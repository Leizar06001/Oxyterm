//! Thread de navigation d'un onglet : possède la connexion SSH/SFTP et
//! exécute les commandes envoyées par l'interface (lister, créer, renommer,
//! supprimer…). Les transferts utilisent une connexion séparée
//! (voir [`crate::transfer`]) pour ne jamais bloquer la navigation.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use crate::fsentry::FileEntry;
use crate::prompt::{PromptKind, PromptReply, PromptRequest, Prompter};
use crate::ssh::{self, AuthCache, ConnectParams};
use crate::transfer::TransferEnd;

/// Fonction appelée après chaque événement pour réveiller l'interface.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug)]
pub enum BrowseCmd {
    List(PathBuf),
    Mkdir(PathBuf),
    Rename { from: PathBuf, to: PathBuf },
    Delete(Vec<PathBuf>),
    Chmod { path: PathBuf, mode: u32 },
}

#[derive(Debug)]
pub enum SessionEvent {
    Status(String),
    Connected { home: PathBuf },
    Listing { path: PathBuf, entries: Vec<FileEntry> },
    ListError { path: PathBuf, error: String },
    /// Opération réussie (message pour le journal) ; la vue distante doit être rafraîchie.
    OpDone(String),
    OpError(String),
    Prompt(PromptRequest),
    /// Un transfert s'est terminé : rafraîchir le volet de destination.
    TransferFinished { job_id: u64, dst: Arc<TransferEnd>, dst_dir: PathBuf },
    Log(String),
    Disconnected(Option<String>),
}

/// Relais des questions vers l'interface via le canal d'événements.
pub struct EventPrompter {
    pub tx: Sender<SessionEvent>,
    pub notify: Notify,
}

impl Prompter for EventPrompter {
    fn ask(&self, kind: PromptKind) -> PromptReply {
        let (req, rx) = PromptRequest::new(kind);
        if self.tx.send(SessionEvent::Prompt(req)).is_err() {
            return PromptReply::Cancel;
        }
        (self.notify)();
        rx.recv().unwrap_or(PromptReply::Cancel)
    }

    fn status(&self, msg: &str) {
        let _ = self.tx.send(SessionEvent::Status(msg.to_string()));
        (self.notify)();
    }
}

pub struct SessionHandle {
    pub cmd: Sender<BrowseCmd>,
    pub events: Receiver<SessionEvent>,
}

impl SessionHandle {
    pub fn send(&self, cmd: BrowseCmd) -> bool {
        self.cmd.send(cmd).is_ok()
    }
}

/// Lance le thread de navigation. `auth` est partagé avec les transferts et
/// survit aux reconnexions de l'onglet.
pub fn spawn_session(params: ConnectParams, auth: Arc<AuthCache>, notify: Notify) -> SessionHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let handle = SessionHandle { cmd: cmd_tx, events: ev_rx };
    thread::Builder::new()
        .name(format!("ssh-{}", params.profile.host))
        .spawn(move || browse_worker(params, auth, cmd_rx, ev_tx, notify))
        .expect("création du thread SSH");
    handle
}

fn browse_worker(
    params: ConnectParams,
    auth: Arc<AuthCache>,
    cmd_rx: Receiver<BrowseCmd>,
    tx: Sender<SessionEvent>,
    notify: Notify,
) {
    let send = |ev: SessionEvent| {
        let ok = tx.send(ev).is_ok();
        notify();
        ok
    };
    let prompter = EventPrompter { tx: tx.clone(), notify: notify.clone() };
    let conn = match ssh::connect(&params, &auth, &prompter) {
        Ok(c) => c,
        Err(e) => {
            send(SessionEvent::Disconnected(Some(format!("{e:#}"))));
            return;
        }
    };
    if !send(SessionEvent::Connected { home: conn.home.clone() }) {
        return;
    }

    let lost = |e: &ssh2::Error| -> Option<String> {
        ssh::is_connection_error(e).then(|| format!("Connexion perdue : {}", ssh::describe(e)))
    };

    loop {
        let cmd = match cmd_rx.recv_timeout(Duration::from_secs(20)) {
            Ok(c) => c,
            Err(RecvTimeoutError::Timeout) => {
                if let Err(e) = conn.session.keepalive_send() {
                    send(SessionEvent::Disconnected(Some(format!("Connexion perdue : {}", ssh::describe(&e)))));
                    return;
                }
                continue;
            }
            // Onglet fermé.
            Err(RecvTimeoutError::Disconnected) => {
                let _ = conn.session.disconnect(None, "Fermeture", None);
                return;
            }
        };
        let result: Result<SessionEvent, ssh2::Error> = match cmd {
            BrowseCmd::List(path) => match ssh::list_remote(&conn.sftp, &path) {
                Ok(entries) => Ok(SessionEvent::Listing { path, entries }),
                Err(e) if ssh::is_connection_error(&e) => Err(e),
                Err(e) => Ok(SessionEvent::ListError { error: format!("{} : {}", path.display(), ssh::describe(&e)), path }),
            },
            BrowseCmd::Mkdir(path) => conn
                .sftp
                .mkdir(&path, 0o755)
                .map(|_| SessionEvent::OpDone(format!("Dossier créé : {}", path.display())))
                .or_else(|e| op_error(e, format!("Création de {}", path.display()))),
            BrowseCmd::Rename { from, to } => conn
                .sftp
                .rename(&from, &to, None)
                .map(|_| SessionEvent::OpDone(format!("Renommé : {} → {}", from.display(), to.display())))
                .or_else(|e| op_error(e, format!("Renommage de {}", from.display()))),
            BrowseCmd::Chmod { path, mode } => ssh::chmod_remote(&conn.sftp, &path, mode)
                .map(|_| SessionEvent::OpDone(format!("Droits de {} : {:o}", path.display(), mode & 0o7777)))
                .or_else(|e| op_error(e, format!("Changement des droits de {}", path.display()))),
            BrowseCmd::Delete(paths) => {
                let mut count = 0;
                let mut failure = None;
                for p in &paths {
                    send(SessionEvent::Status(format!("Suppression de {}…", p.display())));
                    match ssh::remove_remote(&conn.sftp, p) {
                        Ok(n) => count += n,
                        Err(e) => {
                            failure = Some((p.clone(), e));
                            break;
                        }
                    }
                }
                match failure {
                    None => Ok(SessionEvent::OpDone(format!("{count} élément(s) supprimé(s)"))),
                    Some((p, e)) => op_error(e, format!("Suppression de {} ({count} élément(s) supprimé(s) avant l'erreur)", p.display())),
                }
            }
        };
        match result {
            Ok(ev) => {
                if !send(ev) {
                    return;
                }
            }
            Err(e) => {
                let msg = lost(&e).unwrap_or_else(|| ssh::describe(&e));
                send(SessionEvent::Disconnected(Some(msg)));
                return;
            }
        }
    }
}

/// Erreur d'opération : remonte les pertes de connexion, sinon un `OpError`.
fn op_error(e: ssh2::Error, what: String) -> Result<SessionEvent, ssh2::Error> {
    if ssh::is_connection_error(&e) {
        Err(e)
    } else {
        Ok(SessionEvent::OpError(format!("{what} : {}", ssh::describe(&e))))
    }
}
