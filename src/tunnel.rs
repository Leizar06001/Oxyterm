//! Tunnels SSH, comme `ssh -L`, `ssh -R` et `ssh -D` :
//!
//! - **local** : un port de cette machine mène, via le serveur, à une
//!   destination vue depuis le serveur ;
//! - **distant** : un port ouvert sur le serveur mène à une destination vue
//!   depuis cette machine ;
//! - **dynamique** : un proxy SOCKS (4a et 5) local ; chaque connexion part
//!   du serveur vers la destination demandée par le client.
//!
//! Chaque tunnel a son thread et sa connexion SSH, en mode non bloquant :
//! une seule boucle attend (`poll`) sur la socket SSH, l'écoute locale et
//! toutes les connexions, et fait circuler les données dans les deux sens.
//! Contraintes de libssh2 respectées ici : une seule ouverture de canal à la
//! fois par session, et toute opération interrompue (EAGAIN) est rappelée
//! avec les mêmes arguments.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use ssh2::{BlockDirections, Channel, ErrorCode, Session};

use crate::prompt::{PromptKind, PromptReply, PromptRequest, Prompter};
use crate::session::{Notify, SessionEvent};
use crate::ssh::{self, AuthCache, ConnectParams};
use crate::sys;

/// Données en attente par sens et par connexion.
const BUF_CAP: usize = 256 * 1024;
const READ_CHUNK: usize = 32 * 1024;
const MAX_CONNS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TunnelKind {
    #[default]
    Local,
    Remote,
    Dynamic,
}

impl TunnelKind {
    pub const ALL: [TunnelKind; 3] = [TunnelKind::Local, TunnelKind::Remote, TunnelKind::Dynamic];

    pub fn label(self) -> &'static str {
        match self {
            TunnelKind::Local => "Local (-L)",
            TunnelKind::Remote => "Distant (-R)",
            TunnelKind::Dynamic => "Dynamique, proxy SOCKS (-D)",
        }
    }
}

/// Tunnel enregistré dans la configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TunnelSpec {
    pub id: u64,
    pub name: String,
    pub kind: TunnelKind,
    /// Serveur SSH (identifiant du profil).
    pub server_id: u64,
    /// Adresse d'écoute : sur cette machine (local, dynamique) ou sur le
    /// serveur (distant).
    pub listen_host: String,
    pub listen_port: u16,
    /// Destination : vue depuis le serveur (local) ou depuis cette machine
    /// (distant). Inutilisée pour un tunnel dynamique.
    pub dest_host: String,
    pub dest_port: u16,
    /// Démarrer au lancement d'Oxyterm.
    pub autostart: bool,
}

impl Default for TunnelSpec {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            kind: TunnelKind::Local,
            server_id: 0,
            listen_host: "127.0.0.1".into(),
            listen_port: 0,
            dest_host: "localhost".into(),
            dest_port: 0,
            autostart: false,
        }
    }
}

impl TunnelSpec {
    /// Écoute accessible depuis d'autres machines que celle qui écoute.
    pub fn listens_publicly(&self) -> bool {
        !is_loopback_name(&self.listen_host)
    }

    /// Description courte, par exemple `127.0.0.1:8080 → db:5432`.
    pub fn summary(&self, server: &str) -> String {
        let listen = format!("{}:{}", self.listen_host, self.listen_port);
        let dest = format!("{}:{}", self.dest_host, self.dest_port);
        match self.kind {
            TunnelKind::Local => format!("{listen} ➡ {dest} (via {server})"),
            TunnelKind::Remote => format!("{server} {listen} ➡ {dest} (cette machine)"),
            TunnelKind::Dynamic => format!("SOCKS sur {listen} (sortie par {server})"),
        }
    }
}

fn is_loopback_name(host: &str) -> bool {
    let h = host.trim();
    h.eq_ignore_ascii_case("localhost") || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[derive(Clone, Debug, PartialEq)]
pub enum TunnelStatus {
    Stopped,
    Connecting,
    Running,
    Failed(String),
}

impl TunnelStatus {
    /// En connexion ou actif.
    pub fn is_active(&self) -> bool {
        matches!(self, TunnelStatus::Connecting | TunnelStatus::Running)
    }
}

/// État d'un tunnel, lu par l'interface.
#[derive(Clone, Debug)]
pub struct TunnelInfo {
    pub status: TunnelStatus,
    /// Connexions ouvertes.
    pub active: usize,
    /// Connexions depuis le démarrage.
    pub total: u64,
    /// Octets envoyés vers le serveur / reçus du serveur.
    pub sent: u64,
    pub received: u64,
    /// Port effectivement ouvert (utile si 0 a été demandé).
    pub port: Option<u16>,
}

impl Default for TunnelInfo {
    fn default() -> Self {
        Self { status: TunnelStatus::Connecting, active: 0, total: 0, sent: 0, received: 0, port: None }
    }
}

struct TunnelHandle {
    stop: Arc<AtomicBool>,
    info: Arc<Mutex<TunnelInfo>>,
    events: Receiver<SessionEvent>,
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Tunnels démarrés. Leurs questions (clé d'hôte, phrase de passe…) et leur
/// journal se lisent avec [`TunnelManager::drain_events`].
pub struct TunnelManager {
    running: HashMap<u64, TunnelHandle>,
    /// Identifiants validés, par serveur : partagés entre ses tunnels.
    auth: HashMap<u64, ServerAuth>,
    notify: Notify,
}

/// Authentification partagée par les tunnels d'un même serveur. Les
/// connexions passent une à une (`gate`) : quand plusieurs tunnels démarrent
/// ensemble, seul le premier pose les questions, les suivants profitent des
/// réponses mémorisées.
#[derive(Clone, Default)]
struct ServerAuth {
    cache: Arc<AuthCache>,
    gate: Arc<Mutex<()>>,
}

impl TunnelManager {
    pub fn new(notify: Notify) -> Self {
        Self { running: HashMap::new(), auth: HashMap::new(), notify }
    }

    /// Démarre (ou redémarre) un tunnel.
    pub fn start(&mut self, spec: &TunnelSpec, params: ConnectParams) {
        self.running.remove(&spec.id);
        let auth = self.auth.entry(spec.server_id).or_default().clone();
        let stop = Arc::new(AtomicBool::new(false));
        let info = Arc::new(Mutex::new(TunnelInfo::default()));
        let (tx, events) = mpsc::channel();
        let worker = Worker {
            spec: spec.clone(),
            params,
            auth,
            prompter: StopPrompter { tx: tx.clone(), notify: self.notify.clone(), stop: stop.clone() },
            events: tx,
            notify: self.notify.clone(),
            stop: stop.clone(),
            info: info.clone(),
        };
        let name = format!("tunnel-{}", spec.id);
        if let Err(e) = thread::Builder::new().name(name).spawn(move || worker.run()) {
            lock(&info).status = TunnelStatus::Failed(format!("Création du thread : {e}"));
        }
        self.running.insert(spec.id, TunnelHandle { stop, info, events });
    }

    /// Arrête un tunnel. Ses questions en attente doivent être abandonnées
    /// (leur réponse n'est plus attendue).
    pub fn stop(&mut self, id: u64) {
        self.running.remove(&id);
    }

    /// Oublie un tunnel arrêté ou en échec.
    pub fn forget(&mut self, id: u64) {
        if self.running.get(&id).is_some_and(|h| !lock(&h.info).status.is_active()) {
            self.running.remove(&id);
        }
    }

    /// Événements reçus des tunnels, avec l'identifiant de chacun.
    pub fn drain_events(&mut self) -> Vec<(u64, SessionEvent)> {
        let mut out = Vec::new();
        for (&id, h) in &self.running {
            while let Ok(ev) = h.events.try_recv() {
                out.push((id, ev));
            }
        }
        out
    }

    pub fn stop_all(&mut self) {
        self.running.clear();
    }

    /// État du tunnel ; `None` s'il n'a pas été démarré.
    pub fn info(&self, id: u64) -> Option<TunnelInfo> {
        self.running.get(&id).map(|h| lock(&h.info).clone())
    }

    /// Tunnels démarrés (en connexion ou actifs).
    pub fn running_count(&self) -> usize {
        self.running.values().filter(|h| lock(&h.info).status.is_active()).count()
    }

    pub fn is_started(&self, id: u64) -> bool {
        self.info(id).is_some_and(|i| i.status.is_active())
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_eagain(e: &ssh2::Error) -> bool {
    e.code() == ErrorCode::Session(-37)
}

/// Perte de la session elle-même (et non d'un seul canal).
pub(crate) fn session_lost(e: &ssh2::Error) -> bool {
    matches!(e.code(), ErrorCode::Session(-1 | -7 | -13 | -14 | -43))
}

pub(crate) fn io_session_lost(sess: &Session, e: &io::Error) -> bool {
    // ssh2 ne garde que le message de l'erreur en la convertissant en
    // `io::Error` : son code est relu dans la session (même message = même
    // erreur, et non une erreur plus ancienne).
    e.kind() != io::ErrorKind::WouldBlock
        && ssh2::Error::last_session_error(sess).is_some_and(|last| last.message() == e.to_string() && session_lost(&last))
}

/// Relaie les questions vers l'interface, et abandonne dès que le tunnel est
/// arrêté : un tunnel arrêté pendant une question ne garde pas son port.
struct StopPrompter {
    tx: Sender<SessionEvent>,
    notify: Notify,
    stop: Arc<AtomicBool>,
}

impl Prompter for StopPrompter {
    fn ask(&self, kind: PromptKind) -> PromptReply {
        let (req, rx) = PromptRequest::new(kind);
        if self.tx.send(SessionEvent::Prompt(req)).is_err() {
            return PromptReply::Cancel;
        }
        (self.notify)();
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(reply) => return reply,
                Err(mpsc::RecvTimeoutError::Disconnected) => return PromptReply::Cancel,
                Err(mpsc::RecvTimeoutError::Timeout) if self.stop.load(Ordering::Relaxed) => return PromptReply::Cancel,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn status(&self, msg: &str) {
        let _ = self.tx.send(SessionEvent::Status(msg.to_string()));
        (self.notify)();
    }
}

struct Worker {
    spec: TunnelSpec,
    params: ConnectParams,
    auth: ServerAuth,
    prompter: StopPrompter,
    events: Sender<SessionEvent>,
    notify: Notify,
    stop: Arc<AtomicBool>,
    info: Arc<Mutex<TunnelInfo>>,
}

impl Worker {
    /// Journal : `Log` (information), `OpDone` (succès) ou `OpError` (erreur).
    fn emit(&self, event: fn(String) -> SessionEvent, msg: impl AsRef<str>) {
        let name = if self.spec.name.trim().is_empty() { "Tunnel" } else { self.spec.name.trim() };
        let _ = self.events.send(event(format!("Tunnel « {name} » : {}", msg.as_ref())));
        (self.notify)();
    }

    fn log(&self, msg: impl AsRef<str>) {
        self.emit(SessionEvent::Log, msg);
    }

    fn log_ok(&self, msg: impl AsRef<str>) {
        self.emit(SessionEvent::OpDone, msg);
    }

    fn log_err(&self, msg: impl AsRef<str>) {
        self.emit(SessionEvent::OpError, msg);
    }

    fn set_status(&self, status: TunnelStatus) {
        lock(&self.info).status = status;
        (self.notify)();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn run(self) {
        let result = self.run_inner();
        {
            let mut info = lock(&self.info);
            info.active = 0;
            info.status = match &result {
                Ok(()) => TunnelStatus::Stopped,
                Err(e) => TunnelStatus::Failed(e.clone()),
            };
        }
        match result {
            Ok(()) => self.log("arrêté"),
            Err(e) => self.log_err(format!("en échec — {e}")),
        }
    }

    /// Ouvre l'écoute locale. Un port encore tenu par l'instance précédente
    /// du même tunnel (arrêtée à l'instant) est réessayé un court moment.
    fn bind(&self) -> io::Result<TcpListener> {
        let addr = (self.spec.listen_host.trim(), self.spec.listen_port);
        let deadline = Instant::now() + Duration::from_millis(1500);
        loop {
            match TcpListener::bind(addr) {
                Err(e) if e.kind() == io::ErrorKind::AddrInUse && Instant::now() < deadline && !self.stopped() => {
                    thread::sleep(Duration::from_millis(100));
                }
                r => return r,
            }
        }
    }

    fn run_inner(&self) -> Result<(), String> {
        let spec = &self.spec;
        // Écoute locale ouverte avant la connexion : un port déjà pris est
        // signalé tout de suite.
        let listener = match spec.kind {
            TunnelKind::Local | TunnelKind::Dynamic => {
                let l = self.bind().map_err(|e| format!("écoute impossible sur {}:{} : {e}", spec.listen_host, spec.listen_port))?;
                l.set_nonblocking(true).map_err(|e| e.to_string())?;
                lock(&self.info).port = l.local_addr().ok().map(|a| a.port());
                Some(l)
            }
            TunnelKind::Remote => None,
        };
        let local_dest = match spec.kind {
            TunnelKind::Remote => Some(
                (spec.dest_host.trim(), spec.dest_port)
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut a| a.next())
                    .ok_or_else(|| format!("destination introuvable : {}:{}", spec.dest_host, spec.dest_port))?,
            ),
            _ => None,
        };

        self.set_status(TunnelStatus::Connecting);
        let sess = {
            // Attente interrompue par un arrêt, pour ne pas garder le port.
            let _gate = loop {
                match self.auth.gate.try_lock() {
                    Ok(g) => break g,
                    Err(std::sync::TryLockError::Poisoned(p)) => break p.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => {
                        if self.stopped() {
                            return Ok(());
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            };
            ssh::connect_session(&self.params, &self.auth.cache, &self.prompter).map_err(|e| format!("{e:#}"))?
        };
        if self.stopped() {
            return Ok(());
        }
        let fd = sys::raw(&sess);
        sys::set_tcp_keepalive(fd);
        // Canal de veille (session sans commande) : le lire fait traiter ce que
        // le serveur envoie quand aucune connexion n'est ouverte (keepalives
        // auxquels il faut répondre, déconnexion). Pour un tunnel distant,
        // l'écoute sur le serveur joue ce rôle.
        let keeper = match spec.kind {
            TunnelKind::Remote => None,
            _ => sess.channel_session().ok(),
        };
        sess.set_blocking(false);

        let mut remote_listener = None;
        if spec.kind == TunnelKind::Remote {
            let deadline = Instant::now() + self.params.connect_timeout.max(Duration::from_secs(5));
            loop {
                match sess.channel_forward_listen(spec.listen_port, Some(spec.listen_host.trim()), None) {
                    Ok((l, port)) => {
                        lock(&self.info).port = Some(port);
                        remote_listener = Some(l);
                        break;
                    }
                    Err(e) if is_eagain(&e) => {
                        if self.stopped() {
                            return Ok(());
                        }
                        if Instant::now() > deadline {
                            return Err("le serveur ne répond pas à la demande d'écoute".into());
                        }
                        wait_session(&sess, 100);
                    }
                    Err(e) => {
                        return Err(format!(
                            "le serveur refuse d'écouter sur {}:{} ({}) ; AllowTcpForwarding est-il activé ?",
                            spec.listen_host,
                            spec.listen_port,
                            ssh::describe(&e)
                        ));
                    }
                }
            }
        }

        let port = lock(&self.info).port.unwrap_or(spec.listen_port);
        self.set_status(TunnelStatus::Running);
        self.log_ok(match spec.kind {
            TunnelKind::Local => format!("actif : {}:{port} vers {}:{}", spec.listen_host, spec.dest_host, spec.dest_port),
            TunnelKind::Remote => format!(
                "actif : port {port} du serveur ({}) vers {}:{}",
                spec.listen_host, spec.dest_host, spec.dest_port
            ),
            TunnelKind::Dynamic => format!("proxy SOCKS actif sur {}:{port}", spec.listen_host),
        });

        let mut engine = Engine::new(self, keeper);
        let result = engine.run(&sess, listener.as_ref(), remote_listener.as_mut(), local_dest);

        // Le port et les clients sont libérés tout de suite ; puis la session
        // est coupée, pour que la libération des canaux n'attende pas de réponse.
        drop(listener);
        for c in &engine.conns {
            let _ = c.tcp.shutdown(Shutdown::Both);
        }
        sess.set_blocking(true);
        sess.set_timeout(1500);
        let _ = sess.disconnect(None, "Fin du tunnel", None);
        sys::shutdown(fd);
        drop(engine);
        drop(remote_listener);
        drop(sess);
        result
    }
}

/// Délai avant le prochain message de maintien, d'après libssh2 (0 :
/// maintien désactivé, rien à envoyer).
fn keepalive_wait(secs: u32) -> Duration {
    Duration::from_secs(if secs == 0 { 60 } else { u64::from(secs) })
}

/// Attend que la socket SSH soit prête dans le sens bloqué par libssh2.
fn wait_session(sess: &Session, timeout_ms: i32) {
    let mut events = sys::IN;
    if matches!(sess.block_directions(), BlockDirections::Outbound | BlockDirections::Both) {
        events |= sys::OUT;
    }
    sys::poll(&mut [sys::PollFd::new(sys::raw(sess), events)], timeout_ms);
}

// ----------------------------------------------------------------------
// Moteur : connexions et circulation des données
// ----------------------------------------------------------------------

/// Négociation SOCKS d'une connexion du tunnel dynamique.
enum Socks {
    /// En attente du salut (v5) ou de la requête complète (v4).
    Hello,
    /// v5 : salut traité, en attente de la requête CONNECT.
    Request,
    /// Ouverture du canal demandée.
    Waiting { v5: bool },
}

struct Conn {
    id: u64,
    tcp: TcpStream,
    peer: SocketAddr,
    chan: Option<Channel>,
    socks: Option<Socks>,
    /// Octets reçus pendant la négociation SOCKS.
    socks_buf: Vec<u8>,
    to_chan: Vec<u8>,
    /// Longueur d'une écriture libssh2 interrompue : à rappeler à l'identique.
    inflight: Option<usize>,
    to_tcp: Vec<u8>,
    tcp_eof: bool,
    eof_sent: bool,
    chan_eof: bool,
    tcp_shut: bool,
    /// Fermer dès que `to_tcp` est vide (refus SOCKS, ouverture refusée).
    close_after_flush: bool,
    dead: bool,
    /// Opération libssh2 interrompue en plein envoi d'un paquet : elle seule
    /// peut le terminer, et doit être rappelée avant toute autre (même si la
    /// connexion est morte), sinon la session entière reste bloquée.
    blocked_op: Option<SshOp>,
    /// Depuis quand la connexion attend de pouvoir être fermée.
    done_since: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SshOp {
    Write,
    Eof,
    Read,
}

impl Conn {
    fn new(id: u64, tcp: TcpStream, peer: SocketAddr, socks: bool) -> Self {
        Self {
            id,
            tcp,
            peer,
            chan: None,
            socks: socks.then_some(Socks::Hello),
            socks_buf: Vec::new(),
            to_chan: Vec::new(),
            inflight: None,
            to_tcp: Vec::new(),
            tcp_eof: false,
            eof_sent: false,
            chan_eof: false,
            tcp_shut: false,
            close_after_flush: false,
            dead: false,
            blocked_op: None,
            done_since: None,
        }
    }

    fn done(&self) -> bool {
        self.dead
            || (self.close_after_flush && self.to_tcp.is_empty())
            || (self.tcp_eof && self.eof_sent && self.chan_eof && self.tcp_shut)
    }

    /// Rien en cours d'envoi vers le serveur : un message de maintien peut
    /// partir (un paquet laissé à moitié envoyé par libssh2 ne peut être
    /// terminé que par l'opération qui l'a commencé).
    fn quiet(&self) -> bool {
        self.blocked_op.is_none() && self.inflight.is_none() && self.to_chan.is_empty()
    }

    /// Terminée et sans opération libssh2 en suspens (ou abandonnée après 10 s).
    fn finished(&mut self) -> bool {
        if !self.done() {
            return false;
        }
        let since = *self.done_since.get_or_insert_with(Instant::now);
        self.blocked_op.is_none() || since.elapsed() > Duration::from_secs(10)
    }

    /// Lire depuis le client TCP a-t-il un sens maintenant ?
    fn wants_tcp_read(&self) -> bool {
        if self.tcp_eof || self.dead || self.close_after_flush {
            return false;
        }
        match &self.socks {
            Some(Socks::Waiting { .. }) => false,
            Some(_) => true,
            None => self.chan.is_some() && self.to_chan.len() < BUF_CAP,
        }
    }
}

struct OpenReq {
    conn: u64,
    host: String,
    port: u16,
    origin: (String, u16),
}

struct Engine<'a> {
    w: &'a Worker,
    conns: Vec<Conn>,
    open_queue: VecDeque<OpenReq>,
    /// Canaux distants acceptés en attente de la connexion locale (tunnel -R).
    pending: Vec<(Channel, SocketAddr, Receiver<io::Result<TcpStream>>)>,
    /// Canaux en cours de fermeture.
    closing: Vec<(Channel, Instant)>,
    /// Canal de veille (voir `run_inner`).
    keeper: Option<Channel>,
    /// Prochain message de maintien (voir `ConnectParams::keepalive`).
    next_keepalive: Instant,
    next_id: u64,
    total: u64,
    sent: u64,
    received: u64,
    last_publish: Instant,
}

impl<'a> Engine<'a> {
    fn new(w: &'a Worker, keeper: Option<Channel>) -> Self {
        Self {
            w,
            conns: Vec::new(),
            open_queue: VecDeque::new(),
            pending: Vec::new(),
            closing: Vec::new(),
            keeper,
            next_keepalive: Instant::now(),
            next_id: 1,
            total: 0,
            sent: 0,
            received: 0,
            last_publish: Instant::now(),
        }
    }

    /// Publie les compteurs pour l'interface (au plus 4 fois par seconde,
    /// ou tout de suite si le nombre de connexions change).
    fn publish(&mut self, force: bool) {
        if !force && self.last_publish.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.last_publish = Instant::now();
        let active = self.conns.len() + self.pending.len();
        let mut info = lock(&self.w.info);
        let changed = info.active != active || info.sent != self.sent || info.received != self.received;
        info.active = active;
        info.total = self.total;
        info.sent = self.sent;
        info.received = self.received;
        drop(info);
        if changed {
            (self.w.notify)();
        }
    }

    fn run(
        &mut self,
        sess: &Session,
        listener: Option<&TcpListener>,
        mut remote_listener: Option<&mut ssh2::Listener>,
        local_dest: Option<SocketAddr>,
    ) -> Result<(), String> {
        // Ordre de la boucle : tout ce qui lit la socket SSH (ouverture de
        // canal, fermetures, veille, lectures) peut y prendre des données
        // destinées à d'autres canaux ; `wait` ne dort donc pas s'il en reste
        // en attente dans libssh2.
        loop {
            if self.w.stopped() {
                return Ok(());
            }
            let before = self.conns.len() + self.pending.len();
            let mut progress = false;

            if let Some(l) = listener {
                progress |= self.accept_local(l);
            }
            for c in &mut self.conns {
                if c.socks.is_some() && !c.dead && let Some(req) = socks_step(c) {
                    self.open_queue.push_back(req);
                }
            }
            progress |= self.open_channel(sess)?;
            self.closing.retain_mut(|(ch, since)| match ch.close() {
                Err(e) if is_eagain(&e) => since.elapsed() < Duration::from_secs(15),
                _ => false,
            });
            progress |= self.read_keeper(sess)?;

            // Circulation des données.
            for c in &mut self.conns {
                let (p, up, down) = pump(c, sess)?;
                progress |= p;
                self.sent += up;
                self.received += down;
            }

            if let (Some(rl), Some(dest)) = (remote_listener.as_deref_mut(), local_dest) {
                progress |= self.accept_remote(rl, dest)?;
            }
            progress |= self.collect_pending();

            // Connexions terminées : leur canal est fermé proprement.
            let mut k = 0;
            while k < self.conns.len() {
                if self.conns[k].finished() {
                    let c = self.conns.swap_remove(k);
                    if let Some(ch) = c.chan {
                        self.closing.push((ch, Instant::now()));
                    }
                    let _ = c.tcp.shutdown(Shutdown::Both);
                    progress = true;
                } else {
                    k += 1;
                }
            }

            let after = self.conns.len() + self.pending.len();
            self.publish(after != before);

            // Message de maintien quand rien ne circule : le tunnel reste
            // ouvert même sans client (box, pare-feu, ClientAliveInterval).
            if !progress && Instant::now() >= self.next_keepalive && self.quiet(sess) {
                match sess.keepalive_send() {
                    Ok(secs) => self.next_keepalive = Instant::now() + keepalive_wait(secs),
                    Err(e) if session_lost(&e) => return Err(format!("connexion SSH perdue ({})", ssh::describe(&e))),
                    Err(_) => self.next_keepalive = Instant::now() + Duration::from_secs(15),
                }
            }

            if !progress && self.wait(sess, listener, remote_listener.is_some()) {
                return Err("connexion SSH perdue (socket fermée)".into());
            }
        }
    }

    /// Nouvelles connexions locales (-L, -D).
    fn accept_local(&mut self, l: &TcpListener) -> bool {
        let spec = &self.w.spec;
        let mut progress = false;
        loop {
            match l.accept() {
                Ok((tcp, peer)) => {
                    progress = true;
                    if self.conns.len() >= MAX_CONNS {
                        continue; // refusée : fermée aussitôt
                    }
                    let _ = tcp.set_nonblocking(true);
                    let _ = tcp.set_nodelay(true);
                    let id = self.next_id;
                    self.next_id += 1;
                    self.total += 1;
                    let dynamic = spec.kind == TunnelKind::Dynamic;
                    if !dynamic {
                        self.open_queue.push_back(OpenReq {
                            conn: id,
                            host: spec.dest_host.trim().to_string(),
                            port: spec.dest_port,
                            origin: (peer.ip().to_string(), peer.port()),
                        });
                    }
                    self.conns.push(Conn::new(id, tcp, peer, dynamic));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.w.log_err(format!("acceptation impossible : {e}"));
                    break;
                }
            }
        }
        progress
    }

    /// Ouverture de canal pour la première demande : une seule à la fois par
    /// session, rappelée à l'identique tant que libssh2 répond EAGAIN.
    fn open_channel(&mut self, sess: &Session) -> Result<bool, String> {
        let Some(req) = self.open_queue.front() else { return Ok(false) };
        match sess.channel_direct_tcpip(&req.host, req.port, Some((req.origin.0.as_str(), req.origin.1))) {
            Ok(ch) => {
                let req = self.open_queue.pop_front().expect("requête");
                match self.conns.iter_mut().find(|c| c.id == req.conn && !c.dead) {
                    Some(c) => {
                        if let Some(Socks::Waiting { v5 }) = c.socks.take() {
                            c.to_tcp.extend_from_slice(&socks_reply(v5, true));
                            // Données envoyées par le client avant la réponse.
                            c.to_chan.append(&mut c.socks_buf);
                        }
                        c.chan = Some(ch);
                    }
                    None => self.closing.push((ch, Instant::now())),
                }
                Ok(true)
            }
            Err(e) if is_eagain(&e) => Ok(false),
            Err(e) if session_lost(&e) => Err(format!("connexion SSH perdue ({})", ssh::describe(&e))),
            Err(e) => {
                let req = self.open_queue.pop_front().expect("requête");
                self.w.log_err(format!("le serveur n'a pas pu joindre {}:{} ({})", req.host, req.port, ssh::describe(&e)));
                if let Some(c) = self.conns.iter_mut().find(|c| c.id == req.conn) {
                    if let Some(Socks::Waiting { v5 }) = c.socks.take() {
                        c.to_tcp.extend_from_slice(&socks_reply(v5, false));
                    }
                    c.close_after_flush = true;
                }
                Ok(true)
            }
        }
    }

    /// Lit le canal de veille, ce qui traite les paquets reçus du serveur.
    fn read_keeper(&mut self, sess: &Session) -> Result<bool, String> {
        let Some(k) = self.keeper.as_mut() else { return Ok(false) };
        let mut buf = [0u8; 1024];
        match k.read(&mut buf) {
            Ok(n) if n > 0 => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(e) if io_session_lost(sess, &e) => Err(format!("connexion SSH perdue ({e})")),
            // Fermé par le serveur (ChannelTimeout…) : on s'en passe.
            _ => {
                let k = self.keeper.take().expect("canal de veille");
                self.closing.push((k, Instant::now()));
                Ok(true)
            }
        }
    }

    /// Nouvelles connexions sur le serveur (-R) : la connexion locale est
    /// établie dans un thread pour ne jamais bloquer la boucle.
    fn accept_remote(&mut self, rl: &mut ssh2::Listener, dest: SocketAddr) -> Result<bool, String> {
        let mut progress = false;
        loop {
            match rl.accept() {
                Ok(ch) => {
                    progress = true;
                    self.total += 1;
                    let (tx, rx) = mpsc::channel();
                    let _ = thread::Builder::new().name("tunnel-connect".into()).spawn(move || {
                        let _ = tx.send(TcpStream::connect_timeout(&dest, Duration::from_secs(10)));
                    });
                    self.pending.push((ch, dest, rx));
                }
                Err(e) if is_eagain(&e) => break,
                Err(e) if session_lost(&e) => return Err(format!("connexion SSH perdue ({})", ssh::describe(&e))),
                Err(e) => {
                    self.w.log_err(format!("acceptation sur le serveur impossible : {}", ssh::describe(&e)));
                    break;
                }
            }
        }
        Ok(progress)
    }

    /// Connexions locales du tunnel distant établies (ou en échec).
    fn collect_pending(&mut self) -> bool {
        let mut progress = false;
        let mut i = 0;
        while i < self.pending.len() {
            match self.pending[i].2.try_recv() {
                Ok(Ok(tcp)) => {
                    let (ch, dest, _) = self.pending.swap_remove(i);
                    let _ = tcp.set_nonblocking(true);
                    let _ = tcp.set_nodelay(true);
                    let id = self.next_id;
                    self.next_id += 1;
                    let mut c = Conn::new(id, tcp, dest, false);
                    c.chan = Some(ch);
                    self.conns.push(c);
                    progress = true;
                }
                Ok(Err(e)) => {
                    let (ch, dest, _) = self.pending.swap_remove(i);
                    self.w.log_err(format!("connexion locale impossible vers {dest} : {e}"));
                    self.closing.push((ch, Instant::now()));
                    progress = true;
                }
                Err(TryRecvError::Disconnected) => {
                    let (ch, _, _) = self.pending.swap_remove(i);
                    self.closing.push((ch, Instant::now()));
                }
                Err(TryRecvError::Empty) => i += 1,
            }
        }
        progress
    }

    /// Des données déjà lues de la socket par libssh2 attendent-elles un canal ?
    fn ssh_input_buffered(&self, sess: &Session) -> bool {
        let out_blocked = outbound_blocked(sess);
        self.conns.iter().any(|c| {
            let Some(ch) = c.chan.as_ref() else { return false };
            let can_read = !c.chan_eof && !c.dead && c.to_tcp.len() < BUF_CAP;
            (can_read && (ch.read_window().available > 0 || ch.eof()))
                || (!out_blocked && !c.to_chan.is_empty() && ch.write_window().remaining > 0)
        })
    }

    /// Attend un événement sur une socket (au plus 250 ms). Renvoie `true` si
    /// la connexion SSH est coupée.
    /// Rien en cours d'envoi vers le serveur (voir `Conn::quiet`).
    fn quiet(&self, sess: &Session) -> bool {
        !outbound_blocked(sess)
            && self.open_queue.is_empty()
            && self.closing.is_empty()
            && self.conns.iter().all(Conn::quiet)
    }

    fn wait(&self, sess: &Session, listener: Option<&TcpListener>, remote: bool) -> bool {
        let mut timeout = if self.pending.is_empty() { 250 } else { 10 };
        if self.ssh_input_buffered(sess) {
            timeout = 1;
        }
        let mut fds = Vec::with_capacity(self.conns.len() + 2);
        // Sans lecteur (canal de veille refusé, aucune connexion), la socket
        // SSH n'est surveillée qu'en écriture, sinon la boucle tournerait à vide.
        let reader = remote
            || self.keeper.is_some()
            || !self.open_queue.is_empty()
            || !self.closing.is_empty()
            || self.conns.iter().any(|c| c.chan.is_some());
        let mut ev = if reader { sys::IN } else { 0 };
        if outbound_blocked(sess) {
            ev |= sys::OUT;
        }
        fds.push(sys::PollFd::new(sys::raw(sess), ev));
        if let Some(l) = listener {
            fds.push(sys::PollFd::new(sys::raw(l), sys::IN));
        }
        for c in &self.conns {
            let mut ev = 0;
            if c.wants_tcp_read() {
                ev |= sys::IN;
            }
            if !c.to_tcp.is_empty() {
                ev |= sys::OUT;
            }
            if ev != 0 {
                fds.push(sys::PollFd::new(sys::raw(&c.tcp), ev));
            }
        }
        let n = sys::poll(&mut fds, timeout);
        n > 0 && !reader && fds[0].revents() & sys::HANGUP != 0
    }
}

/// Résultat d'une opération libssh2 sur un canal.
enum OpResult {
    /// Rien à faire, ou opération terminée sans données.
    Idle,
    Progress(u64),
    /// EAGAIN : à rappeler à l'identique.
    Again,
}

fn outbound_blocked(sess: &Session) -> bool {
    matches!(sess.block_directions(), BlockDirections::Outbound | BlockDirections::Both)
}

/// Tampon → canal SSH.
fn ssh_write(c: &mut Conn, sess: &Session) -> Result<OpResult, String> {
    let Some(ch) = c.chan.as_mut() else { return Ok(OpResult::Idle) };
    if c.to_chan.is_empty() {
        return Ok(OpResult::Idle);
    }
    let len = c.inflight.unwrap_or_else(|| c.to_chan.len().min(READ_CHUNK));
    match ch.write(&c.to_chan[..len]) {
        Ok(n) => {
            c.to_chan.drain(..n);
            c.inflight = None;
            Ok(OpResult::Progress(n as u64))
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            c.inflight = Some(len);
            Ok(OpResult::Again)
        }
        Err(e) if io_session_lost(sess, &e) => Err(format!("connexion SSH perdue ({e})")),
        Err(_) => {
            c.inflight = None;
            c.dead = true;
            Ok(OpResult::Progress(0))
        }
    }
}

/// Fin de l'envoi côté client : transmise au serveur.
fn ssh_eof(c: &mut Conn) -> Result<OpResult, String> {
    let Some(ch) = c.chan.as_mut() else { return Ok(OpResult::Idle) };
    let wanted = c.tcp_eof && c.to_chan.is_empty() && !c.eof_sent;
    if !wanted || (c.dead && c.blocked_op != Some(SshOp::Eof)) {
        return Ok(OpResult::Idle);
    }
    match ch.send_eof() {
        Ok(()) => {
            c.eof_sent = true;
            Ok(OpResult::Progress(0))
        }
        Err(e) if is_eagain(&e) => Ok(OpResult::Again),
        Err(e) if session_lost(&e) => Err(format!("connexion SSH perdue ({})", ssh::describe(&e))),
        Err(_) => {
            c.dead = true;
            Ok(OpResult::Progress(0))
        }
    }
}

/// Canal SSH → tampon.
fn ssh_read(c: &mut Conn, sess: &Session, buf: &mut [u8]) -> Result<OpResult, String> {
    let Some(ch) = c.chan.as_mut() else { return Ok(OpResult::Idle) };
    let retry = c.blocked_op == Some(SshOp::Read);
    if !retry && (c.chan_eof || c.dead || c.to_tcp.len() >= BUF_CAP) {
        return Ok(OpResult::Idle);
    }
    let room = BUF_CAP.saturating_sub(c.to_tcp.len()).clamp(1, READ_CHUNK);
    match ch.read(&mut buf[..room]) {
        Ok(0) => {
            c.chan_eof = true;
            Ok(OpResult::Progress(0))
        }
        Ok(n) => {
            c.to_tcp.extend_from_slice(&buf[..n]);
            Ok(OpResult::Progress(n as u64))
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(OpResult::Again),
        Err(e) if io_session_lost(sess, &e) => Err(format!("connexion SSH perdue ({e})")),
        Err(_) => {
            c.chan_eof = true;
            Ok(OpResult::Progress(0))
        }
    }
}

/// Fait circuler les données d'une connexion. Renvoie (progrès, octets
/// envoyés au serveur, octets reçus), ou une erreur si la session est perdue.
fn pump(c: &mut Conn, sess: &Session) -> Result<(bool, u64, u64), String> {
    let mut progress = false;
    let (mut up, mut down) = (0u64, 0u64);
    let mut buf = [0u8; READ_CHUNK];

    // Client TCP → tampon.
    if c.wants_tcp_read() {
        let room = if c.socks.is_some() { READ_CHUNK } else { (BUF_CAP - c.to_chan.len()).min(READ_CHUNK) };
        match c.tcp.read(&mut buf[..room]) {
            Ok(0) => {
                c.tcp_eof = true;
                progress = true;
                if c.socks.is_some() {
                    c.dead = true;
                }
            }
            Ok(n) => {
                if c.socks.is_some() {
                    c.socks_buf.extend_from_slice(&buf[..n]);
                } else {
                    c.to_chan.extend_from_slice(&buf[..n]);
                }
                progress = true;
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(_) => {
                c.dead = true;
                progress = true;
            }
        }
    }

    // Opérations SSH. Celle dont le paquet est resté à moitié envoyé est la
    // seule à pouvoir le terminer : elle est marquée pour être rappelée même
    // si la connexion est entre-temps terminée.
    for op in [SshOp::Write, SshOp::Eof, SshOp::Read] {
        let was_blocked = outbound_blocked(sess);
        let r = match op {
            SshOp::Write => ssh_write(c, sess)?,
            SshOp::Eof => ssh_eof(c)?,
            SshOp::Read => ssh_read(c, sess, &mut buf)?,
        };
        match r {
            OpResult::Idle | OpResult::Progress(_) if c.blocked_op == Some(op) => c.blocked_op = None,
            OpResult::Again => {
                let owner = outbound_blocked(sess) && (!was_blocked || c.blocked_op == Some(op));
                if owner {
                    c.blocked_op = Some(op);
                } else if c.blocked_op == Some(op) {
                    c.blocked_op = None;
                }
            }
            _ => {}
        }
        if let OpResult::Progress(n) = r {
            progress = true;
            match op {
                SshOp::Write => up += n,
                SshOp::Read => down += n,
                SshOp::Eof => {}
            }
        }
    }

    // Tampon → client TCP.
    if !c.to_tcp.is_empty() && !c.dead {
        match c.tcp.write(&c.to_tcp) {
            Ok(n) => {
                c.to_tcp.drain(..n);
                progress = true;
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(_) => c.dead = true,
        }
    }
    if c.chan_eof && c.to_tcp.is_empty() && !c.tcp_shut && !c.dead {
        let _ = c.tcp.shutdown(Shutdown::Write);
        c.tcp_shut = true;
        progress = true;
    }
    Ok((progress, up, down))
}

/// Rebond SSH (ProxyJump) : relaie les données entre `local` (une socket
/// locale dont l'autre bout porte la session SSH vers la cible) et `chan`
/// (canal direct-tcpip ouvert sur le serveur de rebond), jusqu'à la fin de
/// l'un des deux. Possède la session de rebond, fermée en sortant.
pub(crate) fn relay(sess: Session, chan: Channel, local: TcpStream) {
    sess.set_blocking(false);
    if local.set_nonblocking(true).is_err() {
        return;
    }
    let peer = local.peer_addr().unwrap_or_else(|_| SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    let mut c = Conn::new(0, local, peer, false);
    c.chan = Some(chan);
    let mut next_keepalive = Instant::now();
    // Arrêt à la perte de la session de rebond (erreur de `pump`).
    while let Ok((progress, _, _)) = pump(&mut c, &sess) {
        if c.finished() {
            break;
        }
        // Le rebond reste ouvert même sans trafic (ClientAliveInterval).
        if !progress && Instant::now() >= next_keepalive && !outbound_blocked(&sess) && c.quiet() {
            next_keepalive = Instant::now() + keepalive_wait(sess.keepalive_send().unwrap_or(15));
        }
        if !progress {
            let mut sess_ev = sys::IN;
            if outbound_blocked(&sess) {
                sess_ev |= sys::OUT;
            }
            let mut tcp_ev = if c.wants_tcp_read() { sys::IN } else { 0 };
            if !c.to_tcp.is_empty() {
                tcp_ev |= sys::OUT;
            }
            sys::poll(
                &mut [sys::PollFd::new(sys::raw(&sess), sess_ev), sys::PollFd::new(sys::raw(&c.tcp), tcp_ev)],
                1000,
            );
        }
    }
    if let Some(mut ch) = c.chan.take() {
        let _ = ch.close();
    }
    let _ = sess.disconnect(None, "fin du rebond", None);
}

// ----------------------------------------------------------------------
// SOCKS 4a / 5 (sans authentification, commande CONNECT seulement)
// ----------------------------------------------------------------------

fn socks_reply(v5: bool, ok: bool) -> Vec<u8> {
    if v5 {
        // Adresse liée : 0.0.0.0:0 (les clients ne l'utilisent pas).
        vec![5, if ok { 0 } else { 5 }, 0, 1, 0, 0, 0, 0, 0, 0]
    } else {
        vec![0, if ok { 0x5a } else { 0x5b }, 0, 0, 0, 0, 0, 0]
    }
}

/// Avance la négociation SOCKS avec les octets reçus. Renvoie une demande
/// d'ouverture de canal quand la destination est connue.
fn socks_step(c: &mut Conn) -> Option<OpenReq> {
    loop {
        let buf = &c.socks_buf;
        match c.socks.as_ref()? {
            Socks::Waiting { .. } => return None,
            Socks::Hello => {
                let ver = *buf.first()?;
                match ver {
                    5 => {
                        let n = *buf.get(1)? as usize;
                        if buf.len() < 2 + n {
                            return None;
                        }
                        let no_auth = buf[2..2 + n].contains(&0);
                        c.socks_buf.drain(..2 + n);
                        if no_auth {
                            c.to_tcp.extend_from_slice(&[5, 0]);
                            c.socks = Some(Socks::Request);
                        } else {
                            c.to_tcp.extend_from_slice(&[5, 0xff]);
                            c.close_after_flush = true;
                            c.socks = None;
                            return None;
                        }
                    }
                    4 => {
                        // VN CD PORT(2) IP(4) USERID\0 [HOST\0 si IP = 0.0.0.x]
                        if buf.len() < 9 {
                            return None;
                        }
                        let user_end = buf[8..].iter().position(|&b| b == 0)? + 8;
                        let port = u16::from_be_bytes([buf[2], buf[3]]);
                        let ip = Ipv4Addr::new(buf[4], buf[5], buf[6], buf[7]);
                        let (host, end) = if ip.octets()[..3] == [0, 0, 0] && ip.octets()[3] != 0 {
                            let host_end = buf[user_end + 1..].iter().position(|&b| b == 0)? + user_end + 1;
                            (String::from_utf8_lossy(&buf[user_end + 1..host_end]).into_owned(), host_end + 1)
                        } else {
                            (ip.to_string(), user_end + 1)
                        };
                        let cmd = buf[1];
                        c.socks_buf.drain(..end);
                        if cmd != 1 {
                            c.to_tcp.extend_from_slice(&socks_reply(false, false));
                            c.close_after_flush = true;
                            c.socks = None;
                            return None;
                        }
                        c.socks = Some(Socks::Waiting { v5: false });
                        return Some(OpenReq { conn: c.id, host, port, origin: (c.peer.ip().to_string(), c.peer.port()) });
                    }
                    _ => {
                        c.dead = true;
                        c.socks = None;
                        return None;
                    }
                }
            }
            Socks::Request => {
                // VER CMD RSV ATYP ADDR PORT(2)
                if buf.len() < 5 {
                    return None;
                }
                let (cmd, atyp) = (buf[1], buf[3]);
                let (host, addr_end) = match atyp {
                    1 => {
                        if buf.len() < 10 {
                            return None;
                        }
                        (Ipv4Addr::new(buf[4], buf[5], buf[6], buf[7]).to_string(), 8)
                    }
                    3 => {
                        let n = buf[4] as usize;
                        if buf.len() < 5 + n + 2 {
                            return None;
                        }
                        (String::from_utf8_lossy(&buf[5..5 + n]).into_owned(), 5 + n)
                    }
                    4 => {
                        if buf.len() < 22 {
                            return None;
                        }
                        let mut o = [0u8; 16];
                        o.copy_from_slice(&buf[4..20]);
                        (Ipv6Addr::from(o).to_string(), 20)
                    }
                    _ => {
                        c.to_tcp.extend_from_slice(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0]);
                        c.close_after_flush = true;
                        c.socks = None;
                        return None;
                    }
                };
                let port = u16::from_be_bytes([buf[addr_end], buf[addr_end + 1]]);
                c.socks_buf.drain(..addr_end + 2);
                if cmd != 1 {
                    // Seul CONNECT est pris en charge.
                    c.to_tcp.extend_from_slice(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]);
                    c.close_after_flush = true;
                    c.socks = None;
                    return None;
                }
                c.socks = Some(Socks::Waiting { v5: true });
                return Some(OpenReq { conn: c.id, host, port, origin: (c.peer.ip().to_string(), c.peer.port()) });
            }
        }
    }
}
