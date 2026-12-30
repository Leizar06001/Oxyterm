//! Interface graphique (egui/eframe).

mod compare;
mod dialogs;
mod home;
mod keys;
mod palette;
pub mod layout;
mod pane;
mod plot;
mod snippets;
mod split;
mod screenshot;
mod serial_tab;
mod sidebar;
mod style;
mod tab;
mod term_group;
mod term_tab;
mod terminal;
mod tunnels;
mod update;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, DragAndDrop, Id, Layout, RichText, TextEdit, Ui};

use crate::config::{
    Config, ConflictPolicy, OpenTab, SerialProfile, ServerProfile, TermPosition, home_dir, parse_ssh_config,
};
use crate::fsentry;
use crate::secrets::SecretId;
use crate::serial::PortInfo;
use crate::session::Notify;
use crate::transfer::{Direction, JobState};

use crate::edit::EditState;
use crate::tunnel::TunnelSpec;
use dialogs::{Dialog, DialogResult, PrefsForm, SerialForm, ServerForm, TunnelForm};
use home::Launch;
use pane::{DragPayload, PaneAction, PaneOpts, Side};
use tab::{ConnState, LogLevel, LogLine, RemoteSide, SessionTab};
use serial_tab::SerialTab;
use term_group::TermGroup;
use term_tab::{TermTab, TermTarget};
use terminal::TermPrefs;
use tunnels::{TunnelAction, Tunnels};

#[derive(PartialEq, Eq, Clone, Copy)]
enum BottomTab {
    Transfers,
    Edits,
    Log,
}

/// Onglets de la liste de gauche.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum SideTab {
    Ssh,
    Serial,
    Tunnels,
}

enum ServerAction {
    /// Double-clic : fichiers, terminal ou les deux, selon les préférences.
    Open(u64),
    /// Fichiers du serveur dans un nouvel onglet.
    Connect(u64),
    /// Fichiers et terminal du serveur.
    FilesTerminal(u64),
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
    /// Retirer du trousseau les secrets mémorisés pour ce serveur.
    ForgetSecrets(u64),
    /// Créer ou choisir une clé SSH et l'installer sur ce serveur.
    InstallKey(u64),
}

/// Couleur de chaque type d'onglet : fond plein pour l'onglet affiché, teinte
/// pâle sinon (le type se repère d'un coup d'œil).
const TAB_FILES: Color32 = Color32::from_rgb(37, 99, 235);
const TAB_SSH: Color32 = Color32::from_rgb(124, 58, 237);
const TAB_LOCAL: Color32 = Color32::from_rgb(13, 148, 136);
const TAB_SERIAL: Color32 = Color32::from_rgb(219, 39, 119);
const TAB_TUNNELS: Color32 = Color32::from_rgb(234, 88, 12);

/// Onglet en mode texte : port série ou shell.
enum Console {
    Serial(Box<SerialTab>),
    Shell(TermGroup),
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
            Console::Shell(t) => t.current().status_color(),
        }
    }

    /// Couleur du type d'onglet (terminal SSH, local, port série).
    fn kind_color(&self) -> Color32 {
        match self {
            Console::Serial(_) => TAB_SERIAL,
            Console::Shell(t) if matches!(t.current().target, TermTarget::Ssh(_)) => TAB_SSH,
            Console::Shell(_) => TAB_LOCAL,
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

/// Largeur du bandeau d'icônes de la liste de gauche repliée.
const SIDEBAR_STRIP: f32 = 46.0;

/// Message pour la barre d'état : (texte, erreur ?).
type Flash = (String, bool);

pub struct OxyApp {
    config: Config,
    config_path: PathBuf,
    /// Configuration illisible qui n'a pas pu être mise de côté : rien n'est
    /// enregistré, pour ne pas l'écraser.
    config_locked: bool,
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
    /// Onglet affiché dans la liste de gauche.
    side_tab: SideTab,
    /// Liste de gauche dépliée (sinon : bandeau d'icônes).
    sidebar_open: bool,
    /// Liste repliée affichée par-dessus le contenu (survol de son bandeau).
    sidebar_peek: bool,
    /// Début du survol du bandeau, fin du survol de la liste affichée (temps
    /// d'egui, en secondes).
    peek_hover: Option<f64>,
    peek_away: Option<f64>,
    /// Palette de commandes ouverte (Cmd/Ctrl+Maj+P).
    palette: Option<palette::Palette>,
    /// Taille et thème de l'interface vus à l'image précédente : un changement
    /// venu d'ailleurs que les préférences (zoom au clavier, menu Affichage)
    /// est enregistré.
    seen_zoom: f32,
    seen_theme: egui::ThemePreference,
    /// Création ou installation d'une clé SSH en cours.
    key_job: Option<keys::KeyJob>,
    /// Recherches de la liste de gauche (une par onglet).
    server_filter: String,
    serial_filter: String,
    tunnel_filter: String,
    selected_server: Option<u64>,
    selected_serial: Option<u64>,
    /// Ports série détectés (actualisés à la demande : la détection lit le système).
    ports: Vec<PortInfo>,
    quick: String,
    flash: Option<(String, bool, Instant)>,
    bottom: BottomTab,
    /// L'utilisateur a confirmé vouloir quitter malgré des transferts en cours.
    quit_confirmed: bool,
    /// Aucun champ de saisie n'avait le focus au début de l'image.
    keyboard_free: bool,
    next_tab_id: u64,
    notify: Notify,
    /// Résultats des opérations sur le trousseau (faites hors de l'interface).
    secret_results: (Sender<Flash>, Receiver<Flash>),
    updater: update::Updater,
    /// Nouvelle version à lancer à la fermeture (redémarrage après mise à jour).
    relaunch: Option<crate::update::Relaunch>,
    ssh_watch: SshWatch,
    debug: DebugOpts,
}

/// Suivi de `~/.ssh/config` : relu quand sa date ou sa taille change.
struct SshWatch {
    /// Date et taille à la dernière lecture (`None` : pas encore lu, ou absent).
    last: Option<(Option<std::time::SystemTime>, u64)>,
    /// Prochaine vérification (à l'image suivante passé ce moment).
    next: Instant,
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
        let mut config_locked = false;
        let (config, flash) = match Config::load(&config_path) {
            Ok(c) => (c, migrated.map(|m| (m, false, Instant::now()))),
            // Fichier illisible : il est mis de côté avant tout enregistrement,
            // sinon la configuration vide utilisée à sa place l'écraserait.
            Err(e) => {
                let msg = match Config::set_aside(&config_path) {
                    Ok(aside) => format!(
                        "{e:#}\nCe fichier a été mis de côté sous {} : corrigez-le puis remettez-le à sa place.",
                        aside.display()
                    ),
                    Err(err) => {
                        config_locked = true;
                        format!("{e:#}\nMise de côté impossible ({err}) : aucun réglage ne sera enregistré.")
                    }
                };
                eprintln!("oxyterm : {msg}");
                (Config::default(), Some((msg, true, Instant::now())))
            }
        };

        let mut app = Self {
            config,
            config_path,
            config_locked,
            tabs: Vec::new(),
            active: None,
            tunnels: Tunnels::new(notify.clone()),
            tunnels_page: false,
            consoles: Vec::new(),
            active_console: None,
            dialog: None,
            side_tab: SideTab::Ssh,
            sidebar_open: true,
            sidebar_peek: false,
            peek_hover: None,
            peek_away: None,
            palette: None,
            seen_zoom: 1.0,
            seen_theme: egui::ThemePreference::System,
            key_job: None,
            server_filter: String::new(),
            serial_filter: String::new(),
            tunnel_filter: String::new(),
            selected_server: None,
            selected_serial: None,
            ports: crate::serial::list_ports(),
            quick: String::new(),
            flash,
            bottom: BottomTab::Transfers,
            quit_confirmed: false,
            keyboard_free: true,
            next_tab_id: 1,
            secret_results: mpsc::channel(),
            updater: update::Updater::new(notify.clone()),
            relaunch: None,
            ssh_watch: SshWatch { last: None, next: Instant::now() },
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
        // Cmd/Ctrl + / − / 0 : taille du texte des terminaux, pas de toute
        // l'interface (réglée dans les préférences).
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        app.apply_settings(&ctx);
        app.seen_theme = ctx.options(|o| o.theme_preference);
        snippets::set(&ctx, &app.config.snippets);
        if app.config.settings.restore_tabs {
            app.restore_tabs();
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
        // Liste de gauche ouverte au lancement (même si des onglets ont été rouverts).
        app.sidebar_open = true;
        app
    }

    fn save_config(&mut self) {
        // Serveurs ajoutés, modifiés ou supprimés : rebonds à jour.
        self.config.resolve_jumps();
        if self.config_locked {
            return;
        }
        if let Err(e) = self.config.save(&self.config_path) {
            self.set_flash(format!("Enregistrement impossible : {e:#}"), true);
        }
    }

    fn set_flash(&mut self, msg: impl Into<String>, error: bool) {
        self.flash = Some((msg.into(), error, Instant::now()));
    }

    /// Onglets ouverts, pour les rouvrir au prochain lancement. Les serveurs
    /// de connexion rapide (non enregistrés) ne sont pas repris.
    fn snapshot_tabs(&self) -> Vec<OpenTab> {
        let mut out = Vec::new();
        for (i, t) in self.tabs.iter().enumerate() {
            // `None` : serveur non enregistré, l'onglet n'est pas repris.
            let server = |s: Side| match &t.pane(s).remote {
                None => Some(None),
                Some(r) if r.profile.id != 0 => Some(Some(r.profile.id)),
                Some(_) => None,
            };
            let (Some(left), Some(right)) = (server(Side::Left), server(Side::Right)) else { continue };
            let dir = |s: Side| t.pane(s).view.path.to_string_lossy().into_owned();
            out.push(OpenTab::Files {
                left,
                right,
                left_dir: dir(Side::Left),
                right_dir: dir(Side::Right),
                terminal: t.term.is_some() && t.term_visible,
                active: self.active_console.is_none() && self.active == Some(i),
            });
        }
        for (i, c) in self.consoles.iter().enumerate() {
            let active = self.active_console == Some(i);
            match c {
                Console::Shell(g) => match &g.terms[0].target {
                    TermTarget::Local => out.push(OpenTab::Terminal { server: None, active, panes: g.terms.len() }),
                    TermTarget::Ssh(p) if p.id != 0 => {
                        out.push(OpenTab::Terminal { server: Some(p.id), active, panes: g.terms.len() })
                    }
                    #[allow(unreachable_patterns)]
                    _ => {}
                },
                Console::Serial(t) => out.push(OpenTab::Serial {
                    profile: t.profile.as_ref().map(|(id, _)| *id),
                    port: t.settings.port.clone(),
                    active,
                }),
            }
        }
        out
    }

    /// Rouvre les onglets de la dernière fermeture (serveurs et
    /// configurations série supprimés depuis : ignorés).
    fn restore_tabs(&mut self) {
        let saved = self.config.open_tabs.clone();
        let mut focus: Option<Result<usize, usize>> = None; // Ok : fichiers, Err : console
        for tab in &saved {
            match tab {
                OpenTab::Files { left, right, left_dir, right_dir, terminal, .. } => {
                    let profile = |id: &Option<u64>, dir: &str| match id {
                        None => Some(None),
                        Some(id) => self.config.server(*id).filter(|p| p.files != crate::config::FileProtocol::None).cloned().map(|mut p| {
                            if !dir.is_empty() {
                                p.remote_dir = dir.to_string();
                            }
                            Some(p)
                        }),
                    };
                    let (Some(l), Some(r)) = (profile(left, left_dir), profile(right, right_dir)) else { continue };
                    self.open_tab(l, r);
                    let Some(t) = self.tabs.last_mut() else { continue };
                    for (side, dir) in [(Side::Left, left_dir), (Side::Right, right_dir)] {
                        if t.pane(side).is_local() && !dir.is_empty() && std::path::Path::new(dir).is_dir() {
                            t.navigate_local(side, PathBuf::from(dir));
                        }
                    }
                    if *terminal {
                        if left.is_some() || right.is_some() {
                            t.term_on_connect = true;
                        } else {
                            let _ = t.open_terminal(None);
                        }
                    }
                    if tab.is_active() {
                        focus = Some(Ok(self.tabs.len() - 1));
                    }
                }
                OpenTab::Terminal { server, panes, .. } => {
                    let target = match server {
                        None if crate::shell::LOCAL_AVAILABLE => TermTarget::Local,
                        None => continue,
                        Some(id) => match self.config.server(*id) {
                            Some(p) => TermTarget::Ssh(Box::new(p.clone())),
                            None => continue,
                        },
                    };
                    self.open_terminal(target);
                    if let Some(Console::Shell(g)) = self.consoles.last_mut() {
                        for _ in 1..(*panes).min(term_group::MAX_TERMS) {
                            let id = self.next_tab_id;
                            self.next_tab_id += 1;
                            g.split(g.terms.len() - 1, id);
                        }
                        g.focused = 0;
                    }
                    if tab.is_active() {
                        focus = Some(Err(self.consoles.len() - 1));
                    }
                }
                OpenTab::Serial { profile, port, .. } => {
                    match profile.filter(|id| self.config.serial_profile(*id).is_some()) {
                        Some(id) => self.open_serial_profile(id),
                        None if !port.is_empty() => self.open_serial_port(port),
                        None => continue,
                    }
                    if tab.is_active() {
                        focus = Some(Err(self.consoles.len() - 1));
                    }
                }
            }
        }
        match focus {
            Some(Ok(i)) => self.show_session(i),
            Some(Err(i)) => self.show_console(i),
            None => self.show_home(),
        }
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
        self.tab_opened();
    }

    /// Applique les réglages qui vivent dans egui ou dans les onglets :
    /// terminaux, thème, taille de l'interface, transferts, journaux.
    fn apply_settings(&mut self, ctx: &egui::Context) {
        let s = &self.config.settings;
        TermPrefs::from_settings(s).set(ctx);
        terminal::set_logs_dir(ctx, s.logs_path());
        ctx.set_theme(match s.ui_theme {
            crate::config::UiTheme::System => egui::ThemePreference::System,
            crate::config::UiTheme::Dark => egui::ThemePreference::Dark,
            crate::config::UiTheme::Light => egui::ThemePreference::Light,
        });
        ctx.set_zoom_factor(s.ui_zoom.clamp(*crate::config::UI_ZOOM_RANGE.start(), *crate::config::UI_ZOOM_RANGE.end()));
        for t in &self.tabs {
            t.transfers.set_lanes(s.parallel_transfers);
            t.set_policy(s.conflict_policy);
        }
    }

    /// Plus aucun onglet ouvert : la liste de gauche réapparaît (elle reste
    /// repliable à la main).
    fn reveal_sidebar_if_empty(&mut self) {
        if self.tabs.is_empty() && self.consoles.is_empty() {
            self.sidebar_open = true;
        }
    }

    /// Un onglet vient d'être ouvert : la liste de gauche se replie, sauf si
    /// elle est fixée.
    fn tab_opened(&mut self) {
        self.close_peek();
        if !self.config.settings.sidebar_pinned {
            self.sidebar_open = false;
        }
    }

    /// Déplie la liste de gauche sur un onglet (SSH, série, tunnels).
    fn open_sidebar(&mut self, tab: SideTab) {
        self.sidebar_open = true;
        self.switch_side_tab(tab);
    }

    /// Onglet de la liste de gauche (sans la déplier).
    fn switch_side_tab(&mut self, tab: SideTab) {
        if tab == SideTab::Serial && self.side_tab != tab {
            self.ports = crate::serial::list_ports();
        }
        self.side_tab = tab;
    }

    fn close_peek(&mut self) {
        self.sidebar_peek = false;
        self.peek_hover = None;
        self.peek_away = None;
    }

    /// Liste repliée : affichée par-dessus le contenu après un court survol
    /// de son bandeau (`strip`), refermée quand la souris s'en éloigne (sauf
    /// pendant un menu ouvert depuis elle).
    fn sidebar_peek(&mut self, ctx: &egui::Context, strip: egui::Rect) {
        const OPEN_DELAY: f64 = 0.25;
        const CLOSE_DELAY: f64 = 0.4;
        let now = ctx.input(|i| i.time);
        let pointer = ctx.pointer_hover_pos();
        if !self.sidebar_peek {
            if pointer.is_some_and(|p| strip.contains(p)) && ctx.dragged_id().is_none() {
                let since = *self.peek_hover.get_or_insert(now);
                if now - since >= OPEN_DELAY {
                    self.sidebar_peek = true;
                    self.peek_away = None;
                } else {
                    ctx.request_repaint_after(Duration::from_secs_f64(OPEN_DELAY - (now - since)));
                }
            } else {
                self.peek_hover = None;
            }
            if !self.sidebar_peek {
                return;
            }
        }
        // Largeur de la liste dépliée (réglée en tirant son bord).
        let width = egui::containers::panel::PanelState::load(ctx, Id::new("servers"))
            .map(|s| s.outer_rect.width())
            .filter(|w| *w >= 200.0)
            .unwrap_or(300.0);
        let frame = egui::Frame::side_top_panel(&ctx.global_style()).shadow(ctx.global_style().visuals.window_shadow);
        let inner = egui::vec2(width, strip.height()) - frame.total_margin().sum();
        let shown = egui::Area::new(Id::new("sidebar-peek"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(strip.right(), strip.top()))
            .show(ctx, |ui| {
                frame.show(ui, |ui| {
                    ui.set_min_size(inner);
                    ui.set_max_size(inner);
                    self.side_panel(ui);
                });
            })
            .response
            .rect;
        let over = pointer.is_some_and(|p| strip.contains(p) || shown.contains(p));
        if over || egui::Popup::is_any_open(ctx) || !self.sidebar_peek {
            self.peek_away = None;
            return;
        }
        let since = *self.peek_away.get_or_insert(now);
        if now - since >= CLOSE_DELAY {
            self.close_peek();
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64(CLOSE_DELAY - (now - since)));
        }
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
        self.consoles.push(Console::Serial(Box::new(SerialTab::new(id, self.config.settings.serial.clone(), self.notify.clone()))));
        self.show_console(self.consoles.len() - 1);
        self.tab_opened();
    }

    /// Ouvre une configuration série enregistrée et s'y connecte si le port est branché.
    fn open_serial_profile(&mut self, profile: u64) {
        let Some(p) = self.config.serial_profile(profile).cloned() else { return };
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = SerialTab::from_profile(id, &p, self.notify.clone());
        if let Err(e) = tab.connect_if_present() {
            self.set_flash(e, true);
        }
        self.consoles.push(Console::Serial(Box::new(tab)));
        self.show_console(self.consoles.len() - 1);
        self.tab_opened();
    }

    /// Ouvre un port détecté avec les derniers réglages utilisés.
    fn open_serial_port(&mut self, port: &str) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let settings = crate::serial::SerialSettings { port: port.to_string(), ..self.config.settings.serial.clone() };
        let mut tab = SerialTab::new(id, settings, self.notify.clone());
        tab.settings.port = port.to_string();
        tab.connect();
        self.config.settings.serial = tab.settings.clone();
        self.save_config();
        self.consoles.push(Console::Serial(Box::new(tab)));
        self.show_console(self.consoles.len() - 1);
        self.tab_opened();
    }

    /// Formulaire d'une nouvelle configuration série (derniers réglages, port éventuel).
    fn new_serial_profile(&mut self, port: Option<String>) {
        let mut settings = self.config.settings.serial.clone();
        if let Some(port) = port {
            settings.port = port;
        }
        let profile = SerialProfile { id: 0, name: String::new(), group: String::new(), settings };
        self.dialog = Some(Dialog::Serial(Box::new(SerialForm::new(profile, true, None))));
    }

    /// Modifier (ou dupliquer) une configuration série.
    fn edit_serial_profile(&mut self, id: u64, duplicate: bool) {
        let Some(mut p) = self.config.serial_profile(id).cloned() else { return };
        if duplicate {
            p.id = 0;
            p.name = format!("{} (copie)", p.name);
        }
        self.dialog = Some(Dialog::Serial(Box::new(SerialForm::new(p, duplicate, None))));
    }

    /// Formulaire de clé SSH (création seule, ou installation sur un serveur).
    fn key_dialog(&mut self, server: Option<u64>) {
        if self.key_job.is_some() {
            self.set_flash("Une installation de clé est déjà en cours.", true);
            return;
        }
        let server = server.and_then(|id| self.config.server(id)).map(|p| (p.id, p.display_name()));
        let form = keys::KeyForm::new(server, home_dir().join(".ssh"));
        self.dialog = Some(Dialog::Key(Box::new(form)));
    }

    /// Événements de la tâche de clé SSH.
    fn poll_key_job(&mut self) {
        let Some(job) = self.key_job.as_mut() else { return };
        for u in job.poll() {
            match u {
                keys::KeyUpdate::Flash(msg, err) => self.set_flash(msg, err),
                keys::KeyUpdate::UseKey { server, key } => {
                    if let Some(p) = self.config.servers.iter_mut().find(|s| s.id == server) {
                        keys::use_key(p, key);
                        self.save_config();
                    }
                }
                keys::KeyUpdate::Finished => self.key_job = None,
            }
        }
    }

    /// Connexion rapide : `utilisateur@hôte:port` saisi dans le champ.
    fn quick_connect(&mut self) {
        match ServerProfile::parse_quick(&self.quick, 0) {
            Some(p) => {
                self.quick.clear();
                self.open_session(p);
            }
            None => self.set_flash("Format attendu : utilisateur@hôte ou utilisateur@hôte:port", true),
        }
    }

    fn open_terminal(&mut self, target: TermTarget) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let t = TermTab::new(id, target, &self.config.settings, self.notify.clone());
        self.consoles.push(Console::Shell(TermGroup::new(t)));
        self.show_console(self.consoles.len() - 1);
        self.tab_opened();
    }

    /// Tous les terminaux (onglets et terminaux à côté des fichiers).
    fn terminals_mut(&mut self) -> impl Iterator<Item = &mut TermTab> {
        let consoles = self
            .consoles
            .iter_mut()
            .filter_map(|c| match c {
                Console::Shell(g) => Some(g.terms.iter_mut()),
                Console::Serial(_) => None,
            })
            .flatten();
        consoles.chain(self.tabs.iter_mut().filter_map(|t| t.term.as_mut()))
    }

    /// Envoi simultané : la saisie d'un terminal part aussi dans les autres
    /// terminaux marqués.
    fn broadcast_input(&mut self, source: u64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        for t in self.terminals_mut().filter(|t| t.broadcast && t.id != source) {
            t.send_input(data);
        }
    }

    fn close_console(&mut self, idx: usize) {
        if idx >= self.consoles.len() {
            return;
        }
        self.consoles.remove(idx);
        self.reveal_sidebar_if_empty();
        self.active_console = match self.active_console {
            Some(a) if a > idx => Some(a - 1),
            Some(a) if a == idx => None,
            other => other,
        };
    }

    /// Retire des secrets du trousseau, dans un thread (l'accès au trousseau
    /// peut attendre son déverrouillage). `done` : message en cas de succès.
    fn forget_secrets(&self, ids: Vec<SecretId>, done: Option<String>) {
        let tx = self.secret_results.0.clone();
        let notify = self.notify.clone();
        std::thread::spawn(move || {
            let errors: Vec<String> = ids.iter().filter_map(|id| crate::secrets::forget(id).err()).collect();
            let msg = match errors.first() {
                Some(e) => Some((format!("Trousseau du système : {e}"), true)),
                None => done.map(|d| (d, false)),
            };
            if let Some(m) = msg {
                let _ = tx.send(m);
                notify();
            }
        });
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
        self.reveal_sidebar_if_empty();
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
                self.config.remember_ssh_hosts(&found);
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

    /// Serveurs ajoutés à `~/.ssh/config` : repris dans la liste. Vérifié
    /// au plus toutes les 2 s, quand l'interface se redessine (retour dans la
    /// fenêtre, survol…).
    fn follow_ssh_config(&mut self) {
        if !self.config.settings.follow_ssh_config || Instant::now() < self.ssh_watch.next {
            return;
        }
        self.ssh_watch.next = Instant::now() + Duration::from_secs(2);
        let path = home_dir().join(".ssh").join("config");
        let Ok(meta) = std::fs::metadata(&path) else {
            self.ssh_watch.last = None;
            return;
        };
        let stamp = (meta.modified().ok(), meta.len());
        if self.ssh_watch.last == Some(stamp) {
            return;
        }
        self.ssh_watch.last = Some(stamp);
        // Illisible (encodage) : rien jusqu'au prochain changement ; le bouton
        // 📥 dit pourquoi.
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let (added, changed) = self.config.follow_ssh_config(parse_ssh_config(&text));
        if changed {
            self.save_config();
        }
        match added.as_slice() {
            [] => {}
            [one] => self.set_flash(format!("Serveur « {one} » ajouté depuis ~/.ssh/config"), false),
            few if few.len() <= 4 => {
                self.set_flash(format!("Serveurs ajoutés depuis ~/.ssh/config : {}", few.join(", ")), false)
            }
            many => self.set_flash(format!("{} serveurs ajoutés depuis ~/.ssh/config", many.len()), false),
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
                if ui.button("➕ Nouvelle configuration série…").clicked() {
                    self.launch(Launch::NewSerial(None));
                    ui.close();
                }
                if ui.button("➕ Nouveau tunnel…").clicked() {
                    self.launch(Launch::NewTunnel);
                    ui.close();
                }
                ui.separator();
                if ui.button("🔑 Créer une clé SSH…").on_hover_text("Pour l'installer sur un serveur : clic droit sur le serveur").clicked() {
                    self.key_dialog(None);
                    ui.close();
                }
                ui.separator();
                if ui.button("💾 Exporter la configuration…").on_hover_text("Pour la retrouver sur un autre ordinateur").clicked() {
                    self.dialog = Some(Dialog::Portable(Box::new(dialogs::PortableForm::export(&home_dir(), &self.config_path))));
                    ui.close();
                }
                if ui.button("📥 Importer une configuration…").on_hover_text("Export ou config.toml d'un autre ordinateur").clicked() {
                    self.dialog = Some(Dialog::Portable(Box::new(dialogs::PortableForm::import(&home_dir(), &self.config_path))));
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
                ui.separator();
                if ui.add_enabled(has, egui::Button::new("↔ Inverser les volets")).clicked() {
                    if let Some(i) = active {
                        self.tabs[i].swap_panes();
                    }
                    ui.close();
                }
                if ui.add_enabled(has, egui::Button::new("🖥 Terminal à côté des fichiers")).clicked() {
                    if let Some(i) = active
                        && let Err(e) = self.tabs[i].toggle_terminal()
                    {
                        self.set_flash(e, true);
                    }
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(has, egui::Button::new("🗙 Fermer l'onglet")).clicked() {
                    if let Some(i) = active {
                        self.close_tab(i);
                    }
                    ui.close();
                }
            }).response);
            bar.push(ui.menu_button("Outils", |ui| {
                let key = if cfg!(target_os = "macos") { "Cmd+Maj+P" } else { "Ctrl+Maj+P" };
                if ui.button(format!("🔍 Palette de commandes   {key}")).on_hover_text("Ouvrir un serveur, un port, un onglet ou une action en tapant son nom").clicked() {
                    self.ports = crate::serial::list_ports();
                    self.palette = Some(palette::Palette::new());
                    ui.close();
                }
                ui.separator();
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
                let all = self.terminals_mut().count();
                let on = self.terminals_mut().filter(|t| t.broadcast).count();
                let mut every = all > 0 && on == all;
                if ui
                    .add_enabled(all > 1, egui::Checkbox::new(&mut every, "📡 Envoi simultané dans tous les terminaux"))
                    .on_hover_text("Ce que vous tapez dans un terminal part dans tous les terminaux ouverts.")
                    .changed()
                {
                    for t in self.terminals_mut() {
                        t.broadcast = every;
                    }
                }
                if ui.button("🔌 Terminal série (derniers réglages)").clicked() {
                    self.open_serial();
                    ui.close();
                }
            }).response);
            bar.push(ui.menu_button("Affichage", |ui| {
                if ui.checkbox(&mut self.config.settings.show_hidden, "Afficher les fichiers cachés").changed() {
                    self.save_config();
                }
                ui.separator();
                ui.checkbox(&mut self.sidebar_open, "Liste de gauche (serveurs, série, tunnels)");
                if ui
                    .checkbox(&mut self.config.settings.sidebar_pinned, "Fixer la liste de gauche")
                    .on_hover_text("Fixée, elle ne se replie pas à l'ouverture d'un onglet")
                    .changed()
                {
                    self.save_config();
                }
                if ui
                    .checkbox(&mut self.config.settings.sidebar_hover, "Liste repliée : l'afficher au survol")
                    .on_hover_text("Survoler le bandeau d'icônes affiche la liste par-dessus le contenu")
                    .changed()
                {
                    self.save_config();
                }
                ui.separator();
                egui::widgets::global_theme_preference_buttons(ui);
            }).response);
            bar.push(ui.menu_button("Aide", |ui| {
                if ui.button("Rechercher les mises à jour…").clicked() {
                    self.updater.check(true);
                    ui.close();
                }
                if ui.button("À propos").clicked() {
                    self.dialog = Some(Dialog::About { config: self.config_path.clone() });
                    ui.close();
                }
            }).response);
            switch_menu_on_hover(ui, &bar);
            self.updater.menu_button(ui);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let go = ui.button("Connexion rapide").clicked();
                // Rétrécit plutôt que de passer sur les menus.
                let width = (ui.available_width() - 8.0).clamp(60.0, 220.0);
                let resp = ui.add(
                    TextEdit::singleline(&mut self.quick)
                        .hint_text("utilisateur@hôte:port")
                        .desired_width(width),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if go || enter {
                    self.quick_connect();
                }
            });
        });
    }

    /// Formulaire d'un serveur, avec les rebonds possibles pour lui.
    fn server_form(&self, profile: ServerProfile, is_new: bool) -> Box<ServerForm> {
        let jumps = self.config.jump_candidates(profile.id).into_iter().map(|s| (s.id, s.display_name())).collect();
        Box::new(ServerForm::new(profile, is_new, jumps))
    }

    fn handle_server_action(&mut self, action: ServerAction) {
        match action {
            ServerAction::Open(id) => self.launch(match self.config.settings.server_double_click {
                crate::config::ServerOpen::Files => Launch::Files(id),
                crate::config::ServerOpen::Terminal => Launch::Terminal(id),
                crate::config::ServerOpen::FilesTerminal => Launch::FilesTerminal(id),
            }),
            ServerAction::Connect(id) => self.launch(Launch::Files(id)),
            ServerAction::FilesTerminal(id) => self.launch(Launch::FilesTerminal(id)),
            ServerAction::ShowIn(id, side) => {
                if let (Some(i), Some(p)) = (self.active, self.config.server(id).cloned()) {
                    if p.files == crate::config::FileProtocol::None {
                        self.set_flash("Ce serveur n'a pas d'explorateur de fichiers (réglé sur « Aucun »).", true);
                    } else {
                        self.tabs[i].set_location(side, Some(p));
                    }
                }
            }
            ServerAction::Edit(id) => {
                if let Some(p) = self.config.server(id).cloned() {
                    self.dialog = Some(Dialog::EditServer(self.server_form(p, false)));
                }
            }
            ServerAction::Duplicate(id) => {
                if let Some(mut p) = self.config.server(id).cloned() {
                    p.id = self.config.next_id();
                    p.name = format!("{} (copie)", p.display_name());
                    self.dialog = Some(Dialog::EditServer(self.server_form(p, true)));
                }
            }
            ServerAction::Delete(id) => {
                if let Some(p) = self.config.server(id) {
                    self.dialog = Some(Dialog::DeleteServer { id, name: p.display_name() });
                }
            }
            ServerAction::New => {
                let mut p = ServerProfile::new(self.config.next_id());
                p.files = self.config.settings.default_files;
                self.dialog = Some(Dialog::EditServer(self.server_form(p, true)));
            }
            ServerAction::Import => self.import_ssh_config(),
            ServerAction::NewTunnel(id) => {
                self.show_tunnels();
                self.tunnel_form(TunnelSpec { server_id: id, ..TunnelSpec::default() }, true);
            }
            ServerAction::InstallKey(id) => self.key_dialog(Some(id)),
            ServerAction::ForgetSecrets(id) => {
                if let Some(p) = self.config.server(id) {
                    let mut ids = vec![SecretId::password(&p.effective_user(), &p.host, p.port)];
                    if let Some(k) = p.key_path.as_ref().filter(|k| !k.as_os_str().is_empty()) {
                        ids.push(SecretId::Passphrase(k.clone()));
                    }
                    self.forget_secrets(ids, Some(format!("Secrets de « {} » retirés du trousseau", p.display_name())));
                }
            }
            ServerAction::Terminal(id) => self.launch(Launch::Terminal(id)),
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
                    // Place restante à côté des onglets : boutons réduits à
                    // leur icône si elle manque.
                    let compact = ui.available_width() < 640.0;
                    let (cancel, clear) =
                        if compact { ("⏹", "🗑") } else { ("⏹ Tout annuler", "🗑 Effacer les terminés") };
                    if ui
                        .add_enabled(active_jobs > 0, egui::Button::new(cancel))
                        .on_hover_text("Annuler tous les transferts")
                        .clicked()
                    {
                        self.tabs[idx].transfers.cancel_all();
                    }
                    if ui.button(clear).on_hover_text("Retirer les transferts terminés de la liste").clicked() {
                        self.tabs[idx].transfers.clear_finished();
                    }
                    let mut policy = self.config.settings.conflict_policy;
                    let width = (ui.available_width() - if compact { 8.0 } else { 150.0 }).clamp(90.0, 170.0);
                    egui::ComboBox::from_id_salt("conflict-policy")
                        .selected_text(policy.label())
                        .width(width)
                        .show_ui(ui, |ui| {
                            for p in ConflictPolicy::ALL {
                                ui.selectable_value(&mut policy, p, p.label());
                            }
                        })
                        .response
                        .on_hover_text("Si le fichier existe déjà à l'arrivée");
                    if !compact {
                        ui.label("Si le fichier existe :");
                    }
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
            ui.weak("Aucun fichier en cours d'édition. Clic droit sur un fichier distant ➡ « Modifier avec l'éditeur local ». Chaque enregistrement dans l'éditeur renvoie le fichier sur le serveur.");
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
                        .on_hover_text(format!("{} : {} ➡ {}", job.direction.noun(), job.src.label, job.dst.label));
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
                        "{} :\n{}\n➡ {} : {}",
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
                            let lanes = if p.lanes > 1 { format!(" · {} à la fois", p.lanes) } else { String::new() };
                            (
                                format!(
                                    "{:.0} % · {} / {} · {}/s · reste {}{lanes} · {}",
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
        enum TabCmd {
            Select(usize),
            Close(usize),
            CloseOthers(usize),
            Duplicate(usize),
            Reconnect(usize),
            SelectConsole(usize),
            CloseConsole(usize),
        }
        let mut cmd = None;
        let mut launch = None;
        egui::ScrollArea::horizontal().id_salt("tabs").auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal(|ui| {
                let home = self.active.is_none() && !self.tunnels_page && self.active_console.is_none();
                let (resp, _) =
                    tab_badge(ui, Id::new("home-badge"), home, None, None, "🏠 Accueil", "Nouvelle session de tout type, sessions récentes", None);
                if resp.clicked() {
                    self.show_home();
                }
                // Même hauteur que les onglets.
                let plus = ui
                    .add(egui::Button::new("➕").min_size(egui::vec2(28.0, 24.0)))
                    .on_hover_text("Nouvelle session : fichiers, terminal SSH ou local, port série, tunnel");
                if plus.clicked() {
                    self.ports = crate::serial::list_ports();
                }
                egui::Popup::menu(&plus).show(|ui| home::new_session_menu(ui, &self.config, &self.ports, &mut launch));
                if self.tunnels_page || self.tunnels.running_count() > 0 || !self.tunnels.prompts.is_empty() {
                    ui.separator();
                    let mut label = "🔀 Tunnels".to_string();
                    let n = self.tunnels.running_count();
                    if n > 0 {
                        label.push_str(&format!(" ({n})"));
                    }
                    if !self.tunnels.prompts.is_empty() {
                        label.push_str(" ❗");
                    }
                    let tip = "Tunnels SSH : redirections de ports et proxy SOCKS";
                    let (resp, _) =
                        tab_badge(ui, Id::new("tunnels-badge"), self.tunnels_page, Some(TAB_TUNNELS), None, &label, tip, None);
                    if resp.clicked() {
                        self.show_tunnels();
                    }
                }
                for (i, t) in self.tabs.iter().enumerate() {
                    let color = match t.overall_state() {
                        ConnState::Connected => Color32::from_rgb(80, 190, 90),
                        ConnState::Connecting => Color32::from_rgb(230, 170, 40),
                        ConnState::Disconnected(_) => Color32::from_rgb(200, 70, 70),
                    };
                    let mut title = format!("📁 {}", t.title());
                    let n = t.transfers.active_count();
                    if n > 0 {
                        title.push_str(&format!(" 🔄{n}"));
                    }
                    if !t.prompts.is_empty() {
                        title.push_str(" ❗");
                    }
                    let id = Id::new(("tab-badge", t.id));
                    let (resp, close) =
                        tab_badge(ui, id, self.active == Some(i), Some(TAB_FILES), Some(color), &title, &t.tooltip(), Some("Fermer l'onglet (ou clic du milieu)"));
                    if close || resp.middle_clicked() {
                        cmd = Some(TabCmd::Close(i));
                    } else if resp.clicked() {
                        cmd = Some(TabCmd::Select(i));
                    }
                    resp.context_menu(|ui| {
                        for (label, c) in [
                            ("🔌 Reconnecter", TabCmd::Reconnect(i)),
                            ("🗐 Dupliquer l'onglet", TabCmd::Duplicate(i)),
                            ("🗙 Fermer", TabCmd::Close(i)),
                            ("Fermer les autres onglets de fichiers", TabCmd::CloseOthers(i)),
                        ] {
                            if ui.button(label).clicked() {
                                cmd = Some(c);
                                ui.close();
                            }
                        }
                    });
                }
                for (i, c) in self.consoles.iter().enumerate() {
                    let tip = match c {
                        Console::Serial(_) => "Fermer (le port est libéré)",
                        Console::Shell(_) => "Fermer (la session est terminée)",
                    };
                    let id = Id::new(("console-badge", i));
                    let (resp, close) =
                        tab_badge(ui, id, self.active_console == Some(i), Some(c.kind_color()), Some(c.status_color()), &c.title(), &c.tooltip(), Some(tip));
                    if close || resp.middle_clicked() {
                        cmd = Some(TabCmd::CloseConsole(i));
                    } else if resp.clicked() {
                        cmd = Some(TabCmd::SelectConsole(i));
                    }
                }
            });
        });
        match cmd {
            Some(TabCmd::Select(i)) => self.show_session(i),
            Some(TabCmd::Close(i)) => self.close_tab(i),
            Some(TabCmd::CloseOthers(i)) => {
                let keep = self.tabs.swap_remove(i);
                self.tabs = vec![keep];
                self.show_session(0);
            }
            Some(TabCmd::Duplicate(i)) => {
                let [l, r] = [Side::Left, Side::Right].map(|s| self.tabs[i].pane(s).remote.as_ref().map(|r| r.profile.clone()));
                self.open_tab(l, r);
            }
            Some(TabCmd::Reconnect(i)) => self.tabs[i].reconnect_all(),
            Some(TabCmd::SelectConsole(i)) => self.show_console(i),
            Some(TabCmd::CloseConsole(i)) => self.close_console(i),
            None => {}
        }
        if let Some(l) = launch {
            self.launch(l);
        }
    }

    /// Ctrl+Tab / Ctrl+Maj+Tab : page suivante / précédente (accueil, tunnels,
    /// onglets de fichiers, puis terminaux et ports série).
    fn cycle_tabs(&mut self, forward: bool) {
        #[derive(PartialEq)]
        enum Page {
            Home,
            Tunnels,
            Tab(usize),
            Console(usize),
        }
        let mut pages = vec![Page::Home];
        if self.tunnels_page || self.tunnels.running_count() > 0 {
            pages.push(Page::Tunnels);
        }
        pages.extend((0..self.tabs.len()).map(Page::Tab));
        pages.extend((0..self.consoles.len()).map(Page::Console));
        let current = match (self.active, self.active_console) {
            (Some(i), _) => Page::Tab(i),
            (None, Some(i)) => Page::Console(i),
            _ if self.tunnels_page => Page::Tunnels,
            _ => Page::Home,
        };
        let at = pages.iter().position(|p| *p == current).unwrap_or(0);
        let n = pages.len();
        let next = if forward { (at + 1) % n } else { (at + n - 1) % n };
        match pages[next] {
            Page::Home => self.show_home(),
            Page::Tunnels => self.show_tunnels(),
            Page::Tab(i) => self.show_session(i),
            Page::Console(i) => self.show_console(i),
        }
    }

    fn console_view(&mut self, ui: &mut Ui, idx: usize) {
        match &mut self.consoles[idx] {
            Console::Serial(t) => {
                let out = t.show(ui);
                let (tab_id, profile, settings) = (t.id, t.profile.clone(), t.settings.clone());
                if let Some(settings) = out.connected {
                    self.config.settings.serial = settings;
                    self.save_config();
                }
                if let Some((msg, err)) = out.flash {
                    self.set_flash(msg, err);
                }
                if out.manage_snippets {
                    self.dialog = Some(Dialog::Snippets(self.config.snippets.clone()));
                }
                if out.save {
                    match profile.and_then(|(id, _)| self.config.serial_profiles.iter_mut().find(|p| p.id == id)) {
                        Some(p) => {
                            p.settings = settings;
                            let msg = format!("Configuration « {} » enregistrée", p.name);
                            self.save_config();
                            self.set_flash(msg, false);
                        }
                        None => {
                            let p = SerialProfile { id: 0, name: String::new(), group: String::new(), settings };
                            self.dialog = Some(Dialog::Serial(Box::new(SerialForm::new(p, true, Some(tab_id)))));
                        }
                    }
                }
            }
            Console::Shell(g) => {
                let out = g.show(ui, &mut self.next_tab_id);
                for (source, bytes) in &out.broadcast {
                    self.broadcast_input(*source, bytes);
                }
                if out.manage_snippets {
                    self.dialog = Some(Dialog::Snippets(self.config.snippets.clone()));
                }
                if let Some((msg, err)) = out.flash {
                    self.set_flash(msg, err);
                }
                if let Some(p) = out.open_files {
                    self.open_session(p);
                }
            }
        }
    }

    fn session_view(&mut self, ui: &mut Ui, idx: usize) {
        // Barre de l'onglet : disposition, inverser les volets, terminal, volet local.
        let mut error = None;
        let mut save_layout = None;
        let notify = self.notify.clone();
        let default_layout = self.config.settings.layout();
        ui.horizontal(|ui| {
            let tab = &mut self.tabs[idx];
            ui.menu_button("☰ Disposition", |ui| {
                ui.label(
                    egui::RichText::new(
                        "Glissez la poignée ☰ d'une fenêtre sur le bord d'une autre pour l'y accoler, au centre pour les échanger.",
                    )
                    .weak(),
                );
                ui.separator();
                if ui
                    .button("💾 Enregistrer comme disposition par défaut")
                    .on_hover_text("Les nouveaux onglets de fichiers reprendront cette disposition")
                    .clicked()
                {
                    save_layout = Some(tab.layout.clone());
                    ui.close();
                }
                if ui.button("↺ Revenir à la disposition par défaut").clicked() {
                    tab.layout = default_layout.clone();
                    ui.close();
                }
                if ui.button("Disposition d'origine").on_hover_text("Explorateurs côte à côte, terminal à droite").clicked() {
                    tab.layout = layout::builtin(false);
                    ui.close();
                }
            });
            if ui.button("↔ Inverser").on_hover_text("Échange le contenu des deux explorateurs").clicked() {
                tab.swap_panes();
            }
            let comparing = tab.compare.is_some();
            if style::toggle(ui, comparing, "⚖ Comparer")
                .on_hover_text("Compare les dossiers des deux volets (sous-dossiers compris) et copie les différences")
                .clicked()
            {
                if comparing {
                    tab.compare = None;
                } else {
                    match compare::CompareView::start(tab, notify.clone()) {
                        Ok(v) => tab.compare = Some(v),
                        Err(e) => error = Some(e),
                    }
                }
            }
            let label = if tab.term.as_ref().is_some_and(|t| t.is_running()) { "🖥 Terminal •" } else { "🖥 Terminal" };
            let resp = style::toggle(ui, tab.term_visible, label)
                .on_hover_text("Terminal sur le serveur du volet actif, à côté des fichiers (le mot de passe n'est pas redemandé)");
            if resp.clicked() {
                error = tab.toggle_terminal().err();
            }
            if tab.can_hide_local() {
                let tip = if tab.hide_local {
                    "Afficher le volet de cet ordinateur"
                } else {
                    "Masquer le volet de cet ordinateur : plus de place pour le terminal et les fichiers du serveur"
                };
                if style::toggle(ui, !tab.hide_local, "💻 Volet local").on_hover_text(tip).clicked() {
                    tab.hide_local = !tab.hide_local;
                }
            }
        });
        if let Some(e) = error {
            self.set_flash(e, true);
        }
        if let Some(l) = save_layout {
            self.config.settings.default_layout = Some(l);
            self.save_config();
            self.set_flash("Disposition enregistrée : les nouveaux onglets de fichiers la reprendront", false);
        }
        self.compare_window(ui.ctx(), idx);

        self.layout_area(ui, idx);
    }

    /// Fenêtre de comparaison des dossiers de l'onglet, et ses actions.
    fn compare_window(&mut self, ctx: &egui::Context, idx: usize) {
        let tab = &mut self.tabs[idx];
        let id = Id::new(("compare-window", tab.id));
        let Some(view) = tab.compare.as_mut() else { return };
        let action = view.show(ctx, id);
        let roots = view.roots().clone();
        let unchanged = tab.compare.as_ref().is_some_and(|v| v.still_matches(tab));
        match action {
            None => {}
            Some(compare::CompareAction::Close) => tab.compare = None,
            Some(compare::CompareAction::Rerun) => match compare::CompareView::start(tab, self.notify.clone()) {
                Ok(v) => tab.compare = Some(v),
                Err(e) => self.set_flash(e, true),
            },
            Some(compare::CompareAction::Sync { .. }) if !unchanged => {
                self.set_flash("Les volets ont changé depuis la comparaison : recomparez avant de copier.", true);
            }
            Some(compare::CompareAction::Sync { to_right, to_left }) => {
                let mut total = 0;
                for (from, rels) in [(Side::Left, &to_right), (Side::Right, &to_left)] {
                    if rels.is_empty() {
                        continue;
                    }
                    match compare::enqueue(tab, &roots, from, rels) {
                        Ok(n) => {
                            total += n;
                            if let Some(v) = tab.compare.as_mut() {
                                v.mark_queued(rels);
                            }
                        }
                        Err(e) => {
                            self.set_flash(e, true);
                            return;
                        }
                    }
                }
                self.bottom = BottomTab::Transfers;
                self.set_flash(format!("{total} élément(s) mis en file de transfert"), false);
            }
        }
    }

    /// Fenêtres de l'onglet (explorateurs, terminal) placées selon sa
    /// disposition ; chacune a une poignée ☰ pour la déplacer.
    fn layout_area(&mut self, ui: &mut Ui, idx: usize) {
        use layout::Item;
        let ctx = ui.ctx().clone();
        let tab = &mut self.tabs[idx];
        let hidden = tab.hidden_side();
        if let Some(h) = hidden
            && tab.active_side == h
        {
            tab.active_side = h.other();
        }
        let term_shown = tab.term_visible && tab.term.is_some();
        let visible = move |it: Item| match it {
            Item::Terminal => term_shown,
            Item::Left => hidden != Some(Side::Left),
            Item::Right => hidden != Some(Side::Right),
        };
        let mut tree = tab.layout.clone();
        let mut leaves = Vec::new();
        layout::place(ui, &mut tree, Id::new(("layout", tab.id)), &visible, &mut leaves);
        // Proportions changées en glissant les séparations.
        tab.layout = tree;
        let rects: Vec<(Item, egui::Rect)> = leaves.iter().map(|(i, u)| (*i, u.max_rect())).collect();
        let handles = rects.len() > 1;
        let rect_of = |it: Item| rects.iter().find(|(i, _)| *i == it).map(|r| r.1);
        let arrow = |from: Item, to: Item, default: &'static str| match (rect_of(from), rect_of(to)) {
            (Some(a), Some(b)) => layout::arrow_between(a, b),
            _ => default,
        };
        let arrows = [arrow(Item::Left, Item::Right, "➡"), arrow(Item::Right, Item::Left, "⬅")];
        // Fenêtre déplacée : traitée avant que les volets ne voient le relâchement.
        self.layout_drop(&ctx, idx, &rects);

        let mut outs: Vec<(Side, PaneOutput)> = Vec::new();
        for (item, mut leaf) in leaves {
            match item {
                Item::Left | Item::Right => {
                    let side = if item == Item::Left { Side::Left } else { Side::Right };
                    let show_hidden = self.config.settings.show_hidden;
                    let keys_ok = self.keyboard_free && self.dialog.is_none() && self.tabs[idx].prompts.is_empty();
                    let opts = PaneLeaf { side, arrow: arrows[side.idx()], handle: handles, show_hidden, keys_ok };
                    let out = pane_column(
                        &mut leaf,
                        &mut self.tabs[idx],
                        &opts,
                        &self.config.servers,
                        &self.config.settings.local_bookmarks,
                    );
                    outs.push((side, out));
                }
                Item::Terminal => self.terminal_panel(&mut leaf, idx, handles),
            }
        }

        let tab = &mut self.tabs[idx];
        // La fenêtre qui reçoit un clic devient active (raccourcis clavier).
        if ui.input(|i| i.pointer.any_pressed())
            && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
            && let Some((item, _)) = rects.iter().find(|(_, r)| r.contains(pos))
        {
            match item {
                Item::Left => tab.active_side = Side::Left,
                Item::Right => tab.active_side = Side::Right,
                Item::Terminal => {}
            }
        }
        tab.leaf_rects = rects.clone();

        for (side, o) in outs {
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

    /// Fenêtre en cours de déplacement (poignée ☰) : aperçu de sa nouvelle
    /// place, et déplacement au relâchement. Échap annule.
    fn layout_drop(&mut self, ctx: &egui::Context, idx: usize, rects: &[(layout::Item, egui::Rect)]) {
        let Some(drag) = DragAndDrop::payload::<layout::LayoutDrag>(ctx) else { return };
        let tab = &mut self.tabs[idx];
        if drag.tab != tab.id {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            DragAndDrop::clear_payload(ctx);
            return;
        }
        let Some(pos) = ctx.pointer_latest_pos() else { return };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::new("layout-drop")));
        let color = ctx.global_style().visuals.selection.bg_fill;
        if let Some((_, r)) = rects.iter().find(|(i, _)| *i == drag.item) {
            painter.rect_stroke(r.shrink(2.0), 4.0, egui::Stroke::new(2.0, color), egui::StrokeKind::Inside);
        }
        let target = rects.iter().find(|(i, r)| *i != drag.item && r.contains(pos)).copied();
        if let Some((item, rect)) = target {
            let dock = layout::dock_at(rect, pos);
            painter.rect_filled(layout::dock_preview(rect, dock), 4.0, color.gamma_multiply(0.45));
            if ctx.input(|i| i.pointer.any_released()) {
                tab.layout = tab.layout.moved(drag.item, item, dock);
                DragAndDrop::clear_payload(ctx);
            }
        }
    }

    /// Terminal à côté des explorateurs (place choisie par la disposition).
    fn terminal_panel(&mut self, ui: &mut Ui, idx: usize, handle: bool) {
        let tab = &mut self.tabs[idx];
        let position = if tab.layout.terminal_below() { TermPosition::Bottom } else { TermPosition::Right };
        let targets = tab.terminal_targets();
        let cd_dir = tab.terminal_dir();
        let current = tab.term_end;
        let tab_id = tab.id;
        let Some(term) = tab.term.as_mut() else { return };
        let opts = term_tab::EmbedOpts {
            targets: &targets,
            current,
            cd_dir,
            position,
            split: None,
            handle: handle.then_some(tab_id),
        };
        let source = term.id;
        let out = term.show(ui, Some(opts));
        if out.restarted {
            tab.terminal_restarted();
        }
        self.broadcast_input(source, &out.broadcast);
        if out.manage_snippets {
            self.dialog = Some(Dialog::Snippets(self.config.snippets.clone()));
        }
        if let Some((msg, err)) = out.flash {
            self.set_flash(msg, err);
        }
        for action in out.embed {
            let tab = &mut self.tabs[idx];
            match action {
                term_tab::EmbedAction::Retarget(t) => {
                    if let Err(e) = tab.open_terminal(Some(t)) {
                        self.set_flash(e, true);
                    }
                }
                term_tab::EmbedAction::Close => tab.close_terminal(),
                term_tab::EmbedAction::TogglePosition => {
                    tab.layout = tab.layout.terminal_to_edge(position == TermPosition::Right);
                }
            }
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
                PaneAction::AddBookmark(p) => self.set_bookmark(idx, side, p, true),
                PaneAction::RemoveBookmark(p) => self.set_bookmark(idx, side, p, false),
            }
        }
    }

    /// Ajoute ou retire un dossier favori de ce qu'affiche le volet (cet
    /// ordinateur ou le serveur enregistré).
    fn set_bookmark(&mut self, idx: usize, side: Side, path: PathBuf, add: bool) {
        let dir = path.to_string_lossy().into_owned();
        let server = self.tabs[idx].pane(side).remote.as_ref().map(|r| r.profile.id);
        let list = match server {
            None => &mut self.config.settings.local_bookmarks,
            Some(id) => match self.config.servers.iter_mut().find(|p| p.id == id && id != 0) {
                Some(p) => &mut p.bookmarks,
                None => return,
            },
        };
        list.retain(|b| *b != dir);
        if add {
            list.push(dir.clone());
            list.sort_by(|a, b| fsentry::natural_cmp(a, b));
        }
        self.save_config();
        self.set_flash(if add { format!("Ajouté aux favoris : {dir}") } else { format!("Retiré des favoris : {dir}") }, false);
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
            DialogResult::SaveServer { mut profile, connect } => {
                match self.config.servers.iter_mut().find(|s| s.id == profile.id) {
                    Some(s) => {
                        // Le formulaire ne modifie pas les favoris : ceux en vigueur restent.
                        profile.bookmarks = s.bookmarks.clone();
                        *s = profile.clone();
                    }
                    None => self.config.servers.push(profile.clone()),
                }
                self.selected_server = Some(profile.id);
                self.save_config();
                // Profil relu : rebond résolu par l'enregistrement.
                if connect && let Some(p) = self.config.server(profile.id).cloned() {
                    self.open_session(p);
                }
            }
            DialogResult::SavePreferences(new) => {
                // Seuls les réglages du formulaire sont recopiés (les autres ont pu
                // changer pendant qu'il était ouvert).
                let c = &mut self.config.settings;
                c.ui_theme = new.ui_theme;
                c.ui_zoom = new.ui_zoom;
                c.sidebar_pinned = new.sidebar_pinned;
                c.sidebar_hover = new.sidebar_hover;
                c.server_double_click = new.server_double_click;
                c.terminal_theme = new.terminal_theme;
                c.terminal_font_size = new.terminal_font_size;
                c.scrollback = new.scrollback;
                c.copy_on_select = new.copy_on_select;
                c.remote_monitor = new.remote_monitor;
                c.show_hidden = new.show_hidden;
                c.conflict_policy = new.conflict_policy;
                c.parallel_transfers = new.parallel_transfers;
                c.default_files = new.default_files;
                c.editor = new.editor.clone();
                c.logs_dir = new.logs_dir.clone();
                c.connect_timeout_secs = new.connect_timeout_secs;
                c.keepalive_secs = new.keepalive_secs;
                c.restore_tabs = new.restore_tabs;
                c.check_updates = new.check_updates;
                c.follow_ssh_config = new.follow_ssh_config;
                self.apply_settings(ctx);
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
            DialogResult::SaveSerial { mut profile, open, tab } => {
                if profile.id == 0 {
                    profile.id = self.config.next_serial_id();
                }
                match self.config.serial_profiles.iter_mut().find(|p| p.id == profile.id) {
                    Some(p) => *p = profile.clone(),
                    None => self.config.serial_profiles.push(profile.clone()),
                }
                // Les onglets de cette configuration (ou celui qui l'a créée) suivent son nom.
                for c in &mut self.consoles {
                    if let Console::Serial(t) = c
                        && (Some(t.id) == tab || t.profile.as_ref().is_some_and(|(id, _)| *id == profile.id))
                    {
                        t.profile = Some((profile.id, profile.name.clone()));
                    }
                }
                self.selected_serial = Some(profile.id);
                self.side_tab = SideTab::Serial;
                self.save_config();
                self.set_flash(format!("Configuration « {} » enregistrée", profile.name), false);
                if open {
                    self.launch(Launch::Serial(profile.id));
                }
            }
            DialogResult::Portable { import: false, path, parts } => match crate::portable::export(&self.config, parts, &path) {
                Ok(b) => self.set_flash(format!("Exporté dans {} : {}", path.display(), b.summary()), false),
                Err(e) => self.set_flash(format!("{e:#}"), true),
            },
            DialogResult::Portable { import: true, path, parts } => match crate::portable::read(&path) {
                Ok(bundle) => {
                    let report = crate::portable::merge(&mut self.config, bundle, parts);
                    self.save_config();
                    snippets::set(ctx, &self.config.snippets);
                    let error = !report.missing_keys.is_empty();
                    self.set_flash(report.message(), error);
                }
                Err(e) => self.set_flash(format!("{e:#}"), true),
            },
            DialogResult::Key { server, key } => {
                let server = server
                    .and_then(|id| self.config.server(id).cloned())
                    .map(|p| (p.id, p.display_name(), keys::connect_params(p, &self.config.settings)));
                self.key_job = Some(keys::KeyJob::start(key, server, self.notify.clone()));
            }
            DialogResult::DeleteSerial(id) => {
                self.config.serial_profiles.retain(|p| p.id != id);
                for c in &mut self.consoles {
                    if let Console::Serial(t) = c
                        && t.profile.as_ref().is_some_and(|(pid, _)| *pid == id)
                    {
                        t.profile = None;
                    }
                }
                self.save_config();
            }
            DialogResult::SaveSnippets(list) => {
                self.config.snippets = list;
                snippets::set(ctx, &self.config.snippets);
                self.save_config();
                self.set_flash("Commandes enregistrées", false);
            }
            DialogResult::Quit => {
                self.quit_confirmed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            DialogResult::DeleteServer(id) => {
                // Son mot de passe mémorisé part avec lui, sauf s'il sert à un autre serveur.
                if let Some(p) = self.config.server(id) {
                    let secret = SecretId::password(&p.effective_user(), &p.host, p.port);
                    let shared = self.config.servers.iter().any(|o| {
                        o.id != id && SecretId::password(&o.effective_user(), &o.host, o.port) == secret
                    });
                    if !shared {
                        self.forget_secrets(vec![secret], None);
                    }
                }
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
        // Un terminal de l'onglet (même non actif) attend une réponse.
        if let Some(idx) = self.active_console
            && let Some(Console::Shell(g)) = self.consoles.get_mut(idx)
            && let Some(t) = g.terms.iter_mut().find(|t| !t.prompts.is_empty())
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
        if let Some(job) = self.key_job.as_mut()
            && let Some(front) = job.prompts.front()
        {
            let kind = front.kind.clone();
            let title = match &job.server {
                Some((_, name)) => format!("Installation de la clé — {name}"),
                None => "Clé SSH".to_string(),
            };
            if let Some(reply) =
                dialogs::prompt_modal(ctx, Id::new("oxyterm-key-prompt"), &title, &kind, &mut job.prompt_inputs, &mut job.prompt_fresh)
            {
                if let Some(req) = job.prompts.pop_front() {
                    req.answer(reply);
                }
                job.prompt_inputs.clear();
                job.prompt_fresh = true;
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
            Some(Direction::Upload) => "➡ envoyer",
            Some(Direction::Download) => "➡ télécharger",
            Some(Direction::Relay) => "➡ copier vers l'autre serveur",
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

    /// Fenêtre des mises à jour ; « Redémarrer » ferme le programme, qui
    /// lance la nouvelle version en quittant (voir `on_exit`).
    fn update_window(&mut self, ctx: &egui::Context) {
        let relaunch = match self.updater.window(ctx) {
            None => return,
            Some(update::UpdateAction::Skip(version)) => {
                self.set_flash(format!("Oxyterm {version} ne sera plus signalé"), false);
                self.config.settings.skipped_version = version;
                self.save_config();
                return;
            }
            Some(update::UpdateAction::Restart(r)) => r,
        };
        let active: usize = self.tabs.iter().map(|t| t.transfers.active_count()).sum();
        if active > 0 {
            self.set_flash(format!("{active} transfert(s) en cours : attendez leur fin ou annulez-les avant de redémarrer."), true);
            return;
        }
        self.relaunch = Some(relaunch);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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
        flashes.extend(self.secret_results.1.try_iter());
        self.poll_key_job();
        self.follow_ssh_config();
        // Zoom des terminaux au clavier : enregistré.
        // Réglages changés hors des préférences (zoom au clavier, 📊, menu
        // Affichage) : enregistrés.
        let prefs = TermPrefs::get(ctx);
        // Thème et taille : seulement s'ils ont changé depuis l'image précédente
        // (une taille réglée dans les préférences ne s'applique qu'à l'image
        // suivante : la comparer au réglage la déferait).
        let theme_pref = ctx.options(|o| o.theme_preference);
        let zoom = ctx.zoom_factor();
        let theme_changed = theme_pref != self.seen_theme;
        let zoom_changed = (zoom - self.seen_zoom).abs() > 0.001;
        self.seen_theme = theme_pref;
        self.seen_zoom = zoom;
        let s = &self.config.settings;
        if prefs.font_size != s.terminal_font_size || prefs.monitor != s.remote_monitor || theme_changed || zoom_changed {
            let s = &mut self.config.settings;
            s.terminal_font_size = prefs.font_size;
            s.remote_monitor = prefs.monitor;
            if theme_changed {
                s.ui_theme = match theme_pref {
                    egui::ThemePreference::System => crate::config::UiTheme::System,
                    egui::ThemePreference::Dark => crate::config::UiTheme::Dark,
                    egui::ThemePreference::Light => crate::config::UiTheme::Light,
                };
            }
            if zoom_changed {
                s.ui_zoom = zoom;
            }
            self.save_config();
        }
        // Pas de vérification automatique pendant une capture d'écran de débogage.
        let auto_update = self.config.settings.check_updates && self.debug.screenshot.is_none();
        flashes.extend(self.updater.poll(auto_update, &self.config.settings.skipped_version));
        for (msg, err) in flashes {
            self.set_flash(msg, err);
        }
        // Port série débranché : son retour est guetté chaque seconde.
        if self.consoles.iter().any(|c| matches!(c, Console::Serial(t) if t.waiting_reconnect())) {
            ctx.request_repaint_after(Duration::from_secs(1));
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
        // Consommés avant le dessin : un terminal ne les reçoit pas.
        if self.dialog.is_none() {
            let (back, next, palette) = ctx.input_mut(|i| {
                let back = i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::Tab);
                let next = i.consume_key(egui::Modifiers::CTRL, egui::Key::Tab);
                (back, next, i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::P))
            });
            if back || next {
                self.cycle_tabs(next);
            }
            if palette {
                self.palette = match self.palette {
                    Some(_) => None,
                    None => {
                        self.ports = crate::serial::list_ports();
                        Some(palette::Palette::new())
                    }
                };
            }
        }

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
                    let groups = || {
                        self.consoles.iter().filter_map(|c| match c {
                            Console::Shell(g) => Some(g),
                            Console::Serial(_) => None,
                        })
                    };
                    let shells: usize = groups().map(|g| g.terms.iter().filter(|t| t.is_running()).count()).sum();
                    if shells > 0 {
                        text.push_str(&format!(" · {shells} terminal(aux)"));
                    }
                    let broadcast = groups().map(|g| g.terms.iter().filter(|t| t.broadcast).count()).sum::<usize>()
                        + self.tabs.iter().filter(|t| t.term.as_ref().is_some_and(|t| t.broadcast)).count();
                    if broadcast > 1 {
                        text.push_str(&format!(" · 📡 envoi simultané dans {broadcast} terminaux"));
                    }
                    ui.weak(text);
                }
            });
        });

        // Liste de gauche, ou bandeau d'icônes quand elle est repliée.
        let collapsed = egui::Panel::left("servers-collapsed").resizable(true).exact_size(SIDEBAR_STRIP);
        let expanded = egui::Panel::left("servers").resizable(true).default_size(300.0).size_range(200.0..=500.0);
        let was = self.sidebar_open;
        let mut open = was;
        let mut strip = None;
        egui::Panel::show_switched(ui, &mut open, collapsed, expanded, |ui, expanded| {
            if expanded {
                self.side_panel(ui);
            } else {
                strip = Some(ui.max_rect());
                self.sidebar_strip(ui);
            }
        });
        // Repliée ou dépliée en tirant son bord. (Comparé à l'état d'avant :
        // un clic sur « « » ou « » », ou un onglet ouvert depuis la liste, a
        // pu le changer pendant le dessin et ne doit pas être annulé.)
        if open != was {
            self.sidebar_open = open;
        }
        // Repliée : affichée au survol de son bandeau (si l'option est active),
        // bandeau pris avec sa marge.
        let strip = strip.map(|r| {
            egui::containers::panel::PanelState::load(&ctx, Id::new("servers-collapsed")).map_or(r, |s| s.outer_rect)
        });
        match strip {
            Some(strip) if !self.sidebar_open && self.config.settings.sidebar_hover => self.sidebar_peek(&ctx, strip),
            _ => self.close_peek(),
        }

        // Transferts et journal : pour un onglet de fichiers ou la page des tunnels.
        if self.active_console.is_none() && (self.active.is_some() || self.tunnels_page) {
            egui::Panel::bottom("transfers")
                .resizable(true)
                .default_size(170.0)
                .size_range(80.0..=600.0)
                .show(ui, |ui| self.bottom_panel(ui));
        }

        egui::CentralPanel::default().show(ui, |ui| {
            // Rangée en haut : les badges (24 points) ne sont pas centrés sur la
            // ligne de 18 points de leur `horizontal`, ce qui les décalerait.
            header_row(ui, Layout::left_to_right(Align::Min), |ui| self.tab_bar(ui));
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

        self.palette_window(&ctx);
        self.prompts(&ctx);
        self.dialogs(&ctx);
        self.update_window(&ctx);
        self.drag_overlay(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.config.open_tabs = if self.config.settings.restore_tabs { self.snapshot_tabs() } else { Vec::new() };
        if !self.config_locked
            && let Err(e) = self.config.save(&self.config_path)
        {
            eprintln!("oxyterm : enregistrement des onglets ouverts impossible : {e:#}");
        }
        if let Some(r) = self.relaunch.take()
            && let Err(e) = r.spawn()
        {
            eprintln!("oxyterm : redémarrage impossible : {e}");
        }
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

/// Onglet en forme de badge : pastille d'état, titre et croix de fermeture
/// ensemble. Renvoie la réponse du titre (clic, clic du milieu, menu) et si
/// la croix a été cliquée.
/// Largeur d'un badge d'onglet sans croix ni pastille (voir `tab_badge`).
fn badge_width(ui: &Ui, title: &str) -> f32 {
    let text = egui::WidgetText::from(title).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body);
    text.size().x + 2.0 * BADGE_MARGIN_X
}

/// Marge horizontale d'un badge d'onglet.
const BADGE_MARGIN_X: f32 = 8.0;

/// Onglet de la barre : `kind` est la couleur de son type (fond plein s'il est
/// affiché, teinte pâle sinon), `color` celle de la pastille d'état.
#[allow(clippy::too_many_arguments)]
fn tab_badge(
    ui: &mut Ui,
    id: Id,
    selected: bool,
    kind: Option<Color32>,
    color: Option<Color32>,
    title: &str,
    tip: &str,
    close_tip: Option<&str>,
) -> (egui::Response, bool) {
    // Survol : d'après la place du badge à l'image précédente.
    let prev: Option<egui::Rect> = ui.ctx().data(|d| d.get_temp(id));
    let hovered = prev.is_some_and(|r| ui.rect_contains_pointer(r));
    let v = ui.visuals();
    let base = if hovered { v.widgets.hovered.weak_bg_fill } else { v.widgets.inactive.weak_bg_fill };
    let (fill, text) = match kind {
        Some(k) if selected => (k, Color32::WHITE),
        Some(k) => (mix(base, k, if hovered { 0.35 } else { 0.21 }), v.text_color()),
        None if selected => (v.selection.bg_fill, v.selection.stroke.color),
        None => (base, v.text_color()),
    };
    let mut close = false;
    let mut title_resp = None;
    let frame = egui::Frame::new()
        .fill(fill)
        .corner_radius(6)
        .inner_margin(egui::Margin {
            left: BADGE_MARGIN_X as i8,
            right: if close_tip.is_some() { 3 } else { BADGE_MARGIN_X as i8 },
            top: 3,
            bottom: 3,
        })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // Même hauteur avec ou sans croix.
                ui.set_min_height(18.0);
                if let Some(color) = color {
                    status_dot(ui, color);
                }
                title_resp =
                    Some(ui.add(egui::Label::new(RichText::new(title).color(text)).selectable(false).sense(egui::Sense::click())));
                if let Some(close_tip) = close_tip {
                    let x = ui
                        .add(egui::Button::new(RichText::new("🗙").size(12.0).color(text)).frame(false).min_size(egui::vec2(18.0, 18.0)))
                        .on_hover_text(close_tip);
                    close = x.clicked();
                }
            });
        });
    ui.ctx().data_mut(|d| d.insert_temp(id, frame.response.rect));
    let resp = title_resp.expect("titre de l'onglet").on_hover_text(tip);
    (resp, close)
}

/// Mélange de deux couleurs (`t` = part de `b`).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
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

/// Hauteur de la barre des onglets et de la rangée du haut de la liste de
/// gauche : leurs boutons et leurs traits de séparation sont alignés.
const HEADER_H: f32 = 24.0;

/// Rangée du haut (onglets, ou onglets de la liste de gauche), de hauteur fixe.
fn header_row<R>(ui: &mut Ui, layout: Layout, add: impl FnOnce(&mut Ui) -> R) -> R {
    let size = egui::vec2(ui.available_width(), HEADER_H);
    ui.allocate_ui_with_layout(size, layout, |ui| {
        ui.set_min_size(size);
        add(ui)
    })
    .inner
}

/// Marge à ajouter en haut d'un panneau latéral pour que son contenu commence
/// à la hauteur de celui de la zone centrale (egui : 2 points contre 8).
fn side_top_pad(ui: &Ui) -> f32 {
    let central = egui::Frame::central_panel(ui.style()).inner_margin.top;
    let side = egui::Frame::side_top_panel(ui.style()).inner_margin.top;
    f32::from(central - side).max(0.0)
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
/// Réglages d'affichage d'un explorateur dans la disposition.
struct PaneLeaf {
    side: Side,
    /// Flèche vers l'autre explorateur.
    arrow: &'static str,
    /// Poignée ☰ (plusieurs fenêtres affichées).
    handle: bool,
    show_hidden: bool,
    keys_ok: bool,
}

fn pane_column(
    ui: &mut Ui,
    tab: &mut SessionTab,
    leaf: &PaneLeaf,
    servers: &[ServerProfile],
    local_bookmarks: &[String],
) -> PaneOutput {
    let PaneLeaf { side, arrow, handle, show_hidden, keys_ok } = *leaf;
    let (verb, mut tip, can_transfer) = tab.transfer_ui(side);
    if tab.hidden_side() == Some(side.other()) {
        let dest = tab.pane(side.other()).view.path.display().to_string();
        tip.push_str(&format!("\nDestination (volet local masqué) : {dest}"));
    }
    let active = tab.active_side == side && keys_ok;
    let tab_id = tab.id;
    let slot = tab.pane_mut(side);
    let enabled = slot.is_ready();
    let bookmarks = match &slot.remote {
        None => Some(local_bookmarks),
        Some(r) => servers.iter().find(|p| p.id == r.profile.id && p.id != 0).map(|p| p.bookmarks.as_slice()),
    };
    let remote = slot.remote.as_ref();
    let waiting = remote.filter(|r| r.state == ConnState::Connecting).map(|r| r.status.as_str());
    let opts =
        PaneOpts { tab: tab_id, enabled, can_transfer, verb, transfer_tip: &tip, show_hidden, active, bookmarks, arrow, waiting };
    let mut out = PaneOutput::default();
    let (location, reconnect) = (&mut out.location, &mut out.reconnect);
    out.actions = pane::show_pane(ui, &mut slot.view, &opts, |ui| {
        if handle {
            let item = if side == Side::Left { layout::Item::Left } else { layout::Item::Right };
            layout::handle(ui, layout::LayoutDrag { tab: tab_id, item });
        }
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
    // Serveurs sans explorateur de fichiers : pas proposés dans un volet.
    let mut sorted: Vec<&ServerProfile> = servers.iter().filter(|s| s.files != crate::config::FileProtocol::None).collect();
    sorted.sort_by(|a, b| {
        a.group.cmp(&b.group).then_with(|| fsentry::natural_cmp(&a.display_name(), &b.display_name()))
    });
    let shown = remote.map(|r| r.profile.id);
    let disconnected = remote.is_some_and(|r| matches!(r.state, ConnState::Disconnected(_)));
    // Moins large dans un volet étroit : place gardée pour le bouton de
    // transfert et, si besoin, l'état « Déconnecté » (abrégé en ⚠).
    let compact = ui.available_width() < 380.0;
    let reserve = match (compact, disconnected) {
        (false, false) => 150.0,
        (false, true) => 270.0,
        (true, false) => 80.0,
        (true, true) => 140.0,
    };
    let width = (ui.available_width() - reserve).clamp(90.0, 220.0);
    egui::ComboBox::from_id_salt(("location", tab_id, side == Side::Left))
        .selected_text(RichText::new(current).strong())
        .width(width)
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
            // Attente montrée par le volet lui-même (roue et message).
            ConnState::Connecting => {}
            // Le détail de l'erreur est affiché dans le volet.
            ConnState::Disconnected(_) => {
                let text = if compact { "⚠" } else { "Déconnecté" };
                ui.colored_label(ui.visuals().error_fg_color, text).on_hover_text("Déconnecté");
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
            .with_min_inner_size([800.0, 500.0])
            .with_icon(Arc::new(
                eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon.png")).unwrap_or_default(),
            )),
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

    /// Caractères des chaînes d'un fichier source (commentaires exclus).
    fn string_chars(src: &str) -> Vec<char> {
        let mut out = Vec::new();
        let mut chars = src.chars().peekable();
        let (mut in_str, mut escaped) = (false, false);
        while let Some(c) = chars.next() {
            if in_str {
                match c {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => in_str = false,
                    _ => out.push(c),
                }
            } else if c == '"' {
                in_str = true;
            } else if c == '\'' && chars.peek() == Some(&'"') {
                chars.next(); // '"'
            } else if c == '/' && chars.peek() == Some(&'/') {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
        }
        out
    }

    /// Chaque symbole affiché existe dans les polices d'egui (sinon un
    /// rectangle vide s'affiche à sa place).
    #[test]
    fn every_symbol_has_a_glyph() {
        // (`Fonts::has_glyph` se trompe pour les symboles de la police qui
        // fournit aussi le glyphe de remplacement : lecture directe des polices.)
        let defs = egui::FontDefinitions::default();
        let faces: Vec<ttf_parser::Face> = defs.families[&egui::FontFamily::Proportional]
            .iter()
            .map(|name| &defs.font_data[name])
            .map(|d| ttf_parser::Face::parse(&d.font, d.index).expect("police"))
            .collect();
        let sources = [
            include_str!("mod.rs"),
            include_str!("compare.rs"),
            include_str!("dialogs.rs"),
            include_str!("home.rs"),
            include_str!("keys.rs"),
            include_str!("palette.rs"),
            include_str!("layout.rs"),
            include_str!("pane.rs"),
            include_str!("plot.rs"),
            include_str!("serial_tab.rs"),
            include_str!("sidebar.rs"),
            include_str!("split.rs"),
            include_str!("tab.rs"),
            include_str!("term_group.rs"),
            include_str!("term_tab.rs"),
            include_str!("terminal.rs"),
            include_str!("tunnels.rs"),
            include_str!("update.rs"),
            // Textes venus du reste du programme (états, erreurs, résumés).
            include_str!("../compare.rs"),
            include_str!("../keys.rs"),
            include_str!("../monitor.rs"),
            include_str!("../portable.rs"),
            include_str!("../textlog.rs"),
            include_str!("../config.rs"),
            include_str!("../edit.rs"),
            include_str!("../fsentry.rs"),
            include_str!("../knownhosts.rs"),
            include_str!("../prompt.rs"),
            include_str!("../secrets.rs"),
            include_str!("../serial.rs"),
            include_str!("../session.rs"),
            include_str!("../shell.rs"),
            include_str!("../ssh.rs"),
            include_str!("../sys.rs"),
            include_str!("../transfer.rs"),
            include_str!("../tunnel.rs"),
            include_str!("../update.rs"),
        ];
        let mut missing = std::collections::BTreeSet::new();
        for src in sources {
            for c in string_chars(src) {
                if c > '\u{ff}' && !faces.iter().any(|f| f.glyph_index(c).is_some()) {
                    missing.insert(c);
                }
            }
        }
        assert!(missing.is_empty(), "symboles sans glyphe : {missing:?}");
    }

    /// La vraie application, pilotée image par image : la liste de gauche se
    /// replie au clic sur « « », se rouvre par « » », se replie toute seule à
    /// l'ouverture d'un onglet, et reste ouverte une fois fixée. La largeur
    /// réellement affichée est vérifiée, pas seulement l'état.
    #[test]
    fn sidebar_collapses_on_click_and_on_new_tab() {
        use eframe::App;
        /// Dossier du test, supprimé même si le test échoue.
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("oxyterm-sidebar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDir(dir.clone());
        let config = dir.join("config.toml");
        // Configuration jetable (jamais celle de l'utilisateur), sans recherche de mise à jour.
        // Serveur injoignable (port 1 : refus immédiat, aucune clé d'hôte lue ni écrite).
        let text = format!(
            "[settings]\ncheck_updates = false\nrestore_tabs = false\nknown_hosts = \"{}\"\n\n\
             [[server]]\nid = 1\nname = \"injoignable\"\nhost = \"127.0.0.1\"\nport = 1\n",
            // Barres obliques : sous Windows, « \ » serait une séquence
            // d'échappement dans une chaîne TOML.
            dir.join("known_hosts").display().to_string().replace('\\', "/")
        );
        std::fs::write(&config, text).unwrap();
        // SAFETY : seul test à lire ces variables, avant la création de l'application.
        unsafe {
            std::env::set_var("OXYTERM_CONFIG", &config);
            std::env::set_var("OXYTERM_KEYRING", "memory");
        }
        let ctx = egui::Context::default();
        let mut app = OxyApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
        assert_eq!(app.config_path, config);
        let mut fr = eframe::Frame::_new_kittest();
        // Horloge simulée (le double-clic dépend du temps écoulé).
        let clock = std::cell::Cell::new(0.0f64);
        let mut frame = |app: &mut OxyApp, events: Vec<Event>| {
            clock.set(clock.get() + 0.05);
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                time: Some(clock.get()),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                app.logic(ui.ctx(), &mut fr);
                app.ui(ui, &mut fr);
            });
        };
        let width = |id: &str| egui::containers::panel::PanelState::load(&ctx, Id::new(id)).map(|s| s.size().x).unwrap_or(0.0);
        let click = |p: Pos2| {
            let b = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            [vec![Event::PointerMoved(p), b(true)], vec![b(false)], vec![]]
        };
        for _ in 0..3 {
            frame(&mut app, vec![]);
        }
        assert!(app.sidebar_open);
        assert!(width("servers") > 150.0, "liste dépliée : {}", width("servers"));
        // Ctrl+= ne change pas la taille de toute l'interface (réservé au texte des terminaux).
        let zoom_key = Event::Key {
            key: egui::Key::Equals,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        frame(&mut app, vec![zoom_key]);
        frame(&mut app, vec![]);
        assert_eq!(ctx.zoom_factor(), 1.0, "zoom de l'interface au clavier désactivé");

        // Clic sur « « » (en haut à droite de la liste) : cherché de la droite vers la gauche.
        let rect = egui::containers::panel::PanelState::load(&ctx, Id::new("servers")).unwrap().outer_rect;
        let mut x = rect.right() - 4.0;
        while app.sidebar_open && x > rect.right() - 50.0 {
            for ev in click(Pos2::new(x, rect.top() + 14.0)) {
                frame(&mut app, ev);
            }
            x -= 3.0;
        }
        assert!(!app.sidebar_open, "« « » doit replier la liste");
        assert!(!app.config.settings.sidebar_pinned, "l'épingle n'a pas été touchée");
        // Elle reste repliée, souris qui bouge ou non (y compris sur le bandeau).
        for i in 0..20 {
            frame(&mut app, vec![Event::PointerMoved(Pos2::new(10.0 + i as f32 * 30.0, 300.0))]);
        }
        assert!(!app.sidebar_open, "la liste se rouvre toute seule");
        assert!(width("servers-collapsed") < 50.0, "bandeau : {}", width("servers-collapsed"));

        // « » » rouvre.
        for ev in click(Pos2::new(SIDEBAR_STRIP / 2.0, rect.top() + 14.0)) {
            frame(&mut app, ev);
        }
        assert!(app.sidebar_open, "« » » doit déplier la liste");
        for _ in 0..20 {
            frame(&mut app, vec![]);
        }
        assert!(width("servers") > 150.0);

        // Double-clic sur un serveur de la liste : l'onglet s'ouvre et la
        // liste se replie (le cas qui ne marchait pas).
        let mut y = rect.top() + 40.0;
        while app.tabs.is_empty() && y < rect.top() + 140.0 {
            let p = Pos2::new(70.0, y);
            let b = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            for ev in [vec![Event::PointerMoved(p), b(true)], vec![b(false)], vec![b(true)], vec![b(false)], vec![]] {
                frame(&mut app, ev);
            }
            // Pause : la tentative suivante ne doit pas compter comme un triple clic.
            for _ in 0..15 {
                frame(&mut app, vec![]);
            }
            y += 6.0;
        }
        assert_eq!(app.tabs.len(), 1, "le double-clic doit ouvrir le serveur");
        for _ in 0..10 {
            frame(&mut app, vec![]);
        }
        assert!(!app.sidebar_open, "ouvert depuis la liste : elle doit se replier");
        assert!(width("servers-collapsed") < 50.0);
        app.sidebar_open = true;

        // Ouverture d'un onglet : repliée toute seule…
        app.open_tab(None, None);
        for _ in 0..20 {
            frame(&mut app, vec![]);
        }
        assert!(!app.sidebar_open, "un nouvel onglet doit replier la liste");
        assert!(width("servers-collapsed") < 50.0);
        // … sauf si elle est fixée.
        app.config.settings.sidebar_pinned = true;
        app.sidebar_open = true;
        app.open_tab(None, None);
        for _ in 0..20 {
            frame(&mut app, vec![]);
        }
        assert!(app.sidebar_open, "fixée, elle reste ouverte");
        assert!(width("servers") > 150.0);

        // Disposition : la poignée ☰ du second explorateur glissée sur le bas du
        // premier les met l'un au-dessus de l'autre.
        {
            use layout::{Item, Node};
            app.config.settings.sidebar_pinned = true;
            app.open_tab(None, None);
            for _ in 0..5 {
                frame(&mut app, vec![]);
            }
            let rect = |app: &OxyApp, it: Item| {
                let tab = app.tabs.last().unwrap();
                tab.leaf_rects.iter().find(|(i, _)| *i == it).map(|r| r.1).expect("fenêtre affichée")
            };
            let (left, right) = (rect(&app, Item::Left), rect(&app, Item::Right));
            assert!(right.left() >= left.right(), "au départ, côte à côte");
            let grip = Pos2::new(right.left() + 10.0, right.top() + 12.0);
            let target = Pos2::new(left.center().x, left.bottom() - 15.0);
            let b = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            frame(&mut app, vec![Event::PointerMoved(grip)]);
            frame(&mut app, vec![b(grip, true)]);
            for k in 1..=10 {
                let p = grip + (target - grip) * (k as f32 / 10.0);
                frame(&mut app, vec![Event::PointerMoved(p)]);
            }
            frame(&mut app, vec![b(target, false)]);
            frame(&mut app, vec![]);
            let tab = app.tabs.last().unwrap();
            let explorers = tab.layout.without(Item::Terminal).unwrap();
            assert!(
                matches!(&explorers, Node::Split { vertical: true, a, b, .. }
                    if **a == Node::Leaf(Item::Left) && **b == Node::Leaf(Item::Right)),
                "disposition après le glisser : {:?}",
                tab.layout
            );
            frame(&mut app, vec![]);
            assert!(rect(&app, Item::Right).top() >= rect(&app, Item::Left).bottom() - 1.0, "l'un au-dessus de l'autre à l'écran");
            app.config.settings.sidebar_pinned = false;
        }

        // Liste repliée, option « au survol » (active par défaut) : affichée
        // après un court survol du bandeau, sans se déplier ; elle reste sous
        // la souris et se referme quand celle-ci s'éloigne.
        app.config.settings.sidebar_pinned = false;
        app.sidebar_open = false;
        frame(&mut app, vec![]);
        let in_strip = Pos2::new(SIDEBAR_STRIP / 2.0, 400.0);
        let away = Pos2::new(1100.0, 400.0);
        frame(&mut app, vec![Event::PointerMoved(in_strip)]);
        assert!(!app.sidebar_peek, "pas dès le premier passage");
        for _ in 0..8 {
            frame(&mut app, vec![]);
        }
        assert!(app.sidebar_peek, "affichée après un court survol");
        assert!(!app.sidebar_open, "sans se déplier");
        let peek: Rect = ctx.memory(|m| m.area_rect(Id::new("sidebar-peek"))).expect("liste affichée");
        assert!(peek.left() >= SIDEBAR_STRIP - 1.0 && peek.width() > 150.0, "à côté du bandeau : {peek:?}");
        frame(&mut app, vec![Event::PointerMoved(peek.center())]);
        for _ in 0..12 {
            frame(&mut app, vec![]);
        }
        assert!(app.sidebar_peek, "reste affichée sous la souris");
        frame(&mut app, vec![Event::PointerMoved(away)]);
        for _ in 0..12 {
            frame(&mut app, vec![]);
        }
        assert!(!app.sidebar_peek, "refermée quand la souris s'éloigne");
        app.config.settings.sidebar_hover = false;
        frame(&mut app, vec![Event::PointerMoved(in_strip)]);
        for _ in 0..12 {
            frame(&mut app, vec![]);
        }
        assert!(!app.sidebar_peek, "option désactivée : pas d'affichage au survol");
        app.config.settings.sidebar_hover = true;
        frame(&mut app, vec![Event::PointerMoved(away)]);

        // Croix dans le badge de l'onglet : ferme l'onglet (sans le sélectionner).
        // Le dernier fermé, la liste réapparaît.
        app.config.settings.sidebar_pinned = false;
        app.sidebar_open = false;
        frame(&mut app, vec![]);
        while let Some(t) = app.tabs.first() {
            let n = app.tabs.len();
            let badge: Rect = ctx.data(|d| d.get_temp(Id::new(("tab-badge", t.id)))).expect("badge affiché");
            for ev in click(Pos2::new(badge.right() - 12.0, badge.center().y)) {
                frame(&mut app, ev);
            }
            assert_eq!(app.tabs.len(), n - 1, "la croix du badge ferme l'onglet");
            if !app.tabs.is_empty() {
                assert!(!app.sidebar_open, "il reste un onglet : la liste reste repliée");
            }
        }
        assert!(app.sidebar_open, "plus aucun onglet : la liste réapparaît");
        for _ in 0..10 {
            frame(&mut app, vec![]);
        }
        assert!(width("servers") > 150.0);

        // Lancement qui rouvre des onglets : la liste est ouverte quand même.
        let config2 = dir.join("config2.toml");
        std::fs::write(
            &config2,
            "[settings]\ncheck_updates = false\nrestore_tabs = true\n\n[[open_tab]]\nkind = \"files\"\nactive = true\n",
        )
        .unwrap();
        unsafe { std::env::set_var("OXYTERM_CONFIG", &config2) };
        let app2 = OxyApp::new(&eframe::CreationContext::_new_kittest(egui::Context::default()));
        assert_eq!(app2.tabs.len(), 1, "onglet rouvert");
        assert!(app2.sidebar_open, "liste ouverte au lancement");

        // Préférences appliquées sans redémarrer : thème, taille de
        // l'interface, terminaux, dossier des journaux ; et enregistrées.
        let ctx2 = egui::Context::default();
        let mut app2 = OxyApp::new(&eframe::CreationContext::_new_kittest(ctx2.clone()));
        let s = &mut app2.config.settings;
        s.ui_theme = crate::config::UiTheme::Light;
        s.ui_zoom = 1.25;
        s.scrollback = 2_000;
        s.copy_on_select = true;
        s.logs_dir = dir.join("journaux").display().to_string();
        app2.apply_settings(&ctx2);
        assert_eq!(ctx2.options(|o| o.theme_preference), egui::ThemePreference::Light);
        let prefs = TermPrefs::get(&ctx2);
        assert_eq!((prefs.scrollback, prefs.copy_on_select), (2_000, true));
        assert_eq!(terminal::logs_dir(&ctx2), dir.join("journaux"));
        app2.save_config();
        let mut fr2 = eframe::Frame::_new_kittest();
        // La taille ne s'applique qu'à l'image suivante : elle ne doit pas être
        // défaite entre-temps.
        for _ in 0..3 {
            let _ = ctx2.run_ui(RawInput::default(), |ui| {
                app2.logic(ui.ctx(), &mut fr2);
                app2.ui(ui, &mut fr2);
            });
        }
        assert_eq!(ctx2.zoom_factor(), 1.25);
        assert_eq!(app2.config.settings.ui_zoom, 1.25, "pas défait par la synchronisation");
        assert_eq!(app2.config.settings.ui_theme, crate::config::UiTheme::Light);
        let saved = Config::load(&config2).unwrap();
        assert_eq!((saved.settings.ui_zoom, saved.settings.ui_theme), (1.25, crate::config::UiTheme::Light));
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
