//! Un onglet = deux volets côte à côte, chacun affichant cet ordinateur ou un
//! serveur, plus une file de transferts, un journal et les questions en
//! attente. Deux serveurs côte à côte permettent la copie directe de l'un à
//! l'autre.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Local;

use crate::config::{ConflictPolicy, ServerProfile, Settings, expand_tilde, home_dir};
use crate::edit::{self, EditEvent, EditSession, EditState};
use crate::fsentry;
use crate::prompt::PromptRequest;
use crate::session::{BrowseCmd, Notify, SessionEvent, SessionHandle, spawn_session};
use crate::ssh::{AuthCache, ConnectParams};
use crate::transfer::{Direction, JobState, TransferEnd, TransferItem, TransferManager};

use super::pane::{PaneState, Side};
use super::term_tab::{TermTab, TermTarget};

#[derive(Clone, Debug, PartialEq)]
pub enum ConnState {
    Connecting,
    Connected,
    Disconnected(Option<String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Ok,
    Error,
}

pub struct LogLine {
    pub time: String,
    pub level: LogLevel,
    pub text: String,
}

/// Connexion de navigation d'un volet distant.
pub struct RemoteSide {
    pub profile: ServerProfile,
    session: Option<SessionHandle>,
    pub state: ConnState,
    pub status: String,
    pub home: Option<PathBuf>,
}

/// Un volet : ce qu'il affiche (local ou serveur) et son contenu.
pub struct PaneSlot {
    /// Extrémité de transfert du volet : identifiant, paramètres de connexion
    /// et cache d'identifiants partagé avec les transferts.
    pub end: Arc<TransferEnd>,
    pub remote: Option<RemoteSide>,
    pub view: PaneState,
}

impl PaneSlot {
    fn new(side: Side, profile: Option<ServerProfile>, known_hosts: &Path, timeout: Duration, keepalive: u32) -> Self {
        match profile {
            None => Self { end: TransferEnd::local(), remote: None, view: PaneState::new(side, true) },
            Some(profile) => {
                let params = ConnectParams {
                    profile: profile.clone(),
                    known_hosts: known_hosts.to_path_buf(),
                    connect_timeout: timeout,
                    op_timeout: Duration::from_secs(120),
                    keepalive,
                };
                Self {
                    end: TransferEnd::remote(params, Arc::new(AuthCache::default())),
                    remote: Some(RemoteSide {
                        profile,
                        session: None,
                        state: ConnState::Disconnected(None),
                        status: String::new(),
                        home: None,
                    }),
                    view: PaneState::new(side, false),
                }
            }
        }
    }

    pub fn is_local(&self) -> bool {
        self.remote.is_none()
    }

    /// Le volet peut être parcouru (local, ou serveur connecté).
    pub fn is_ready(&self) -> bool {
        self.remote.as_ref().is_none_or(|r| r.state == ConnState::Connected)
    }

    pub fn label(&self) -> &str {
        &self.end.label
    }

    /// Pour les messages : « sur cet ordinateur », « sur serveur ».
    pub fn place(&self) -> String {
        match &self.remote {
            None => "sur cet ordinateur".into(),
            Some(r) => format!("sur {}", r.profile.display_name()),
        }
    }

    pub fn target(&self) -> String {
        match &self.remote {
            None => "Cet ordinateur".into(),
            Some(r) => r.profile.target(),
        }
    }
}

/// Origine d'une question : la connexion de navigation d'un volet (repérée
/// par l'identifiant de son extrémité) ou la file de transferts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptOrigin {
    Pane(u64),
    Transfers,
    Terminal,
}

pub struct PendingPrompt {
    pub origin: PromptOrigin,
    /// Affiché en tête de la fenêtre de question.
    pub label: String,
    pub req: PromptRequest,
}

pub struct SessionTab {
    pub id: u64,
    pub panes: [PaneSlot; 2],
    pub transfers: TransferManager,
    pub prompts: VecDeque<PendingPrompt>,
    /// Saisies du formulaire de la question affichée.
    pub prompt_inputs: Vec<String>,
    pub prompt_fresh: bool,
    pub log: Vec<LogLine>,
    pub active_side: Side,
    notify: Notify,
    known_hosts: PathBuf,
    connect_timeout: Duration,
    keepalive: u32,
    /// Source des fichiers déposés depuis le gestionnaire de fichiers.
    drop_source: Arc<TransferEnd>,
    /// Fichiers distants ouverts dans un éditeur local.
    pub edits: Vec<EditSession>,
    /// Terminal affiché à côté des volets.
    pub term: Option<TermTab>,
    /// Volet dont le serveur sert au terminal (`None` : cet ordinateur).
    pub term_end: Option<u64>,
    pub term_visible: bool,
    /// Disposition des fenêtres (explorateurs, terminal).
    pub layout: super::layout::Node,
    /// Place des fenêtres à l'image précédente (flèches de transfert, dépôt).
    pub leaf_rects: Vec<(super::layout::Item, eframe::egui::Rect)>,
    /// Masquer le volet local quand le terminal est affiché (voir `hidden_side`).
    pub hide_local: bool,
    /// Ouvrir le terminal dès qu'un volet distant est connecté (il profite
    /// alors du mot de passe déjà saisi).
    pub term_on_connect: bool,
    /// Fenêtre « Comparer les dossiers » ouverte.
    pub compare: Option<super::compare::CompareView>,
}

impl SessionTab {
    /// `None` = cet ordinateur. Habituellement : local à gauche, serveur à droite.
    pub fn new(
        id: u64,
        left: Option<ServerProfile>,
        right: Option<ServerProfile>,
        settings: &Settings,
        notify: Notify,
    ) -> Self {
        let known_hosts = settings.known_hosts_path();
        let timeout = Duration::from_secs(settings.connect_timeout_secs.max(1));
        let keepalive = settings.keepalive();
        // Dossier local de départ : celui du profil affiché en face, s'il y en a un.
        let local_dir = [&left, &right]
            .into_iter()
            .flatten()
            .map(|p| p.local_dir.trim().to_string())
            .find(|d| !d.is_empty());
        let mut tab = Self {
            id,
            panes: [
                PaneSlot::new(Side::Left, left, &known_hosts, timeout, keepalive),
                PaneSlot::new(Side::Right, right, &known_hosts, timeout, keepalive),
            ],
            transfers: {
                let t = TransferManager::new(notify.clone(), settings.conflict_policy);
                t.set_lanes(settings.parallel_transfers);
                t
            },
            prompts: VecDeque::new(),
            prompt_inputs: Vec::new(),
            prompt_fresh: true,
            log: Vec::new(),
            active_side: Side::Right,
            notify,
            known_hosts,
            connect_timeout: timeout,
            keepalive,
            drop_source: TransferEnd::local(),
            edits: Vec::new(),
            term: None,
            term_end: None,
            term_visible: false,
            layout: settings.layout(),
            leaf_rects: Vec::new(),
            hide_local: false,
            term_on_connect: false,
            compare: None,
        };
        tab.update_live();
        for side in Side::BOTH {
            if tab.pane(side).is_local() {
                let start = local_dir.as_deref().map(expand_tilde).unwrap_or_else(home_dir);
                tab.navigate_local(side, start);
                if tab.pane(side).view.path.as_os_str().is_empty() {
                    tab.navigate_local(side, home_dir());
                }
            } else {
                tab.connect(side);
            }
        }
        if tab.pane(Side::Right).is_local() && !tab.pane(Side::Left).is_local() {
            tab.active_side = Side::Left;
        }
        tab
    }

    pub fn pane(&self, side: Side) -> &PaneSlot {
        &self.panes[side.idx()]
    }

    pub fn pane_mut(&mut self, side: Side) -> &mut PaneSlot {
        &mut self.panes[side.idx()]
    }

    fn remotes(&self) -> impl Iterator<Item = &RemoteSide> {
        self.panes.iter().filter_map(|p| p.remote.as_ref())
    }

    pub fn title(&self) -> String {
        let names: Vec<String> = self.remotes().map(|r| r.profile.display_name()).collect();
        match names.len() {
            0 => "Local".into(),
            1 => names[0].clone(),
            _ => format!("{} ↔ {}", names[0], names[1]),
        }
    }

    pub fn tooltip(&self) -> String {
        format!("{}  |  {}", self.panes[0].target(), self.panes[1].target())
    }

    /// État global : déconnecté si un serveur l'est, en cours si l'un se connecte.
    pub fn overall_state(&self) -> ConnState {
        let mut st = ConnState::Connected;
        for r in self.remotes() {
            match r.state {
                ConnState::Disconnected(_) => return ConnState::Disconnected(None),
                ConnState::Connecting => st = ConnState::Connecting,
                ConnState::Connected => {}
            }
        }
        st
    }

    pub fn is_connected(&self) -> bool {
        self.overall_state() == ConnState::Connected
    }

    /// Extrémités dont les connexions de transfert restent ouvertes : les
    /// deux volets et les serveurs des fichiers en cours d'édition.
    fn update_live(&self) {
        let mut ids = vec![self.panes[0].end.id, self.panes[1].end.id];
        ids.extend(self.edits.iter().map(|e| e.end.id));
        self.transfers.set_live(&ids);
    }

    // ----- Connexions -----

    pub fn connect(&mut self, side: Side) {
        let notify = self.notify.clone();
        let slot = self.pane_mut(side);
        let Some(target) = &slot.end.remote else { return };
        let (params, auth) = (target.params.clone(), target.auth.clone());
        let Some(r) = slot.remote.as_mut() else { return };
        r.state = ConnState::Connecting;
        r.status = format!("Connexion à {}…", r.profile.target());
        r.session = Some(spawn_session(params, auth, notify));
        slot.view.loading = true;
        slot.view.error = None;
        let msg = r.status.clone();
        self.log(LogLevel::Info, msg);
    }

    pub fn disconnect(&mut self, side: Side) {
        let slot = self.pane_mut(side);
        let Some(r) = slot.remote.as_mut() else { return };
        r.session = None;
        r.state = ConnState::Disconnected(None);
        r.status = "Déconnecté".into();
        slot.view.loading = false;
        let msg = format!("Déconnecté de {}", r.profile.target());
        let id = slot.end.id;
        self.drop_prompts(PromptOrigin::Pane(id));
        self.log(LogLevel::Info, msg);
    }

    pub fn reconnect_all(&mut self) {
        for side in Side::BOTH {
            self.connect(side);
        }
        if let Some(t) = &mut self.term
            && !t.is_running()
        {
            self.drop_prompts(PromptOrigin::Terminal);
            if let Some(t) = &mut self.term {
                t.start();
            }
        }
    }

    pub fn disconnect_all(&mut self) {
        for side in Side::BOTH {
            self.disconnect(side);
        }
        if let Some(t) = &mut self.term {
            t.stop();
        }
        self.drop_prompts(PromptOrigin::Terminal);
    }

    // ----- Terminal -----

    /// Machines possibles pour le terminal : les serveurs des volets, puis
    /// cet ordinateur.
    pub fn terminal_targets(&self) -> Vec<(Option<u64>, String)> {
        let mut v: Vec<(Option<u64>, String)> = Vec::new();
        for p in &self.panes {
            if let Some(r) = &p.remote
                && !v.iter().any(|(id, _)| *id == Some(p.end.id))
            {
                v.push((Some(p.end.id), format!("🖥 {}", r.profile.display_name())));
            }
        }
        if crate::shell::LOCAL_AVAILABLE {
            v.push((None, "💻 Cet ordinateur".into()));
        }
        v
    }

    /// Cible par défaut : le serveur du volet actif, sinon celui de l'autre
    /// volet, sinon cet ordinateur.
    fn default_terminal_target(&self) -> Option<u64> {
        [self.active_side, self.active_side.other()]
            .into_iter()
            .map(|s| self.pane(s))
            .find(|p| p.remote.is_some())
            .map(|p| p.end.id)
    }

    /// Ouvre le terminal sur une cible (`None` dans `target` : cible par défaut).
    /// Renvoie une erreur à afficher si aucune cible n'est possible.
    pub fn open_terminal(&mut self, target: Option<Option<u64>>) -> Result<(), String> {
        let end_id = target.unwrap_or_else(|| self.default_terminal_target());
        let (target, auth) = match end_id {
            Some(id) => {
                let slot = self.panes.iter().find(|p| p.end.id == id).ok_or("Ce volet n'existe plus.")?;
                let (Some(r), Some(remote)) = (&slot.remote, &slot.end.remote) else {
                    return Err("Ce volet n'affiche pas de serveur.".into());
                };
                (TermTarget::Ssh(Box::new(r.profile.clone())), remote.auth.clone())
            }
            None if crate::shell::LOCAL_AVAILABLE => (TermTarget::Local, Arc::new(AuthCache::default())),
            None => return Err("Le terminal local n'est pas encore disponible sur ce système.".into()),
        };
        self.drop_prompts(PromptOrigin::Terminal);
        self.term = Some(TermTab::with_auth(
            self.id,
            target,
            self.known_hosts.clone(),
            self.connect_timeout,
            self.keepalive,
            auth,
            self.notify.clone(),
        ));
        self.term_end = end_id;
        self.show_terminal();
        Ok(())
    }

    /// Rend le terminal visible ; les deux volets reprennent des largeurs égales.
    fn show_terminal(&mut self) {
        self.term_visible = true;
        self.layout.equalize_explorers();
        if let Some(t) = &mut self.term {
            t.focus();
        }
    }

    /// Le volet local peut être masqué : terminal affiché, un volet local et
    /// un volet distant.
    pub fn can_hide_local(&self) -> bool {
        self.term_visible && self.panes.iter().filter(|p| p.is_local()).count() == 1
    }

    /// Volet masqué (le volet local, si demandé et possible).
    pub fn hidden_side(&self) -> Option<Side> {
        if !self.hide_local || !self.can_hide_local() {
            return None;
        }
        Side::BOTH.into_iter().find(|s| self.pane(*s).is_local())
    }

    /// Affiche ou masque le terminal (la session continue, masquée).
    pub fn toggle_terminal(&mut self) -> Result<(), String> {
        if self.term.is_some() {
            if self.term_visible {
                self.term_visible = false;
            } else {
                self.show_terminal();
            }
            Ok(())
        } else {
            self.open_terminal(None)
        }
    }

    pub fn close_terminal(&mut self) {
        self.term = None;
        self.term_end = None;
        self.term_visible = false;
        self.drop_prompts(PromptOrigin::Terminal);
    }

    /// Dossier affiché du côté du terminal, pour y aller par `cd`.
    pub fn terminal_dir(&self) -> Option<String> {
        let slot = match self.term_end {
            Some(id) => self.panes.iter().find(|p| p.end.id == id)?,
            // Terminal local : le volet local actif, sinon l'autre.
            None => [self.active_side, self.active_side.other()].into_iter().map(|s| self.pane(s)).find(|p| p.is_local())?,
        };
        let path = &slot.view.path;
        (slot.is_ready() && !path.as_os_str().is_empty())
            .then(|| if slot.is_local() { path.to_string_lossy().into_owned() } else { crate::rpath::text(path) })
    }

    /// Une nouvelle session de terminal a été lancée depuis sa barre d'outils.
    pub fn terminal_restarted(&mut self) {
        self.drop_prompts(PromptOrigin::Terminal);
    }

    /// Change ce qu'affiche un volet : cet ordinateur (`None`) ou un serveur.
    pub fn set_location(&mut self, side: Side, profile: Option<ServerProfile>) {
        self.compare = None;
        let old = self.pane(side).end.id;
        self.drop_prompts(PromptOrigin::Pane(old));
        let what = profile.as_ref().map(|p| p.display_name()).unwrap_or_else(|| "cet ordinateur".into());
        self.panes[side.idx()] = PaneSlot::new(side, profile, &self.known_hosts, self.connect_timeout, self.keepalive);
        self.update_live();
        self.log(LogLevel::Info, format!("Volet {} : {what}", side.name()));
        if self.pane(side).is_local() {
            // Même dossier que l'autre volet s'il est local, sinon le dossier personnel.
            let other = self.pane(side.other());
            let start = if other.is_local() { other.view.path.clone() } else { home_dir() };
            self.navigate_local(side, start);
        } else {
            self.connect(side);
        }
        self.active_side = side;
    }

    /// Échange les deux volets : chacun garde sa connexion, son dossier et
    /// sa sélection.
    pub fn swap_panes(&mut self) {
        // La comparaison ouverte ne correspond plus aux côtés.
        self.compare = None;
        self.panes.swap(0, 1);
        for side in Side::BOTH {
            self.panes[side.idx()].view.side = side;
        }
        self.active_side = self.active_side.other();
        // Chaque volet garde sa largeur (explorateurs voisins).
        if let Some(r) = self.layout.explorers_ratio() {
            *r = 1.0 - *r;
        }
        let msg = format!("Volets inversés : {} | {}", self.panes[0].label(), self.panes[1].label());
        self.log(LogLevel::Info, msg);
    }

    /// Abandonne les questions d'une origine (leur thread reçoit « Annuler »).
    fn drop_prompts(&mut self, origin: PromptOrigin) {
        let front_dropped = self.prompts.front().is_some_and(|p| p.origin == origin);
        self.prompts.retain(|p| p.origin != origin);
        if front_dropped {
            self.prompt_inputs.clear();
            self.prompt_fresh = true;
        }
    }

    pub fn log(&mut self, level: LogLevel, text: impl Into<String>) {
        self.log.push(LogLine { time: Local::now().format("%H:%M:%S").to_string(), level, text: text.into() });
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }

    pub fn set_policy(&self, policy: ConflictPolicy) {
        self.transfers.set_policy(policy);
    }

    fn send(&mut self, side: Side, cmd: BrowseCmd) -> bool {
        match &self.pane(side).remote {
            Some(RemoteSide { session: Some(s), state: ConnState::Connected, .. }) => s.send(cmd),
            _ => false,
        }
    }

    /// Traite les événements des threads réseau. Renvoie un message à
    /// afficher dans la barre d'état (texte, erreur ?) s'il y a lieu.
    pub fn poll(&mut self) -> Option<(String, bool)> {
        let mut flash = None;
        if let Some(t) = &mut self.term {
            if let Some(f) = t.poll().pop() {
                flash = Some(f);
            }
            // Les questions du terminal passent par la file de l'onglet.
            let label = format!("Terminal — {}", t.name());
            let moved: Vec<_> = t.prompts.drain(..).collect();
            for req in moved {
                if self.prompts.is_empty() {
                    self.prompt_inputs.clear();
                    self.prompt_fresh = true;
                }
                self.prompts.push_back(PendingPrompt { origin: PromptOrigin::Terminal, label: label.clone(), req });
            }
        }
        let mut events: Vec<(Option<Side>, SessionEvent)> = Vec::new();
        for side in Side::BOTH {
            if let Some(RemoteSide { session: Some(s), .. }) = &self.pane(side).remote {
                while let Ok(ev) = s.events.try_recv() {
                    events.push((Some(side), ev));
                }
            }
        }
        while let Ok(ev) = self.transfers.events.try_recv() {
            events.push((None, ev));
        }
        for (side, ev) in events {
            if let Some(f) = self.handle_event(side, ev) {
                flash = Some(f);
            }
        }
        flash
    }

    fn handle_event(&mut self, side: Option<Side>, ev: SessionEvent) -> Option<(String, bool)> {
        match (side, ev) {
            (Some(side), SessionEvent::Status(s)) => {
                if let Some(r) = self.pane_mut(side).remote.as_mut()
                    && r.state == ConnState::Connecting
                {
                    r.status = s.clone();
                }
                self.log(LogLevel::Info, s);
            }
            (None, SessionEvent::Status(s)) | (_, SessionEvent::Log(s)) => self.log(LogLevel::Info, s),
            (Some(side), SessionEvent::Connected { home }) => {
                let slot = self.pane_mut(side);
                let r = slot.remote.as_mut()?;
                r.state = ConnState::Connected;
                r.status = format!("Connecté à {}", r.profile.target());
                r.home = Some(home.clone());
                let dir = r.profile.remote_dir.trim().to_string();
                let msg = r.status.clone();
                let target = if slot.view.path.as_os_str().is_empty() {
                    if dir.is_empty() || dir == "~" {
                        home
                    } else if let Some(rest) = dir.strip_prefix("~/") {
                        crate::rpath::join(&home, rest)
                    } else {
                        PathBuf::from(dir)
                    }
                } else {
                    // Reconnexion : on reste où l'on était.
                    slot.view.path.clone()
                };
                self.log(LogLevel::Ok, msg);
                self.navigate_remote(side, target);
                if std::mem::take(&mut self.term_on_connect) && self.term.is_none() {
                    let id = self.pane(side).end.id;
                    if let Err(e) = self.open_terminal(Some(Some(id))) {
                        return Some((e, true));
                    }
                }
            }
            (Some(side), SessionEvent::Listing { path, entries }) => {
                self.pane_mut(side).view.set_listing(path, entries);
            }
            (Some(side), SessionEvent::ListError { path, error }) => {
                self.log(LogLevel::Error, error.clone());
                let slot = self.pane_mut(side);
                slot.view.loading = false;
                if slot.view.path.as_os_str().is_empty() {
                    // Dossier initial inaccessible : repli sur le dossier personnel.
                    let home = slot.remote.as_ref().and_then(|r| r.home.clone()).filter(|h| *h != path);
                    if let Some(home) = home {
                        self.navigate_remote(side, home);
                    }
                } else {
                    slot.view.requested = slot.view.path.clone();
                    slot.view.path_edit = slot.view.path.display().to_string();
                    slot.view.error = Some(error.clone());
                }
                return Some((error, true));
            }
            (Some(side), SessionEvent::OpDone(msg)) => {
                self.log(LogLevel::Ok, msg);
                self.refresh_same_place(side);
            }
            (Some(side), SessionEvent::OpError(msg)) => {
                self.log(LogLevel::Error, msg.clone());
                self.refresh_same_place(side);
                return Some((msg, true));
            }
            (side, SessionEvent::Prompt(req)) => {
                let (origin, label) = match side {
                    Some(s) => (PromptOrigin::Pane(self.pane(s).end.id), self.pane(s).label().to_string()),
                    None => (PromptOrigin::Transfers, "Transferts".to_string()),
                };
                if self.prompts.is_empty() {
                    self.prompt_inputs.clear();
                    self.prompt_fresh = true;
                }
                self.prompts.push_back(PendingPrompt { origin, label, req });
            }
            (_, SessionEvent::TransferFinished { job_id, dst, dst_dir }) => {
                for side in Side::BOTH {
                    let slot = self.pane(side);
                    if slot.end.same_place(&dst) && slot.view.path == dst_dir {
                        self.refresh(side);
                    }
                }
                return self.log_job(job_id);
            }
            (Some(side), SessionEvent::Disconnected(err)) => {
                let slot = self.pane_mut(side);
                let id = slot.end.id;
                slot.view.loading = false;
                // Affiché dans le volet jusqu'au prochain affichage réussi.
                slot.view.error = err.clone();
                let r = slot.remote.as_mut()?;
                r.session = None;
                r.status = if err.is_some() { "Déconnecté (erreur)".into() } else { "Déconnecté".into() };
                r.state = ConnState::Disconnected(err.clone());
                let target = r.profile.target();
                // Les questions de cette connexion n'ont plus d'objet.
                self.drop_prompts(PromptOrigin::Pane(id));
                match err {
                    Some(e) => self.log(LogLevel::Error, format!("{target} : {e}")),
                    None => self.log(LogLevel::Info, format!("Déconnecté de {target}")),
                }
            }
            // Événements de navigation venant de la file de transferts : sans objet.
            (None, _) => {}
        }
        None
    }

    fn log_job(&mut self, job_id: u64) -> Option<(String, bool)> {
        let job = self.transfers.jobs().iter().find(|j| j.id == job_id).cloned()?;
        let p = job.progress();
        let what = job.direction.noun();
        match &p.state {
            JobState::Done => self.log(
                LogLevel::Ok,
                format!(
                    "{what} terminé : {} ({} fichier(s), {}{})",
                    job.label,
                    p.done_files,
                    fsentry::format_size(p.total_bytes),
                    if p.skipped_files > 0 { format!(", {} ignoré(s)", p.skipped_files) } else { String::new() }
                ),
            ),
            JobState::Failed(e) => {
                for err in &p.errors {
                    self.log(LogLevel::Error, err.clone());
                }
                self.log(LogLevel::Error, format!("{what} en échec : {} — {e}", job.label));
                return Some((format!("{what} en échec : {}", job.label), true));
            }
            JobState::Cancelled => self.log(LogLevel::Info, format!("{what} annulé : {}", job.label)),
            _ => {}
        }
        None
    }

    // ----- Navigation -----

    pub fn navigate(&mut self, side: Side, path: PathBuf) {
        if self.pane(side).is_local() {
            self.navigate_local(side, path);
        } else {
            self.navigate_remote(side, path);
        }
    }

    pub fn navigate_local(&mut self, side: Side, path: PathBuf) {
        match fsentry::list_local(&path) {
            Ok(entries) => {
                let path = crate::sys::canonical(&path);
                self.pane_mut(side).view.set_listing(path, entries);
            }
            Err(e) => {
                let msg = format!("{} : {e}", path.display());
                let view = &mut self.pane_mut(side).view;
                view.error = Some(msg.clone());
                view.path_edit = view.path.display().to_string();
                self.log(LogLevel::Error, msg);
            }
        }
    }

    fn navigate_remote(&mut self, side: Side, path: PathBuf) {
        let path = crate::rpath::normalize(&path);
        let view = &mut self.pane_mut(side).view;
        view.requested = path.clone();
        view.loading = true;
        if !self.send(side, BrowseCmd::List(path)) {
            self.pane_mut(side).view.loading = false;
        }
    }

    pub fn refresh(&mut self, side: Side) {
        let view = &self.pane(side).view;
        let p = if self.pane(side).is_local() { view.path.clone() } else { view.requested.clone() };
        if !p.as_os_str().is_empty() {
            self.navigate(side, p);
        }
    }

    /// Rafraîchit le volet, et l'autre s'il montre le même dossier au même endroit.
    fn refresh_same_place(&mut self, side: Side) {
        self.refresh(side);
        let (a, b) = (self.pane(side), self.pane(side.other()));
        if a.end.same_place(&b.end) && a.view.path == b.view.path {
            self.refresh(side.other());
        }
    }

    pub fn up(&mut self, side: Side) {
        if let Some(p) = self.pane(side).view.path.parent().map(Path::to_path_buf) {
            self.navigate(side, p);
        }
    }

    pub fn home(&mut self, side: Side) {
        let p = match &self.pane(side).remote {
            None => home_dir(),
            Some(r) => r.home.clone().unwrap_or_else(|| PathBuf::from("/")),
        };
        self.navigate(side, p);
    }

    // ----- Opérations sur les fichiers (renvoient un message d'erreur) -----

    pub fn mkdir(&mut self, side: Side, name: &str) -> Option<String> {
        let local = self.pane(side).is_local();
        let full = crate::rpath::join_on(!local, &self.pane(side).view.path, name);
        if !local {
            self.send(side, BrowseCmd::Mkdir(full));
            return None;
        }
        match std::fs::create_dir(&full) {
            Ok(()) => {
                self.log(LogLevel::Ok, format!("Dossier créé : {}", full.display()));
                self.refresh_same_place(side);
                None
            }
            Err(e) => Some(format!("{} : {e}", full.display())),
        }
    }

    pub fn rename(&mut self, side: Side, from: PathBuf, to: PathBuf) -> Option<String> {
        if !self.pane(side).is_local() {
            // `with_file_name` du dialogue : `\` sous Windows.
            self.send(side, BrowseCmd::Rename { from, to: crate::rpath::fix(to) });
            return None;
        }
        if to.exists() {
            return Some(format!("{} existe déjà", to.display()));
        }
        if let Err(e) = std::fs::rename(&from, &to) {
            return Some(format!("Renommage : {e}"));
        }
        self.log(LogLevel::Ok, format!("Renommé : {} ➡ {}", from.display(), to.display()));
        self.refresh_same_place(side);
        None
    }

    pub fn delete(&mut self, side: Side, paths: Vec<PathBuf>) -> Option<String> {
        if !self.pane(side).is_local() {
            self.send(side, BrowseCmd::Delete(paths));
            return None;
        }
        let mut errors = Vec::new();
        for p in &paths {
            let res = match std::fs::symlink_metadata(p) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(p),
                Ok(_) => std::fs::remove_file(p),
                Err(e) => Err(e),
            };
            if let Err(e) = res {
                errors.push(format!("{} : {e}", p.display()));
            }
        }
        for e in &errors {
            self.log(LogLevel::Error, e.clone());
        }
        self.log(LogLevel::Ok, format!("{} élément(s) supprimé(s)", paths.len() - errors.len()));
        self.refresh_same_place(side);
        errors.into_iter().next()
    }

    pub fn chmod(&mut self, side: Side, path: PathBuf, mode: u32) -> Option<String> {
        if !self.pane(side).is_local() {
            self.send(side, BrowseCmd::Chmod { path, mode });
            return None;
        }
        match crate::sys::set_mode(&path, mode) {
            Ok(()) => {
                self.refresh_same_place(side);
                None
            }
            Err(e) => Some(format!("{} : {e}", path.display())),
        }
    }

    // ----- Transferts -----

    /// Sens d'un transfert partant du volet `from` vers l'autre, s'il est possible.
    pub fn direction_from(&self, from: Side) -> Option<Direction> {
        Direction::between(&self.pane(from).end, &self.pane(from.other()).end)
    }

    /// Libellé du bouton de transfert d'un volet, bulle d'aide, et disponibilité.
    pub fn transfer_ui(&self, from: Side) -> (&'static str, String, bool) {
        let (src, dst) = (self.pane(from), self.pane(from.other()));
        let ready = src.is_ready() && dst.is_ready();
        match self.direction_from(from) {
            None => ("Copier", "Les deux volets sont locaux : choisissez un serveur dans l'un d'eux.".into(), false),
            Some(d) => {
                let verb = match d {
                    Direction::Upload => "Envoyer",
                    Direction::Download => "Télécharger",
                    Direction::Relay => "Copier",
                };
                let tip = format!(
                    "{verb} la sélection vers {} : {}",
                    dst.label(),
                    if dst.view.path.as_os_str().is_empty() { "…".into() } else { dst.view.path.display().to_string() }
                );
                (verb, tip, ready)
            }
        }
    }

    /// Transfère `sources` (chemins du volet `from`) vers le dossier affiché
    /// en face, ou vers `dst_dir`. Renvoie un message d'erreur éventuel.
    pub fn transfer(&mut self, from: Side, sources: Vec<PathBuf>, dst_dir: Option<PathBuf>) -> Option<String> {
        if sources.is_empty() {
            return None;
        }
        let (src, dst) = (self.pane(from), self.pane(from.other()));
        let Some(direction) = self.direction_from(from) else {
            return Some("Copie locale non prise en charge : choisissez un serveur dans l'un des volets.".into());
        };
        if !src.is_ready() || !dst.is_ready() {
            return Some("Les deux volets doivent être connectés.".into());
        }
        let dst_dir = dst_dir.unwrap_or_else(|| dst.view.path.clone());
        if dst_dir.as_os_str().is_empty() {
            return None;
        }
        if src.end.same_place(&dst.end) {
            if let Some(s) = sources.iter().find(|s| dst_dir.starts_with(s)) {
                return Some(format!("Impossible de copier {} dans lui-même.", s.display()));
            }
            if sources.iter().all(|s| s.parent() == Some(dst_dir.as_path())) {
                return Some("La source et la destination sont le même dossier.".into());
            }
        }
        let (src_end, dst_end) = (src.end.clone(), dst.end.clone());
        let n = sources.len();
        let msg = format!("{} de {n} élément(s) vers {} : {}", direction.noun(), dst_end.label, dst_dir.display());
        self.transfers
            .enqueue(src_end, dst_end, sources.into_iter().map(|src| TransferItem { src }).collect(), dst_dir);
        self.log(LogLevel::Info, msg);
        None
    }

    /// Fichiers déposés depuis le gestionnaire de fichiers : envoyés vers le
    /// volet distant actif (ou l'autre volet s'il est le seul distant).
    pub fn upload_dropped(&mut self, paths: Vec<PathBuf>) -> Result<String, String> {
        let side = [self.active_side, self.active_side.other()]
            .into_iter()
            .find(|s| !self.pane(*s).is_local() && self.pane(*s).is_ready())
            .ok_or_else(|| "Aucun volet connecté à un serveur pour recevoir ces fichiers.".to_string())?;
        let dst = self.pane(side);
        let (end, dir, label) = (dst.end.clone(), dst.view.path.clone(), dst.label().to_string());
        let n = paths.len();
        self.transfers
            .enqueue(self.drop_source.clone(), end, paths.into_iter().map(|src| TransferItem { src }).collect(), dir.clone());
        self.log(LogLevel::Info, format!("Envoi de {n} élément(s) vers {label} : {}", dir.display()));
        Ok(format!("{n} élément(s) ajouté(s) à la file d'envoi vers {label}"))
    }
}

// ----- Édition de fichiers distants -----

impl SessionTab {
    /// Ouvre un fichier distant du volet `side` dans l'éditeur local.
    pub fn edit_remote(&mut self, side: Side, path: PathBuf) -> Option<String> {
        let slot = self.pane(side);
        if slot.is_local() || !slot.is_ready() {
            return Some("Le volet doit être connecté à un serveur.".into());
        }
        if let Some(e) = self.edits.iter().find(|e| e.end.id == slot.end.id && e.remote_path == path) {
            return Some(format!("{} est déjà ouvert (onglet « Éditions »).", e.file_name()));
        }
        let end = slot.end.clone();
        match EditSession::start(end, path.clone(), &edit::cache_root(), &mut self.transfers) {
            Ok(e) => {
                self.log(LogLevel::Info, format!("Édition de {} : téléchargement…", path.display()));
                self.edits.push(e);
                self.update_live();
                None
            }
            Err(e) => Some(e),
        }
    }

    /// Suit les éditions en cours. Renvoie les messages à afficher.
    pub fn poll_edits(&mut self, editor: &str) -> Vec<(String, bool)> {
        let mut flashes = Vec::new();
        let mut logs = Vec::new();
        for e in &mut self.edits {
            let Some(ev) = e.poll(&mut self.transfers) else { continue };
            let name = e.file_name();
            let server = e.end.label.clone();
            match ev {
                EditEvent::Opened => match edit::open_in_editor(editor, &e.local_path) {
                    Ok(()) => logs.push((LogLevel::Ok, format!("{name} ouvert dans l'éditeur (copie : {})", e.local_path.display()))),
                    Err(err) => {
                        logs.push((LogLevel::Error, err.clone()));
                        flashes.push((format!("{err}. Réglez l'éditeur dans Fichier > Préférences."), true));
                    }
                },
                EditEvent::Uploaded => {
                    logs.push((LogLevel::Ok, format!("{name} enregistré sur {server} : {}", e.remote_path.display())));
                    flashes.push((format!("{name} enregistré sur {server}"), false));
                }
                EditEvent::UploadCancelled => {
                    let msg = format!("{name} : modification non envoyée (fichier modifié sur {server})");
                    logs.push((LogLevel::Error, msg.clone()));
                    flashes.push((msg, true));
                }
                EditEvent::UploadFailed(err) => {
                    let msg = format!("{name} : envoi impossible — {err}");
                    logs.push((LogLevel::Error, msg.clone()));
                    flashes.push((msg, true));
                }
                EditEvent::DownloadFailed(err) => {
                    let msg = format!("{name} : ouverture impossible — {err}");
                    logs.push((LogLevel::Error, msg.clone()));
                    flashes.push((msg, true));
                }
            }
        }
        for (level, text) in logs {
            self.log(level, text);
        }
        flashes
    }

    /// Des éditions sont-elles surveillées (rafraîchissement périodique) ?
    pub fn has_live_edits(&self) -> bool {
        self.edits.iter().any(|e| !matches!(e.state, EditState::Failed(_)))
    }

    pub fn reopen_edit(&mut self, id: u64, editor: &str) -> Option<String> {
        let e = self.edits.iter().find(|e| e.id == id)?;
        if e.state != EditState::Watching && !matches!(e.state, EditState::Uploading(_)) {
            return Some("Le fichier n'est pas encore téléchargé.".into());
        }
        edit::open_in_editor(editor, &e.local_path).err()
    }

    pub fn send_edit(&mut self, id: u64) {
        if let Some(e) = self.edits.iter_mut().find(|e| e.id == id) {
            e.send_now(&mut self.transfers, true);
        }
    }

    /// Arrête le suivi. La copie locale est supprimée sauf si elle contient
    /// des modifications non envoyées.
    pub fn stop_edit(&mut self, id: u64) {
        let Some(pos) = self.edits.iter().position(|e| e.id == id) else { return };
        let e = self.edits.remove(pos);
        match e.cleanup() {
            Some(kept) => self.log(
                LogLevel::Error,
                format!("{} : modifications non envoyées, copie conservée dans {}", e.file_name(), kept.display()),
            ),
            None => self.log(LogLevel::Info, format!("Fin de l'édition de {}", e.file_name())),
        }
        self.update_live();
    }
}

impl Drop for SessionTab {
    fn drop(&mut self) {
        for e in &self.edits {
            let _ = e.cleanup();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_keeps_each_pane_whole() {
        // Chemin résolu comme le fait le volet (macOS : /var est un lien vers
        // /private/var ; Windows : sans préfixe \\?\).
        let base = crate::sys::canonical(&std::env::temp_dir()).join(format!("oxyterm-swap-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut tab = SessionTab::new(1, None, None, &Settings::default(), Arc::new(|| {}));
        tab.navigate_local(Side::Left, a.clone());
        tab.navigate_local(Side::Right, b.clone());
        tab.active_side = Side::Left;
        let ids = [tab.panes[0].end.id, tab.panes[1].end.id];

        tab.swap_panes();
        assert_eq!(tab.pane(Side::Left).view.path, b);
        assert_eq!(tab.pane(Side::Right).view.path, a);
        assert_eq!(tab.pane(Side::Left).view.side, Side::Left);
        assert_eq!(tab.pane(Side::Right).view.side, Side::Right);
        assert_eq!([tab.panes[0].end.id, tab.panes[1].end.id], [ids[1], ids[0]]);
        assert_eq!(tab.active_side, Side::Right, "le volet actif suit son contenu");

        tab.swap_panes();
        assert_eq!(tab.pane(Side::Left).view.path, a);

        // Terminal : sans serveur, seule cette machine est proposée, et `cd`
        // vise le volet local actif. (Aucun shell n'est lancé ici.)
        assert_eq!(tab.default_terminal_target(), None);
        assert_eq!(tab.terminal_targets().iter().map(|t| t.0).collect::<Vec<_>>(), [None][..usize::from(crate::shell::LOCAL_AVAILABLE)]);
        tab.active_side = Side::Right;
        assert_eq!(tab.terminal_dir().as_deref(), b.to_str());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Une comparaison ouverte n'est plus valable après une inversion des
    /// volets ou un changement de machine (sinon une copie partirait dans
    /// le mauvais sens).
    #[test]
    fn panes_change_invalidates_comparison() {
        let base = std::env::temp_dir().join(format!("oxyterm-cmpinv-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut tab = SessionTab::new(1, None, None, &Settings::default(), Arc::new(|| {}));
        tab.navigate_local(Side::Left, a.clone());
        tab.navigate_local(Side::Right, b.clone());
        let view = super::super::compare::CompareView::start(&tab, Arc::new(|| {})).unwrap();
        assert!(view.still_matches(&tab));
        tab.compare = Some(view);
        tab.swap_panes();
        assert!(tab.compare.is_none(), "inversion : fenêtre fermée");
        let view = super::super::compare::CompareView::start(&tab, Arc::new(|| {})).unwrap();
        // Même si la fenêtre était restée ouverte, la copie serait refusée.
        tab.swap_panes();
        assert!(!view.still_matches(&tab));
        tab.compare = Some(view);
        tab.set_location(Side::Left, None);
        assert!(tab.compare.is_none(), "changement de machine : fenêtre fermée");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_pane_hides_only_beside_a_terminal_and_a_server() {
        // Serveur injoignable (port 1) : la connexion échoue aussitôt, sans
        // toucher au known_hosts de l'utilisateur.
        let settings = Settings { known_hosts: Some(std::env::temp_dir().join("oxyterm-none-known_hosts")), ..Settings::default() };
        let mut server = ServerProfile::new(7);
        server.host = "127.0.0.1".into();
        server.port = 1;
        let mut tab = SessionTab::new(1, None, Some(server.clone()), &settings, Arc::new(|| {}));
        tab.hide_local = true;
        assert_eq!(tab.hidden_side(), None, "sans terminal, les deux volets restent");
        tab.term_visible = true;
        assert_eq!(tab.hidden_side(), Some(Side::Left));
        *tab.layout.explorers_ratio().unwrap() = 0.3;
        tab.swap_panes();
        assert_eq!(tab.hidden_side(), Some(Side::Right), "le volet local reste masqué après inversion");
        assert!((*tab.layout.explorers_ratio().unwrap() - 0.7).abs() < 1e-6, "chaque volet garde sa largeur");
        // Deux volets locaux : rien à masquer.
        tab.set_location(Side::Left, None);
        assert_eq!(tab.hidden_side(), None);
        tab.set_location(Side::Left, Some(server));
        tab.set_location(Side::Right, None);
        assert_eq!(tab.hidden_side(), Some(Side::Right));
    }
}
