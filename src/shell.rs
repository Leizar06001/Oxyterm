//! Sessions de terminal : un shell sur un serveur SSH (canal avec pty) ou
//! sur cette machine (pseudo-terminal local). Un thread par session ; les
//! données reçues passent par un canal borné : si l'interface n'arrive pas à
//! suivre, la lecture s'interrompt et le programme distant ou local est
//! freiné, au lieu de remplir la mémoire.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ssh2::{BlockDirections, ErrorCode, ExtendedData, Session};

use crate::prompt::{PromptKind, PromptReply, PromptRequest, Prompter};
use crate::session::Notify;
use crate::ssh::{self, AuthCache, ConnectParams};
use crate::sys::{self, Waker};

/// Morceaux de données en attente au plus (de `READ_CHUNK` octets chacun).
const QUEUE: usize = 64;
const READ_CHUNK: usize = 64 * 1024;
const WRITE_CHUNK: usize = 32 * 1024;

pub enum ShellEvent {
    /// Étape de connexion (« Authentification… »).
    Status(String),
    Prompt(PromptRequest),
    Started,
    Data(Vec<u8>),
    /// Fin de session : message d'erreur, ou `None` si le shell s'est terminé.
    Closed(Option<String>),
}

enum ShellCmd {
    Write(Vec<u8>),
    Resize(u16, u16),
}

/// Programme à lancer dans un terminal local.
#[derive(Clone, Debug)]
pub struct LocalShell {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub struct ShellHandle {
    cmd: Sender<ShellCmd>,
    pub events: Receiver<ShellEvent>,
    /// `None` si la session n'a pas pu démarrer.
    wake: Option<Waker>,
    stop: Arc<AtomicBool>,
}

impl ShellHandle {
    fn wake(&self) {
        if let Some(w) = &self.wake {
            w.wake();
        }
    }

    pub fn write(&self, data: &[u8]) {
        if !data.is_empty() && self.cmd.send(ShellCmd::Write(data.to_vec())).is_ok() {
            self.wake();
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if self.cmd.send(ShellCmd::Resize(cols, rows)).is_ok() {
            self.wake();
        }
    }

    /// À appeler après avoir lu des données : le thread a peut-être suspendu
    /// sa lecture faute de place.
    pub fn resume(&self) {
        self.wake();
    }
}

impl Drop for ShellHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake();
    }
}

/// Tout ce que le thread partage avec l'interface.
struct Ctx {
    events: SyncSender<ShellEvent>,
    cmds: Receiver<ShellCmd>,
    wake: Waker,
    stop: Arc<AtomicBool>,
    notify: Notify,
}

impl Ctx {
    fn send(&self, ev: ShellEvent) {
        let _ = self.events.send(ev);
        (self.notify)();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn drain_wake(&self) {
        self.wake.drain();
    }

    /// Données reçues : envoyées si la file a de la place, sinon gardées.
    fn deliver(&self, held: &mut Option<Vec<u8>>, data: Vec<u8>) -> bool {
        match self.events.try_send(ShellEvent::Data(data)) {
            Ok(()) => {
                (self.notify)();
                true
            }
            Err(TrySendError::Full(ShellEvent::Data(d))) => {
                *held = Some(d);
                (self.notify)();
                false
            }
            Err(_) => false,
        }
    }

    /// Tente de livrer les données gardées. Renvoie `true` s'il n'en reste plus.
    fn flush_held(&self, held: &mut Option<Vec<u8>>) -> bool {
        match held.take() {
            Some(d) => self.deliver(held, d),
            None => true,
        }
    }
}

/// Session qui n'a pas pu démarrer : seul l'événement de fin est reçu.
fn failed(msg: String) -> ShellHandle {
    let (cmd, _) = mpsc::channel();
    let (tx, rx) = mpsc::sync_channel(1);
    let _ = tx.send(ShellEvent::Closed(Some(msg)));
    ShellHandle { cmd, events: rx, wake: None, stop: Arc::new(AtomicBool::new(false)) }
}

fn spawn(notify: Notify, name: String, body: impl FnOnce(&Ctx) -> Result<Option<String>, String> + Send + 'static) -> ShellHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::sync_channel(QUEUE);
    let stop = Arc::new(AtomicBool::new(false));
    let (wake_w, wake_r) = match Waker::pair() {
        Ok(p) => p,
        Err(e) => return failed(format!("socket interne impossible : {e}")),
    };
    let ctx = Ctx { events: ev_tx, cmds: cmd_rx, wake: wake_r, stop: stop.clone(), notify };
    let spawned = thread::Builder::new().name(name).spawn(move || {
        let result = body(&ctx);
        let msg = match &result {
            Ok(end) => end.as_ref().map(|m| format!("\r\n\x1b[33m[{m}]\x1b[0m\r\n")),
            Err(_) => None,
        };
        if let Some(m) = msg {
            let _ = ctx.events.send(ShellEvent::Data(m.into_bytes()));
        }
        ctx.send(ShellEvent::Closed(result.err()));
    });
    if let Err(e) = spawned {
        return failed(format!("création du thread impossible : {e}"));
    }
    ShellHandle { cmd: cmd_tx, events: ev_rx, wake: Some(wake_w), stop }
}

// ----------------------------------------------------------------------
// Shell sur un serveur SSH
// ----------------------------------------------------------------------

/// Questions (clé d'hôte, mot de passe…) relayées à l'interface ; abandon
/// si la session est fermée entre-temps.
struct ShellPrompter {
    events: SyncSender<ShellEvent>,
    notify: Notify,
    stop: Arc<AtomicBool>,
}

impl ShellPrompter {
    fn new(ctx: &Ctx) -> Self {
        Self { events: ctx.events.clone(), notify: ctx.notify.clone(), stop: ctx.stop.clone() }
    }
}

impl Prompter for ShellPrompter {
    fn ask(&self, kind: PromptKind) -> PromptReply {
        let (req, rx) = PromptRequest::new(kind);
        if self.events.send(ShellEvent::Prompt(req)).is_err() {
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
        let _ = self.events.send(ShellEvent::Status(msg.to_string()));
        (self.notify)();
    }
}

/// Ouvre un shell sur le serveur, dans un pty de `cols`×`rows`.
pub fn spawn_ssh(params: ConnectParams, auth: Arc<AuthCache>, cols: u16, rows: u16, notify: Notify) -> ShellHandle {
    let name = format!("shell-{}", params.profile.name);
    spawn(notify, name, move |ctx| run_ssh(&params, &auth, cols, rows, ctx))
}

fn is_eagain(e: &ssh2::Error) -> bool {
    e.code() == ErrorCode::Session(-37)
}

/// Erreur d'entrée-sortie sur le canal : connexion perdue, ou autre.
fn channel_error(sess: &Session, what: &str, e: &io::Error) -> String {
    if crate::tunnel::io_session_lost(sess, e) {
        format!("connexion perdue ({e})")
    } else {
        format!("{what} impossible ({e})")
    }
}

fn run_ssh(params: &ConnectParams, auth: &AuthCache, cols: u16, rows: u16, ctx: &Ctx) -> Result<Option<String>, String> {
    let sess = ssh::connect_session(params, auth, &ShellPrompter::new(ctx)).map_err(|e| format!("{e:#}"))?;
    if ctx.stopped() {
        return Ok(None);
    }
    sys::set_tcp_keepalive(sys::raw(&sess));
    ctx.send(ShellEvent::Status("Ouverture du terminal…".into()));
    let setup = |e: ssh2::Error| format!("le serveur refuse le terminal : {}", ssh::describe(&e));
    let mut ch = sess.channel_session().map_err(setup)?;
    // stderr mêlé à stdout (sinon des données non lues bloqueraient le canal).
    ch.handle_extended_data(ExtendedData::Merge).map_err(setup)?;
    ch.request_pty("xterm-256color", None, Some((cols as u32, rows as u32, 0, 0))).map_err(setup)?;
    let mut agent = start_agent_forwarding(&sess, &mut ch, params, ctx);
    ch.shell().map_err(setup)?;
    ctx.send(ShellEvent::Started);
    sess.set_blocking(false);

    let result = ssh_loop(&sess, &mut ch, (cols, rows), ctx, &mut agent, params.keepalive);
    // Arrête le transfert d'agent avant de fermer le canal (Unix).
    #[cfg(unix)]
    drop(agent);

    // Connexion perdue : rien à fermer proprement (chaque essai attendrait
    // le délai en vain).
    if result.is_ok() {
        sess.set_blocking(true);
        sess.set_timeout(1500);
        let _ = ch.close();
        let _ = sess.disconnect(None, "Fin de session", None);
    }
    result
}

/// Transfert de l'agent SSH, si le profil le demande et qu'un agent local
/// existe. Un refus du serveur est signalé dans le terminal, sans plus.
#[cfg(unix)]
fn start_agent_forwarding(
    sess: &Session,
    ch: &mut ssh2::Channel,
    params: &ConnectParams,
    ctx: &Ctx,
) -> Option<crate::agent_fwd::AgentForward> {
    if !params.profile.forward_agent {
        return None;
    }
    let note = |m: &str| {
        let _ = ctx.events.send(ShellEvent::Data(format!("\x1b[33m[{m}]\x1b[0m\r\n").into_bytes()));
    };
    if crate::agent_fwd::agent_socket().is_none() {
        note("Agent SSH non transféré : aucun agent sur cet ordinateur (SSH_AUTH_SOCK)");
        return None;
    }
    let agent = crate::agent_fwd::AgentForward::install(sess);
    match ch.request_auth_agent_forwarding() {
        Ok(()) => Some(agent),
        Err(e) => {
            note(&format!("Le serveur refuse le transfert de l'agent ({})", ssh::describe(&e)));
            None
        }
    }
}

#[cfg(not(unix))]
fn start_agent_forwarding(_: &Session, _: &mut ssh2::Channel, _: &ConnectParams, _: &Ctx) -> Option<NoAgent> {
    None
}

/// Windows : pas de transfert d'agent.
#[cfg(not(unix))]
struct NoAgent;

#[cfg(not(unix))]
impl NoAgent {
    fn pump(&mut self) -> bool {
        false
    }
    fn poll_fds(&self) -> Vec<sys::PollFd> {
        Vec::new()
    }
}

#[cfg(unix)]
type Agent = crate::agent_fwd::AgentForward;
#[cfg(not(unix))]
type Agent = NoAgent;

/// Messages de maintien du terminal sans réponse au-delà desquels la
/// connexion est déclarée perdue (comme `ServerAliveCountMax` d'OpenSSH).
const KEEPALIVE_MISSES: u32 = 3;

/// Maintien de la connexion d'un terminal : un message quand rien ne passe
/// depuis `every` (il garde ouverte une connexion inactive : box, pare-feu,
/// `ClientAliveInterval` du serveur). Le serveur y répond toujours ; rien
/// reçu après `KEEPALIVE_MISSES` messages : connexion perdue.
struct Keepalive {
    every: Duration,
    next: Instant,
    unanswered: u32,
    heard: Instant,
}

impl Keepalive {
    fn new(secs: u32) -> Option<Self> {
        // Pas moins de 2 s : en dessous, libssh2 n'enverrait pas à chaque appel.
        let every = Duration::from_secs(u64::from(secs.max(2)));
        (secs > 0).then(|| Self { every, next: Instant::now() + every, unanswered: 0, heard: Instant::now() })
    }

    /// Le serveur a envoyé quelque chose.
    fn heard(&mut self) {
        self.unanswered = 0;
        self.heard = Instant::now();
        self.next = self.heard + self.every;
    }
}

/// Des données du serveur attendent d'être lues (sans attendre).
fn readable(sess: &Session) -> bool {
    let mut fds = [sys::PollFd::new(sys::raw(sess), sys::IN)];
    sys::poll(&mut fds, 0) > 0 && fds[0].revents() & sys::IN != 0
}

fn ssh_loop(
    sess: &Session,
    ch: &mut ssh2::Channel,
    size: (u16, u16),
    ctx: &Ctx,
    agent: &mut Option<Agent>,
    keepalive_secs: u32,
) -> Result<Option<String>, String> {
    // Cadence des messages réglée ici : libssh2 envoie à chaque appel (son
    // intervalle minimal est de 2 s).
    let mut keepalive = Keepalive::new(keepalive_secs);
    if keepalive.is_some() {
        sess.set_keepalive(true, 2);
    }
    let mut out: Vec<u8> = Vec::new();
    // Longueur d'une écriture interrompue : à rappeler à l'identique.
    let mut inflight: Option<usize> = None;
    // Taille du pty : demandée, en cours d'envoi, connue du serveur.
    let mut size_wanted = size;
    let mut size_inflight: Option<(u16, u16)> = None;
    let mut size_sent = size;
    let mut held: Option<Vec<u8>> = None;
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        if ctx.stopped() {
            return Ok(None);
        }
        ctx.drain_wake();
        // Réponse à un message de maintien : libssh2 la lit en même temps que
        // le reste (écriture, lecture) sans la signaler, d'où ce coup d'œil.
        if let Some(k) = keepalive.as_mut()
            && k.unanswered > 0
            && readable(sess)
        {
            k.heard();
        }
        loop {
            match ctx.cmds.try_recv() {
                Ok(ShellCmd::Write(d)) => out.extend_from_slice(&d),
                Ok(ShellCmd::Resize(c, r)) => size_wanted = (c, r),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(None),
            }
        }
        let mut progress = false;

        if !out.is_empty() {
            let len = inflight.unwrap_or_else(|| out.len().min(WRITE_CHUNK));
            match ch.write(&out[..len]) {
                Ok(n) => {
                    out.drain(..n);
                    inflight = None;
                    progress = true;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => inflight = Some(len),
                Err(e) => return Err(channel_error(sess, "envoi", &e)),
            }
        }

        if size_inflight.is_none() && size_wanted != size_sent {
            size_inflight = Some(size_wanted);
        }
        if let Some((c, r)) = size_inflight {
            match ch.request_pty_size(c as u32, r as u32, None, None) {
                Ok(()) => {
                    size_sent = (c, r);
                    size_inflight = None;
                    progress = true;
                }
                Err(e) if is_eagain(&e) => {}
                Err(e) if crate::tunnel::session_lost(&e) => return Err(format!("connexion perdue ({})", ssh::describe(&e))),
                Err(_) => {
                    // Refusé par le serveur : on n'insiste pas.
                    size_sent = (c, r);
                    size_inflight = None;
                }
            }
        }

        if ctx.flush_held(&mut held) {
            match ch.read(&mut buf) {
                Ok(0) => {
                    let code = ch.exit_status().ok();
                    return Ok(Some(match code {
                        Some(c) if c != 0 => format!("session terminée (code {c})"),
                        _ => "session terminée".to_string(),
                    }));
                }
                Ok(n) => {
                    ctx.deliver(&mut held, buf[..n].to_vec());
                    progress = true;
                    if let Some(k) = keepalive.as_mut() {
                        k.heard();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(channel_error(sess, "lecture", &e)),
            }
        }

        if let Some(a) = agent.as_mut() {
            progress |= a.pump();
        }

        let outbound_blocked = matches!(sess.block_directions(), BlockDirections::Outbound | BlockDirections::Both);
        if !progress
            && held.is_none()
            && let Some(k) = keepalive.as_mut()
            && Instant::now() >= k.next
        {
            if k.unanswered >= KEEPALIVE_MISSES {
                return Err(format!("connexion perdue (le serveur ne répond plus depuis {} s)", k.heard.elapsed().as_secs()));
            }
            // Seulement si rien d'autre n'attend d'être envoyé : un paquet
            // laissé à moitié envoyé bloquerait la session (libssh2).
            if out.is_empty() && size_inflight.is_none() && !outbound_blocked {
                match sess.keepalive_send() {
                    Ok(_) => k.unanswered += 1,
                    Err(e) if crate::tunnel::session_lost(&e) => {
                        return Err(format!("connexion perdue ({})", ssh::describe(&e)));
                    }
                    Err(_) => {}
                }
            }
            k.next = Instant::now() + k.every;
        }

        if !progress {
            let mut ev = if held.is_none() { sys::IN } else { 0 };
            if outbound_blocked {
                ev |= sys::OUT;
            }
            let timeout = if held.is_some() { 10 } else { 1000 };
            let mut fds = vec![sys::PollFd::new(sys::raw(sess), ev), sys::PollFd::new(ctx.wake.raw(), sys::IN)];
            if let Some(a) = agent.as_ref() {
                fds.extend(a.poll_fds());
            }
            sys::poll(&mut fds, timeout);
            if fds[0].revents() & sys::IN != 0
                && let Some(k) = keepalive.as_mut()
            {
                k.heard();
            }
        }
    }
}

// ----------------------------------------------------------------------
// Shell local
// ----------------------------------------------------------------------

/// Le terminal local est-il disponible sur ce système ?
pub const LOCAL_AVAILABLE: bool = cfg!(any(unix, windows));

/// Lance un shell sur cette machine (`None` : le shell de l'utilisateur ;
/// PowerShell sous Windows).
#[cfg(any(unix, windows))]
pub fn spawn_local(shell: Option<LocalShell>, dir: PathBuf, cols: u16, rows: u16, notify: Notify) -> ShellHandle {
    spawn(notify, "shell-local".into(), move |ctx| local::run(shell, dir, cols, rows, ctx))
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_local(_shell: Option<LocalShell>, _dir: PathBuf, _cols: u16, _rows: u16, _notify: Notify) -> ShellHandle {
    failed("le terminal local n'est pas disponible sur ce système".into())
}

/// Windows : pseudo-console (ConPTY). Ses tubes se lisent sans bloquer mais
/// ne se surveillent pas avec `poll` : attente sur la socket de réveil (saisie
/// immédiate) avec un délai qui s'allonge quand rien ne se passe.
#[cfg(windows)]
mod local {
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, EventedReadWrite};

use super::{Ctx, LocalShell, ShellCmd, ShellEvent, READ_CHUNK};
use crate::sys;

fn window_size(cols: u16, rows: u16) -> WindowSize {
    WindowSize { num_lines: rows, num_cols: cols, cell_width: 8, cell_height: 16 }
}

pub(super) fn run(shell: Option<LocalShell>, dir: PathBuf, cols: u16, rows: u16, ctx: &Ctx) -> Result<Option<String>, String> {
    let mut env: HashMap<String, String> =
        [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let shell = shell.map(|s| {
        env.extend(s.env.iter().cloned());
        tty::Shell::new(s.program, s.args)
    });
    let options = tty::Options { shell, working_directory: Some(dir), drain_on_exit: true, env, escape_args: true };
    let mut pty = tty::new(&options, window_size(cols, rows), 0).map_err(|e| format!("lancement du shell impossible : {e}"))?;
    ctx.send(ShellEvent::Started);
    let mut out: Vec<u8> = Vec::new();
    let mut held: Option<Vec<u8>> = None;
    let mut buf = vec![0u8; READ_CHUNK];
    let mut exit: Option<Option<i32>> = None;
    let mut idle_ms: i32 = 1;
    loop {
        if ctx.stopped() {
            return Ok(None);
        }
        ctx.drain_wake();
        loop {
            match ctx.cmds.try_recv() {
                Ok(ShellCmd::Write(d)) => out.extend_from_slice(&d),
                Ok(ShellCmd::Resize(c, r)) => pty.on_resize(window_size(c, r)),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(None),
            }
        }
        let mut progress = false;
        if !out.is_empty() {
            match pty.writer().write(&out) {
                Ok(0) => {}
                Ok(n) => {
                    out.drain(..n);
                    progress = true;
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(_) => out.clear(),
            }
        }
        if ctx.flush_held(&mut held) {
            // 0 : rien pour l'instant (lecture non bloquante), pas la fin.
            match pty.reader().read(&mut buf) {
                Ok(0) => {}
                Ok(n) => {
                    ctx.deliver(&mut held, buf[..n].to_vec());
                    progress = true;
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(_) => exit = exit.or(Some(None)),
            }
        }
        if exit.is_none()
            && let Some(ChildEvent::Exited(status)) = pty.next_child_event()
        {
            exit = Some(status.and_then(|s| s.code()));
        }
        // Processus terminé et sortie lue jusqu'au bout.
        if let Some(code) = exit
            && !progress
            && held.is_none()
        {
            return Ok(Some(match code {
                Some(c) if c != 0 => format!("processus terminé (code {c})"),
                _ => "processus terminé".into(),
            }));
        }
        if progress {
            idle_ms = 1;
        } else {
            sys::poll(&mut [sys::PollFd::new(ctx.wake.raw(), sys::IN)], idle_ms);
            idle_ms = (idle_ms * 2).min(30);
        }
    }
}
}

#[cfg(unix)]
mod local {
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;
use std::thread;
use std::time::Duration;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty;

use super::{Ctx, LocalShell, ShellCmd, ShellEvent, READ_CHUNK};
use crate::sys;

fn window_size(cols: u16, rows: u16) -> WindowSize {
    WindowSize { num_lines: rows, num_cols: cols, cell_width: 8, cell_height: 16 }
}

pub(super) fn run(shell: Option<LocalShell>, dir: PathBuf, cols: u16, rows: u16, ctx: &Ctx) -> Result<Option<String>, String> {
    let mut env: HashMap<String, String> =
        [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let shell = shell.map(|s| {
        env.extend(s.env.iter().cloned());
        tty::Shell::new(s.program, s.args)
    });
    let options = tty::Options { shell, working_directory: Some(dir), drain_on_exit: true, env };
    // Le thread possède le pty : sa libération attend la fin du processus.
    let mut pty = tty::new(&options, window_size(cols, rows), 0).map_err(|e| format!("lancement du shell impossible : {e}"))?;
    ctx.send(ShellEvent::Started);
    let pid = pty.child().id() as libc::pid_t;
    let fd = pty.file().as_raw_fd();
    let mut out: Vec<u8> = Vec::new();
    let mut held: Option<Vec<u8>> = None;
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        if ctx.stopped() {
            return Ok(None);
        }
        ctx.drain_wake();
        loop {
            match ctx.cmds.try_recv() {
                Ok(ShellCmd::Write(d)) => out.extend_from_slice(&d),
                Ok(ShellCmd::Resize(c, r)) => pty.on_resize(window_size(c, r)),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(None),
            }
        }
        let mut progress = false;
        if !out.is_empty() {
            match pty.file().write(&out) {
                Ok(n) => {
                    out.drain(..n);
                    progress = true;
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(_) => out.clear(),
            }
        }
        if ctx.flush_held(&mut held) {
            match pty.file().read(&mut buf) {
                Ok(0) => return Ok(Some(exit_message(pid))),
                Ok(n) => {
                    ctx.deliver(&mut held, buf[..n].to_vec());
                    progress = true;
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                // EIO : le shell est terminé.
                Err(_) => return Ok(Some(exit_message(pid))),
            }
        }
        if !progress {
            let mut ev = if held.is_none() { sys::IN } else { 0 };
            if !out.is_empty() {
                ev |= sys::OUT;
            }
            let timeout = if held.is_some() { 10 } else { 1000 };
            sys::poll(&mut [sys::PollFd::new(fd, ev), sys::PollFd::new(ctx.wake.raw(), sys::IN)], timeout);
        }
    }
}

fn exit_message(pid: libc::pid_t) -> String {
    let mut status = 0;
    for _ in 0..20 {
        if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == pid {
            if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) != 0 {
                return format!("processus terminé (code {})", libc::WEXITSTATUS(status));
            }
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    "processus terminé".into()
}
}
