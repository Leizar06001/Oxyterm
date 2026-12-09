//! Comparaison de deux dossiers (cet ordinateur ou des serveurs) : fichiers
//! présents d'un seul côté, plus récents d'un côté, de taille différente.
//!
//! Les deux arborescences sont parcourues ensemble : un dossier présent d'un
//! seul côté est signalé tel quel (le copier copie son contenu), sans être
//! parcouru. Les liens symboliques ne sont pas suivis. La synchronisation
//! elle-même passe par la file de transferts habituelle : rien n'est jamais
//! supprimé.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use crate::fsentry::{self, FileEntry};
use crate::prompt::NoPrompt;
use crate::session::Notify;
use crate::ssh;
use crate::transfer::TransferEnd;

/// Entrées examinées au plus (au-delà : comparer un sous-dossier).
pub const MAX_ENTRIES: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub is_dir: bool,
    pub size: u64,
    pub mtime: Option<i64>,
}

impl Item {
    fn of(e: &FileEntry) -> Self {
        Self { is_dir: e.is_dir, size: e.size, mtime: e.mtime }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    OnlyLeft,
    OnlyRight,
    LeftNewer,
    RightNewer,
    /// Même date, tailles différentes.
    Differs,
    /// Un fichier d'un côté, un dossier de l'autre : à régler à la main.
    TypeMismatch,
    Same,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::OnlyLeft => "seulement à gauche",
            Status::OnlyRight => "seulement à droite",
            Status::LeftNewer => "plus récent à gauche",
            Status::RightNewer => "plus récent à droite",
            Status::Differs => "taille différente",
            Status::TypeMismatch => "fichier / dossier",
            Status::Same => "identique",
        }
    }

    /// Copie proposée : vers la droite (`Some(true)`), la gauche, ou aucune.
    pub fn suggested_to_right(self) -> Option<bool> {
        match self {
            Status::OnlyLeft | Status::LeftNewer => Some(true),
            Status::OnlyRight | Status::RightNewer => Some(false),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    /// Chemin relatif aux deux dossiers comparés.
    pub rel: PathBuf,
    pub left: Option<Item>,
    pub right: Option<Item>,
    pub status: Status,
}

/// Dates égales à la seconde près (SFTP ne donne que des secondes, et
/// certains systèmes de fichiers arrondissent à deux secondes).
fn same_time(a: Option<i64>, b: Option<i64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= 1,
        _ => true,
    }
}

fn status_of(l: Item, r: Item) -> Status {
    match (l.is_dir, r.is_dir) {
        (true, true) => Status::Same,
        (false, false) if l.size == r.size && same_time(l.mtime, r.mtime) => Status::Same,
        (false, false) if !same_time(l.mtime, r.mtime) => {
            if l.mtime > r.mtime {
                Status::LeftNewer
            } else {
                Status::RightNewer
            }
        }
        (false, false) => Status::Differs,
        _ => Status::TypeMismatch,
    }
}

/// Compare deux arborescences. `left` et `right` listent un dossier donné
/// par son chemin relatif ; `progress` reçoit le nombre d'entrées vues.
pub fn compare(
    mut left: impl FnMut(&Path) -> Result<Vec<FileEntry>, String>,
    mut right: impl FnMut(&Path) -> Result<Vec<FileEntry>, String>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize),
) -> Result<Vec<Diff>, String> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Comparaison annulée".into());
        }
        let index = |list: Vec<FileEntry>| -> BTreeMap<String, Item> {
            list.iter().filter(|e| !e.is_link).map(|e| (e.name.clone(), Item::of(e))).collect()
        };
        let l = index(left(&dir)?);
        let r = index(right(&dir)?);
        seen += l.len() + r.len();
        if seen > MAX_ENTRIES {
            return Err(format!("Plus de {MAX_ENTRIES} éléments : comparez plutôt un sous-dossier."));
        }
        progress(seen);
        let mut names: Vec<&String> = l.keys().chain(r.keys()).collect();
        names.sort_by(|a, b| fsentry::natural_cmp(a, b));
        names.dedup();
        for name in names {
            let rel = dir.join(name);
            let (li, ri) = (l.get(name).copied(), r.get(name).copied());
            let status = match (li, ri) {
                (Some(a), Some(b)) if a.is_dir && b.is_dir => {
                    stack.push(rel);
                    continue;
                }
                (Some(a), Some(b)) => status_of(a, b),
                (Some(_), None) => Status::OnlyLeft,
                (None, Some(_)) => Status::OnlyRight,
                (None, None) => continue,
            };
            out.push(Diff { rel, left: li, right: ri, status });
        }
    }
    out.sort_by(|a, b| fsentry::natural_cmp(&a.rel.to_string_lossy(), &b.rel.to_string_lossy()));
    Ok(out)
}

pub enum CompareEvent {
    Progress(usize),
    Done(Result<Vec<Diff>, String>),
}

/// Comparaison en cours (annulée à la destruction).
pub struct CompareJob {
    pub events: Receiver<CompareEvent>,
    cancel: Arc<AtomicBool>,
}

impl Drop for CompareJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Moyen de lister une extrémité : cet ordinateur ou une connexion SFTP à
/// part (avec les identifiants déjà donnés au volet ; aucune question).
enum Lister {
    Local(PathBuf),
    Remote(ssh::Connection, PathBuf),
}

impl Lister {
    fn open(end: &TransferEnd, root: PathBuf) -> Result<Self, String> {
        match &end.remote {
            None => Ok(Lister::Local(root)),
            Some(t) => ssh::connect(&t.params, &t.auth, &NoPrompt)
                .map(|c| Lister::Remote(c, root))
                .map_err(|e| format!("{} : connexion de comparaison impossible : {e:#}", end.label)),
        }
    }

    fn list(&self, rel: &Path) -> Result<Vec<FileEntry>, String> {
        match self {
            Lister::Local(root) => {
                let dir = root.join(rel);
                fsentry::list_local(&dir).map_err(|e| format!("{} : {e}", dir.display()))
            }
            Lister::Remote(c, root) => {
                let dir = root.join(rel);
                ssh::list_remote(&c.sftp, &dir).map_err(|e| format!("{} : {}", dir.display(), ssh::describe(&e)))
            }
        }
    }
}

impl CompareJob {
    pub fn spawn(left: (Arc<TransferEnd>, PathBuf), right: (Arc<TransferEnd>, PathBuf), notify: Notify) -> Self {
        let (tx, events) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        thread::Builder::new()
            .name("comparaison".into())
            .spawn(move || {
                let result = (|| {
                    let l = Lister::open(&left.0, left.1)?;
                    let r = Lister::open(&right.0, right.1)?;
                    let mut last = std::time::Instant::now();
                    compare(
                        |rel| l.list(rel),
                        |rel| r.list(rel),
                        &flag,
                        |n| {
                            if last.elapsed().as_millis() > 150 {
                                last = std::time::Instant::now();
                                let _ = tx.send(CompareEvent::Progress(n));
                                notify();
                            }
                        },
                    )
                })();
                let _ = tx.send(CompareEvent::Done(result));
                notify();
            })
            .expect("création du thread de comparaison");
        Self { events, cancel }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn touch(path: &Path, content: &str, mtime: i64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime as u64);
        fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn local_trees() {
        let base = std::env::temp_dir().join(format!("oxyterm-compare-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (a, b) = (base.join("a"), base.join("b"));
        touch(&a.join("same.txt"), "x", 1_000_000);
        touch(&b.join("same.txt"), "x", 1_000_001); // une seconde d'écart : identique
        touch(&a.join("newer.txt"), "v2", 2_000_000);
        touch(&b.join("newer.txt"), "v1", 1_000_000);
        touch(&a.join("older.txt"), "v1", 1_000_000);
        touch(&b.join("older.txt"), "v2", 2_000_000);
        touch(&a.join("size.txt"), "abc", 1_000_000);
        touch(&b.join("size.txt"), "ab", 1_000_000);
        touch(&a.join("sub/deep/only-a.txt"), "a", 1_000_000);
        fs::create_dir_all(b.join("sub/deep")).unwrap();
        touch(&b.join("only-b-dir/x.txt"), "b", 1_000_000);
        touch(&a.join("clash"), "fichier", 1_000_000);
        fs::create_dir_all(b.join("clash")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(a.join("same.txt"), a.join("lien")).unwrap();

        let cancel = AtomicBool::new(false);
        let list = |root: PathBuf| move |rel: &Path| fsentry::list_local(&root.join(rel)).map_err(|e| e.to_string());
        let diffs = compare(list(a.clone()), list(b.clone()), &cancel, |_| {}).unwrap();
        let got: Vec<(String, Status)> = diffs.iter().map(|d| (d.rel.to_string_lossy().replace('\\', "/"), d.status)).collect();
        assert_eq!(
            got,
            [
                ("clash".to_string(), Status::TypeMismatch),
                ("newer.txt".into(), Status::LeftNewer),
                ("older.txt".into(), Status::RightNewer),
                ("only-b-dir".into(), Status::OnlyRight),
                ("same.txt".into(), Status::Same),
                ("size.txt".into(), Status::Differs),
                ("sub/deep/only-a.txt".into(), Status::OnlyLeft),
            ]
        );
        assert_eq!(Status::OnlyRight.suggested_to_right(), Some(false));
        assert_eq!(Status::Differs.suggested_to_right(), None);

        cancel.store(true, Ordering::Relaxed);
        assert!(compare(list(a), list(b), &cancel, |_| {}).is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
