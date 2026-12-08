//! Interface graphique (egui/eframe).

mod dialogs;
mod pane;
mod screenshot;
mod serial_tab;
mod tab;
mod term_tab;
mod terminal;
mod tunnels;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, DragAndDrop, Id, Layout, RichText, TextEdit, Ui};

use crate::config::{Config, ConflictPolicy, ServerProfile, home_dir, parse_ssh_config};
use crate::fsentry;
use crate::session::Notify;
use crate::transfer::{Direction, JobState};

use crate::edit::EditState;
use crate::tunnel::TunnelSpec;
use dialogs::{Dialog, DialogResult, PrefsForm, ServerForm, TunnelForm};
use pane::{DragPayload, PaneAction, PaneOpts, Side};
use tab::{ConnState, LogLevel, LogLine, RemoteSide, SessionTab};
use serial_tab::SerialTab;
use term_tab::{TermTab, TermTarget};
use tunnels::{TunnelAction, Tunnels};

#[derive(PartialEq, Eq, Clone, Copy)]
enum BottomTab {
    Transfers,
    Edits,
    Log,
}

enum ServerAction {
    Connect(u64),
    /// Afficher le serveur dans un volet de l'onglet actif.
    ShowIn(u64, Side),
    Edit(u64),
    Duplicate(u64),
    Delete(u64),
    New,
    Import,
    /// Nouveau tunnel passant par ce serveur.
    NewTunnel(u64),
    /// Terminal SSH sur ce serveur.
    Terminal(u64),
}

/// Onglet en mode texte : port série ou shell.
enum Console {
    Serial(SerialTab),
    Shell(TermTab),
}

impl Console {
    fn title(&self) -> String {
        match self {
            Console::Serial(t) => t.title(),
            Console::Shell(t) => t.title(),
        }
    }

    fn tooltip(&self) -> String {
        match self {
            Console::Serial(t) => t.tooltip(),
            Console::Shell(t) => t.tooltip(),
        }
    }

    fn status_color(&self) -> Color32 {
        match self {
            Console::Serial(t) => t.status_color(),
            Console::Shell(t) => t.status_color(),
        }
    }

    fn poll(&mut self) -> Vec<(String, bool)> {
        match self {
            Console::Serial(t) => t.poll(),
            Console::Shell(t) => t.poll(),
        }
    }

    fn focus(&mut self) {
        if let Console::Shell(t) = self {
            t.focus();
        }
    }
}

struct DebugOpts {
    screenshot: Option<PathBuf>,
    delay: Duration,
    exit: bool,
    requested: bool,
    start: Instant,
}

pub struct OxyApp {
    config: Config,
    config_path: PathBuf,
    tabs: Vec<SessionTab>,
    /// `None` = page d'accueil (ou des tunnels, voir `tunnels_page`).
    active: Option<usize>,
    tunnels: Tunnels,
    /// Page des tunnels affichée (quand aucun onglet n'est actif).
    tunnels_page: bool,
    /// Onglets série et terminal.
    consoles: Vec<Console>,
    /// Onglet série ou terminal affiché (exclusif avec `active` et `tunnels_page`).
    active_console: Option<usize>,
    dialog: Option<Dialog>,
    server_filter: String,
    selected_server: Option<u64>,
    quick: String,
    flash: Option<(String, bool, Instant)>,
    bottom: BottomTab,
    /// L'utilisateur a confirmé vouloir quitter malgré des transferts en cours.
    quit_confirmed: bool,
    /// Aucun champ de saisie n'avait le focus au début de l'image.
    keyboard_free: bool,
    next_tab_id: u64,
    notify: Notify,
    debug: DebugOpts,
}

impl OxyApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        ctx.all_styles_mut(|s| {
            // Les libellés ne capturent pas la souris : clics et glisser vont aux lignes.
            s.interaction.selectable_labels = false;
            s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        });
        let notify_ctx = ctx.clone();
        let notify: Notify = Arc::new(move || notify_ctx.request_repaint());

        let config_path = Config::default_path();
        let migrated = Config::migrate_legacy(&config_path);
        let (config, flash) = match Config::load(&config_path) {
            Ok(c) => (c, migrated.map(|m| (m, false, Instant::now()))),
            Err(e) => (Config::default(), Some((format!("{e:#}"), true, Instant::now()))),
        };

        let mut app = Self {
            config,
            config_path,
            tabs: Vec::new(),
            active: None,
            tunnels: Tunnels::new(notify.clone()),
            tunnels_page: false,
            consoles: Vec::new(),
            active_console: None,
            dialog: None,
            server_filter: String::new(),
            selected_server: None,
            quick: String::new(),
            flash,
            bottom: BottomTab::Transfers,
            quit_confirmed: false,
            keyboard_free: true,
            next_tab_id: 1,
            notify,
            debug: DebugOpts {
                screenshot: std::env::var_os("OXYTERM_SCREENSHOT").map(PathBuf::from),
                delay: Duration::from_secs_f64(
                    std::env::var("OXYTERM_SCREENSHOT_DELAY").ok().and_then(|s| s.parse().ok()).unwrap_or(2.0),
                ),
                exit: std::env::var_os("OXYTERM_SCREENSHOT_EXIT").is_some(),
                requested: false,
                start: Instant::now(),
            },
        };
        let auto: Vec<TunnelSpec> = app.config.tunnels.iter().filter(|t| t.autostart).cloned().collect();
        for t in &auto {
            if let Err(e) = app.tunnels.start(t, &app.config) {
                app.tunnels.push_log(LogLevel::Error, e);
            }
        }
        // Débogage : OXYTERM_TUNNELS=1 ouvre la page des tunnels.
        app.tunnels_page = std::env::var_os("OXYTERM_TUNNELS").is_some();
        // Débogage : OXYTERM_SERIAL=/dev/ttyUSB0 ouvre ce port dans un onglet série.
        if let Some(port) = std::env::var_os("OXYTERM_SERIAL") {
            app.config.settings.serial.port = port.to_string_lossy().into_owned();
            app.open_serial();
            if let Some(Console::Serial(t)) = app.consoles.last_mut() {
                t.settings.port = port.to_string_lossy().into_owned();
                t.connect();
            }
        }
        // Débogage : OXYTERM_TERMINAL=local ou nom d'un serveur ouvre un terminal.
        if let Ok(name) = std::env::var("OXYTERM_TERMINAL") {
            if name == "local" {
                app.open_terminal(TermTarget::Local);
            } else if let Some(p) = app.config.servers.iter().find(|s| s.name == name).cloned() {
                app.open_terminal(TermTarget::Ssh(Box::new(p)));
            }
        }
        // Débogage : OXYTERM_AUTOCONNECT=nom (local + serveur) ou nom1,nom2 (deux serveurs).
        if let Ok(names) = std::env::var("OXYTERM_AUTOCONNECT") {
            let find = |n: &str| app.config.servers.iter().find(|s| s.name == n.trim()).cloned();
            let found: Vec<_> = names.split(',').map(find).collect();
            match found.as_slice() {
                [Some(p)] => app.open_session(p.clone()),
                [Some(a), Some(b)] => app.open_tab(Some(a.clone()), Some(b.clone())),
                _ => {}
            }
        }
        app
    }

    fn save_config(&mut self) {
        if let Err(e) = self.config.save(&self.config_path) {
            self.set_flash(format!("Enregistrement impossible : {e:#}"), true);
        }
    }

    fn set_flash(&mut self, msg: impl Into<String>, error: bool) {
        self.flash = Some((msg.into(), error, Instant::now()));
    }

    /// Nouvel onglet : cet ordinateur à gauche, le serveur à droite.
    fn open_session(&mut self, profile: ServerProfile) {
        self.open_tab(None, Some(profile));
    }

    fn open_tab(&mut self, left: Option<ServerProfile>, right: Option<ServerProfile>) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let tab = SessionTab::new(id, left, right, &self.config.settings, self.notify.clone());
        self.tabs.push(tab);
        self.show_session(self.tabs.len() - 1);
    }

    fn show_home(&mut self) {
        self.active = None;
        self.tunnels_page = false;
        self.active_console = None;
    }

    fn show_tunnels(&mut self) {
        self.show_home();
        self.tunnels_page = true;
    }

    fn show_session(&mut self, idx: usize) {
        self.show_home();
        self.active = Some(idx);
    }

    fn show_console(&mut self, idx: usize) {
        self.show_home();
        self.active_console = Some(idx);
        if let Some(c) = self.consoles.get_mut(idx) {
            c.focus();
        }
    }

    fn open_serial(&mut self) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.consoles.push(Console::Serial(SerialTab::new(id, self.config.settings.serial.clone(), self.notify.clone())));
        self.show_console(self.consoles.len() - 1);
    }

    fn open_terminal(&mut self, target: TermTarget) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.consoles.push(Console::Shell(TermTab::new(id, target, &self.config.settings, self.notify.clone())));
        self.show_console(self.consoles.len() - 1);
    }

    fn close_console(&mut self, idx: usize) {
        if idx >= self.consoles.len() {
            return;
        }
        self.consoles.remove(idx);
        self.active_console = match self.active_console {
            Some(a) if a > idx => Some(a - 1),
            Some(a) if a == idx => None,
            other => other,
        };
    }

    fn tunnel_form(&mut self, spec: TunnelSpec, is_new: bool) {
        let servers = self.config.servers.iter().map(|s| (s.id, s.name.clone())).collect();
        self.dialog = Some(Dialog::Tunnel(Box::new(TunnelForm::new(spec, is_new, servers))));
    }

    fn handle_tunnel_action(&mut self, action: TunnelAction) {
        let find = |id: u64| self.config.tunnels.iter().find(|t| t.id == id).cloned();
        match action {
            TunnelAction::New => {
                let server_id = self
                    .selected_server
                    .filter(|id| self.config.server(*id).is_some())
                    .or(self.config.servers.first().map(|s| s.id))
                    .unwrap_or(0);
                self.tunnel_form(TunnelSpec { server_id, ..TunnelSpec::default() }, true);
            }
            TunnelAction::Edit(id) => {
                if let Some(t) = find(id) {
                    self.tunnel_form(t, false);
                }
            }
            TunnelAction::Delete(id) => {
                if let Some(t) = find(id) {
                    self.dialog = Some(Dialog::DeleteTunnel { id, name: t.name });
                }
            }
            TunnelAction::Start(id) => {
                if let Some(t) = find(id)
                    && let Err(e) = self.tunnels.start(&t, &self.config)
                {
                    self.set_flash(e, true);
                }
            }
            TunnelAction::Stop(id) => {
                if let Some(t) = find(id) {
                    self.tunnels.stop(&t);
                }
            }
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.tabs.remove(idx);
        self.active = match self.active {
            _ if self.tabs.is_empty() => None,
            Some(a) if a > idx => Some(a - 1),
            Some(a) if a == idx => Some(idx.min(self.tabs.len() - 1)),
            other => other,
        };
    }

    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn import_ssh_config(&mut self) {
        let path = home_dir().join(".ssh").join("config");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let found = parse_ssh_config(&text);
                let total = found.len();
                let added = self.config.import_profiles(found);
                self.save_config();
                self.set_flash(
                    format!("{added} serveur(s) importé(s) depuis {} ({total} trouvé(s))", path.display()),
                    false,
                );
            }
            Err(e) => self.set_flash(format!("Lecture de {} : {e}", path.display()), true),
        }
    }

    // ------------------------------------------------------------------
    // Barre de menus
    // ------------------------------------------------------------------

    fn menu_bar(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            let mut bar = Vec::new();
            bar.push(ui.menu_button("Fichier", |ui| {
                if ui.button("➕ Nouveau serveur…").clicked() {
                    self.handle_server_action(ServerAction::New);
                    ui.close();
                }
                if ui.button("📥 Importer depuis ~/.ssh/config").clicked() {
                    self.handle_server_action(ServerAction::Import);
                    ui.close();
                }
                ui.separator();
                if ui.button("⚙ Préférences…").clicked() {
                    self.dialog = Some(Dialog::Preferences(Box::new(PrefsForm::new(&self.config.settings))));
                    ui.close();
                }
                ui.separator();
                if ui.button("Quitter").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }).response);
            bar.push(ui.menu_button("Session", |ui| {
                let active = self.active;
                let has = active.is_some();
                if ui.add_enabled(has, egui::Button::new("🔌 Reconnecter")).clicked() {
                    if let Some(i) = active {
                        self.tabs[i].reconnect_all();
                    }
                    ui.close();
                }
                if ui.add_enabled(has, egui::Button::new("⏏ Déconnecter")).clicked() {
                    if let Some(i) = active {
                        self.tabs[i].disconnect_all();
                    }
                    ui.close();
                }
                if ui.add_enabled(has, egui::Button::new("✕ Fermer l'onglet")).clicked() {
                    if let Some(i) = active {
                        self.close_tab(i);
                    }
                    ui.close();
                }
            }).response);
            bar.push(ui.menu_button("Outils", |ui| {
                let n = self.tunnels.running_count();
                let label = if n > 0 { format!("🔀 Tunnels SSH ({n} actif(s))") } else { "🔀 Tunnels SSH".into() };
                if ui.button(label).clicked() {
                    self.show_tunnels();
                    ui.close();
                }
                if crate::shell::LOCAL_AVAILABLE && ui.button("🖥 Terminal local").clicked() {
                    self.open_terminal(TermTarget::Local);
                    ui.close();
                }
                if ui.button("🔌 Terminal série…").clicked() {
                    self.open_serial();
                    ui.close();
                }
            }).response);
            bar.push(ui.menu_button("Affichage", |ui| {
                if ui.checkbox(&mut self.config.settings.show_hidden, "Afficher les fichiers cachés").changed() {
                    self.save_config();
                }
                ui.separator();
                egui::widgets::global_theme_preference_buttons(ui);
            }).response);
            bar.push(ui.menu_button("Aide", |ui| {
                if ui.button("À propos").clicked() {
                    self.dialog = Some(Dialog::About);
                    ui.close();
                }
            }).response);
            switch_menu_on_hover(ui, &bar);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let go = ui.button("Connexion rapide").clicked();
                let resp = ui.add(
                    TextEdit::singleline(&mut self.quick)
                        .hint_text("utilisateur@hôte:port")
                        .desired_width(220.0),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if go || enter {
                    match ServerProfile::parse_quick(&self.quick, 0) {
                        Some(p) => {
                            self.quick.clear();
                            self.open_session(p);
                        }
                        None => self.set_flash("Format attendu : utilisateur@hôte ou utilisateur@hôte:port", true),
                    }
                }
            });
        });
    }

    // ------------------------------------------------------------------
    // Liste des serveurs
    // ------------------------------------------------------------------

    fn servers_panel(&mut self, ui: &mut Ui) {
        let mut action = None;
        ui.horizontal(|ui| {
            ui.heading("Serveurs");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("➕").on_hover_text("Nouveau serveur").clicked() {
                    action = Some(ServerAction::New);
                }
                if ui.button("📥").on_hover_text("Importer depuis ~/.ssh/config").clicked() {
                    action = Some(ServerAction::Import);
                }
            });
        });
        ui.add(TextEdit::singleline(&mut self.server_filter).hint_text("🔍 Rechercher").desired_width(f32::INFINITY));
        ui.add_space(4.0);

        let filter = self.server_filter.to_lowercase();
        let mut groups: BTreeMap<String, Vec<&ServerProfile>> = BTreeMap::new();
        for s in &self.config.servers {
            let hay = format!("{} {} {} {}", s.name, s.host, s.username, s.group).to_lowercase();
            if filter.is_empty() || hay.contains(&filter) {
                groups.entry(s.group.clone()).or_default().push(s);
            }
        }
        for list in groups.values_mut() {
            list.sort_by(|a, b| fsentry::natural_cmp(&a.display_name(), &b.display_name()));
        }

        let bottom_h = 2.0 * ui.spacing().interact_size.y + 16.0;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height((ui.available_height() - bottom_h).max(50.0))
            .show(ui, |ui| {
                if self.config.servers.is_empty() {
                    ui.weak("Aucun serveur enregistré.");
                    ui.add_space(4.0);
                    if ui.link("➕ Ajouter un serveur").clicked() {
                        action = Some(ServerAction::New);
                    }
                    if ui.link("📥 Importer ~/.ssh/config").clicked() {
                        action = Some(ServerAction::Import);
                    }
                }
                let selected = self.selected_server;
                let has_tab = self.active.is_some();
                let row = |ui: &mut Ui, s: &ServerProfile, action: &mut Option<ServerAction>, sel: &mut Option<u64>| {
                    let resp = ui
                        .selectable_label(selected == Some(s.id), format!("🖥 {}", s.display_name()))
                        .on_hover_text(s.target());
                    if resp.clicked() {
                        *sel = Some(s.id);
                    }
                    if resp.double_clicked() {
                        *action = Some(ServerAction::Connect(s.id));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("🔌 Se connecter (nouvel onglet)").clicked() {
                            *action = Some(ServerAction::Connect(s.id));
                            ui.close();
                        }
                        if ui.button("🖥 Ouvrir un terminal").clicked() {
                            *action = Some(ServerAction::Terminal(s.id));
                            ui.close();
                        }
                        for side in Side::BOTH {
                            let label = match side {
                                Side::Left => "⬅ Afficher dans le volet gauche",
                                Side::Right => "➡ Afficher dans le volet droit",
                            };
                            if ui
                                .add_enabled(has_tab, egui::Button::new(label))
                                .on_hover_text("Dans l'onglet actif : deux serveurs côte à côte permettent la copie directe")
                                .on_disabled_hover_text("Ouvrez d'abord un onglet")
                                .clicked()
                            {
                                *action = Some(ServerAction::ShowIn(s.id, side));
                                ui.close();
                            }
                        }
                        if ui.button("✏ Modifier…").clicked() {
                            *action = Some(ServerAction::Edit(s.id));
                            ui.close();
                        }
                        if ui.button("🗐 Dupliquer").clicked() {
                            *action = Some(ServerAction::Duplicate(s.id));
                            ui.close();
                        }
                        if ui.button("🔀 Nouveau tunnel…").clicked() {
                            *action = Some(ServerAction::NewTunnel(s.id));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("🗑 Supprimer").clicked() {
                            *action = Some(ServerAction::Delete(s.id));
                            ui.close();
                        }
                    });
                };
                let mut sel = self.selected_server;
                for (group, list) in &groups {
                    if group.is_empty() {
                        for s in list {
                            row(ui, s, &mut action, &mut sel);
                        }
                    } else {
                        egui::CollapsingHeader::new(format!("📂 {group}"))
                            .id_salt(("group", group))
                            .default_open(true)
                            .show(ui, |ui| {
                                for s in list {
                                    row(ui, s, &mut action, &mut sel);
                                }
                            });
                    }
                }
                self.selected_server = sel;
            });

        ui.separator();
        let sel = self.selected_server.filter(|id| self.config.server(*id).is_some());
        ui.horizontal(|ui| {
            if ui.add_enabled(sel.is_some(), egui::Button::new("🔌 Connecter")).clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Connect(id));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("🖥")).on_hover_text("Ouvrir un terminal").clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Terminal(id));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("✏")).on_hover_text("Modifier").clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Edit(id));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("🗑")).on_hover_text("Supprimer").clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Delete(id));
            }
        });
        if let Some(a) = action {
            self.handle_server_action(a);
        }
    }

    fn handle_server_action(&mut self, action: ServerAction) {
        match action {
            ServerAction::Connect(id) => {
                if let Some(p) = self.config.server(id).cloned() {
                    self.open_session(p);
                }
            }
            ServerAction::ShowIn(id, side) => {
                if let (Some(i), Some(p)) = (self.active, self.config.server(id).cloned()) {
                    self.tabs[i].set_location(side, Some(p));
                }
            }
            ServerAction::Edit(id) => {
                if let Some(p) = self.config.server(id).cloned() {
                    self.dialog = Some(Dialog::EditServer(Box::new(ServerForm::new(p, false))));
                }
            }
            ServerAction::Duplicate(id) => {
                if let Some(mut p) = self.config.server(id).cloned() {
                    p.id = self.config.next_id();
                    p.name = format!("{} (copie)", p.display_name());
                    self.dialog = Some(Dialog::EditServer(Box::new(ServerForm::new(p, true))));
                }
            }
            ServerAction::Delete(id) => {
                if let Some(p) = self.config.server(id) {
                    self.dialog = Some(Dialog::DeleteServer { id, name: p.display_name() });
                }
            }
            ServerAction::New => {
                let p = ServerProfile::new(self.config.next_id());
                self.dialog = Some(Dialog::EditServer(Box::new(ServerForm::new(p, true))));
            }
            ServerAction::Import => self.import_ssh_config(),
            ServerAction::NewTunnel(id) => {
                self.show_tunnels();
                self.tunnel_form(TunnelSpec { server_id: id, ..TunnelSpec::default() }, true);
            }
            ServerAction::Terminal(id) => {
                if let Some(p) = self.config.server(id).cloned() {
                    self.open_terminal(TermTarget::Ssh(Box::new(p)));
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Panneau du bas : transferts et journal
    // ------------------------------------------------------------------

    fn bottom_panel(&mut self, ui: &mut Ui) {
        let Some(idx) = self.active else {
            if self.tunnels_page {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("📜 Journal des tunnels").strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("🗑 Effacer").clicked() {
                            self.tunnels.log.clear();
                        }
                    });
                });
                ui.separator();
                log_view(ui, &self.tunnels.log);
            } else {
                ui.weak("Ouvrez une session pour voir ses transferts.");
            }
            return;
        };
        let active_jobs = self.tabs[idx].transfers.active_count();
        ui.horizontal(|ui| {
            let t_label = if active_jobs > 0 { format!("🔄 Transferts ({active_jobs})") } else { "🔄 Transferts".into() };
            ui.selectable_value(&mut self.bottom, BottomTab::Transfers, t_label);
            let n_edits = self.tabs[idx].edits.len();
            let e_label = if n_edits > 0 { format!("✏ Éditions ({n_edits})") } else { "✏ Éditions".into() };
            ui.selectable_value(&mut self.bottom, BottomTab::Edits, e_label);
            ui.selectable_value(&mut self.bottom, BottomTab::Log, "📜 Journal");
            if self.bottom == BottomTab::Transfers {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(active_jobs > 0, egui::Button::new("⏹ Tout annuler")).clicked() {
                        self.tabs[idx].transfers.cancel_all();
                    }
                    if ui.button("🗑 Effacer les terminés").clicked() {
                        self.tabs[idx].transfers.clear_finished();
                    }
                    let mut policy = self.config.settings.conflict_policy;
                    egui::ComboBox::from_id_salt("conflict-policy")
                        .selected_text(policy.label())
                        .width(230.0)
                        .show_ui(ui, |ui| {
                            for p in ConflictPolicy::ALL {
                                ui.selectable_value(&mut policy, p, p.label());
                            }
                        });
                    ui.label("Si le fichier existe :");
                    if policy != self.config.settings.conflict_policy {
                        self.config.settings.conflict_policy = policy;
                        for t in &self.tabs {
                            t.set_policy(policy);
                        }
                        self.save_config();
                    }
                });
            }
        });
        ui.separator();
        match self.bottom {
            BottomTab::Transfers => self.transfers_list(ui, idx),
            BottomTab::Edits => self.edits_list(ui, idx),
            BottomTab::Log => log_view(ui, &self.tabs[idx].log),
        }
    }

    fn edits_list(&mut self, ui: &mut Ui, idx: usize) {
        enum EditAction {
            Open(u64),
            Send(u64),
            Stop(u64),
        }
        let tab = &self.tabs[idx];
        if tab.edits.is_empty() {
            ui.weak("Aucun fichier en cours d'édition. Clic droit sur un fichier distant → « Modifier avec l'éditeur local ». Chaque enregistrement dans l'éditeur renvoie le fichier sur le serveur.");
            return;
        }
        let waiting = tab.prompts.iter().any(|p| p.origin == tab::PromptOrigin::Transfers);
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for e in &tab.edits {
                ui.horizontal(|ui| {
                    ui.label("✏");
                    ui.allocate_ui_with_layout(
                        egui::vec2(220.0, ui.spacing().interact_size.y),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_min_width(220.0);
                            ui.add(egui::Label::new(RichText::new(e.file_name()).strong()).truncate())
                        },
                    )
                    .inner
                    .on_hover_text(format!(
                        "{} : {}\nCopie locale : {}",
                        e.end.label,
                        e.remote_path.display(),
                        e.local_path.display()
                    ));
                    let (text, color) = match &e.state {
                        EditState::Downloading(_) => ("Téléchargement…".to_string(), None),
                        EditState::Uploading(_) if waiting => {
                            ("Envoi : question en attente (voir la fenêtre)".to_string(), Some(Color32::from_rgb(230, 170, 40)))
                        }
                        EditState::Uploading(_) => ("Envoi…".to_string(), None),
                        EditState::Failed(err) => (format!("Échec : {err}"), Some(ui.visuals().error_fg_color)),
                        EditState::Watching if e.unsent => (
                            "⚠ Modification non envoyée (« Renvoyer » pour écraser)".to_string(),
                            Some(Color32::from_rgb(230, 170, 40)),
                        ),
                        EditState::Watching => {
                            let when = e
                                .last_upload
                                .map(|t| {
                                    let t: chrono::DateTime<chrono::Local> = t.into();
                                    format!(" · {} envoi(s), dernier à {}", e.uploads, t.format("%H:%M:%S"))
                                })
                                .unwrap_or_default();
                            (format!("Surveillé : enregistrez dans l'éditeur pour envoyer{when}"), None)
                        }
                    };
                    ui.label(format!("{} · ", e.end.label));
                    match color {
                        Some(c) => ui.colored_label(c, text),
                        None => ui.label(text),
                    };
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("⏹ Arrêter").on_hover_text("Arrêter le suivi et supprimer la copie locale (conservée si des modifications n'ont pas été envoyées)").clicked() {
                            action = Some(EditAction::Stop(e.id));
                        }
                        let ready = e.state == EditState::Watching;
                        if ui
                            .add_enabled(ready, egui::Button::new("⬆ Renvoyer").small())
                            .on_hover_text("Envoyer la copie locale maintenant, en écrasant le fichier distant")
                            .clicked()
                        {
                            action = Some(EditAction::Send(e.id));
                        }
                        if ui
                            .add_enabled(ready || matches!(e.state, EditState::Uploading(_)), egui::Button::new("🗗 Ouvrir").small())
                            .on_hover_text("Rouvrir dans l'éditeur")
                            .clicked()
                        {
                            action = Some(EditAction::Open(e.id));
                        }
                    });
                });
            }
        });
        let editor = self.config.settings.editor.clone();
        let tab = &mut self.tabs[idx];
        match action {
            Some(EditAction::Open(id)) => {
                if let Some(err) = tab.reopen_edit(id, &editor) {
                    self.set_flash(err, true);
                }
            }
            Some(EditAction::Send(id)) => tab.send_edit(id),
            Some(EditAction::Stop(id)) => tab.stop_edit(id),
            None => {}
        }
    }

    fn transfers_list(&mut self, ui: &mut Ui, idx: usize) {
        enum JobAction {
            Cancel(u64),
            Retry(u64),
            Remove(u64),
        }
        let mut action = None;
        let tab = &self.tabs[idx];
        if tab.transfers.jobs().is_empty() {
            ui.weak("Aucun transfert. Glissez des fichiers d'un volet à l'autre, double-cliquez sur un fichier ou utilisez les boutons Envoyer / Télécharger / Copier.");
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for job in tab.transfers.jobs() {
                let p = job.progress();
                ui.horizontal(|ui| {
                    let icon = match job.direction {
                        Direction::Upload => "⬆",
                        Direction::Download => "⬇",
                        Direction::Relay => "↔",
                    };
                    ui.label(icon)
                        .on_hover_text(format!("{} : {} → {}", job.direction.noun(), job.src.label, job.dst.label));
                    ui.allocate_ui_with_layout(
                        egui::vec2(200.0, ui.spacing().interact_size.y),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_min_width(200.0);
                            ui.add(egui::Label::new(&job.label).truncate())
                        },
                    )
                    .inner
                    .on_hover_text(format!(
                        "{} :\n{}\n→ {} : {}",
                        job.src.label,
                        job.items.iter().map(|i| i.src.display().to_string()).collect::<Vec<_>>().join("\n"),
                        job.dst.label,
                        job.dst_dir.display()
                    ));
                    let frac = if p.total_bytes > 0 {
                        p.done_bytes as f32 / p.total_bytes as f32
                    } else if p.state.is_finished() {
                        1.0
                    } else {
                        0.0
                    };
                    let (text, fill) = match &p.state {
                        JobState::Queued => ("En attente".to_string(), None),
                        JobState::Connecting => ("Connexion…".to_string(), None),
                        JobState::Scanning => ("Analyse des dossiers…".to_string(), None),
                        JobState::Running => {
                            let eta = if p.speed > 1.0 {
                                fsentry::format_duration((p.total_bytes.saturating_sub(p.done_bytes)) as f64 / p.speed)
                            } else {
                                "--:--".into()
                            };
                            (
                                format!(
                                    "{:.0} % · {} / {} · {}/s · reste {} · {}",
                                    frac * 100.0,
                                    fsentry::format_size(p.done_bytes),
                                    fsentry::format_size(p.total_bytes),
                                    fsentry::format_size(p.speed as u64),
                                    eta,
                                    p.current
                                ),
                                None,
                            )
                        }
                        JobState::Done => {
                            let secs = match (p.started, p.finished) {
                                (Some(s), Some(f)) => f.duration_since(s).as_secs_f64(),
                                _ => 0.0,
                            };
                            let mut t = format!(
                                "Terminé · {} fichier(s) · {} en {}",
                                p.done_files,
                                fsentry::format_size(p.total_bytes),
                                fsentry::format_duration(secs)
                            );
                            if p.skipped_files > 0 {
                                t.push_str(&format!(" · {} ignoré(s)", p.skipped_files));
                            }
                            (t, Some(Color32::from_rgb(60, 150, 70)))
                        }
                        JobState::Failed(e) => (format!("Échec : {e}"), Some(Color32::from_rgb(170, 60, 60))),
                        JobState::Cancelled => ("Annulé".to_string(), Some(Color32::from_gray(110))),
                    };
                    let mut bar = egui::ProgressBar::new(frac).desired_width((ui.available_width() - 90.0).max(120.0)).text(text);
                    if let Some(c) = fill {
                        bar = bar.fill(c);
                    }
                    let resp = ui.add(bar);
                    if !p.errors.is_empty() {
                        resp.on_hover_text(p.errors.join("\n"));
                    }
                    if p.state.is_finished() {
                        if !matches!(p.state, JobState::Done) && ui.small_button("🔄").on_hover_text("Relancer").clicked() {
                            action = Some(JobAction::Retry(job.id));
                        }
                        if ui.small_button("🗙").on_hover_text("Retirer de la liste").clicked() {
                            action = Some(JobAction::Remove(job.id));
                        }
                    } else if ui.small_button("⏹").on_hover_text("Annuler").clicked() {
                        action = Some(JobAction::Cancel(job.id));
                    }
                });
            }
        });
        let tab = &mut self.tabs[idx];
        match action {
            Some(JobAction::Cancel(id)) => {
                if let Some(j) = tab.transfers.jobs().iter().find(|j| j.id == id) {
                    j.cancel();
                }
            }
            Some(JobAction::Retry(id)) => tab.transfers.retry(id),
            Some(JobAction::Remove(id)) => tab.transfers.remove(id),
            None => {}
        }
    }

    // ------------------------------------------------------------------
    // Zone centrale : onglets
    // ------------------------------------------------------------------

    fn tab_bar(&mut self, ui: &mut Ui) {
        let (mut close, mut select, mut close_console, mut select_console) = (None, None, None, None);
        egui::ScrollArea::horizontal().id_salt("tabs").auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal(|ui| {
                let home = self.active.is_none() && !self.tunnels_page && self.active_console.is_none();
                if ui.selectable_label(home, "🏠 Accueil").clicked() {
                    self.show_home();
                }
                ui.separator();
                let mut label = "🔀 Tunnels".to_string();
                let n = self.tunnels.running_count();
                if n > 0 {
                    label.push_str(&format!(" ({n})"));
                }
                if !self.tunnels.prompts.is_empty() {
                    label.push_str(" ❗");
                }
                if ui
                    .selectable_label(self.tunnels_page, label)
                    .on_hover_text("Tunnels SSH : redirections de ports et proxy SOCKS")
                    .clicked()
                {
                    self.show_tunnels();
                }
                for (i, t) in self.tabs.iter().enumerate() {
                    let color = match t.overall_state() {
                        ConnState::Connected => Color32::from_rgb(80, 190, 90),
                        ConnState::Connecting => Color32::from_rgb(230, 170, 40),
                        ConnState::Disconnected(_) => Color32::from_rgb(200, 70, 70),
                    };
                    ui.separator();
                    status_dot(ui, color);
                    let mut title = t.title();
                    let n = t.transfers.active_count();
                    if n > 0 {
                        title.push_str(&format!(" 🔄{n}"));
                    }
                    if !t.prompts.is_empty() {
                        title.push_str(" ❗");
                    }
                    if ui.selectable_label(self.active == Some(i), title).on_hover_text(t.tooltip()).clicked() {
                        select = Some(i);
                    }
                    if ui.small_button("🗙").on_hover_text("Fermer l'onglet").clicked() {
                        close = Some(i);
                    }
                }
                for (i, c) in self.consoles.iter().enumerate() {
                    ui.separator();
                    status_dot(ui, c.status_color());
                    if ui.selectable_label(self.active_console == Some(i), c.title()).on_hover_text(c.tooltip()).clicked() {
                        select_console = Some(i);
                    }
                    let tip = match c {
                        Console::Serial(_) => "Fermer (le port est libéré)",
                        Console::Shell(_) => "Fermer (la session est terminée)",
                    };
                    if ui.small_button("🗙").on_hover_text(tip).clicked() {
                        close_console = Some(i);
                    }
                }
            });
        });
        if let Some(i) = select {
            self.show_session(i);
        }
        if let Some(i) = select_console {
            self.show_console(i);
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
        if let Some(i) = close_console {
            self.close_console(i);
        }
    }

    fn console_view(&mut self, ui: &mut Ui, idx: usize) {
        match &mut self.consoles[idx] {
            Console::Serial(t) => {
                let out = t.show(ui);
                if let Some(settings) = out.connected {
                    self.config.settings.serial = settings;
                    self.save_config();
                }
                if let Some((msg, err)) = out.flash {
                    self.set_flash(msg, err);
                }
            }
            Console::Shell(t) => {
                let out = t.show(ui);
                if let Some((msg, err)) = out.flash {
                    self.set_flash(msg, err);
                }
                if let Some(p) = out.open_files {
                    self.open_session(p);
                }
            }
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.15);
            ui.heading(RichText::new("Oxyterm").size(32.0).strong());
            ui.label("Terminal SSH, SFTP, tunnels et port série");
            ui.add_space(20.0);
            ui.horizontal(|ui| {
                let w = 470.0;
                ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                if ui.button(RichText::new("➕ Nouveau serveur").size(16.0)).clicked() {
                    self.handle_server_action(ServerAction::New);
                }
                if ui.button(RichText::new("📥 Importer ~/.ssh/config").size(16.0)).clicked() {
                    self.handle_server_action(ServerAction::Import);
                }
            });
            ui.add_space(24.0);
            for tip in [
                "Double-cliquez sur un serveur de la liste pour ouvrir une session.",
                "Clic droit sur un serveur → « Ouvrir un terminal » pour un shell SSH ; Outils → Terminal local pour cette machine.",
                "Saisissez utilisateur@hôte:port dans « Connexion rapide » pour une connexion ponctuelle.",
                "Glissez des fichiers d'un volet à l'autre pour les transférer (dossiers compris).",
                "Choisissez un serveur en haut d'un volet pour en afficher deux côte à côte et copier directement de l'un à l'autre.",
                "Clic droit sur un fichier : renommer, supprimer, permissions…",
                "Onglet « Tunnels » : redirections de ports (-L, -R) et proxy SOCKS (-D) par un serveur SSH.",
                "Outils → Terminal série : console d'une carte (Arduino, ESP32, routeur…) sur un port USB ou série.",
                "Raccourcis : F5 actualiser · F2 renommer · Suppr supprimer · Retour arrière dossier parent · Ctrl+A tout sélectionner",
            ] {
                ui.label(RichText::new(format!("• {tip}")).weak());
            }
        });
    }

    fn session_view(&mut self, ui: &mut Ui, idx: usize) {
        let show_hidden = self.config.settings.show_hidden;
        let keys_ok = self.keyboard_free && self.dialog.is_none() && self.tabs[idx].prompts.is_empty();
        let servers = &self.config.servers;
        let tab = &mut self.tabs[idx];
        let half = (ui.available_width() / 2.0).max(200.0);
        let mut out = [PaneOutput::default(), PaneOutput::default()];

        let [out_l, out_r] = &mut out;
        let left_resp = egui::Panel::left(Id::new(("left-pane", tab.id)))
            .frame(egui::Frame::NONE.inner_margin(egui::Margin { left: 0, right: 6, top: 0, bottom: 0 }))
            .resizable(true)
            .default_size(half)
            .size_range(200.0..=ui.available_width() - 200.0)
            .show(ui, |ui| *out_l = pane_column(ui, tab, Side::Left, servers, show_hidden, keys_ok));
        let right_resp = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.inner_margin(egui::Margin { left: 6, right: 0, top: 0, bottom: 0 }))
            .show(ui, |ui| *out_r = pane_column(ui, tab, Side::Right, servers, show_hidden, keys_ok));

        // Le volet qui reçoit un clic devient actif (raccourcis clavier).
        if ui.input(|i| i.pointer.any_pressed()) {
            if left_resp.response.contains_pointer() {
                tab.active_side = Side::Left;
            } else if right_resp.response.contains_pointer() {
                tab.active_side = Side::Right;
            }
        }

        for (side, o) in Side::BOTH.into_iter().zip(out) {
            if o.reconnect {
                self.tabs[idx].connect(side);
            }
            if let Some(loc) = o.location {
                let profile = match loc {
                    Location::Local => None,
                    Location::Server(id) => self.config.server(id).cloned(),
                };
                if loc == Location::Local || profile.is_some() {
                    self.tabs[idx].set_location(side, profile);
                }
            }
            self.apply_pane_actions(ui.ctx(), idx, side, o.actions);
        }
    }

    fn apply_pane_actions(&mut self, ctx: &egui::Context, idx: usize, side: Side, actions: Vec<PaneAction>) {
        for action in actions {
            let tab = &mut self.tabs[idx];
            tab.active_side = side;
            let paths = |entries: Vec<fsentry::FileEntry>| entries.into_iter().map(|e| e.path).collect::<Vec<_>>();
            match action {
                PaneAction::Navigate(p) => tab.navigate(side, p),
                PaneAction::Refresh => tab.refresh(side),
                PaneAction::Up => tab.up(side),
                PaneAction::Home => tab.home(side),
                // Vers l'autre volet.
                PaneAction::Transfer(entries) => {
                    self.bottom = BottomTab::Transfers;
                    if let Some(e) = tab.transfer(side, paths(entries), None) {
                        self.set_flash(e, true);
                    }
                }
                // Déposé sur ce volet : vient de l'autre.
                PaneAction::Dropped(entries, dir) => {
                    self.bottom = BottomTab::Transfers;
                    if let Some(e) = tab.transfer(side.other(), paths(entries), dir) {
                        self.set_flash(e, true);
                    }
                }
                PaneAction::Delete(entries) => {
                    if !entries.is_empty() {
                        let place = tab.pane(side).place();
                        self.dialog = Some(Dialog::Delete { tab: tab.id, side, entries, place });
                    }
                }
                PaneAction::Rename(e) => {
                    self.dialog = Some(Dialog::Rename { tab: tab.id, side, from: e.path, name: e.name, fresh: true });
                }
                PaneAction::NewFolder => {
                    self.dialog = Some(Dialog::NewFolder { tab: tab.id, side, name: String::new(), fresh: true });
                }
                PaneAction::Chmod(e) => {
                    let mode = e.mode.unwrap_or(0o644) & 0o7777;
                    self.dialog = Some(Dialog::Chmod { tab: tab.id, side, path: e.path, mode, octal: format!("{mode:03o}") });
                }
                PaneAction::OpenExternal(p) => {
                    if let Err(e) = crate::sys::open_with_default(&p) {
                        self.set_flash(format!("{} : {e}", crate::sys::OPENER), true);
                    }
                }
                PaneAction::Edit(e) => {
                    self.bottom = BottomTab::Edits;
                    if let Some(err) = tab.edit_remote(side, e.path) {
                        self.set_flash(err, true);
                    }
                }
                PaneAction::CopyPath(p) => {
                    ctx.copy_text(p.display().to_string());
                    self.set_flash("Chemin copié dans le presse-papiers", false);
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Dialogues
    // ------------------------------------------------------------------

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let result = dialogs::show_dialog(ctx, &mut dialog);
        match result {
            DialogResult::Keep => self.dialog = Some(dialog),
            DialogResult::Close => {}
            DialogResult::SaveServer { profile, connect } => {
                match self.config.servers.iter_mut().find(|s| s.id == profile.id) {
                    Some(s) => *s = profile.clone(),
                    None => self.config.servers.push(profile.clone()),
                }
                self.selected_server = Some(profile.id);
                self.save_config();
                if connect {
                    self.open_session(profile);
                }
            }
            DialogResult::SavePreferences { editor, timeout } => {
                self.config.settings.editor = editor;
                self.config.settings.connect_timeout_secs = timeout;
                self.save_config();
                self.set_flash("Préférences enregistrées", false);
            }
            DialogResult::SaveTunnel { mut spec, start } => {
                let was_started = self.tunnels.manager.is_started(spec.id);
                if spec.id == 0 {
                    spec.id = self.config.next_tunnel_id();
                    self.config.tunnels.push(spec.clone());
                } else if let Some(t) = self.config.tunnels.iter_mut().find(|t| t.id == spec.id) {
                    *t = spec.clone();
                }
                self.save_config();
                if start || was_started {
                    if was_started {
                        self.tunnels.push_log(LogLevel::Info, format!("Tunnel « {} » : redémarré avec les nouveaux réglages", spec.name));
                    }
                    if let Err(e) = self.tunnels.start(&spec, &self.config) {
                        self.set_flash(e, true);
                    }
                }
            }
            DialogResult::DeleteTunnel(id) => {
                if let Some(t) = self.config.tunnels.iter().find(|t| t.id == id).cloned() {
                    self.tunnels.stop(&t);
                    self.tunnels.manager.forget(id);
                }
                self.config.tunnels.retain(|t| t.id != id);
                self.save_config();
            }
            DialogResult::Quit => {
                self.quit_confirmed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            DialogResult::DeleteServer(id) => {
                self.config.servers.retain(|s| s.id != id);
                if self.selected_server == Some(id) {
                    self.selected_server = None;
                }
                self.save_config();
            }
            DialogResult::Mkdir { tab, side, path } => {
                let Some(i) = self.tab_index(tab) else { return };
                let name = path.to_string_lossy().into_owned();
                if let Some(e) = self.tabs[i].mkdir(side, &name) {
                    self.set_flash(e, true);
                }
            }
            DialogResult::Rename { tab, side, from, to } => {
                let Some(i) = self.tab_index(tab) else { return };
                if let Some(e) = self.tabs[i].rename(side, from, to) {
                    self.set_flash(e, true);
                }
            }
            DialogResult::Delete { tab, side, paths } => {
                let Some(i) = self.tab_index(tab) else { return };
                if let Some(e) = self.tabs[i].delete(side, paths) {
                    self.set_flash(e, true);
                }
            }
            DialogResult::Chmod { tab, side, path, mode } => {
                let Some(i) = self.tab_index(tab) else { return };
                if let Some(e) = self.tabs[i].chmod(side, path, mode) {
                    self.set_flash(e, true);
                }
            }
        }
    }

    fn prompts(&mut self, ctx: &egui::Context) {
        // Questions de l'onglet actif d'abord, puis celles des tunnels (qui
        // s'affichent quelle que soit la page).
        if let Some(idx) = self.active_console
            && let Some(Console::Shell(t)) = self.consoles.get_mut(idx)
            && let Some(front) = t.prompts.front()
        {
            let kind = front.kind.clone();
            let title = format!("Terminal « {} »", t.name());
            let id = Id::new(("oxyterm-term-prompt", t.id));
            if let Some(reply) = dialogs::prompt_modal(ctx, id, &title, &kind, &mut t.prompt_inputs, &mut t.prompt_fresh) {
                if let Some(req) = t.prompts.pop_front() {
                    req.answer(reply);
                }
                t.prompt_inputs.clear();
                t.prompt_fresh = true;
                t.focus();
            }
            return;
        }
        if let Some(idx) = self.active
            && !self.tabs[idx].prompts.is_empty()
        {
            let tab = &mut self.tabs[idx];
            if let Some(reply) = dialogs::show_prompt(ctx, tab) {
                if let Some(p) = tab.prompts.pop_front() {
                    p.req.answer(reply);
                }
                tab.prompt_inputs.clear();
                tab.prompt_fresh = true;
            }
            return;
        }
        let t = &mut self.tunnels;
        let Some(front) = t.prompts.front() else { return };
        let (label, kind) = (front.label.clone(), front.req.kind.clone());
        let id = Id::new("oxyterm-tunnel-prompt");
        if let Some(reply) = dialogs::prompt_modal(ctx, id, &label, &kind, &mut t.prompt_inputs, &mut t.prompt_fresh) {
            if let Some(p) = t.prompts.pop_front() {
                p.req.answer(reply);
            }
            t.prompt_inputs.clear();
            t.prompt_fresh = true;
        }
    }

    /// Étiquette qui suit le pointeur pendant un glisser-déposer.
    fn drag_overlay(&self, ctx: &egui::Context) {
        let Some(payload) = DragAndDrop::payload::<DragPayload>(ctx) else { return };
        let Some(pos) = ctx.pointer_latest_pos() else { return };
        let n = payload.entries.len();
        let text = if n == 1 {
            format!("{} {}", if payload.entries[0].is_dir { "📁" } else { "📄" }, payload.entries[0].name)
        } else {
            format!("📄 {n} éléments")
        };
        let hint = match self.tabs.iter().find(|t| t.id == payload.tab).and_then(|t| t.direction_from(payload.side)) {
            Some(Direction::Upload) => "→ envoyer",
            Some(Direction::Download) => "→ télécharger",
            Some(Direction::Relay) => "→ copier vers l'autre serveur",
            None => "",
        };
        egui::Area::new(Id::new("drag-overlay"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos + egui::vec2(14.0, 10.0))
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(format!("{text} {hint}"));
                });
            });
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.debug.screenshot.clone() else { return };
        if !self.debug.requested && self.debug.start.elapsed() >= self.debug.delay {
            self.debug.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        if !self.debug.requested {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = shot {
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
            match screenshot::write_png(&path, image.size[0], image.size[1], &rgba) {
                Ok(()) => eprintln!("Capture enregistrée : {}", path.display()),
                Err(e) => eprintln!("Capture impossible : {e}"),
            }
            self.debug.screenshot = None;
            if self.debug.exit {
                self.quit_confirmed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

impl eframe::App for OxyApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut flashes = Vec::new();
        for t in &mut self.tabs {
            if let Some(f) = t.poll() {
                flashes.push(f);
            }
        }
        let editor = self.config.settings.editor.clone();
        for t in &mut self.tabs {
            flashes.extend(t.poll_edits(&editor));
        }
        flashes.extend(self.tunnels.poll(&self.config));
        for c in &mut self.consoles {
            flashes.extend(c.poll());
        }
        for (msg, err) in flashes {
            self.set_flash(msg, err);
        }
        // Surveillance des fichiers en cours d'édition.
        if self.tabs.iter().any(|t| t.has_live_edits()) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        // Pendant un transfert, rafraîchit régulièrement la vitesse affichée.
        if self.tabs.iter().any(|t| t.transfers.active_count() > 0) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if let Some((_, _, t)) = &self.flash {
            if t.elapsed() > Duration::from_secs(7) {
                self.flash = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        self.handle_screenshot(ctx);

        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_confirmed {
            let active: usize = self.tabs.iter().map(|t| t.transfers.active_count()).sum();
            if active > 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.dialog = Some(Dialog::ConfirmQuit { transfers: active });
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Lu avant de dessiner : un champ validé par Entrée perd le focus pendant
        // l'image, et la même touche ne doit pas déclencher aussi un raccourci.
        self.keyboard_free = !ctx.egui_wants_keyboard_input();

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));

        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| match &self.flash {
                Some((msg, err, _)) => {
                    let color = if *err { ui.visuals().error_fg_color } else { Color32::from_rgb(90, 180, 90) };
                    ui.colored_label(color, msg);
                }
                None => {
                    let n = self.tabs.iter().filter(|t| t.is_connected()).count();
                    let mut text = format!("{} session(s) ouverte(s) · {n} connectée(s)", self.tabs.len());
                    let tunnels = self.tunnels.running_count();
                    if tunnels > 0 {
                        text.push_str(&format!(" · {tunnels} tunnel(s) actif(s)"));
                    }
                    let serial = self.consoles.iter().filter(|c| matches!(c, Console::Serial(t) if t.is_open())).count();
                    if serial > 0 {
                        text.push_str(&format!(" · {serial} port(s) série ouvert(s)"));
                    }
                    let shells = self.consoles.iter().filter(|c| matches!(c, Console::Shell(t) if t.is_running())).count();
                    if shells > 0 {
                        text.push_str(&format!(" · {shells} terminal(aux)"));
                    }
                    ui.weak(text);
                }
            });
        });

        egui::Panel::left("servers")
            .resizable(true)
            .default_size(230.0)
            .size_range(160.0..=450.0)
            .show(ui, |ui| self.servers_panel(ui));

        if self.active_console.is_none() {
            egui::Panel::bottom("transfers")
                .resizable(true)
                .default_size(170.0)
                .size_range(80.0..=600.0)
                .show(ui, |ui| self.bottom_panel(ui));
        }

        egui::CentralPanel::default().show(ui, |ui| {
            self.tab_bar(ui);
            ui.separator();
            let console = self.active_console.filter(|i| *i < self.consoles.len());
            match self.active {
                Some(idx) if idx < self.tabs.len() => self.session_view(ui, idx),
                _ if console.is_some() => self.console_view(ui, console.unwrap_or(0)),
                _ if self.tunnels_page => {
                    self.active = None;
                    let actions = self.tunnels.page(ui, &self.config);
                    for a in actions {
                        self.handle_tunnel_action(a);
                    }
                }
                _ => {
                    self.active = None;
                    self.welcome(ui);
                }
            }
        });

        // Fichiers déposés depuis le gestionnaire de fichiers du système
        // (X11 / XWayland ; winit ne le gère pas encore sous Wayland natif).
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            match self.active {
                Some(i) => match self.tabs[i].upload_dropped(dropped) {
                    Ok(msg) => {
                        self.bottom = BottomTab::Transfers;
                        self.set_flash(msg, false);
                    }
                    Err(e) => self.set_flash(e, true),
                },
                None => self.set_flash("Ouvrez une session connectée pour y déposer des fichiers.", true),
            }
        }

        self.prompts(&ctx);
        self.dialogs(&ctx);
        self.drag_overlay(&ctx);
    }
}

/// Comportement habituel d'une barre de menus : quand un menu est ouvert,
/// survoler le titre d'un autre menu l'ouvre à sa place (egui n'ouvre les
/// menus qu'au clic).
fn switch_menu_on_hover(ui: &Ui, buttons: &[egui::Response]) {
    let ctx = ui.ctx();
    let popup_id = |r: &egui::Response| egui::Popup::default_response_id(r);
    let Some(open) = buttons.iter().position(|r| egui::Popup::is_id_open(ctx, popup_id(r))) else { return };
    if let Some(hovered) = buttons.iter().position(|r| r.hovered())
        && hovered != open
    {
        egui::Popup::open_id(ctx, popup_id(&buttons[hovered]));
        ctx.request_repaint();
    }
}

/// Pastille de couleur (dessinée : le glyphe « ● » ne s'affiche pas avec les polices par défaut).
fn log_view(ui: &mut Ui, log: &[LogLine]) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        for line in log {
            let color = match line.level {
                LogLevel::Info => ui.visuals().text_color(),
                LogLevel::Ok => Color32::from_rgb(90, 180, 90),
                LogLevel::Error => ui.visuals().error_fg_color,
            };
            ui.horizontal(|ui| {
                ui.monospace(RichText::new(&line.time).weak());
                ui.label(RichText::new(&line.text).color(color));
            });
        }
    });
}

fn status_dot(ui: &mut Ui, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
    resp
}

/// Ce qu'un volet doit afficher, choisi dans son en-tête.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Local,
    Server(u64),
}

#[derive(Default)]
struct PaneOutput {
    actions: Vec<PaneAction>,
    location: Option<Location>,
    reconnect: bool,
}

/// Un volet complet : en-tête (choix local / serveur, état de la connexion)
/// puis la liste des fichiers.
fn pane_column(
    ui: &mut Ui,
    tab: &mut SessionTab,
    side: Side,
    servers: &[ServerProfile],
    show_hidden: bool,
    keys_ok: bool,
) -> PaneOutput {
    let (verb, tip, can_transfer) = tab.transfer_ui(side);
    let active = tab.active_side == side && keys_ok;
    let tab_id = tab.id;
    let slot = tab.pane_mut(side);
    let enabled = slot.is_ready();
    let opts = PaneOpts { tab: tab_id, enabled, can_transfer, verb, transfer_tip: &tip, show_hidden, active };
    let mut out = PaneOutput::default();
    let (location, reconnect) = (&mut out.location, &mut out.reconnect);
    let remote = slot.remote.as_ref();
    out.actions = pane::show_pane(ui, &mut slot.view, &opts, |ui| {
        location_header(ui, tab_id, side, remote, servers, location, reconnect);
    });
    out
}

fn location_header(
    ui: &mut Ui,
    tab_id: u64,
    side: Side,
    remote: Option<&RemoteSide>,
    servers: &[ServerProfile],
    location: &mut Option<Location>,
    reconnect: &mut bool,
) {
    let (color, status) = match remote {
        None => (Color32::from_rgb(110, 140, 200), "Cet ordinateur".to_string()),
        Some(r) => (
            match r.state {
                ConnState::Connected => Color32::from_rgb(80, 190, 90),
                ConnState::Connecting => Color32::from_rgb(230, 170, 40),
                ConnState::Disconnected(_) => Color32::from_rgb(200, 70, 70),
            },
            r.status.clone(),
        ),
    };
    status_dot(ui, color).on_hover_text(&status);

    let current = match remote {
        None => "💻 Local".to_string(),
        Some(r) => format!("🖧 {}", r.profile.display_name()),
    };
    let mut sorted: Vec<&ServerProfile> = servers.iter().collect();
    sorted.sort_by(|a, b| {
        a.group.cmp(&b.group).then_with(|| fsentry::natural_cmp(&a.display_name(), &b.display_name()))
    });
    let shown = remote.map(|r| r.profile.id);
    egui::ComboBox::from_id_salt(("location", tab_id, side == Side::Left))
        .selected_text(RichText::new(current).strong())
        .width(180.0)
        .height(420.0)
        .show_ui(ui, |ui| {
            if ui.selectable_label(remote.is_none(), "💻 Local (cet ordinateur)").clicked() && remote.is_some() {
                *location = Some(Location::Local);
            }
            if !sorted.is_empty() {
                ui.separator();
            }
            for s in sorted {
                let is_shown = shown == Some(s.id) && s.id != 0;
                let mut text = format!("🖧 {}", s.display_name());
                if !s.group.is_empty() {
                    text.push_str(&format!("   ({})", s.group));
                }
                if ui.selectable_label(is_shown, text).on_hover_text(s.target()).clicked() && !is_shown {
                    *location = Some(Location::Server(s.id));
                }
            }
        })
        .response
        .on_hover_text(format!("{status}\nChoisir ce qu'affiche ce volet : cet ordinateur ou un serveur."));

    if let Some(r) = remote {
        match &r.state {
            ConnState::Connecting => {
                ui.spinner().on_hover_text(&r.status);
            }
            // Le détail de l'erreur est affiché dans le volet.
            ConnState::Disconnected(_) => {
                ui.colored_label(ui.visuals().error_fg_color, "Déconnecté");
                if ui.button("🔌").on_hover_text("Reconnecter").clicked() {
                    *reconnect = true;
                }
            }
            ConnState::Connected => {}
        }
    }
}

pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Oxyterm")
            .with_app_id("oxyterm")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native("Oxyterm", options, Box::new(|cc| Ok(Box::new(OxyApp::new(cc)))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, PointerButton, Pos2, RawInput, Rect, vec2};

    /// Barre de menus de test : renvoie le centre de chaque titre et
    /// l'identifiant de son menu.
    fn frame(ctx: &egui::Context, events: Vec<Event>) -> Vec<(Pos2, Id)> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
            events,
            ..Default::default()
        };
        let mut out = Vec::new();
        let _ = ctx.run_ui(input, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                let mut bar = Vec::new();
                for name in ["Fichier", "Session", "Aide"] {
                    bar.push(
                        ui.menu_button(name, |ui| {
                            let _ = ui.button(format!("{name} : entrée"));
                        })
                        .response,
                    );
                }
                switch_menu_on_hover(ui, &bar);
                out = bar.iter().map(|r| (r.rect.center(), egui::Popup::default_response_id(r))).collect();
            });
        });
        out
    }

    #[test]
    fn menu_bar_switches_on_hover() {
        let ctx = egui::Context::default();
        let items = frame(&ctx, vec![]);
        let open = |i: usize| egui::Popup::is_id_open(&ctx, items[i].1);
        let p = items[0].0;
        // Clic sur « Fichier » : son menu s'ouvre.
        frame(
            &ctx,
            vec![
                Event::PointerMoved(p),
                Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Default::default() },
            ],
        );
        frame(
            &ctx,
            vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }],
        );
        frame(&ctx, vec![]);
        assert!(open(0), "le clic doit ouvrir « Fichier »");
        // Survol de « Session » : bascule sans clic.
        frame(&ctx, vec![Event::PointerMoved(items[1].0)]);
        frame(&ctx, vec![]);
        assert!(open(1), "le menu survolé doit s'ouvrir");
        assert!(!open(0));
        // Sans menu ouvert, un simple survol n'ouvre rien.
        egui::Popup::close_all(&ctx);
        frame(&ctx, vec![Event::PointerMoved(items[2].0)]);
        frame(&ctx, vec![]);
        assert!(!open(2));
    }
}
