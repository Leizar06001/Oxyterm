//! Édition d'un fichier distant avec un éditeur local : le fichier est
//! téléchargé dans un dossier privé, ouvert dans l'éditeur, puis renvoyé à
//! chaque enregistrement. Les échanges passent par la file de transferts de
//! l'onglet ; le renvoi n'écrase le fichier distant sans demander que s'il
//! n'a pas changé depuis son ouverture.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crate::transfer::{ConflictMode, JobState, RemoteStamp, TransferEnd, TransferItem, TransferManager};

static NEXT_EDIT_ID: AtomicU64 = AtomicU64::new(1);

/// Intervalle entre deux vérifications du fichier local.
const CHECK_EVERY: Duration = Duration::from_millis(400);
/// Un changement doit être stable ce temps-là avant l'envoi (écriture terminée).
const SETTLE: Duration = Duration::from_millis(600);

/// Taille et date de modification du fichier local.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct LocalStamp {
    len: u64,
    mtime: SystemTime,
}

fn local_stamp(path: &Path) -> Option<LocalStamp> {
    let m = fs::metadata(path).ok()?;
    Some(LocalStamp { len: m.len(), mtime: m.modified().ok()? })
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditState {
    Downloading(u64),
    /// Surveillance du fichier local.
    Watching,
    Uploading(u64),
    /// Le téléchargement initial a échoué.
    Failed(String),
}

#[derive(Debug, PartialEq)]
pub enum EditEvent {
    /// Fichier prêt : l'ouvrir dans l'éditeur.
    Opened,
    Uploaded,
    /// Envoi refusé par l'utilisateur (fichier distant modifié entre-temps).
    UploadCancelled,
    UploadFailed(String),
    DownloadFailed(String),
}

pub struct EditSession {
    pub id: u64,
    pub end: Arc<TransferEnd>,
    pub remote_path: PathBuf,
    pub local_path: PathBuf,
    dir: PathBuf,
    pub state: EditState,
    /// État connu du fichier distant (dernier téléchargement ou envoi).
    remote_known: Option<RemoteStamp>,
    /// État du fichier local correspondant au contenu distant connu.
    baseline: Option<LocalStamp>,
    /// Changement repéré, en attente de stabilité.
    pending: Option<(LocalStamp, Instant)>,
    /// Envoi en cours : l'état local envoyé.
    sending: Option<LocalStamp>,
    last_check: Option<Instant>,
    /// Dernière modification non envoyée (échec ou refus).
    pub unsent: bool,
    pub uploads: u32,
    pub last_upload: Option<SystemTime>,
}

impl EditSession {
    /// Crée le dossier de travail et lance le téléchargement.
    pub fn start(
        end: Arc<TransferEnd>,
        remote_path: PathBuf,
        cache_root: &Path,
        transfers: &mut TransferManager,
    ) -> Result<Self, String> {
        if end.is_local() {
            return Err("L'édition ne concerne que les fichiers distants.".into());
        }
        let name = remote_path
            .file_name()
            .ok_or_else(|| format!("{} : nom de fichier invalide", remote_path.display()))?
            .to_os_string();
        let id = NEXT_EDIT_ID.fetch_add(1, Ordering::Relaxed);
        // Un dossier par édition : le fichier garde son nom (coloration de
        // l'éditeur) sans collision entre serveurs.
        let dir = cache_root.join(format!("{}-{id}", std::process::id()));
        fs::create_dir_all(cache_root).map_err(|e| format!("{} : {e}", cache_root.display()))?;
        crate::sys::create_private_dir(&dir, false).map_err(|e| format!("{} : {e}", dir.display()))?;
        let job = transfers
            .enqueue_with(
                end.clone(),
                TransferEnd::local(),
                vec![TransferItem { src: remote_path.clone() }],
                dir.clone(),
                ConflictMode::Overwrite,
            )
            .ok_or("Téléchargement impossible")?;
        Ok(Self {
            id,
            local_path: dir.join(name),
            end,
            remote_path,
            dir,
            state: EditState::Downloading(job),
            remote_known: None,
            baseline: None,
            pending: None,
            sending: None,
            last_check: None,
            unsent: false,
            uploads: 0,
            last_upload: None,
        })
    }

    pub fn file_name(&self) -> String {
        self.remote_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Le fichier local contient-il des modifications non envoyées ?
    pub fn has_unsent_changes(&self) -> bool {
        if self.unsent {
            return true;
        }
        match (self.baseline, local_stamp(&self.local_path)) {
            (Some(b), Some(now)) => b != now,
            _ => false,
        }
    }

    /// À appeler régulièrement : suit les transferts et surveille le fichier.
    pub fn poll(&mut self, transfers: &mut TransferManager) -> Option<EditEvent> {
        match self.state.clone() {
            EditState::Failed(_) => None,
            EditState::Downloading(job_id) => {
                let p = transfers.job(job_id)?.progress();
                match p.state {
                    JobState::Done => {
                        self.remote_known = p.remote_stamp;
                        self.baseline = local_stamp(&self.local_path);
                        self.state = EditState::Watching;
                        Some(EditEvent::Opened)
                    }
                    JobState::Failed(e) => {
                        let msg = p.errors.first().cloned().unwrap_or(e);
                        self.state = EditState::Failed(msg.clone());
                        Some(EditEvent::DownloadFailed(msg))
                    }
                    JobState::Cancelled => {
                        self.state = EditState::Failed("Téléchargement annulé".into());
                        Some(EditEvent::DownloadFailed("Téléchargement annulé".into()))
                    }
                    _ => None,
                }
            }
            EditState::Uploading(job_id) => {
                let Some(job) = transfers.job(job_id) else {
                    // Retiré de la liste avant la fin : on considère l'envoi perdu.
                    self.state = EditState::Watching;
                    self.unsent = true;
                    return Some(EditEvent::UploadFailed("Envoi retiré de la file".into()));
                };
                let p = job.progress();
                let sent = self.sending;
                let event = match p.state {
                    JobState::Done => {
                        if p.remote_stamp.is_some() {
                            self.remote_known = p.remote_stamp;
                        }
                        self.unsent = false;
                        self.uploads += 1;
                        self.last_upload = Some(SystemTime::now());
                        EditEvent::Uploaded
                    }
                    JobState::Cancelled => {
                        self.unsent = true;
                        EditEvent::UploadCancelled
                    }
                    JobState::Failed(e) => {
                        self.unsent = true;
                        EditEvent::UploadFailed(p.errors.first().cloned().unwrap_or(e))
                    }
                    _ => return None,
                };
                // Dans tous les cas, cet état local est traité : pas de boucle
                // d'envois automatiques après un refus ou une erreur.
                self.baseline = sent.or(self.baseline);
                self.sending = None;
                self.pending = None;
                self.state = EditState::Watching;
                Some(event)
            }
            EditState::Watching => {
                let now = Instant::now();
                if self.last_check.is_some_and(|t| now.duration_since(t) < CHECK_EVERY) {
                    return None;
                }
                self.last_check = Some(now);
                // Fichier absent : certains éditeurs le suppriment un instant
                // pendant l'enregistrement. On attend.
                let current = local_stamp(&self.local_path)?;
                if Some(current) == self.baseline {
                    self.pending = None;
                    return None;
                }
                match self.pending {
                    Some((stamp, since)) if stamp == current && now.duration_since(since) >= SETTLE => {
                        self.upload(transfers, false, current);
                        None
                    }
                    Some((stamp, _)) if stamp == current => None,
                    _ => {
                        self.pending = Some((current, now));
                        None
                    }
                }
            }
        }
    }

    /// Renvoie le fichier tout de suite. `force` : écrase même si le fichier
    /// distant a changé (demande explicite de l'utilisateur).
    pub fn send_now(&mut self, transfers: &mut TransferManager, force: bool) -> bool {
        if self.state != EditState::Watching {
            return false;
        }
        match local_stamp(&self.local_path) {
            Some(current) => {
                self.upload(transfers, force, current);
                true
            }
            None => false,
        }
    }

    fn upload(&mut self, transfers: &mut TransferManager, force: bool, current: LocalStamp) {
        let mode = match (force, self.remote_known) {
            (false, Some((size, mtime))) => ConflictMode::Guarded { size, mtime },
            _ => ConflictMode::Overwrite,
        };
        let dst_dir = self.remote_path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/"));
        match transfers.enqueue_with(
            TransferEnd::local(),
            self.end.clone(),
            vec![TransferItem { src: self.local_path.clone() }],
            dst_dir,
            mode,
        ) {
            Some(job) => {
                self.state = EditState::Uploading(job);
                self.sending = Some(current);
                self.pending = None;
            }
            None => self.unsent = true,
        }
    }

    /// Supprime la copie locale, sauf si elle contient des modifications non
    /// envoyées. Renvoie alors le chemin conservé.
    pub fn cleanup(&self) -> Option<PathBuf> {
        if self.has_unsent_changes() {
            return Some(self.local_path.clone());
        }
        let _ = fs::remove_dir_all(&self.dir);
        None
    }
}

/// Dossier des copies de travail : `~/.cache/oxyterm/edit`.
pub fn cache_root() -> PathBuf {
    directories::ProjectDirs::from("", "", "oxyterm")
        .map(|d| d.cache_dir().join("edit"))
        .unwrap_or_else(|| crate::config::home_dir().join(".cache/oxyterm/edit"))
}

/// Ouvre un fichier avec la commande d'éditeur choisie (vide : application
/// par défaut du bureau). La commande peut contenir des arguments.
pub fn open_in_editor(editor: &str, path: &Path) -> Result<(), String> {
    let editor = editor.trim();
    let name = if editor.is_empty() { crate::sys::OPENER } else { editor };
    let spawned = if editor.is_empty() {
        crate::sys::open_with_default(path)
    } else {
        // Passe par le shell pour accepter « code -n », « gedit --new-window »…
        crate::sys::shell_command_with_file(editor, path).stdin(std::process::Stdio::null()).spawn()
    };
    let mut child = spawned.map_err(|e| format!("Lancement de l'éditeur « {name} » : {e}"))?;
    // Récupère le processus à sa fin (pas de zombie).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
