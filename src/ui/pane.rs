//! Volet de fichiers (local ou distant) : barre d'outils, chemin, tableau
//! triable, sélection multiple, menu contextuel, glisser-déposer.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Color32, DragAndDrop, Id, Key, Layout, Modifiers, RichText, Sense, Stroke, TextEdit, Ui,
};
use egui_extras::{Column, TableBuilder};

use crate::fsentry::{self, FileEntry, SortKey};

/// Position d'un volet dans l'onglet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub const BOTH: [Side; 2] = [Side::Left, Side::Right];

    pub fn idx(self) -> usize {
        match self {
            Side::Left => 0,
            Side::Right => 1,
        }
    }

    pub fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Side::Left => "gauche",
            Side::Right => "droit",
        }
    }
}

/// Contenu glissé d'un volet à l'autre.
#[derive(Clone)]
pub struct DragPayload {
    pub tab: u64,
    pub side: Side,
    pub entries: Vec<FileEntry>,
}

pub enum PaneAction {
    Navigate(PathBuf),
    Refresh,
    Up,
    Home,
    /// Transférer vers l'autre volet.
    Transfer(Vec<FileEntry>),
    /// Éléments déposés depuis l'autre volet (dossier cible éventuel).
    Dropped(Vec<FileEntry>, Option<PathBuf>),
    Delete(Vec<FileEntry>),
    Rename(FileEntry),
    NewFolder,
    Chmod(FileEntry),
    OpenExternal(PathBuf),
    /// Modifier un fichier distant avec l'éditeur local.
    Edit(FileEntry),
    CopyPath(PathBuf),
    AddBookmark(PathBuf),
    RemoveBookmark(PathBuf),
}

pub struct PaneState {
    pub side: Side,
    /// Affiche cet ordinateur (sinon un serveur).
    pub local: bool,
    /// Dossier affiché.
    pub path: PathBuf,
    /// Dernier dossier demandé (peut différer de `path` pendant un chargement distant).
    pub requested: PathBuf,
    pub path_edit: String,
    pub entries: Vec<FileEntry>,
    pub selected: HashSet<PathBuf>,
    anchor: Option<usize>,
    pub sort_key: SortKey,
    pub sort_asc: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub filter: String,
    scroll_top: bool,
}

pub struct PaneOpts<'a> {
    pub tab: u64,
    pub enabled: bool,
    pub can_transfer: bool,
    /// Verbe du bouton de transfert (« Envoyer », « Télécharger », « Copier »).
    pub verb: &'a str,
    pub transfer_tip: &'a str,
    pub show_hidden: bool,
    pub active: bool,
    /// Dossiers favoris de ce que montre le volet (`None` : serveur non
    /// enregistré, sans favoris).
    pub bookmarks: Option<&'a [String]>,
    /// Flèche vers l'autre explorateur, d'après sa place (➡ ⬅ ⬆ ⬇).
    pub arrow: &'a str,
    /// Message du volet vide pendant l'attente (« Connexion à … »).
    pub waiting: Option<&'a str>,
}

impl PaneState {
    pub fn new(side: Side, local: bool) -> Self {
        Self {
            side,
            local,
            path: PathBuf::new(),
            requested: PathBuf::new(),
            path_edit: String::new(),
            entries: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            sort_key: SortKey::Name,
            sort_asc: true,
            loading: false,
            error: None,
            filter: String::new(),
            scroll_top: false,
        }
    }

    /// Remplace le contenu affiché. La sélection est conservée si l'on
    /// rafraîchit le même dossier.
    pub fn set_listing(&mut self, path: PathBuf, mut entries: Vec<FileEntry>) {
        fsentry::sort_entries(&mut entries, self.sort_key, self.sort_asc);
        if path != self.path {
            self.selected.clear();
            self.anchor = None;
            self.filter.clear();
            self.scroll_top = true;
        } else {
            let names: HashSet<&PathBuf> = entries.iter().map(|e| &e.path).collect();
            self.selected.retain(|p| names.contains(p));
        }
        self.path_edit = if self.local { path.display().to_string() } else { crate::rpath::text(&path) };
        self.path = path.clone();
        self.requested = path;
        self.entries = entries;
        self.loading = false;
        self.error = None;
    }

    pub fn selected_entries(&self) -> Vec<FileEntry> {
        self.entries.iter().filter(|e| self.selected.contains(&e.path)).cloned().collect()
    }

    fn visible(&self, show_hidden: bool) -> Vec<usize> {
        let filter = self.filter.to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| show_hidden || !e.is_hidden())
            .filter(|(_, e)| filter.is_empty() || e.name.to_lowercase().contains(&filter))
            .map(|(i, _)| i)
            .collect()
    }

    fn resort(&mut self) {
        fsentry::sort_entries(&mut self.entries, self.sort_key, self.sort_asc);
        self.anchor = None;
    }
}

/// Largeur minimale de la colonne « Nom » : en dessous, le tableau défile
/// horizontalement au lieu de rétrécir.
const NAME_MIN_WIDTH: f32 = 180.0;

/// Largeurs initiales des colonnes Taille, Modifié et Droits.
const SIDE_COLUMNS: [f32; 3] = [80.0, 125.0, 90.0];

fn icon_for(e: &FileEntry) -> &'static str {
    if e.is_dir {
        if e.is_link { "🔗" } else { "📁" }
    } else if e.is_link {
        "🔗"
    } else {
        "📄"
    }
}

fn tool_button(ui: &mut Ui, enabled: bool, icon: &str, tip: &str) -> bool {
    ui.add_enabled(enabled, egui::Button::new(icon).min_size(egui::vec2(26.0, 22.0)))
        .on_hover_text(tip)
        .on_disabled_hover_text(tip)
        .clicked()
}

/// Bouton des favoris : aller à un dossier favori, ajouter ou retirer
/// le dossier affiché.
fn bookmarks_button(ui: &mut Ui, pane: &PaneState, opts: &PaneOpts, actions: &mut Vec<PaneAction>) {
    let tip = if opts.bookmarks.is_some() { "Dossiers favoris" } else { "Favoris : enregistrez d'abord ce serveur" };
    let resp = ui
        .add_enabled(opts.enabled && opts.bookmarks.is_some(), egui::Button::new("⭐").min_size(egui::vec2(26.0, 22.0)))
        .on_hover_text(tip)
        .on_disabled_hover_text(tip);
    let Some(list) = opts.bookmarks else { return };
    egui::Popup::menu(&resp).show(|ui| {
        ui.set_min_width(220.0);
        let current = pane.path.to_string_lossy().into_owned();
        for b in list {
            if ui.selectable_label(*b == current, format!("📁 {b}")).clicked() {
                actions.push(PaneAction::Navigate(PathBuf::from(b)));
                ui.close();
            }
        }
        if list.is_empty() {
            ui.weak("Aucun favori");
        }
        ui.separator();
        let known = list.contains(&current);
        if !known && ui.button("⭐ Ajouter ce dossier").clicked() {
            actions.push(PaneAction::AddBookmark(pane.path.clone()));
            ui.close();
        }
        if known && ui.button("🗑 Retirer ce dossier").clicked() {
            actions.push(PaneAction::RemoveBookmark(pane.path.clone()));
            ui.close();
        }
    });
}

fn transfer_label(_pane: &PaneState, opts: &PaneOpts, n: usize) -> String {
    match opts.arrow {
        "⬅" | "⬆" => format!("{} {} ({n})", opts.arrow, opts.verb),
        a => format!("{} ({n}) {a}", opts.verb),
    }
}

/// Dessine le volet et renvoie les actions demandées par l'utilisateur.
/// `header` dessine le début de la ligne de titre (choix du serveur, état).
pub fn show_pane(ui: &mut Ui, pane: &mut PaneState, opts: &PaneOpts, header: impl FnOnce(&mut Ui)) -> Vec<PaneAction> {
    let mut actions = Vec::new();
    let enabled = opts.enabled;
    let has_parent = pane.path.parent().is_some();
    let pane_rect = ui.available_rect_before_wrap();

    // --- En-tête : titre + boutons ---
    ui.horizontal(|ui| {
        header(ui);
        if pane.loading && !pane.entries.is_empty() {
            ui.spinner();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let sel = pane.selected.len();
            let mut label = transfer_label(pane, opts, sel);
            // Volet étroit : flèche et nombre seulement (le verbe est dans l'infobulle).
            let full = egui::WidgetText::from(label.as_str())
                .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button)
                .size()
                .x
                + 2.0 * ui.spacing().button_padding.x;
            if ui.available_width() < full {
                label = match pane.side {
                    Side::Left => format!("{sel} ➡"),
                    Side::Right => format!("⬅ {sel}"),
                };
            }
            if ui
                .add_enabled(enabled && opts.can_transfer && sel > 0, egui::Button::new(label))
                .on_hover_text(opts.transfer_tip)
                .on_disabled_hover_text(opts.transfer_tip)
                .clicked()
            {
                actions.push(PaneAction::Transfer(pane.selected_entries()));
            }
        });
    });

    ui.horizontal(|ui| {
        if tool_button(ui, enabled && has_parent, "⬆", "Dossier parent (Retour arrière)") {
            actions.push(PaneAction::Up);
        }
        if tool_button(ui, enabled, "🏠", "Dossier personnel") {
            actions.push(PaneAction::Home);
        }
        if tool_button(ui, enabled, "🔄", "Actualiser (F5)") {
            actions.push(PaneAction::Refresh);
        }
        if tool_button(ui, enabled, "➕", "Nouveau dossier") {
            actions.push(PaneAction::NewFolder);
        }
        bookmarks_button(ui, pane, opts, &mut actions);
        let resp = ui.add_enabled(
            enabled,
            TextEdit::singleline(&mut pane.path_edit)
                .desired_width(f32::INFINITY)
                .hint_text("Chemin…"),
        );
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let text = pane.path_edit.trim().to_string();
            if !text.is_empty() {
                let p = if pane.local {
                    crate::config::expand_tilde(&text)
                } else {
                    PathBuf::from(text)
                };
                actions.push(PaneAction::Navigate(p));
            }
        }
    });

    if let Some(err) = &pane.error {
        egui::Frame::group(ui.style()).fill(ui.visuals().extreme_bg_color).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().id_salt("pane-error").max_height(140.0).show(ui, |ui| {
                ui.colored_label(ui.visuals().error_fg_color, format!("⚠ {err}"));
            });
        });
    }

    let visible = pane.visible(opts.show_hidden);

    // --- Pied : filtre et compteurs (réservé avant le tableau) ---
    let footer_h = ui.spacing().interact_size.y + 6.0;
    let table_h = (ui.available_height() - footer_h).max(60.0);

    // --- Tableau ---
    let row_h = ui.spacing().interact_size.y.max(20.0);
    let parent_row = usize::from(has_parent);
    let n_rows = visible.len() + parent_row;
    let modifiers = ui.input(|i| i.modifiers);
    let dragging_foreign = DragAndDrop::payload::<DragPayload>(ui.ctx())
        .is_some_and(|p| p.side != pane.side && p.tab == opts.tab);

    let mut click: Option<(usize, Modifiers)> = None;
    let mut secondary: Option<usize> = None;
    let mut open: Option<usize> = None;
    let mut go_up = false;
    let mut drag_row: Option<usize> = None;
    let mut drop_dir: Option<PathBuf> = None;
    let mut ctx_action: Option<PaneAction> = None;

    // Toutes les colonnes restent affichées : quand le volet est trop étroit,
    // le tableau garde sa largeur minimale et défile horizontalement. « Nom »
    // prend la place restante ; Taille, Modifié et Droits se redimensionnent
    // (leur largeur totale, lue à l'image précédente, fixe le minimum).
    let left = pane.side == Side::Left;
    let side_w_id = Id::new(("pane-side-columns", opts.tab, left));
    let side_w: f32 = ui.data(|d| d.get_temp(side_w_id)).unwrap_or(SIDE_COLUMNS.iter().sum());
    let table_min_w = NAME_MIN_WIDTH
        + side_w
        + ui.spacing().item_spacing.x * SIDE_COLUMNS.len() as f32
        + ui.spacing().scroll.allocated_width();
    let table_w = ui.available_width().max(table_min_w.ceil() + 1.0);
    let mut seen_side_w: Option<f32> = None;
    let hscroll = egui::ScrollArea::horizontal()
        .id_salt(("pane-hscroll", opts.tab, left))
        .auto_shrink([false, false])
        .max_height(table_h);
    let table_out = hscroll.show(ui, |ui| {
        let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(table_w, table_h));
        let mut scope = egui::UiBuilder::new().max_rect(rect);
        if !enabled {
            scope = scope.disabled();
        }
        ui.scope_builder(scope, |ui| {
            let table = TableBuilder::new(ui)
                .id_salt(("pane", opts.tab, left))
                .striped(true)
                .resizable(true)
                .sense(Sense::click_and_drag())
                .cell_layout(Layout::left_to_right(Align::Center))
                // Non redimensionnable : sa largeur suit celle du volet.
                .column(Column::remainder().at_least(NAME_MIN_WIDTH).clip(true).resizable(false))
                .column(Column::initial(SIDE_COLUMNS[0]).at_least(50.0).clip(true))
                .column(Column::initial(SIDE_COLUMNS[1]).at_least(60.0).clip(true))
                .column(Column::initial(SIDE_COLUMNS[2]).at_least(60.0).clip(true));
            let mut table = table
                .min_scrolled_height(0.0)
                .max_scroll_height(table_h)
                .auto_shrink([false, false]);
            if std::mem::take(&mut pane.scroll_top) {
                table = table.scroll_to_row(0, Some(Align::TOP));
            }
            let mut sort_clicked: Option<SortKey> = None;
            let header = |ui: &mut Ui, label: &str, key: SortKey, pane: &PaneState, out: &mut Option<SortKey>| {
                let arrow = if pane.sort_key == key {
                    if pane.sort_asc { " ⏶" } else { " ⏷" }
                } else {
                    ""
                };
                if ui
                    .add(egui::Label::new(RichText::new(format!("{label}{arrow}")).strong()).sense(Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    *out = Some(key);
                }
            };
            table
                .header(row_h + 2.0, |mut h| {
                    h.col(|ui| header(ui, "Nom", SortKey::Name, pane, &mut sort_clicked));
                    h.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            header(ui, "Taille", SortKey::Size, pane, &mut sort_clicked)
                        });
                    });
                    h.col(|ui| header(ui, "Modifié", SortKey::Modified, pane, &mut sort_clicked));
                    h.col(|ui| header(ui, "Droits", SortKey::Mode, pane, &mut sort_clicked));
                })
                .body(|body| {
                    seen_side_w = Some(body.widths()[1..].iter().sum());
                    body.rows(row_h, n_rows, |mut row| {
                        let r = row.index();
                        if r < parent_row {
                            row.col(|ui| {
                                ui.label("⬆ ..");
                            });
                            for _ in SIDE_COLUMNS {
                                row.col(|_| {});
                            }
                            let resp = row.response();
                            if resp.double_clicked() {
                                go_up = true;
                            }
                            if dragging_foreign && resp.contains_pointer() {
                                // Dépôt sur « .. » : dossier parent, signalé
                                // comme un dépôt sur un dossier.
                                drop_dir = pane.path.parent().map(Path::to_path_buf);
                                ui_highlight(&resp);
                            }
                            return;
                        }
                        let vi = r - parent_row;
                        let e = &pane.entries[visible[vi]];
                        let is_sel = pane.selected.contains(&e.path);
                        row.set_selected(is_sel);
                        row.col(|ui| {
                            let icon_color = if e.is_dir {
                                Color32::from_rgb(222, 178, 80)
                            } else {
                                ui.visuals().weak_text_color()
                            };
                            ui.label(RichText::new(icon_for(e)).color(icon_color));
                            let mut text = RichText::new(&e.name);
                            if e.is_dir {
                                text = text.strong();
                            }
                            if e.is_hidden() {
                                text = text.weak();
                            }
                            ui.add(egui::Label::new(text).truncate());
                        });
                        row.col(|ui| {
                            if !e.is_dir {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(fsentry::format_size(e.size));
                                });
                            }
                        });
                        row.col(|ui| {
                            ui.label(fsentry::format_time(e.mtime));
                        });
                        row.col(|ui| {
                            ui.monospace(fsentry::format_mode(e.mode, e.is_dir, e.is_link));
                        });
                        let resp = row.response();
                        if resp.double_clicked() {
                            open = Some(vi);
                        } else if resp.clicked() {
                            click = Some((vi, modifiers));
                        }
                        if resp.secondary_clicked() && !is_sel {
                            secondary = Some(vi);
                        }
                        if resp.drag_started() {
                            drag_row = Some(vi);
                        }
                        if dragging_foreign && e.is_dir && resp.contains_pointer() {
                            drop_dir = Some(e.path.clone());
                            ui_highlight(&resp);
                        }
                        resp.context_menu(|ui| {
                            let sel = pane.selected_entries();
                            let targets = if sel.is_empty() { vec![e.clone()] } else { sel };
                            let n = targets.len();
                            if e.is_dir && ui.button("📂 Ouvrir").clicked() {
                                ctx_action = Some(PaneAction::Navigate(e.path.clone()));
                                ui.close();
                            }
                            let label = transfer_label(pane, opts, n);
                            if ui
                                .add_enabled(opts.can_transfer, egui::Button::new(label))
                                .on_disabled_hover_text(opts.transfer_tip)
                                .clicked()
                            {
                                ctx_action = Some(PaneAction::Transfer(targets.clone()));
                                ui.close();
                            }
                            if !pane.local && !e.is_dir && ui.button("✏ Modifier avec l'éditeur local").clicked() {
                                ctx_action = Some(PaneAction::Edit(e.clone()));
                                ui.close();
                            }
                            if pane.local && ui.button("🗗 Ouvrir avec l'application par défaut").clicked() {
                                ctx_action = Some(PaneAction::OpenExternal(e.path.clone()));
                                ui.close();
                            }
                            ui.separator();
                            if ui.add_enabled(n == 1, egui::Button::new("✏ Renommer   F2")).clicked() {
                                ctx_action = Some(PaneAction::Rename(e.clone()));
                                ui.close();
                            }
                            if ui.add_enabled(n == 1, egui::Button::new("🔒 Permissions…")).clicked() {
                                ctx_action = Some(PaneAction::Chmod(e.clone()));
                                ui.close();
                            }
                            if ui.button(format!("🗑 Supprimer ({n})   Suppr")).clicked() {
                                ctx_action = Some(PaneAction::Delete(targets.clone()));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("➕ Nouveau dossier").clicked() {
                                ctx_action = Some(PaneAction::NewFolder);
                                ui.close();
                            }
                            if ui.button("📋 Copier le chemin").clicked() {
                                ctx_action = Some(PaneAction::CopyPath(e.path.clone()));
                                ui.close();
                            }
                        });
                        // Glisser : la charge utile est (re)posée tant que la ligne est tirée.
                        if resp.dragged() {
                            let entries = if is_sel { pane.selected_entries() } else { vec![e.clone()] };
                            resp.dnd_set_drag_payload(DragPayload { tab: opts.tab, side: pane.side, entries });
                        }
                    });
                });
            if let Some(key) = sort_clicked {
                if pane.sort_key == key {
                    pane.sort_asc = !pane.sort_asc;
                } else {
                    pane.sort_key = key;
                    pane.sort_asc = true;
                }
                pane.resort();
            }
        });
    });
    // Volet encore vide pendant une connexion ou un chargement : roue et
    // message au milieu.
    if pane.loading && pane.entries.is_empty() {
        let c = table_out.inner_rect.center();
        // Dessinée sans prendre de place : le pied du volet reste en bas.
        egui::Spinner::new().paint_at(ui, egui::Rect::from_center_size(c - egui::vec2(0.0, 14.0), egui::vec2(20.0, 20.0)));
        ui.painter().text(
            c + egui::vec2(0.0, 12.0),
            egui::Align2::CENTER_CENTER,
            opts.waiting.unwrap_or("Chargement…"),
            egui::TextStyle::Body.resolve(ui.style()),
            ui.visuals().weak_text_color(),
        );
    }
    // Une colonne redimensionnée change la largeur minimale du tableau :
    // nouvelle image tout de suite pour l'appliquer.
    if let Some(w) = seen_side_w
        && (w - side_w).abs() > 0.5
    {
        ui.data_mut(|d| d.insert_temp(side_w_id, w));
        ui.ctx().request_repaint();
    }

    // --- Application des clics ---
    if go_up {
        actions.push(PaneAction::Up);
    }
    if let Some(vi) = drag_row {
        let path = pane.entries[visible[vi]].path.clone();
        if !pane.selected.contains(&path) {
            pane.selected.clear();
            pane.selected.insert(path);
            pane.anchor = Some(vi);
        }
    }
    if let Some(vi) = secondary {
        pane.selected.clear();
        pane.selected.insert(pane.entries[visible[vi]].path.clone());
        pane.anchor = Some(vi);
    }
    if let Some((vi, m)) = click {
        let path = pane.entries[visible[vi]].path.clone();
        if m.shift && let Some(a) = pane.anchor.filter(|a| *a < visible.len()) {
            if !m.command {
                pane.selected.clear();
            }
            let (lo, hi) = if a <= vi { (a, vi) } else { (vi, a) };
            for &i in &visible[lo..=hi] {
                pane.selected.insert(pane.entries[i].path.clone());
            }
        } else if m.command {
            if !pane.selected.remove(&path) {
                pane.selected.insert(path);
            }
            pane.anchor = Some(vi);
        } else {
            pane.selected.clear();
            pane.selected.insert(path);
            pane.anchor = Some(vi);
        }
    }
    if let Some(vi) = open {
        let e = pane.entries[visible[vi]].clone();
        if e.is_dir {
            actions.push(PaneAction::Navigate(e.path));
        } else if opts.can_transfer {
            actions.push(PaneAction::Transfer(vec![e]));
        }
    }
    if let Some(a) = ctx_action {
        actions.push(a);
    }

    // --- Pied ---
    ui.horizontal(|ui| {
        let total = pane.entries.len();
        let shown = visible.len();
        let sel = pane.selected.len();
        let size: u64 = pane
            .entries
            .iter()
            .filter(|e| pane.selected.contains(&e.path) && !e.is_dir)
            .map(|e| e.size)
            .sum();
        let mut text = if shown == total {
            format!("{total} élément(s)")
        } else {
            format!("{shown}/{total} élément(s)")
        };
        if sel > 0 {
            text.push_str(&format!(" · {sel} sélectionné(s), {}", fsentry::format_size(size)));
        }
        ui.weak(text);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(TextEdit::singleline(&mut pane.filter).hint_text("🔍 Filtrer").desired_width(140.0));
        });
    });

    // --- Zone de dépôt : tout le volet ---
    let zone = ui.interact(pane_rect, Id::new(("drop", opts.tab, pane.side == Side::Left)), Sense::hover());
    if dragging_foreign && zone.contains_pointer() {
        ui.painter().rect_stroke(
            pane_rect.shrink(1.0),
            4.0,
            Stroke::new(2.0, ui.visuals().selection.stroke.color),
            egui::StrokeKind::Inside,
        );
    }
    // (`dnd_release_payload` retire aussi une charge d'un autre type, comme le
    // déplacement d'une fenêtre : seulement des fichiers ici.)
    if DragAndDrop::has_payload_of_type::<DragPayload>(ui.ctx())
        && let Some(payload) = zone.dnd_release_payload::<DragPayload>()
        && payload.side != pane.side
        && payload.tab == opts.tab
    {
        actions.push(PaneAction::Dropped(payload.entries.clone(), drop_dir));
    }

    // --- Clavier (volet actif uniquement) ---
    if opts.active && enabled && !ui.ctx().egui_wants_keyboard_input() {
        handle_keys(ui, pane, &visible, opts, &mut actions);
    }

    actions
}

fn ui_highlight(resp: &egui::Response) {
    resp.ctx.debug_painter().rect_filled(resp.rect, 2.0, Color32::from_rgba_unmultiplied(100, 150, 255, 40));
}

fn handle_keys(ui: &mut Ui, pane: &mut PaneState, visible: &[usize], opts: &PaneOpts, actions: &mut Vec<PaneAction>) {
    let (f5, del, f2, back, enter, select_all, down, up) = ui.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::F5),
            i.consume_key(Modifiers::NONE, Key::Delete),
            i.consume_key(Modifiers::NONE, Key::F2),
            i.consume_key(Modifiers::NONE, Key::Backspace),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::COMMAND, Key::A),
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
        )
    });
    if f5 {
        actions.push(PaneAction::Refresh);
    }
    if back && pane.path.parent().is_some() {
        actions.push(PaneAction::Up);
    }
    let sel = pane.selected_entries();
    if del && !sel.is_empty() {
        actions.push(PaneAction::Delete(sel.clone()));
    }
    if f2 && sel.len() == 1 {
        actions.push(PaneAction::Rename(sel[0].clone()));
    }
    if enter && sel.len() == 1 {
        if sel[0].is_dir {
            actions.push(PaneAction::Navigate(sel[0].path.clone()));
        } else if opts.can_transfer {
            actions.push(PaneAction::Transfer(sel));
        }
    } else if enter && sel.len() > 1 && opts.can_transfer {
        actions.push(PaneAction::Transfer(sel));
    }
    if select_all {
        pane.selected = visible.iter().map(|&i| pane.entries[i].path.clone()).collect();
    }
    if (down || up) && !visible.is_empty() {
        let cur = pane.anchor.filter(|a| *a < visible.len());
        let next = match (cur, down) {
            (None, _) => 0,
            (Some(c), true) => (c + 1).min(visible.len() - 1),
            (Some(c), false) => c.saturating_sub(1),
        };
        pane.selected.clear();
        pane.selected.insert(pane.entries[visible[next]].path.clone());
        pane.anchor = Some(next);
    }
}
