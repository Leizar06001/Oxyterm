//! Terminal VT100/xterm affiché dans egui. L'émulation (séquences
//! d'échappement, grille, historique, sélection) est celle
//! d'`alacritty_terminal` ; ce module dessine la grille et traduit le clavier
//! en octets à envoyer.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side as CellSide};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexSearch};
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Processor, Rgb};
use eframe::egui::{
    self, Color32, CursorIcon, Event, EventFilter, FontId, Id, Key, Modifiers, Pos2, Rect, Sense, Stroke, TextEdit,
    Ui, UiBuilder, Vec2,
    text::{LayoutJob, TextFormat},
};

use crate::config::{TERMINAL_FONT_RANGE, TERMINAL_FONT_SIZE, TermTheme};

const PAD: f32 = 4.0;
/// Fond et texte du résultat de recherche affiché.
const MATCH_BG: Color32 = Color32::from_rgb(230, 170, 40);
const MATCH_FG: Color32 = Color32::BLACK;

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Couleurs d'un thème : texte, fond, curseur et les 16 couleurs de base
/// (normales puis vives).
struct Palette {
    fg: Color32,
    bg: Color32,
    cursor: Color32,
    base: [Color32; 16],
}

const DARK: Palette = Palette {
    fg: hex(0xd4d4d4),
    bg: hex(0x1a1b1e),
    cursor: hex(0xc8c8c8),
    base: [
        hex(0x000000), hex(0xcd3131), hex(0x0dbc79), hex(0xe5e510), hex(0x2472c8), hex(0xbc3fbc), hex(0x11a8cd),
        hex(0xe5e5e5), hex(0x666666), hex(0xf14c4c), hex(0x23d18b), hex(0xf5f543), hex(0x3b8eea), hex(0xd670d6),
        hex(0x29b8db), hex(0xffffff),
    ],
};

const LIGHT: Palette = Palette {
    fg: hex(0x383a42),
    bg: hex(0xfafafa),
    cursor: hex(0x526fff),
    base: [
        hex(0x383a42), hex(0xe45649), hex(0x50a14f), hex(0xc18401), hex(0x4078f2), hex(0xa626a4), hex(0x0184bc),
        hex(0xa0a1a7), hex(0x4f525e), hex(0xe06c75), hex(0x3e953a), hex(0x986801), hex(0x2f5fd0), hex(0x9a1f98),
        hex(0x0997b3), hex(0x202227),
    ],
};

const SOLARIZED: Palette = Palette {
    fg: hex(0x839496),
    bg: hex(0x002b36),
    cursor: hex(0x93a1a1),
    base: [
        hex(0x073642), hex(0xdc322f), hex(0x859900), hex(0xb58900), hex(0x268bd2), hex(0xd33682), hex(0x2aa198),
        hex(0xeee8d5), hex(0x586e75), hex(0xcb4b16), hex(0x93a1a1), hex(0xb58900), hex(0x839496), hex(0x6c71c4),
        hex(0x93a1a1), hex(0xfdf6e3),
    ],
};

const GRUVBOX: Palette = Palette {
    fg: hex(0xebdbb2),
    bg: hex(0x282828),
    cursor: hex(0xebdbb2),
    base: [
        hex(0x282828), hex(0xcc241d), hex(0x98971a), hex(0xd79921), hex(0x458588), hex(0xb16286), hex(0x689d6a),
        hex(0xa89984), hex(0x928374), hex(0xfb4934), hex(0xb8bb26), hex(0xfabd2f), hex(0x83a598), hex(0xd3869b),
        hex(0x8ec07c), hex(0xebdbb2),
    ],
};

fn palette(theme: TermTheme) -> &'static Palette {
    match theme {
        TermTheme::Dark => &DARK,
        TermTheme::Light => &LIGHT,
        TermTheme::Solarized => &SOLARIZED,
        TermTheme::Gruvbox => &GRUVBOX,
    }
}

/// Réglages communs à tous les terminaux (police, couleurs), déposés par
/// l'application dans la mémoire d'egui. Le zoom au clavier les modifie :
/// l'application les relit pour les enregistrer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TermPrefs {
    pub font_size: f32,
    pub theme: TermTheme,
    /// Barre de surveillance sous les terminaux SSH.
    pub monitor: bool,
    /// Lignes d'historique.
    pub scrollback: usize,
    /// Copier la sélection dès qu'elle est faite.
    pub copy_on_select: bool,
}

impl Default for TermPrefs {
    fn default() -> Self {
        Self { font_size: TERMINAL_FONT_SIZE, theme: TermTheme::default(), monitor: true, scrollback: 10_000, copy_on_select: false }
    }
}

impl TermPrefs {
    pub fn from_settings(s: &crate::config::Settings) -> Self {
        Self {
            font_size: s.terminal_font_size,
            theme: s.terminal_theme,
            monitor: s.remote_monitor,
            scrollback: s.scrollback,
            copy_on_select: s.copy_on_select,
        }
    }
}

/// Dossier des journaux (réglage de l'application, gardé dans la mémoire d'egui).
pub fn logs_dir(ctx: &egui::Context) -> std::path::PathBuf {
    ctx.data(|d| d.get_temp::<std::path::PathBuf>(Id::new("oxyterm-logs-dir")))
        .unwrap_or_else(|| crate::config::home_dir().join("oxyterm-logs"))
}

pub fn set_logs_dir(ctx: &egui::Context, dir: std::path::PathBuf) {
    ctx.data_mut(|d| d.insert_temp(Id::new("oxyterm-logs-dir"), dir));
}

impl TermPrefs {
    fn id() -> Id {
        Id::new("oxyterm-terminal-prefs")
    }

    pub fn get(ctx: &egui::Context) -> Self {
        ctx.data(|d| d.get_temp(Self::id())).unwrap_or_default()
    }

    pub fn set(self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(Self::id(), self));
    }
}

/// Recherche dans l'historique.
#[derive(Default)]
struct Search {
    query: String,
    regex: Option<RegexSearch>,
    /// Résultat affiché.
    current: Option<Match>,
    /// Donner le focus au champ au prochain affichage.
    focus: bool,
}

/// Ce que le terminal signale en traitant les données reçues.
#[derive(Default)]
struct Signals {
    /// Réponses à renvoyer à l'appareil (position du curseur…).
    replies: Vec<u8>,
    /// Titre de fenêtre demandé par le programme (séquence OSC 0/2).
    title: Option<String>,
}

#[derive(Clone, Default)]
struct Replies(Arc<Mutex<Signals>>);

impl Replies {
    fn lock(&self) -> std::sync::MutexGuard<'_, Signals> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl EventListener for Replies {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::PtyWrite(s) => self.lock().replies.extend_from_slice(s.as_bytes()),
            TermEvent::Title(t) => self.lock().title = Some(t.chars().filter(|c| !c.is_control()).take(120).collect()),
            TermEvent::ResetTitle => self.lock().title = None,
            _ => {}
        }
    }
}

/// Comportement du clavier.
#[derive(Clone, Copy)]
pub struct KeyOpts<'a> {
    /// Octets envoyés par la touche Entrée.
    pub enter: &'a [u8],
    /// Ctrl+V colle (sinon il envoie ^V, comme dans un terminal Linux ;
    /// Ctrl+Maj+V et Maj+Inser collent toujours).
    pub ctrl_v_pastes: bool,
}

pub struct Terminal {
    /// Identifiant egui, propre à ce terminal et stable : le focus clavier y
    /// reste même si ce qui l'entoure change (barre de surveillance qui
    /// apparaît une fois connecté, terminal déplacé dans la disposition).
    /// Un identifiant tiré de sa place le perdrait à chaque changement.
    id: Id,
    term: Term<Replies>,
    parser: Processor,
    replies: Replies,
    cols: usize,
    rows: usize,
    /// Défilement à la molette pas encore appliqué (fraction de ligne).
    scroll_acc: f32,
    /// Prendre le focus au prochain affichage.
    focus_next: bool,
    /// Collage demandé (menu, Maj+Inser) : le contenu arrive plus tard.
    paste_requested: bool,
    /// Barre de recherche ouverte.
    search: Option<Search>,
    /// Lien sous la souris (Cmd/Ctrl enfoncé) : souligné.
    hover_link: Option<Match>,
    /// Souris transmise au programme : bouton enfoncé (code), dernière case.
    mouse_down: Option<u8>,
    mouse_cell: Option<(usize, usize)>,
    /// Lignes d'historique en vigueur (réglage appliqué à l'affichage).
    scrollback: usize,
}

impl Terminal {
    pub fn new() -> Self {
        let replies = Replies::default();
        let (cols, rows) = (80, 24);
        let config = TermConfig { scrolling_history: 10_000, ..TermConfig::default() };
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: Id::new(("terminal", NEXT.fetch_add(1, Ordering::Relaxed))),
            term: Term::new(config, &TermSize::new(cols, rows), replies.clone()),
            parser: Processor::new(),
            replies,
            cols,
            rows,
            scroll_acc: 0.0,
            focus_next: false,
            paste_requested: false,
            search: None,
            hover_link: None,
            mouse_down: None,
            mouse_cell: None,
            scrollback: 10_000,
        }
    }

    /// Octets reçus de l'appareil.
    pub fn feed(&mut self, data: &[u8]) {
        self.parser.advance(&mut self.term, data);
    }

    /// Réponses produites par le terminal, à envoyer à l'appareil.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies.lock().replies)
    }

    /// Titre choisi par le programme en cours, s'il y en a un.
    pub fn title(&self) -> Option<String> {
        self.replies.lock().title.clone().filter(|t| !t.trim().is_empty())
    }

    /// Un programme plein écran (`vim`, `less`…) est-il affiché ?
    pub fn alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Donne le focus clavier au terminal au prochain affichage.
    pub fn grab_focus(&mut self) {
        self.focus_next = true;
    }

    /// Efface l'écran et l'historique.
    pub fn clear(&mut self) {
        self.term.selection = None;
        self.feed(b"\x1b[H\x1b[2J\x1b[3J");
    }

    /// Texte de l'écran visible.
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.term.bounds_to_string(Point::new(alacritty_terminal::index::Line(0), Column(0)), end)
    }

    /// Texte de l'historique et de l'écran.
    pub fn all_text(&self) -> String {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.term.bounds_to_string(start, end)
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    pub fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    /// Ouvre la barre de recherche (ou y redonne le focus).
    pub fn open_search(&mut self) {
        self.search.get_or_insert_with(Search::default).focus = true;
    }

    /// Dessine le terminal sur tout l'espace disponible et traite clavier et
    /// souris. Renvoie les octets tapés ; les réponses du terminal se lisent
    /// avec [`Terminal::take_replies`].
    pub fn show(&mut self, ui: &mut Ui, keys: KeyOpts) -> Vec<u8> {
        let prefs = TermPrefs::get(ui.ctx());
        if prefs.scrollback != self.scrollback {
            self.scrollback = prefs.scrollback;
            self.term.set_options(TermConfig { scrolling_history: prefs.scrollback, ..TermConfig::default() });
        }
        let pal = palette(prefs.theme);
        let font = FontId::monospace(prefs.font_size);
        let (cw, rh) = ui.ctx().fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let (_, rect) = ui.allocate_space(ui.available_size());
        let resp = ui.interact(rect, self.id, Sense::click_and_drag());
        let id = resp.id;
        if resp.clicked() || resp.drag_started() || std::mem::take(&mut self.focus_next) {
            resp.request_focus();
        }
        // Un clic ailleurs rend le clavier au reste de la fenêtre (sinon une
        // touche destinée à la liste des fichiers partirait vers le shell).
        let clicked_outside =
            ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p)));
        if clicked_outside && resp.has_focus() {
            resp.surrender_focus();
        }
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
            )
        });
        let focused = resp.has_focus();
        // Cmd/Ctrl + survol d'un lien : souligné, ouvert au clic.
        self.hover_link = None;
        let link_mod = ui.input(|i| i.modifiers.command);
        if resp.hovered() {
            let link = match ui.input(|i| i.pointer.hover_pos()) {
                Some(pos) if link_mod => {
                    let origin = rect.min + Vec2::splat(PAD);
                    self.link_at(self.cell_at(pos, origin, cw, rh).0)
                }
                _ => None,
            };
            match link {
                Some((_, range)) => {
                    self.hover_link = Some(range);
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                None => ui.ctx().set_cursor_icon(CursorIcon::Text),
            }
        }

        // Taille de la grille d'après la place disponible.
        let cols = (((rect.width() - 2.0 * PAD) / cw).floor() as usize).max(20);
        let rows = (((rect.height() - 2.0 * PAD) / rh).floor() as usize).max(4);
        if (cols, rows) != (self.cols, self.rows) {
            self.cols = cols;
            self.rows = rows;
            self.term.resize(TermSize::new(cols, rows));
        }
        let origin = rect.min + Vec2::splat(PAD);

        let reporting = self.mouse_reporting(ui);
        let mut out = self.mouse(ui, &resp, rect, origin, cw, rh, reporting);
        if focused || self.paste_requested {
            out.extend(self.keyboard(ui, keys, focused));
        }
        // Programme qui suit la souris : le clic droit lui revient (Maj+clic
        // droit : menu).
        if !reporting {
            self.context_menu(&resp);
        }
        if !out.is_empty() {
            self.term.selection = None;
            self.term.scroll_display(Scroll::Bottom);
        }
        let highlight = self.search.as_ref().and_then(|s| s.current.clone());
        self.paint(ui, rect, origin, &font, cw, rh, focused, pal, highlight.as_ref());
        if self.search.is_some() {
            self.search_bar(ui, rect);
        }
        out
    }

    /// Barre de recherche, en haut à droite du terminal.
    fn search_bar(&mut self, ui: &mut Ui, rect: Rect) {
        let width = 340.0_f32.min(rect.width() - 8.0);
        let bar = Rect::from_min_size(Pos2::new(rect.max.x - width - 4.0, rect.min.y + 4.0), Vec2::new(width, 34.0));
        let (mut changed, mut older, mut newer, mut close) = (false, false, false, false);
        ui.scope_builder(UiBuilder::new().max_rect(bar), |ui| {
            let Some(s) = self.search.as_mut() else { return };
            egui::Frame::popup(ui.style()).inner_margin(4.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let resp = ui.add(TextEdit::singleline(&mut s.query).hint_text("Rechercher").desired_width(150.0));
                    if std::mem::take(&mut s.focus) {
                        resp.request_focus();
                    }
                    changed = resp.changed();
                    let (enter, shift, escape) =
                        ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
                    if resp.lost_focus() && enter {
                        // Entrée : plus ancien ; Maj+Entrée : plus récent.
                        if shift {
                            newer = true;
                        } else {
                            older = true;
                        }
                        s.focus = true;
                    }
                    if resp.lost_focus() && escape {
                        close = true;
                    }
                    older |= ui.small_button("⏶").on_hover_text("Plus ancien (Entrée)").clicked();
                    newer |= ui.small_button("⏷").on_hover_text("Plus récent (Maj+Entrée)").clicked();
                    if !s.query.is_empty() && s.current.is_none() {
                        ui.colored_label(ui.visuals().warn_fg_color, "introuvable");
                    }
                    close |= ui.small_button("✖").on_hover_text("Fermer (Échap)").clicked();
                });
            });
        });
        if changed {
            self.search_from_bottom();
        }
        if older {
            self.search_step(Direction::Left);
        }
        if newer {
            self.search_step(Direction::Right);
        }
        if close {
            self.search = None;
            self.focus_next = true;
        }
    }

    /// Nouvelle recherche : le résultat le plus récent.
    fn search_from_bottom(&mut self) {
        let Some(s) = self.search.as_mut() else { return };
        s.current = None;
        s.regex = if s.query.is_empty() { None } else { RegexSearch::new(&escape_regex(&s.query)).ok() };
        self.search_step(Direction::Left);
    }

    /// Résultat suivant vers le haut (`Left`, plus ancien) ou vers le bas.
    fn search_step(&mut self, dir: Direction) {
        let Self { term, search, .. } = self;
        let Some(s) = search.as_mut() else { return };
        let Some(regex) = s.regex.as_mut() else { return };
        let origin = match (&s.current, dir) {
            (Some(m), Direction::Left) => m.start().sub(term, Boundary::None, 1),
            (Some(m), Direction::Right) => m.end().add(term, Boundary::None, 1),
            (None, _) => Point::new(term.bottommost_line(), term.last_column()),
        };
        s.current = term.search_next(regex, origin, dir, CellSide::Left, None);
        if let Some(m) = &s.current {
            term.scroll_to_point(*m.start());
        }
    }

    /// Lien à cette position : lien OSC 8 du programme, sinon adresse
    /// `http(s)://` du texte (sur une ligne, même repliée).
    fn link_at(&self, point: Point) -> Option<(String, Match)> {
        let grid = self.term.grid();
        let cell = &grid[point.line][point.column];
        if let Some(link) = cell.hyperlink() {
            let same = |c: usize| grid[point.line][Column(c)].hyperlink().is_some_and(|h| h == link);
            let mut start = point.column.0;
            while start > 0 && same(start - 1) {
                start -= 1;
            }
            let mut end = point.column.0;
            while end < self.cols - 1 && same(end + 1) {
                end += 1;
            }
            let range = Point::new(point.line, Column(start))..=Point::new(point.line, Column(end));
            return Some((link.uri().to_string(), range));
        }
        let first = self.term.line_search_left(point);
        let last = self.term.line_search_right(point);
        let mut cells: Vec<(Point, char)> = Vec::new();
        for line in first.line.0..=last.line.0 {
            for col in 0..self.cols {
                let c = &grid[Line(line)][Column(col)];
                if !c.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    cells.push((Point::new(Line(line), Column(col)), c.c));
                }
            }
        }
        let chars: Vec<char> = cells.iter().map(|(_, c)| *c).collect();
        let i = cells.iter().position(|(p, _)| *p == point)?;
        let range = find_urls(&chars).into_iter().find(|r| r.contains(&i))?;
        let url: String = chars[range.clone()].iter().collect();
        Some((url, cells[range.start].0..=cells[range.end - 1].0))
    }

    fn cell_at(&self, pos: Pos2, origin: Pos2, cw: f32, rh: f32) -> (Point, CellSide) {
        let x = ((pos.x - origin.x) / cw).max(0.0);
        let y = ((pos.y - origin.y) / rh).max(0.0);
        let col = (x as usize).min(self.cols - 1);
        let line = (y as usize).min(self.rows - 1);
        let side = if x.fract() < 0.5 { CellSide::Left } else { CellSide::Right };
        let offset = self.term.grid().display_offset();
        (alacritty_terminal::term::viewport_to_point(offset, Point::new(line, Column(col))), side)
    }

    /// Le programme suit-il la souris (`htop`, `mc`, `vim` avec `mouse=a`) ?
    /// Maj enfoncée : la souris reste au terminal (sélection, menu).
    fn mouse_reporting(&mut self, ui: &Ui) -> bool {
        let on = self.term.mode().intersects(TermMode::MOUSE_MODE) && !ui.input(|i| i.modifiers.shift);
        if !on {
            self.mouse_down = None;
            self.mouse_cell = None;
        }
        on
    }

    /// Case sous le pointeur, comptée à partir de 1 (comme le veulent les programmes).
    fn report_cell(&self, pos: Pos2, origin: Pos2, cw: f32, rh: f32) -> (usize, usize) {
        let col = (((pos.x - origin.x) / cw).max(0.0) as usize).min(self.cols - 1);
        let line = (((pos.y - origin.y) / rh).max(0.0) as usize).min(self.rows - 1);
        (col + 1, line + 1)
    }

    /// Clics, relâchements et déplacements transmis au programme.
    /// `over` : le pointeur est sur le terminal (et non sur une fenêtre
    /// affichée par-dessus, comme la palette ou un dialogue).
    #[allow(clippy::too_many_arguments)]
    fn report_mouse(&mut self, ui: &Ui, rect: Rect, over: bool, origin: Pos2, cw: f32, rh: f32) -> Vec<u8> {
        let mode = *self.term.mode();
        let mut out = Vec::new();
        let events = ui.input(|i| i.events.clone());
        for ev in events {
            match ev {
                // Maj+clic : sélection ou menu du terminal, pas pour le programme.
                egui::Event::PointerButton { modifiers, pressed: true, .. } if modifiers.shift => {}
                egui::Event::PointerButton { pos, button, pressed, modifiers } => {
                    let code = match button {
                        egui::PointerButton::Primary => 0,
                        egui::PointerButton::Middle => 1,
                        egui::PointerButton::Secondary => 2,
                        _ => continue,
                    } | mouse_mods(modifiers);
                    let cell = self.report_cell(pos, origin, cw, rh);
                    if pressed {
                        if !rect.contains(pos) || !over {
                            continue;
                        }
                        self.mouse_down = Some(code);
                        out.extend(mouse_report(mode, code, cell, true));
                    } else if let Some(down) = self.mouse_down.take() {
                        out.extend(mouse_report(mode, down, cell, false));
                    }
                    self.mouse_cell = Some(cell);
                }
                egui::Event::PointerMoved(pos) => {
                    let cell = self.report_cell(pos, origin, cw, rh);
                    if self.mouse_cell == Some(cell) {
                        continue;
                    }
                    match self.mouse_down {
                        Some(b) if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => {
                            out.extend(mouse_report(mode, b + 32, cell, true));
                        }
                        None if mode.contains(TermMode::MOUSE_MOTION) && rect.contains(pos) && over => {
                            out.extend(mouse_report(mode, 3 + 32, cell, true));
                        }
                        _ => {}
                    }
                    self.mouse_cell = Some(cell);
                }
                _ => {}
            }
        }
        out
    }

    /// Souris : molette et sélection, ou transmise au programme qui la suit.
    /// Renvoie les octets à envoyer (molette dans un programme plein écran
    /// comme `less` : flèches).
    #[allow(clippy::too_many_arguments)]
    fn mouse(
        &mut self,
        ui: &Ui,
        resp: &egui::Response,
        rect: Rect,
        origin: Pos2,
        cw: f32,
        rh: f32,
        reporting: bool,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        if resp.hovered() {
            let (dy, mods) = ui.input(|i| (i.smooth_scroll_delta.y, i.modifiers));
            if dy != 0.0 && !mods.ctrl {
                self.scroll_acc += dy / rh;
                let lines = self.scroll_acc.trunc() as i32;
                if lines != 0 {
                    self.scroll_acc -= lines as f32;
                    let mode = *self.term.mode();
                    if reporting {
                        // Molette : boutons 64 (haut) et 65 (bas).
                        let pos = ui.input(|i| i.pointer.hover_pos()).unwrap_or(origin);
                        let cell = self.report_cell(pos, origin, cw, rh);
                        let code = if lines > 0 { 64 } else { 65 } | mouse_mods(mods);
                        for _ in 0..lines.unsigned_abs().min(10) {
                            out.extend(mouse_report(mode, code, cell, true));
                        }
                    } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) && !mods.shift {
                        let app = mode.contains(TermMode::APP_CURSOR);
                        let key = if lines > 0 { Key::ArrowUp } else { Key::ArrowDown };
                        let seq = key_bytes(key, Modifiers::NONE, app, b"\r").unwrap_or_default();
                        for _ in 0..lines.unsigned_abs().min(20) {
                            out.extend_from_slice(&seq);
                        }
                    } else {
                        self.term.scroll_display(Scroll::Delta(lines));
                    }
                }
            }
        }
        if reporting {
            out.extend(self.report_mouse(ui, rect, resp.contains_pointer(), origin, cw, rh));
            return out;
        }
        let Some(pos) = resp.interact_pointer_pos() else { return out };
        let (point, side) = self.cell_at(pos, origin, cw, rh);
        if resp.clicked()
            && ui.input(|i| i.modifiers.command)
            && let Some((url, _)) = self.link_at(point)
        {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            return out;
        }
        if resp.double_clicked() {
            self.term.selection = Some(Selection::new(SelectionType::Semantic, point, side));
        } else if resp.drag_started() {
            // Depuis l'endroit où le bouton a été enfoncé (le glisser n'est
            // reconnu que quelques pixels plus loin).
            let start = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            let (p0, s0) = self.cell_at(start, origin, cw, rh);
            let mut sel = Selection::new(SelectionType::Simple, p0, s0);
            sel.update(point, side);
            self.term.selection = Some(sel);
        } else if resp.dragged() {
            if let Some(sel) = self.term.selection.as_mut() {
                sel.update(point, side);
            }
        } else if resp.clicked() {
            self.term.selection = None;
        }
        // Copie à la sélection (réglage) : à la fin du glisser, ou d'un double-clic.
        if (resp.drag_stopped() || resp.double_clicked())
            && TermPrefs::get(ui.ctx()).copy_on_select
            && let Some(text) = self.selection_text().filter(|t| !t.is_empty())
        {
            ui.ctx().copy_text(text);
        }
        out
    }

    fn context_menu(&mut self, resp: &egui::Response) {
        resp.context_menu(|ui| {
            let selection = self.selection_text();
            if ui.add_enabled(selection.is_some(), egui::Button::new("📋 Copier")).clicked() {
                if let Some(text) = selection {
                    ui.ctx().copy_text(text);
                }
                ui.close();
            }
            if ui.button("📥 Coller").clicked() {
                self.request_paste(ui.ctx());
                ui.close();
            }
            ui.separator();
            if ui.button(format!("🔍 Rechercher   {}", search_shortcut_label())).clicked() {
                self.open_search();
                ui.close();
            }
        });
    }

    fn request_paste(&mut self, ctx: &egui::Context) {
        self.paste_requested = true;
        self.focus_next = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }

    fn paste(&self, text: &str, enter: &[u8], out: &mut Vec<u8>) {
        let text = text.replace("\r\n", "\n");
        let bracketed = self.term.mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            out.extend_from_slice(b"\x1b[200~");
        }
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                out.extend_from_slice(enter);
            }
            // Pas d'échappement dans un collage : il ne doit pas pouvoir
            // terminer le mode « collage » ni envoyer de commandes.
            out.extend(part.bytes().filter(|&b| b != 0x1b));
        }
        if bracketed {
            out.extend_from_slice(b"\x1b[201~");
        }
    }

    /// Clavier → octets. Ctrl+C copie s'il y a une sélection (sinon envoie
    /// ^C) ; Ctrl+Maj+C copie toujours ; Ctrl+Maj+V et Maj+Inser collent,
    /// Ctrl+V aussi selon `keys`. Sans le focus, seul un collage demandé
    /// est traité.
    fn keyboard(&mut self, ui: &Ui, keys: KeyOpts, focused: bool) -> Vec<u8> {
        let app_cursor = self.term.mode().contains(TermMode::APP_CURSOR);
        let (events, mods) = ui.input(|i| (i.events.clone(), i.modifiers));
        let mut out = Vec::new();
        // Alt+lettre : la lettre est précédée d'Échap (Meta), sauf si la
        // touche donne un autre caractère (AltGr, Option sur macOS).
        let mut alt_letter: Option<char> = None;
        for ev in events {
            if !focused && !matches!(ev, Event::Paste(_)) {
                continue;
            }
            match ev {
                Event::Text(t) => {
                    if let Some(letter) = alt_letter.take() {
                        let mut chars = t.chars();
                        if chars.next().is_some_and(|c| c.eq_ignore_ascii_case(&letter)) && chars.next().is_none() {
                            out.push(0x1b);
                        }
                    }
                    out.extend_from_slice(t.as_bytes());
                }
                Event::Copy => match self.selection_text() {
                    Some(text) => ui.ctx().copy_text(text),
                    None if !mods.shift => out.push(0x03),
                    None => {}
                },
                Event::Cut => out.push(0x18),
                Event::Paste(text) => {
                    let requested = std::mem::take(&mut self.paste_requested);
                    if !requested && !keys.ctrl_v_pastes && mods.ctrl && !mods.shift {
                        out.push(0x16);
                    } else if requested || focused {
                        self.paste(&text, keys.enter, &mut out);
                    }
                }
                Event::Key { key, pressed: true, modifiers, .. } => {
                    alt_letter = None;
                    if modifiers.shift && matches!(key, Key::PageUp | Key::PageDown) {
                        let page = if key == Key::PageUp { Scroll::PageUp } else { Scroll::PageDown };
                        self.term.scroll_display(page);
                        continue;
                    }
                    if modifiers.shift && !modifiers.ctrl && !modifiers.alt && key == Key::Insert {
                        self.request_paste(ui.ctx());
                        continue;
                    }
                    // Zoom : Cmd (macOS) ou Ctrl avec +, − ou 0, pour tous les terminaux.
                    if (modifiers.command || modifiers.ctrl)
                        && !modifiers.shift
                        && matches!(key, Key::Plus | Key::Equals | Key::Minus | Key::Num0)
                    {
                        let mut prefs = TermPrefs::get(ui.ctx());
                        prefs.font_size = match key {
                            Key::Num0 => TERMINAL_FONT_SIZE,
                            Key::Minus => prefs.font_size - 1.0,
                            _ => prefs.font_size + 1.0,
                        }
                        .clamp(*TERMINAL_FONT_RANGE.start(), *TERMINAL_FONT_RANGE.end());
                        prefs.set(ui.ctx());
                        continue;
                    }
                    if key == Key::F && is_search_shortcut(modifiers) {
                        self.open_search();
                        continue;
                    }
                    if modifiers.alt && !modifiers.ctrl {
                        let name = key.name();
                        if name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric()) {
                            alt_letter = name.chars().next();
                        }
                    }
                    if let Some(bytes) = key_bytes(key, modifiers, app_cursor, keys.enter) {
                        out.extend_from_slice(&bytes);
                    }
                }
                _ => {}
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(
        &self,
        ui: &Ui,
        rect: Rect,
        origin: Pos2,
        font: &FontId,
        cw: f32,
        rh: f32,
        focused: bool,
        pal: &Palette,
        highlight: Option<&Match>,
    ) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, pal.bg);
        let content = self.term.renderable_content();
        let offset = content.display_offset;
        let colors = content.colors;
        let cursor = content.cursor.point;
        let show_cursor = content.mode.contains(TermMode::SHOW_CURSOR) && offset == 0;
        let selection = content.selection;

        // Une ligne à la fois : suites de cellules de même style.
        let mut runs: Vec<(usize, usize, String, Color32, Color32, Flags)> = Vec::new(); // (ligne, col, texte, fg, bg, flags)
        for cell in content.display_iter {
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let Ok(line) = usize::try_from(cell.point.line.0 + offset as i32) else { continue };
            let col = cell.point.column.0;
            let mut fg = resolve(cell.fg, colors, flags, true, pal);
            let mut bg = resolve(cell.bg, colors, flags, false, pal);
            let selected = selection.is_some_and(|s| s.contains(cell.point));
            let is_cursor = show_cursor && focused && cell.point == cursor;
            if flags.contains(Flags::INVERSE) ^ selected ^ is_cursor {
                std::mem::swap(&mut fg, &mut bg);
                if is_cursor && !selected {
                    bg = pal.cursor;
                }
            }
            if highlight.is_some_and(|m| m.contains(&cell.point)) {
                (fg, bg) = (MATCH_FG, MATCH_BG);
            }
            if flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            let mut text = String::new();
            text.push(if cell.c == '\0' || cell.c == '\t' { ' ' } else { cell.c });
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra.iter());
            }
            let style_flags = flags & (Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
            // Les caractères non ASCII sont placés un par un, à leur colonne
            // (leur glyphe peut venir d'une police plus large).
            let ascii = cell.c.is_ascii();
            match runs.last_mut() {
                Some((l, c, t, f, b, s))
                    if *l == line
                        && ascii
                        && t.is_ascii()
                        && *f == fg
                        && *b == bg
                        && *s == style_flags
                        && *c + t.chars().count() == col =>
                {
                    t.push_str(&text);
                }
                _ => runs.push((line, col, text, fg, bg, style_flags)),
            }
        }

        for (line, col, text, fg, bg, flags) in runs {
            let pos = origin + Vec2::new(col as f32 * cw, line as f32 * rh);
            let width = text.chars().count().max(1) as f32 * cw;
            if bg != pal.bg {
                painter.rect_filled(Rect::from_min_size(pos, Vec2::new(width, rh)), 0.0, bg);
            }
            if text.trim().is_empty() {
                continue;
            }
            let mut job = LayoutJob::default();
            job.append(
                &text,
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color: fg,
                    italics: flags.contains(Flags::ITALIC),
                    underline: if flags.intersects(Flags::ALL_UNDERLINES) { Stroke::new(1.0, fg) } else { Stroke::NONE },
                    strikethrough: if flags.contains(Flags::STRIKEOUT) { Stroke::new(1.0, fg) } else { Stroke::NONE },
                    ..Default::default()
                },
            );
            painter.galley(pos, painter.layout_job(job), fg);
        }

        if show_cursor && !focused {
            let line = cursor.line.0 as f32;
            let pos = origin + Vec2::new(cursor.column.0 as f32 * cw, line * rh);
            painter.rect_stroke(
                Rect::from_min_size(pos, Vec2::new(cw, rh)),
                0.0,
                Stroke::new(1.0, pal.cursor),
                egui::StrokeKind::Inside,
            );
        }
        // Lien survolé : souligné, cellule par cellule (il peut être replié).
        if let Some(link) = &self.hover_link {
            let content_offset = self.term.grid().display_offset() as i32;
            for line in link.start().line.0..=link.end().line.0 {
                let Ok(row) = usize::try_from(line + content_offset) else { continue };
                if row >= self.rows {
                    continue;
                }
                let first = if line == link.start().line.0 { link.start().column.0 } else { 0 };
                let last = if line == link.end().line.0 { link.end().column.0 } else { self.cols - 1 };
                let y = origin.y + (row as f32 + 1.0) * rh - 1.0;
                painter.line_segment(
                    [Pos2::new(origin.x + first as f32 * cw, y), Pos2::new(origin.x + (last + 1) as f32 * cw, y)],
                    Stroke::new(1.0, pal.fg),
                );
            }
        }
        if offset > 0 {
            let text = format!("historique : {offset} ligne(s) plus haut");
            let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), Color32::BLACK);
            let r = Rect::from_min_size(
                Pos2::new(rect.max.x - galley.size().x - 14.0, rect.min.y + 4.0),
                galley.size() + Vec2::new(8.0, 4.0),
            );
            painter.rect_filled(r, 3.0, Color32::from_rgb(230, 170, 40));
            painter.galley(r.min + Vec2::new(4.0, 2.0), galley, Color32::BLACK);
        }
    }
}

/// Couleur d'une cellule. Le gras éclaircit les 8 couleurs de base.
fn resolve(
    color: AnsiColor,
    colors: &alacritty_terminal::term::color::Colors,
    flags: Flags,
    fg: bool,
    pal: &Palette,
) -> Color32 {
    let rgb = |r: Rgb| Color32::from_rgb(r.r, r.g, r.b);
    let indexed = |i: usize| -> Color32 {
        if let Some(c) = colors[i] {
            return rgb(c);
        }
        match i {
            0..16 => pal.base[i],
            16..232 => {
                let i = i - 16;
                let v = |n: usize| if n == 0 { 0 } else { (55 + n * 40) as u8 };
                Color32::from_rgb(v(i / 36), v((i / 6) % 6), v(i % 6))
            }
            232..256 => {
                let g = (8 + (i - 232) * 10) as u8;
                Color32::from_gray(g)
            }
            _ => pal.fg,
        }
    };
    let c = match color {
        AnsiColor::Spec(r) => rgb(r),
        AnsiColor::Indexed(i) => {
            let i = i as usize;
            if fg && i < 8 && flags.contains(Flags::BOLD) { indexed(i + 8) } else { indexed(i) }
        }
        AnsiColor::Named(n) => {
            let i = n as usize;
            match n {
                NamedColor::Foreground | NamedColor::BrightForeground => colors[i].map(rgb).unwrap_or(pal.fg),
                NamedColor::Background => colors[i].map(rgb).unwrap_or(pal.bg),
                NamedColor::Cursor => colors[i].map(rgb).unwrap_or(pal.cursor),
                NamedColor::DimForeground => dim(colors[i].map(rgb).unwrap_or(pal.fg)),
                _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
                    dim(indexed(i - NamedColor::DimBlack as usize))
                }
                _ if fg && i < 8 && flags.contains(Flags::BOLD) => indexed(i + 8),
                _ => indexed(i),
            }
        }
    };
    if fg && flags.contains(Flags::DIM) { dim(c) } else { c }
}

/// Raccourci de la recherche : Cmd+F sous macOS ; ailleurs Ctrl+Maj+F
/// (Ctrl+F reste au shell).
fn is_search_shortcut(m: Modifiers) -> bool {
    if cfg!(target_os = "macos") { m.mac_cmd && !m.ctrl } else { m.ctrl && m.shift && !m.alt }
}

fn search_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") { "Cmd+F" } else { "Ctrl+Maj+F" }
}

/// Texte cherché tel quel : la ponctuation ASCII est échappée pour la regex.
fn escape_regex(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Adresses `http://` et `https://` dans une suite de caractères (indices).
fn find_urls(chars: &[char]) -> Vec<std::ops::Range<usize>> {
    let starts_with = |i: usize, p: &str| p.chars().enumerate().all(|(k, c)| chars.get(i + k) == Some(&c));
    let allowed = |c: char| !c.is_whitespace() && !c.is_control() && !matches!(c, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '\\' | '^');
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !(starts_with(i, "https://") || starts_with(i, "http://")) {
            i += 1;
            continue;
        }
        let mut end = i;
        while end < chars.len() && allowed(chars[end]) {
            end += 1;
        }
        // Ponctuation finale (fin de phrase, parenthèse fermante sans ouvrante).
        while end > i {
            let c = chars[end - 1];
            let opens = chars[i..end].iter().filter(|&&x| x == '(').count();
            let closes = chars[i..end].iter().filter(|&&x| x == ')').count();
            if matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | ']') || (c == ')' && closes > opens) {
                end -= 1;
            } else {
                break;
            }
        }
        let scheme = if starts_with(i, "https://") { 8 } else { 7 };
        if end > i + scheme {
            out.push(i..end);
        }
        i = end.max(i + 1);
    }
    out
}

fn dim(c: Color32) -> Color32 {
    let f = |v: u8| (v as f32 * 0.66) as u8;
    Color32::from_rgb(f(c.r()), f(c.g()), f(c.b()))
}

/// Séquence envoyée pour une touche spéciale ou une combinaison Ctrl. Avec
/// Maj, Alt ou Ctrl, les flèches et touches d'édition suivent l'encodage
/// d'xterm (Ctrl+← : `ESC [1;5D`).
fn key_bytes(key: Key, m: Modifiers, app_cursor: bool, enter: &[u8]) -> Option<Vec<u8>> {
    let modp = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    // Flèches, Début, Fin, F1 à F4 : SS3 ou CSI selon le mode, CSI 1;m avec modificateurs.
    let letter = |c: char, ss3: bool| -> Vec<u8> {
        if modp > 1 {
            format!("\x1b[1;{modp}{c}").into_bytes()
        } else if ss3 {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modp > 1 { format!("\x1b[{n};{modp}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    let b = match key {
        Key::Enter if m.alt => [b"\x1b", enter].concat(),
        Key::Enter => enter.to_vec(),
        Key::Backspace if m.ctrl => vec![0x08],
        Key::Backspace if m.alt => vec![0x1b, 0x7f],
        Key::Backspace => vec![0x7f],
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => vec![b'\t'],
        Key::Escape => vec![0x1b],
        Key::ArrowUp => letter('A', app_cursor),
        Key::ArrowDown => letter('B', app_cursor),
        Key::ArrowRight => letter('C', app_cursor),
        Key::ArrowLeft => letter('D', app_cursor),
        Key::Home => letter('H', app_cursor),
        Key::End => letter('F', app_cursor),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => letter('P', true),
        Key::F2 => letter('Q', true),
        Key::F3 => letter('R', true),
        Key::F4 => letter('S', true),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        // Ctrl+Alt reste ignoré : sous Windows, AltGr se présente ainsi.
        _ if m.ctrl && !m.alt => {
            let name = key.name();
            let c = name.chars().next()?;
            if name.len() == 1 && c.is_ascii_alphabetic() {
                vec![c.to_ascii_uppercase() as u8 & 0x1f]
            } else {
                match key {
                    Key::Space => vec![0],
                    Key::OpenBracket => vec![0x1b],
                    Key::Backslash => vec![0x1c],
                    Key::CloseBracket => vec![0x1d],
                    _ => return None,
                }
            }
        }
        _ => return None,
    };
    Some(b)
}

/// Bits des touches de modification dans un code de souris (Alt : 8, Ctrl : 16).
fn mouse_mods(m: Modifiers) -> u8 {
    (if m.alt { 8 } else { 0 }) | (if m.ctrl { 16 } else { 0 })
}

/// Séquence envoyée au programme pour un événement de souris : format SGR
/// (`ESC [ < b ; x ; y M/m`) s'il l'a demandé, sinon le format historique
/// (`ESC [ M` puis trois octets, coordonnées limitées à 223 ; en UTF-8 si
/// demandé). `cell` : colonne et ligne, à partir de 1.
fn mouse_report(mode: TermMode, code: u8, cell: (usize, usize), pressed: bool) -> Vec<u8> {
    let (x, y) = cell;
    if mode.contains(TermMode::SGR_MOUSE) {
        return format!("\x1b[<{code};{x};{y}{}", if pressed { 'M' } else { 'm' }).into_bytes();
    }
    // Relâchement : bouton 3, modificateurs gardés.
    let b = if pressed { code } else { (code & !0b11) | 3 };
    let mut out = b"\x1b[M".to_vec();
    out.push(32 + b);
    for v in [x, y] {
        if mode.contains(TermMode::UTF8_MOUSE) {
            let c = char::from_u32((32 + v.min(2015)) as u32).unwrap_or(' ');
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        } else {
            out.push(32 + v.min(223) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_line_handling() {
        let mut t = Terminal::new();
        t.feed(b"hello\r\nwor\x08\x08ORLD\r\n\x1b[31mrouge\x1b[0m");
        let screen = t.screen_text();
        let lines: Vec<&str> = screen.lines().collect();
        assert_eq!(lines[0].trim_end(), "hello");
        assert_eq!(lines[1].trim_end(), "wORLD");
        assert_eq!(lines[2].trim_end(), "rouge");
        t.clear();
        assert!(t.all_text().trim().is_empty());
    }

    fn urls(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        find_urls(&chars).into_iter().map(|r| chars[r].iter().collect()).collect()
    }

    #[test]
    fn url_detection() {
        assert_eq!(urls("voir https://exemple.org/page."), ["https://exemple.org/page"]);
        assert_eq!(urls("(http://a.b/c) et https://x.y/z?q=1&r=2"), ["http://a.b/c", "https://x.y/z?q=1&r=2"]);
        assert_eq!(urls("https://fr.wikipedia.org/wiki/Rust_(langage)"), ["https://fr.wikipedia.org/wiki/Rust_(langage)"]);
        assert_eq!(urls("<https://exemple.org>"), ["https://exemple.org"]);
        assert!(urls("https:// rien http://").is_empty());
    }

    #[test]
    fn link_under_point() {
        let mut t = Terminal::new();
        t.feed(b"lien : https://exemple.org/doc fin");
        let at = |col: usize| t.link_at(Point::new(Line(0), Column(col))).map(|(u, _)| u);
        assert_eq!(at(10).as_deref(), Some("https://exemple.org/doc"));
        assert_eq!(at(2), None);
        // Lien OSC 8 : texte affiché différent de l'adresse.
        t.feed(b"\r\n\x1b]8;;https://cible.example/\x1b\\ici\x1b]8;;\x1b\\ suite");
        let link = t.link_at(Point::new(Line(1), Column(1)));
        assert_eq!(link.map(|(u, r)| (u, r.end().column.0)), Some(("https://cible.example/".to_string(), 2)));
    }

    #[test]
    fn search_walks_history() {
        let mut t = Terminal::new();
        for i in 0..60 {
            t.feed(format!("ligne {i} {}\r\n", if i % 20 == 5 { "Cible" } else { "" }).as_bytes());
        }
        t.open_search();
        t.search.as_mut().unwrap().query = "cible".into();
        t.search_from_bottom();
        let line_of = |t: &Terminal| {
            let m = t.search.as_ref().unwrap().current.clone().expect("résultat");
            t.term.bounds_to_string(Point::new(m.start().line, Column(0)), Point::new(m.start().line, Column(12)))
        };
        assert!(line_of(&t).starts_with("ligne 45"), "le plus récent d'abord : {}", line_of(&t));
        t.search_step(Direction::Left);
        assert!(line_of(&t).starts_with("ligne 25"));
        t.search_step(Direction::Right);
        assert!(line_of(&t).starts_with("ligne 45"));
        // Ponctuation cherchée telle quelle.
        t.feed(b"a.b axb\r\n");
        t.search.as_mut().unwrap().query = "a.b".into();
        t.search_from_bottom();
        let m = t.search.as_ref().unwrap().current.clone().unwrap();
        assert_eq!(m.start().column.0, 0);
        assert_eq!(escape_regex("a.b(c)"), "a\\.b\\(c\\)");
    }

    #[test]
    fn zoom_changes_shared_prefs() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        let keys = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        t.grab_focus();
        typed(&ctx, &mut t, keys, Modifiers::NONE, vec![]);
        typed(&ctx, &mut t, keys, Modifiers::COMMAND, vec![key(Key::Equals, Modifiers::COMMAND)]);
        assert_eq!(TermPrefs::get(&ctx).font_size, TERMINAL_FONT_SIZE + 1.0);
        typed(&ctx, &mut t, keys, Modifiers::COMMAND, vec![key(Key::Num0, Modifiers::COMMAND)]);
        assert_eq!(TermPrefs::get(&ctx).font_size, TERMINAL_FONT_SIZE);
    }

    #[test]
    fn answers_cursor_position_report() {
        let mut t = Terminal::new();
        t.feed(b"abc\r\nde\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[2;3R");
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn keys() {
        let none = Modifiers::NONE;
        assert_eq!(key_bytes(Key::Enter, none, false, b"\r\n").unwrap(), b"\r\n");
        assert_eq!(key_bytes(Key::ArrowUp, none, false, b"\r").unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(Key::ArrowUp, none, true, b"\r").unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(Key::C, Modifiers::CTRL, false, b"\r").unwrap(), [3]);
        assert_eq!(key_bytes(Key::D, Modifiers::CTRL, false, b"\r").unwrap(), [4]);
        assert!(key_bytes(Key::A, none, false, b"\r").is_none(), "lettres : par Event::Text");
        assert_eq!(key_bytes(Key::ArrowLeft, Modifiers::CTRL, true, b"\r").unwrap(), b"\x1b[1;5D");
        assert_eq!(key_bytes(Key::ArrowUp, Modifiers::SHIFT, false, b"\r").unwrap(), b"\x1b[1;2A");
        assert_eq!(key_bytes(Key::Delete, Modifiers::ALT, false, b"\r").unwrap(), b"\x1b[3;3~");
        assert_eq!(key_bytes(Key::F5, Modifiers::NONE, false, b"\r").unwrap(), b"\x1b[15~");
        assert_eq!(key_bytes(Key::Backspace, Modifiers::ALT, false, b"\r").unwrap(), b"\x1b\x7f");
        assert!(key_bytes(Key::E, Modifiers::CTRL | Modifiers::ALT, false, b"\r").is_none(), "AltGr sous Windows");
    }

    /// Une image avec ces événements ; renvoie les octets produits.
    fn typed(ctx: &egui::Context, t: &mut Terminal, keys: KeyOpts, mods: Modifiers, events: Vec<Event>) -> Vec<u8> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0))),
            modifiers: mods,
            events,
            ..Default::default()
        };
        let mut out = Vec::new();
        let _ = ctx.run_ui(input, |ui| out = t.show(ui, keys));
        out
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn keyboard_and_paste() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        t.grab_focus();
        let shell = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        let serial = KeyOpts { enter: b"\r\n", ctrl_v_pastes: true };
        let none = Modifiers::NONE;
        assert!(typed(&ctx, &mut t, shell, none, vec![]).is_empty());

        // Ctrl+V : ^V dans un shell, collage pour le port série ; Ctrl+Maj+V colle.
        let paste = || vec![Event::Paste("ls\n\x1b[201~x".into())];
        assert_eq!(typed(&ctx, &mut t, shell, Modifiers::CTRL, paste()), [0x16]);
        assert_eq!(typed(&ctx, &mut t, shell, Modifiers::CTRL | Modifiers::SHIFT, paste()), b"ls\r[201~x");
        assert_eq!(typed(&ctx, &mut t, serial, Modifiers::CTRL, paste()), b"ls\r\n[201~x");
        // Mode « collage » : encadré, sans échappement venu du texte collé.
        t.feed(b"\x1b[?2004h");
        assert_eq!(typed(&ctx, &mut t, shell, Modifiers::CTRL | Modifiers::SHIFT, paste()), b"\x1b[200~ls\r[201~x\x1b[201~");
        t.feed(b"\x1b[?2004l");

        // Maj+Inser : demande le presse-papiers, collé quand il arrive.
        assert!(typed(&ctx, &mut t, shell, Modifiers::SHIFT, vec![key(Key::Insert, Modifiers::SHIFT)]).is_empty());
        assert_eq!(typed(&ctx, &mut t, shell, none, vec![Event::Paste("y".into())]), b"y");

        // Alt+lettre : précédée d'Échap ; AltGr (autre caractère) : non.
        let alt = Modifiers::ALT;
        assert_eq!(typed(&ctx, &mut t, shell, alt, vec![key(Key::B, alt), Event::Text("b".into())]), b"\x1bb");
        assert_eq!(typed(&ctx, &mut t, shell, alt, vec![key(Key::E, alt), Event::Text("€".into())]), "€".as_bytes());
        assert_eq!(typed(&ctx, &mut t, shell, none, vec![Event::Text("b".into())]), b"b");
        assert_eq!(
            typed(&ctx, &mut t, shell, Modifiers::CTRL, vec![key(Key::ArrowLeft, Modifiers::CTRL)]),
            b"\x1b[1;5D"
        );

        // Molette dans un programme plein écran : flèches.
        t.feed(b"\x1b[?1049h");
        let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: Vec2::new(0.0, 3.0), phase: egui::TouchPhase::Move, modifiers: none };
        let mut got = Vec::new();
        for _ in 0..30 {
            let ev = if got.is_empty() { vec![Event::PointerMoved(Pos2::new(300.0, 200.0)), wheel.clone()] } else { vec![] };
            got.extend(typed(&ctx, &mut t, shell, none, ev));
        }
        assert!(!got.is_empty() && got.chunks(3).all(|c| c == b"\x1b[A"), "{got:?}");
    }

    #[test]
    fn click_outside_releases_keyboard() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        t.grab_focus();
        let keys = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        let run = |t: &mut Terminal, events: Vec<Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0))),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            // Le terminal n'occupe que la moitié droite de la fenêtre.
            let _ = ctx.run_ui(input, |ui| {
                ui.horizontal(|ui| {
                    ui.allocate_space(Vec2::new(400.0, 500.0));
                    out = t.show(ui, keys);
                });
            });
            out
        };
        assert!(run(&mut t, vec![]).is_empty());
        assert_eq!(run(&mut t, vec![Event::Text("a".into())]), b"a");
        let p = Pos2::new(100.0, 100.0);
        let click = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(&mut t, vec![Event::PointerMoved(p), click(true)]);
        run(&mut t, vec![click(false)]);
        assert!(run(&mut t, vec![Event::Text("b".into())]).is_empty(), "clavier rendu après un clic ailleurs");
        assert!(!ctx.egui_wants_keyboard_input());
    }

    #[test]
    fn mouse_report_encodings() {
        let click = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(mouse_report(click, 0, (1, 1), true), b"\x1b[M !!");
        assert_eq!(mouse_report(click, 0, (1, 1), false), b"\x1b[M#!!", "relâchement : bouton 3");
        assert_eq!(mouse_report(click, 16, (300, 2), true), b"\x1b[M0\xff\"", "Ctrl, colonne limitée à 223");
        let sgr = click | TermMode::SGR_MOUSE;
        assert_eq!(mouse_report(sgr, 2, (120, 40), true), b"\x1b[<2;120;40M");
        assert_eq!(mouse_report(sgr, 2, (120, 40), false), b"\x1b[<2;120;40m");
        let utf8 = click | TermMode::UTF8_MOUSE;
        assert_eq!(mouse_report(utf8, 0, (300, 1), true), "\x1b[M \u{14c}!".as_bytes());
    }

    #[test]
    fn mouse_goes_to_programs_that_ask() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        let keys = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        let run = |t: &mut Terminal, events: Vec<Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0))),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let _ = ctx.run_ui(input, |ui| out = t.show(ui, keys));
            out
        };
        let at = Pos2::new(PAD + 1.0, PAD + 1.0);
        let button = |pressed, modifiers| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers };
        run(&mut t, vec![]);
        // Sans demande du programme : rien n'est envoyé (sélection).
        assert!(run(&mut t, vec![Event::PointerMoved(at), button(true, Modifiers::NONE)]).is_empty());
        assert!(run(&mut t, vec![button(false, Modifiers::NONE)]).is_empty());

        // `htop` : clics (1000) au format SGR (1006).
        t.feed(b"\x1b[?1000h\x1b[?1006h");
        assert_eq!(run(&mut t, vec![button(true, Modifiers::NONE)]), b"\x1b[<0;1;1M");
        assert_eq!(run(&mut t, vec![button(false, Modifiers::NONE)]), b"\x1b[<0;1;1m");
        // Déplacement sans suivi des mouvements : rien.
        assert!(run(&mut t, vec![Event::PointerMoved(Pos2::new(300.0, 200.0))]).is_empty());
        // Molette : bouton 64 (vers le haut).
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        };
        let mut got = Vec::new();
        for i in 0..20 {
            got.extend(run(&mut t, if i == 0 { vec![wheel.clone()] } else { vec![] }));
        }
        let text = String::from_utf8(got).unwrap();
        assert!(text.starts_with("\x1b[<64;") && text.ends_with('M'), "{text:?}");
        // Glisser (1002) : mouvements avec le bouton enfoncé (32 + 0).
        t.feed(b"\x1b[?1002h");
        run(&mut t, vec![Event::PointerMoved(at), button(true, Modifiers::NONE)]);
        let moved = run(&mut t, vec![Event::PointerMoved(Pos2::new(at.x + 60.0, at.y))]);
        assert!(String::from_utf8(moved).unwrap().starts_with("\x1b[<32;"));
        run(&mut t, vec![button(false, Modifiers::NONE)]);
        // Maj : la souris reste au terminal.
        assert!(run(&mut t, vec![button(true, Modifiers::SHIFT)]).is_empty());
        run(&mut t, vec![button(false, Modifiers::SHIFT)]);
        // Le programme quitte (1000l) : plus rien n'est envoyé.
        t.feed(b"\x1b[?1002l\x1b[?1000l");
        assert!(run(&mut t, vec![button(true, Modifiers::NONE)]).is_empty());
    }

    /// Réglages des préférences : copie à la sélection, taille de l'historique.
    #[test]
    fn copy_on_select_and_scrollback() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        let keys = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        TermPrefs { copy_on_select: true, scrollback: 1_000, ..TermPrefs::default() }.set(&ctx);
        let run = |t: &mut Terminal, events: Vec<Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0))),
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                t.show(ui, keys);
            });
            out.platform_output.commands.iter().find_map(|c| match c {
                egui::OutputCommand::CopyText(s) => Some(s.clone()),
                _ => None,
            })
        };
        t.feed(b"bonjour le monde");
        run(&mut t, vec![]);
        // Glisser du début à la fin de « bonjour » : copié sans Ctrl+C.
        let font = FontId::monospace(TermPrefs::get(&ctx).font_size);
        let cw = ctx.fonts_mut(|f| f.glyph_width(&font, 'M'));
        let y = PAD + 4.0;
        let from = Pos2::new(PAD + 1.0, y);
        let to = Pos2::new(PAD + cw * 7.0 - 1.0, y);
        let b = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(&mut t, vec![Event::PointerMoved(from), b(from, true)]);
        run(&mut t, vec![Event::PointerMoved(Pos2::new(from.x + 20.0, y))]);
        run(&mut t, vec![Event::PointerMoved(to)]);
        let copied = run(&mut t, vec![b(to, false)]);
        assert_eq!(copied.as_deref(), Some("bonjour"));
        // Sans le réglage : rien n'est copié.
        TermPrefs { copy_on_select: false, scrollback: 1_000, ..TermPrefs::default() }.set(&ctx);
        run(&mut t, vec![Event::PointerMoved(from), b(from, true)]);
        run(&mut t, vec![Event::PointerMoved(Pos2::new(from.x + 20.0, y))]);
        run(&mut t, vec![Event::PointerMoved(to)]);
        assert_eq!(run(&mut t, vec![b(to, false)]), None);
        // Historique limité au réglage.
        for i in 0..3_000 {
            t.feed(format!("ligne {i}\r\n").as_bytes());
        }
        run(&mut t, vec![]);
        assert!(t.term.grid().history_size() <= 1_000, "{}", t.term.grid().history_size());
    }

    /// Le focus reste au terminal quand ce qui l'entoure change : la barre de
    /// surveillance apparaît une fois la session SSH ouverte, et le terminal
    /// passe alors dans une zone à part. Avec un identifiant tiré de sa place,
    /// egui le croyait disparu et lui retirait le focus : la saisie partait
    /// vers la liste des fichiers.
    #[test]
    fn keeps_focus_when_wrapped() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        let keys = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        let frame = |t: &mut Terminal, wrapped: bool, events: Vec<Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0))),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let _ = ctx.run_ui(input, |ui| {
                ui.label("barre d'outils");
                out = if wrapped {
                    let size = ui.available_size() - Vec2::new(0.0, 30.0);
                    let typed = ui.allocate_ui(size, |ui| t.show(ui, keys)).inner;
                    ui.label("surveillance");
                    typed
                } else {
                    t.show(ui, keys)
                };
            });
            out
        };
        t.grab_focus();
        frame(&mut t, false, vec![]);
        frame(&mut t, false, vec![]);
        assert!(ctx.memory(|m| m.focused()).is_some());
        frame(&mut t, true, vec![]);
        frame(&mut t, true, vec![]);
        assert_eq!(frame(&mut t, true, vec![Event::Text("ls".into())]), b"ls");
    }

    #[test]
    fn window_title() {
        let mut t = Terminal::new();
        assert_eq!(t.title(), None);
        t.feed(b"\x1b]0;user@host: ~\x07");
        assert_eq!(t.title().as_deref(), Some("user@host: ~"));
        t.feed(b"\x1b]2;\x1b\\");
        assert_eq!(t.title(), None);
    }
}
