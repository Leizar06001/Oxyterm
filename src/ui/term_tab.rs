//! Onglet « terminal » : un shell sur un serveur SSH ou sur cette machine.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};

use crate::config::{ServerProfile, Settings, TermPosition, home_dir};
use crate::prompt::PromptRequest;
use crate::session::Notify;
use crate::shell::{self, ShellEvent, ShellHandle};
use crate::ssh::{AuthCache, ConnectParams};

use super::status_dot;
use super::terminal::{KeyOpts, TermPrefs, Terminal};

/// Données affichées au plus par image : au-delà, la suite attend l'image
/// suivante (l'interface reste fluide pendant un `cat` de gros fichier).
const FRAME_BUDGET: usize = 1 << 20;

#[derive(Clone)]
pub enum TermTarget {
    Ssh(Box<ServerProfile>),
    /// Le shell de l'utilisateur, sur cette machine.
    Local,
    /// Programme donné (tests : jamais le shell de l'utilisateur).
    #[cfg(all(test, unix))]
    Program(crate::shell::LocalShell),
}

#[derive(Clone, Debug, PartialEq)]
pub enum TermState {
    /// Connexion en cours (étape affichée).
    Starting(String),
    Running,
    /// Session terminée : erreur, ou `None` si le shell s'est arrêté.
    Ended(Option<String>),
}

pub struct TermTab {
    pub id: u64,
    pub target: TermTarget,
    known_hosts: PathBuf,
    connect_timeout: Duration,
    keepalive: u32,
    /// Gardé d'une session à l'autre : « Relancer » ne redemande pas le mot de passe.
    auth: Arc<AuthCache>,
    handle: Option<ShellHandle>,
    pub state: TermState,
    pub(super) term: Terminal,
    pub prompts: VecDeque<PromptRequest>,
    pub prompt_inputs: Vec<String>,
    pub prompt_fresh: bool,
    /// Taille connue du shell.
    size: (u16, u16),
    notify: Notify,
    /// Envoi simultané : ce qui est tapé ici part aussi dans les autres
    /// terminaux marqués, et ce qui est tapé dans ceux-ci arrive ici.
    pub broadcast: bool,
    /// Journal de la session (texte affiché, sans séquences d'échappement).
    log: Option<crate::textlog::TextLog>,
    /// Surveillance du serveur (terminal SSH) : relevés, dernier relevé, ou
    /// raison de son absence (elle n'est plus retentée avant « Relancer »).
    monitor: Option<crate::monitor::Monitor>,
    stats: Option<crate::monitor::Stats>,
    monitor_off: Option<String>,
}

/// Ce que l'application doit faire après l'affichage de l'onglet.
#[derive(Default)]
pub struct TermOutput {
    pub flash: Option<(String, bool)>,
    /// Ouvrir les fichiers de ce serveur dans un onglet SFTP.
    pub open_files: Option<ServerProfile>,
    /// Une nouvelle session a été lancée (les questions de l'ancienne sont caduques).
    pub restarted: bool,
    pub embed: Vec<EmbedAction>,
    /// Saisie à envoyer aussi aux autres terminaux en envoi simultané.
    pub broadcast: Vec<u8>,
    /// Ouvrir la gestion des commandes enregistrées.
    pub manage_snippets: bool,
    /// « ⊞ Scinder » : un terminal de plus sur la même machine, à côté.
    pub split: bool,
}

/// Terminal affiché dans un onglet de fichiers, à côté des volets.
pub struct EmbedOpts<'a> {
    /// Cibles possibles : (identifiant, libellé) ; l'identifiant est celui
    /// du volet dont le serveur est utilisé, `None` pour cet ordinateur.
    pub targets: &'a [(Option<u64>, String)],
    pub current: Option<u64>,
    /// Dossier du volet correspondant, pour le bouton « cd ».
    pub cd_dir: Option<String>,
    pub position: TermPosition,
    /// Volet d'un onglet de terminaux scindé (pas d'un onglet de fichiers) :
    /// `Some(peut encore scinder)`.
    pub split: Option<bool>,
    /// Onglet de fichiers dont la disposition est modifiable : poignée ☰.
    pub handle: Option<u64>,
}

pub enum EmbedAction {
    Retarget(Option<u64>),
    TogglePosition,
    Close,
}

/// Chemin entre apostrophes pour un shell POSIX.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl TermTab {
    pub fn new(id: u64, target: TermTarget, settings: &Settings, notify: Notify) -> Self {
        let timeout = Duration::from_secs(settings.connect_timeout_secs.max(1));
        let keepalive = settings.keepalive();
        Self::with_auth(id, target, settings.known_hosts_path(), timeout, keepalive, Arc::new(AuthCache::default()), notify)
    }

    /// Avec les identifiants d'un volet : mot de passe et clé d'hôte déjà
    /// validés ne sont pas redemandés.
    pub fn with_auth(
        id: u64,
        target: TermTarget,
        known_hosts: PathBuf,
        connect_timeout: Duration,
        keepalive: u32,
        auth: Arc<AuthCache>,
        notify: Notify,
    ) -> Self {
        let mut tab = Self {
            id,
            target,
            known_hosts,
            connect_timeout,
            keepalive,
            auth,
            handle: None,
            state: TermState::Ended(None),
            term: Terminal::new(),
            prompts: VecDeque::new(),
            prompt_inputs: Vec::new(),
            prompt_fresh: true,
            size: (80, 24),
            notify,
            broadcast: false,
            log: None,
            monitor: None,
            stats: None,
            monitor_off: None,
        };
        tab.start();
        tab
    }

    /// Démarre ou arrête le journal de la session.
    fn toggle_log(&mut self, dir: std::path::PathBuf) -> (String, bool) {
        if let Some(log) = self.log.take() {
            let msg = format!("Journal enregistré : {}", log.path.display());
            drop(log);
            return (msg, false);
        }
        let prefix = match &self.target {
            TermTarget::Ssh(_) => "ssh",
            _ => "local",
        };
        match crate::textlog::TextLog::create(&dir, prefix, &self.name()) {
            Ok(log) => {
                let msg = format!("Session enregistrée dans {}", log.path.display());
                self.log = Some(log);
                (msg, false)
            }
            Err(e) => (format!("Journal impossible dans {} : {e}", dir.display()), true),
        }
    }

    /// Nouveau terminal sur la même machine, avec les mêmes identifiants
    /// (rien n'est redemandé).
    pub fn sibling(&self, id: u64) -> TermTab {
        TermTab::with_auth(
            id,
            self.target.clone(),
            self.known_hosts.clone(),
            self.connect_timeout,
            self.keepalive,
            self.auth.clone(),
            self.notify.clone(),
        )
    }

    /// Lance (ou relance) le shell.
    pub fn start(&mut self) {
        self.handle = None;
        self.prompts.clear();
        self.stop_monitor();
        self.monitor_off = None;
        let (cols, rows) = self.term.size();
        self.size = (cols.min(u16::MAX as usize) as u16, rows.min(u16::MAX as usize) as u16);
        let (cols, rows) = self.size;
        let handle = match &self.target {
            TermTarget::Ssh(profile) => {
                self.state = TermState::Starting("Connexion…".into());
                self.term.feed(format!("\x1b[32m[Connexion à {}…]\x1b[0m\r\n", profile.target()).as_bytes());
                let params = ConnectParams {
                    profile: (**profile).clone(),
                    known_hosts: self.known_hosts.clone(),
                    connect_timeout: self.connect_timeout,
                    op_timeout: Duration::from_secs(30),
                    keepalive: self.keepalive,
                };
                shell::spawn_ssh(params, self.auth.clone(), cols, rows, self.notify.clone())
            }
            TermTarget::Local => {
                self.state = TermState::Starting("Lancement…".into());
                shell::spawn_local(None, home_dir(), cols, rows, self.notify.clone())
            }
            #[cfg(all(test, unix))]
            TermTarget::Program(p) => {
                self.state = TermState::Starting("Lancement…".into());
                shell::spawn_local(Some(p.clone()), home_dir(), cols, rows, self.notify.clone())
            }
        };
        self.handle = Some(handle);
        self.term.grab_focus();
    }

    fn stop_monitor(&mut self) {
        self.monitor = None;
        self.stats = None;
    }

    /// Lance la surveillance d'un terminal SSH ouvert, si elle est voulue.
    fn ensure_monitor(&mut self, wanted: bool) {
        if !wanted {
            self.stop_monitor();
            return;
        }
        let TermTarget::Ssh(profile) = &self.target else { return };
        if self.monitor.is_some() || self.monitor_off.is_some() || self.state != TermState::Running {
            return;
        }
        let params = ConnectParams {
            profile: (**profile).clone(),
            known_hosts: self.known_hosts.clone(),
            connect_timeout: self.connect_timeout,
            op_timeout: Duration::from_secs(30),
            keepalive: self.keepalive,
        };
        self.monitor = Some(crate::monitor::Monitor::spawn(params, self.auth.clone(), self.notify.clone()));
    }

    /// Barre de surveillance : processeur, mémoire, disque, charge.
    fn monitor_bar(&self, ui: &mut Ui) {
        use crate::fsentry::format_size;
        let pct = |used: u64, total: u64| if total == 0 { 0.0 } else { used as f64 * 100.0 / total as f64 };
        let color = |p: f64, ui: &Ui| {
            if p >= 90.0 {
                ui.visuals().error_fg_color
            } else if p >= 70.0 {
                Color32::from_rgb(230, 170, 40)
            } else {
                ui.visuals().weak_text_color()
            }
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let Some(s) = &self.stats else {
                ui.weak("📊 Surveillance du serveur…");
                return;
            };
            if let Some(cpu) = s.cpu {
                ui.label(RichText::new(format!("Processeur {cpu:.0} %")).small().color(color(cpu, ui)))
                    .on_hover_text(format!("{} cœur(s)", s.cores));
            }
            let mem = pct(s.mem_used(), s.mem_total);
            ui.label(
                RichText::new(format!("Mémoire {} / {} ({mem:.0} %)", format_size(s.mem_used()), format_size(s.mem_total)))
                    .small()
                    .color(color(mem, ui)),
            );
            if s.disk_total > 0 {
                let disk = pct(s.disk_used, s.disk_total);
                ui.label(
                    RichText::new(format!("Disque / {disk:.0} % ({} / {})", format_size(s.disk_used), format_size(s.disk_total)))
                        .small()
                        .color(color(disk, ui)),
                );
            }
            let load_hot = s.cores > 0 && s.load[0] > s.cores as f64;
            ui.label(
                RichText::new(format!("Charge {:.2} {:.2} {:.2}", s.load[0], s.load[1], s.load[2]))
                    .small()
                    .color(if load_hot { Color32::from_rgb(230, 170, 40) } else { ui.visuals().weak_text_color() }),
            )
            .on_hover_text("Charge moyenne sur 1, 5 et 15 minutes");
            ui.label(RichText::new(format!("En marche depuis {}", crate::monitor::format_uptime(s.uptime))).small().weak());
        });
    }

    /// Ferme la session (l'onglet reste, « Relancer » en ouvre une autre).
    pub fn stop(&mut self) {
        if self.handle.take().is_some() {
            self.prompts.clear();
            self.state = TermState::Ended(None);
            self.term.feed("\r\n\x1b[33m[session fermée]\x1b[0m\r\n".as_bytes());
        }
    }

    /// Tape une commande dans le shell, sauf si un programme plein écran
    /// l'occupe. Renvoie une erreur à afficher sinon.
    fn type_command(&mut self, cmd: &str) -> Result<(), String> {
        let Some(h) = &self.handle else { return Err("Aucune session en cours.".into()) };
        if self.state != TermState::Running || self.term.alt_screen() {
            return Err("Le terminal est occupé : quittez d'abord le programme en cours.".into());
        }
        // ^U efface ce qui était déjà tapé sur la ligne.
        h.write(format!("\x15{cmd}\r").as_bytes());
        self.term.grab_focus();
        Ok(())
    }

    pub fn name(&self) -> String {
        match &self.target {
            TermTarget::Ssh(p) => p.display_name(),
            TermTarget::Local => "Local".into(),
            #[cfg(all(test, unix))]
            TermTarget::Program(p) => p.program.clone(),
        }
    }

    pub fn title(&self) -> String {
        // 💻 : cet ordinateur (comme dans les volets de fichiers) ; 🖥 : un serveur.
        let icon = if matches!(self.target, TermTarget::Ssh(_)) { "🖥" } else { "💻" };
        let mut t = format!("{icon} {}", self.name());
        if !self.prompts.is_empty() {
            t.push_str(" ❗");
        }
        t
    }

    pub fn tooltip(&self) -> String {
        let what = match &self.target {
            TermTarget::Ssh(p) => format!("Terminal SSH — {}", p.target()),
            #[cfg(all(test, unix))]
            TermTarget::Program(_) => "Terminal sur cette machine".into(),
            TermTarget::Local => "Terminal sur cette machine".into(),
        };
        let state = match &self.state {
            TermState::Starting(s) => s.clone(),
            TermState::Running => self.term.title().unwrap_or_else(|| "en cours".into()),
            TermState::Ended(None) => "terminé".into(),
            TermState::Ended(Some(e)) => format!("erreur : {e}"),
        };
        format!("{what} — {state}")
    }

    pub fn status_color(&self) -> Color32 {
        match self.state {
            TermState::Running => Color32::from_rgb(80, 190, 90),
            TermState::Starting(_) => Color32::from_rgb(230, 170, 40),
            TermState::Ended(None) => Color32::GRAY,
            TermState::Ended(Some(_)) => Color32::from_rgb(200, 70, 70),
        }
    }

    /// Saisie venue d'un autre terminal (envoi simultané).
    pub fn send_input(&self, data: &[u8]) {
        if let Some(h) = &self.handle {
            h.write(data);
        }
    }

    pub fn is_running(&self) -> bool {
        self.handle.is_some()
    }

    pub fn focus(&mut self) {
        self.term.grab_focus();
    }

    /// Lit ce que le shell a envoyé. Renvoie les messages pour la barre d'état.
    pub fn poll(&mut self) -> Vec<(String, bool)> {
        let mut flashes = Vec::new();
        let Some(h) = &self.handle else { return flashes };
        let mut budget = FRAME_BUDGET;
        let mut fed = false;
        let mut ended = None;
        loop {
            if budget == 0 {
                // Reste à lire : une autre image suivra.
                (self.notify)();
                break;
            }
            match h.events.try_recv() {
                Ok(ShellEvent::Data(d)) => {
                    budget = budget.saturating_sub(d.len());
                    self.term.feed(&d);
                    fed = true;
                    if let Some(log) = &mut self.log
                        && let Err(e) = log.write(&d)
                    {
                        flashes.push((format!("Journal {} interrompu : {e}", log.path.display()), true));
                        self.log = None;
                    }
                }
                Ok(ShellEvent::Status(s)) => {
                    if matches!(self.state, TermState::Starting(_)) {
                        self.state = TermState::Starting(s);
                    }
                }
                Ok(ShellEvent::Prompt(req)) => self.prompts.push_back(req),
                Ok(ShellEvent::Started) => self.state = TermState::Running,
                Ok(ShellEvent::Closed(e)) => {
                    ended = Some(e);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    ended = Some(Some("session interrompue".into()));
                    break;
                }
            }
        }
        if fed {
            if let Some(log) = &mut self.log {
                log.flush();
            }
            h.resume();
            let replies = self.term.take_replies();
            h.write(&replies);
        }
        if let Some(m) = &self.monitor {
            for ev in m.events.try_iter().collect::<Vec<_>>() {
                match ev {
                    crate::monitor::MonitorEvent::Stats(s) => self.stats = Some(s),
                    crate::monitor::MonitorEvent::Unavailable(why) => {
                        self.monitor_off = Some(why);
                        self.monitor = None;
                        self.stats = None;
                        break;
                    }
                }
            }
        }
        if let Some(e) = ended {
            self.stop_monitor();
            self.handle = None;
            self.prompts.clear();
            if let Some(msg) = &e {
                self.term.feed(format!("\r\n\x1b[31m[{msg}]\x1b[0m\r\n").as_bytes());
                flashes.push((format!("Terminal « {} » : {msg}", self.name()), true));
            }
            self.term.feed("\x1b[2m[Entrée : nouvelle session]\x1b[0m\r\n".as_bytes());
            self.state = TermState::Ended(e);
        }
        flashes
    }

    /// Affiche la barre d'outils et le terminal. Dans un onglet de fichiers
    /// (`embed`), la barre est compacte et propose la cible, `cd`, la place
    /// du terminal et sa fermeture.
    pub fn show(&mut self, ui: &mut Ui, embed: Option<EmbedOpts>) -> TermOutput {
        let mut out = TermOutput::default();
        let compact = embed.is_some();
        // Libellé complet ou icône seule (barre compacte), avec infobulle.
        let button = |ui: &mut Ui, icon: &str, text: &str, tip: &str| {
            let label = if compact { icon.to_string() } else { format!("{icon} {text}") };
            ui.button(label).on_hover_text(tip).clicked()
        };
        ui.horizontal(|ui| {
            if let Some(tab) = embed.as_ref().and_then(|e| e.handle) {
                super::layout::handle(ui, super::layout::LayoutDrag { tab, item: super::layout::Item::Terminal });
            }
            status_dot(ui, self.status_color()).on_hover_text(self.tooltip());
            match &embed {
                Some(e) if e.targets.len() > 1 => {
                    let current = e.targets.iter().find(|t| t.0 == e.current).map(|t| t.1.clone()).unwrap_or_default();
                    egui::ComboBox::from_id_salt(("term-target", self.id))
                        .selected_text(RichText::new(current).strong())
                        .show_ui(ui, |ui| {
                            for (id, label) in e.targets {
                                if ui.selectable_label(*id == e.current, label).clicked() && *id != e.current {
                                    out.embed.push(EmbedAction::Retarget(*id));
                                }
                            }
                        })
                        .response
                        .on_hover_text("Machine sur laquelle le terminal est ouvert");
                }
                _ => {
                    ui.label(RichText::new(self.name()).strong());
                }
            }
            match &self.state {
                TermState::Starting(s) => {
                    ui.spinner();
                    if !compact {
                        ui.weak(s);
                    }
                }
                TermState::Running => {
                    if !compact && let Some(t) = self.term.title() {
                        ui.weak(t);
                    }
                }
                TermState::Ended(None) => {
                    ui.weak("terminé");
                }
                TermState::Ended(Some(e)) => {
                    ui.colored_label(ui.visuals().error_fg_color, if compact { "erreur" } else { e }).on_hover_text(e);
                }
            }
            ui.separator();
            let tip = if self.is_running() { "Relancer : ferme cette session et en ouvre une nouvelle" } else { "Ouvre une nouvelle session" };
            if button(ui, if self.is_running() { "🔄" } else { "▶" }, "Relancer", tip) {
                self.term.feed(b"\r\n");
                self.start();
                out.restarted = true;
            }
            if let Some(e) = &embed
                && let Some(dir) = &e.cd_dir
                && button(ui, "📂", "cd", &format!("Aller dans le dossier du volet : cd {dir}"))
                && let Err(msg) = self.type_command(&format!("cd {}", sh_quote(dir)))
            {
                out.flash = Some((msg, true));
            }
            if !compact
                && let TermTarget::Ssh(p) = &self.target
                && ui.button("📁 Fichiers").on_hover_text("Ouvre les fichiers de ce serveur dans un nouvel onglet").clicked()
            {
                out.open_files = Some((**p).clone());
            }
            if button(ui, "📋", "Tout copier", "Copie l'historique et l'écran") {
                ui.ctx().copy_text(self.term.all_text());
                out.flash = Some(("Contenu du terminal copié".into(), false));
            }
            if button(ui, "🗑", "Effacer", "Efface l'écran et l'historique") {
                self.term.clear();
                self.term.grab_focus();
            }
            let (icon, text, tip) = match &self.log {
                Some(l) => ("⏹", "Arrêter le journal", format!("Session enregistrée dans {}", l.path.display())),
                None => ("⏺", "Journal", "Enregistre la session (texte affiché) dans le dossier des journaux (Préférences)".to_string()),
            };
            let resp = ui.add(egui::Button::new(if compact { icon.to_string() } else { format!("{icon} {text}") }).selected(self.log.is_some()));
            if resp.on_hover_text(tip).clicked() {
                out.flash = Some(self.toggle_log(super::terminal::logs_dir(ui.ctx())));
            }
            if matches!(self.target, TermTarget::Ssh(_)) {
                let mut prefs = TermPrefs::get(ui.ctx());
                let tip = match &self.monitor_off {
                    Some(why) if prefs.monitor => format!("Surveillance indisponible pour ce serveur : {why}"),
                    _ => "Barre de surveillance du serveur : processeur, mémoire, disque, charge (tous les terminaux SSH)".into(),
                };
                let label = if compact { "📊".to_string() } else { "📊 Surveillance".to_string() };
                if ui.add(egui::Button::new(label).selected(prefs.monitor)).on_hover_text(tip).clicked() {
                    prefs.monitor = !prefs.monitor;
                    prefs.set(ui.ctx());
                }
            }
            let mut snippet: Option<Vec<u8>> = None;
            match super::snippets::menu(ui, compact, self.is_running(), b"\r") {
                Some(super::snippets::Pick::Send(bytes)) => snippet = Some(bytes),
                Some(super::snippets::Pick::Manage) => out.manage_snippets = true,
                None => {}
            }
            if let Some(bytes) = snippet {
                self.send_input(&bytes);
                if self.broadcast {
                    out.broadcast = bytes;
                }
                self.term.grab_focus();
            }
            let label = if compact { "📡" } else { "📡 Envoi simultané" };
            if super::style::toggle(ui, self.broadcast, label)
                .on_hover_text(
                    "Envoi simultané : ce que vous tapez dans un terminal marqué 📡 part aussi dans tous \
                     les autres terminaux marqués (Outils : tous à la fois).",
                )
                .clicked()
            {
                self.broadcast = !self.broadcast;
                self.term.grab_focus();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(e) = &embed {
                    let tip = if e.split.is_some() { "Fermer ce terminal" } else { "Fermer le terminal (la session est terminée)" };
                    if ui.small_button("🗙").on_hover_text(tip).clicked() {
                        out.embed.push(EmbedAction::Close);
                    }
                    if e.split.is_none() {
                        let (icon, tip) = match e.position {
                            TermPosition::Right => ("⬇", "Placer le terminal sous les volets"),
                            TermPosition::Bottom => ("➡", "Placer le terminal à droite des volets"),
                        };
                        if ui.small_button(icon).on_hover_text(tip).clicked() {
                            out.embed.push(EmbedAction::TogglePosition);
                        }
                    }
                }
                // Onglet de terminaux : un terminal de plus à côté (4 au plus).
                let can_split = match &embed {
                    None => Some(true),
                    Some(e) => e.split,
                };
                if let Some(enabled) = can_split
                    && ui
                        .add_enabled(enabled, egui::Button::new("⊞").small())
                        .on_hover_text("Scinder : un terminal de plus sur la même machine, dans cet onglet")
                        .on_disabled_hover_text("4 terminaux au plus par onglet")
                        .clicked()
                {
                    out.split = true;
                }
                let (c, r) = self.term.size();
                ui.weak(format!("{c}×{r}")).on_hover_text(
                    "Ctrl+C copie la sélection (sinon envoie ^C) · Ctrl+Maj+C copie · Ctrl+Maj+V, Maj+Inser \
                     ou clic droit : coller · Maj+Page préc./suiv. et molette : historique · \
                     Ctrl+plus/moins : taille du texte",
                );
            });
        });
        ui.add_space(2.0);

        let prefs = TermPrefs::get(ui.ctx());
        self.ensure_monitor(prefs.monitor);
        let keys = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        let typed = if self.monitor.is_some() {
            let h = ui.spacing().interact_size.y + 2.0;
            let size = egui::vec2(ui.available_width(), (ui.available_height() - h).max(40.0));
            let typed = ui.allocate_ui(size, |ui| self.term.show(ui, keys)).inner;
            self.monitor_bar(ui);
            typed
        } else {
            self.term.show(ui, keys)
        };
        // Session terminée : Entrée en ouvre une nouvelle.
        if self.handle.is_none() && matches!(self.state, TermState::Ended(_)) && typed.contains(&b'\r') {
            self.term.feed(b"\r\n");
            self.start();
            out.restarted = true;
        }
        if self.broadcast && self.handle.is_some() && !typed.is_empty() {
            out.broadcast.extend_from_slice(&typed);
        }
        if let Some(h) = &self.handle {
            h.write(&typed);
            let (cols, rows) = self.term.size();
            let size = (cols.min(u16::MAX as usize) as u16, rows.min(u16::MAX as usize) as u16);
            if size != self.size {
                self.size = size;
                h.resize(size.0, size.1);
            }
        }
        out
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Instant;

    use eframe::egui::{self, Event, Key, Modifiers, Pos2, RawInput, Rect, vec2};

    use super::*;
    use crate::shell::LocalShell;

    fn frame(ctx: &egui::Context, tab: &mut TermTab, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            tab.show(ui, None);
        });
        tab.poll();
    }

    fn enter() -> Event {
        Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
    }

    /// Affiche des images jusqu'à ce que l'écran contienne `needle`.
    fn wait_for(ctx: &egui::Context, tab: &mut TermTab, needle: &str) {
        let t0 = Instant::now();
        while !tab.term.all_text().contains(needle) {
            assert!(t0.elapsed() < Duration::from_secs(10), "« {needle} » attendu :\n{}", tab.term.all_text());
            std::thread::sleep(Duration::from_millis(10));
            frame(ctx, tab, vec![]);
        }
    }

    #[test]
    fn typing_reaches_the_shell() {
        let sh = LocalShell {
            program: "/bin/sh".into(),
            args: vec!["-i".into()],
            env: vec![("PS1".into(), "$ ".into()), ("HISTFILE".into(), "/dev/null".into()), ("ENV".into(), String::new())],
        };
        let mut tab = TermTab::new(1, TermTarget::Program(sh), &Settings::default(), Arc::new(|| {}));
        let ctx = egui::Context::default();
        wait_for(&ctx, &mut tab, "$");
        assert_eq!(tab.state, TermState::Running);
        // Le terminal a pris le focus tout seul : la saisie lui parvient.
        frame(&ctx, &mut tab, vec![Event::Text("echo $((6*7))".into()), enter()]);
        wait_for(&ctx, &mut tab, "\n42");
        // Taille de la grille transmise au shell.
        let (c, r) = tab.term.size();
        frame(&ctx, &mut tab, vec![Event::Text("stty size".into()), enter()]);
        wait_for(&ctx, &mut tab, &format!("\n{r} {c}"));
        // Fin du shell, puis Entrée : nouvelle session.
        frame(&ctx, &mut tab, vec![Event::Text("exit".into()), enter()]);
        let t0 = Instant::now();
        while tab.is_running() {
            assert!(t0.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
            frame(&ctx, &mut tab, vec![]);
        }
        assert_eq!(tab.state, TermState::Ended(None));
        // Lignes d'invite (« $ », espace final non gardé par le terminal).
        let prompts = |tab: &TermTab| tab.term.all_text().lines().filter(|l| l.starts_with('$')).count();
        let before = prompts(&tab);
        frame(&ctx, &mut tab, vec![enter()]);
        assert!(tab.is_running());
        // Nouvelle invite avant de taper : un shell qui démarre peut vider ce
        // qui a été tapé avant lui (dash, le /bin/sh d'Ubuntu).
        let t0 = Instant::now();
        while prompts(&tab) <= before {
            assert!(t0.elapsed() < Duration::from_secs(10), "nouvelle invite attendue :\n{}", tab.term.all_text());
            std::thread::sleep(Duration::from_millis(10));
            frame(&ctx, &mut tab, vec![]);
        }
        frame(&ctx, &mut tab, vec![Event::Text("echo re$((1+1))".into()), enter()]);
        wait_for(&ctx, &mut tab, "\nre2");
    }
}
