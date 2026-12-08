//! Transfert de l'agent SSH (`ssh -A`) pour le terminal SSH : les programmes
//! du serveur (`git`, `ssh` vers une autre machine…) utilisent les clés de
//! l'agent de cet ordinateur, sans qu'elles quittent celui-ci.
//!
//! Le serveur ouvre un canal « auth-agent@openssh.com » par connexion d'un
//! programme à l'agent. libssh2 le signale par une fonction de rappel, que la
//! crate `ssh2` n'expose pas : elle est enregistrée ici directement, et ne fait
//! que noter le canal. La boucle du terminal relaie ensuite chaque canal vers
//! l'agent local (`SSH_AUTH_SOCK`), en mode non bloquant.
//!
//! macOS et Linux seulement (sous Windows, l'agent est un tube nommé).

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::raw::{c_char, c_int};
use std::os::unix::net::UnixStream;
use std::sync::Mutex;

use ssh2::Session;
use ssh2::libssh2_sys as raw;

use crate::sys;

const EAGAIN: isize = raw::LIBSSH2_ERROR_EAGAIN as isize;
/// `LIBSSH2_CALLBACK_AUTHAGENT` (libssh2.h).
const CALLBACK_AUTHAGENT: c_int = 7;
/// Données en attente au plus, dans chaque sens (les messages de l'agent
/// sont petits).
const BUF_CAP: usize = 64 * 1024;

type Callback = unsafe extern "C" fn();
type AuthAgentFn = unsafe extern "C" fn(*mut raw::LIBSSH2_SESSION, *mut raw::LIBSSH2_CHANNEL, *mut *mut c_void);

unsafe extern "C" {
    // Présente dans libssh2 ≥ 1.11.1 (liée par libssh2-sys), sans liaison Rust.
    fn libssh2_session_callback_set2(
        session: *mut raw::LIBSSH2_SESSION,
        cbtype: c_int,
        callback: Option<Callback>,
    ) -> Option<Callback>;
}

/// Canaux d'agent ouverts par les serveurs et pas encore pris en charge :
/// (session, canal). Remplie par la fonction de rappel, vidée par la boucle
/// du terminal de la session concernée.
static PENDING: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Appelée par libssh2 pendant la lecture des paquets : note le canal, sans
/// rien appeler d'autre de libssh2.
unsafe extern "C" fn on_agent_channel(
    session: *mut raw::LIBSSH2_SESSION,
    channel: *mut raw::LIBSSH2_CHANNEL,
    _abstract: *mut *mut c_void,
) {
    if !channel.is_null() {
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).push((session as usize, channel as usize));
    }
}

/// Chemin de l'agent local, s'il y en a un.
pub fn agent_socket() -> Option<std::path::PathBuf> {
    std::env::var_os("SSH_AUTH_SOCK").filter(|s| !s.is_empty()).map(Into::into)
}

/// Une connexion d'un programme du serveur à l'agent.
struct AgentConn {
    chan: *mut raw::LIBSSH2_CHANNEL,
    agent: Option<UnixStream>,
    /// Agent → serveur.
    to_chan: Vec<u8>,
    /// Serveur → agent.
    to_agent: Vec<u8>,
    agent_eof: bool,
    eof_sent: bool,
    chan_eof: bool,
    /// Fermeture du canal faite ; reste à le libérer.
    closed: bool,
    dead: bool,
}

impl AgentConn {
    fn finished(&self) -> bool {
        self.dead || (self.chan_eof && self.to_agent.is_empty() && (self.agent_eof || self.agent.is_none()))
    }
}

/// Transfert d'agent actif sur une session (à créer après elle, et donc
/// détruit avant elle).
pub struct AgentForward {
    session: *mut raw::LIBSSH2_SESSION,
    conns: Vec<AgentConn>,
}

impl AgentForward {
    /// Prépare la session à recevoir les canaux d'agent. À appeler avant
    /// `request_auth_agent_forwarding` sur le canal du terminal.
    pub fn install(sess: &Session) -> Self {
        let session: *mut raw::LIBSSH2_SESSION = &mut *sess.raw();
        // SAFETY : la session est valide ; la fonction a la signature attendue
        // par libssh2 pour LIBSSH2_CALLBACK_AUTHAGENT (vue comme générique).
        unsafe {
            let cb = std::mem::transmute::<AuthAgentFn, Callback>(on_agent_channel);
            libssh2_session_callback_set2(session, CALLBACK_AUTHAGENT, Some(cb));
        }
        Self { session, conns: Vec::new() }
    }

    /// Fait circuler les données de toutes les connexions à l'agent.
    /// Renvoie `true` s'il y a eu du progrès.
    pub fn pump(&mut self) -> bool {
        let mut progress = false;
        // Nouveaux canaux de cette session.
        {
            let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
            let mine = self.session as usize;
            pending.retain(|&(s, c)| {
                if s != mine {
                    return true;
                }
                let agent = agent_socket().and_then(|p| UnixStream::connect(p).ok());
                if let Some(a) = &agent {
                    let _ = a.set_nonblocking(true);
                }
                let failed = agent.is_none();
                self.conns.push(AgentConn {
                    chan: c as *mut raw::LIBSSH2_CHANNEL,
                    agent,
                    to_chan: Vec::new(),
                    to_agent: Vec::new(),
                    agent_eof: failed,
                    eof_sent: false,
                    chan_eof: false,
                    closed: false,
                    dead: failed,
                });
                false
            });
        }
        let mut buf = [0u8; 16 * 1024];
        for c in &mut self.conns {
            progress |= step(c, &mut buf);
        }
        // Canaux terminés : fermés puis libérés (chaque appel peut devoir
        // être répété en mode non bloquant).
        self.conns.retain_mut(|c| {
            if !c.finished() {
                return true;
            }
            // SAFETY : canal reçu de libssh2 pour cette session, pas encore libéré.
            unsafe {
                if !c.closed {
                    match raw::libssh2_channel_close(c.chan) as isize {
                        EAGAIN => return true,
                        _ => c.closed = true,
                    }
                }
                if raw::libssh2_channel_free(c.chan) as isize == EAGAIN {
                    return true;
                }
            }
            progress = true;
            false
        });
        progress
    }

    /// Sockets de l'agent à surveiller pendant l'attente.
    pub fn poll_fds(&self) -> Vec<sys::PollFd> {
        self.conns
            .iter()
            .filter_map(|c| {
                let a = c.agent.as_ref()?;
                let mut ev = 0;
                if !c.agent_eof && c.to_chan.len() < BUF_CAP {
                    ev |= sys::IN;
                }
                if !c.to_agent.is_empty() {
                    ev |= sys::OUT;
                }
                Some(sys::PollFd::new(a.as_raw_fd(), ev))
            })
            .collect()
    }
}

impl Drop for AgentForward {
    fn drop(&mut self) {
        // Plus de nouveaux canaux ; ceux en cours sont libérés avec la session.
        // SAFETY : la session est encore valide (détruite après ce transfert).
        unsafe {
            libssh2_session_callback_set2(self.session, CALLBACK_AUTHAGENT, None);
        }
        let mine = self.session as usize;
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).retain(|&(s, _)| s != mine);
    }
}

/// Une étape de circulation pour une connexion.
fn step(c: &mut AgentConn, buf: &mut [u8]) -> bool {
    let mut progress = false;
    if c.dead {
        return false;
    }
    // Agent → tampon.
    if let Some(a) = c.agent.as_mut()
        && !c.agent_eof
        && c.to_chan.len() < BUF_CAP
    {
        match a.read(buf) {
            Ok(0) => {
                c.agent_eof = true;
                progress = true;
            }
            Ok(n) => {
                c.to_chan.extend_from_slice(&buf[..n]);
                progress = true;
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(_) => c.dead = true,
        }
    }
    // SAFETY : canal valide tant qu'il n'est pas libéré (voir `pump`) ; les
    // pointeurs et longueurs désignent nos tampons.
    unsafe {
        // Tampon → serveur.
        if !c.to_chan.is_empty() {
            let rc = raw::libssh2_channel_write_ex(c.chan, 0, c.to_chan.as_ptr() as *const c_char, c.to_chan.len());
            if rc > 0 {
                c.to_chan.drain(..rc as usize);
                progress = true;
            } else if rc != EAGAIN && rc < 0 {
                c.dead = true;
            }
        } else if c.agent_eof && !c.eof_sent {
            match raw::libssh2_channel_send_eof(c.chan) as isize {
                EAGAIN => {}
                _ => {
                    c.eof_sent = true;
                    progress = true;
                }
            }
        }
        // Serveur → tampon.
        if !c.chan_eof && c.to_agent.len() < BUF_CAP {
            let rc = raw::libssh2_channel_read_ex(c.chan, 0, buf.as_mut_ptr() as *mut c_char, buf.len());
            if rc > 0 {
                c.to_agent.extend_from_slice(&buf[..rc as usize]);
                progress = true;
            } else if rc == 0 {
                if raw::libssh2_channel_eof(c.chan) != 0 {
                    c.chan_eof = true;
                    progress = true;
                }
            } else if rc != EAGAIN {
                c.dead = true;
            }
        }
    }
    // Tampon → agent.
    if let Some(a) = c.agent.as_mut()
        && !c.to_agent.is_empty()
    {
        match a.write(&c.to_agent) {
            Ok(n) => {
                c.to_agent.drain(..n);
                progress = true;
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(_) => c.dead = true,
        }
    }
    if c.chan_eof && c.to_agent.is_empty() && !c.agent_eof {
        // Le programme distant a fini : l'agent n'a plus rien à recevoir.
        if let Some(a) = c.agent.take() {
            let _ = a.shutdown(std::net::Shutdown::Both);
        }
        c.agent_eof = true;
        progress = true;
    }
    progress
}
