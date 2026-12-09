//! File de transferts d'un onglet. Un thread dédié traite les travaux un par
//! un : envoi (local → serveur), téléchargement (serveur → local) ou copie
//! directe entre deux serveurs. Dans ce dernier cas les données transitent en
//! flux par cette machine (lecture sur l'un, écriture sur l'autre), sans
//! fichier temporaire local. Le thread ouvre ses propres connexions SSH, à la
//! demande, avec les identifiants déjà validés par les volets.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use ssh2::{FileStat, OpenFlags, OpenType, Sftp};

use crate::config::ConflictPolicy;
use crate::prompt::{ConflictChoice, ConflictInfo, NoPrompt, PromptKind, PromptReply, Prompter};
use crate::session::{EventPrompter, Notify, SessionEvent};
use crate::ssh::{self, AuthCache, ConnectParams, Connection};

const CHUNK: usize = 256 * 1024;

/// Fichiers transférés en même temps par défaut (connexions par serveur).
pub const DEFAULT_LANES: usize = 4;
/// Au plus.
pub const MAX_LANES: usize = 8;
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
const S_IFDIR: u32 = 0o040000;

static NEXT_END_ID: AtomicU64 = AtomicU64::new(1);

/// Serveur visé par une extrémité de transfert.
pub struct RemoteTarget {
    pub params: ConnectParams,
    /// Partagé avec le volet : mot de passe, phrase de passe et clé d'hôte
    /// déjà validés ne sont pas redemandés.
    pub auth: Arc<AuthCache>,
}

/// Extrémité d'un transfert : cet ordinateur ou un serveur.
pub struct TransferEnd {
    /// Identifiant unique de l'extrémité (un volet), distinct de l'id du
    /// profil : les connexions rapides partagent toutes le profil 0.
    pub id: u64,
    pub label: String,
    pub remote: Option<RemoteTarget>,
}

impl std::fmt::Debug for TransferEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TransferEnd({}, {})", self.id, self.label)
    }
}

impl TransferEnd {
    pub fn local() -> Arc<Self> {
        Arc::new(Self { id: NEXT_END_ID.fetch_add(1, Ordering::Relaxed), label: "Local".into(), remote: None })
    }

    pub fn remote(params: ConnectParams, auth: Arc<AuthCache>) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_END_ID.fetch_add(1, Ordering::Relaxed),
            label: params.profile.display_name(),
            remote: Some(RemoteTarget { params, auth }),
        })
    }

    pub fn is_local(&self) -> bool {
        self.remote.is_none()
    }

    /// Même machine et même compte (deux volets peuvent viser le même serveur).
    pub fn same_place(&self, other: &TransferEnd) -> bool {
        match (&self.remote, &other.remote) {
            (None, None) => true,
            (Some(a), Some(b)) => a.params.profile.target() == b.params.profile.target(),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Upload,
    Download,
    /// D'un serveur à un autre.
    Relay,
}

impl Direction {
    /// `None` entre deux volets locaux (pas de copie locale).
    pub fn between(src: &TransferEnd, dst: &TransferEnd) -> Option<Self> {
        match (src.is_local(), dst.is_local()) {
            (true, false) => Some(Self::Upload),
            (false, true) => Some(Self::Download),
            (false, false) => Some(Self::Relay),
            (true, true) => None,
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Self::Upload => "Envoi",
            Self::Download => "Téléchargement",
            Self::Relay => "Copie",
        }
    }
}

/// Que faire quand le fichier de destination existe déjà.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictMode {
    /// Politique choisie dans l'interface (demander, écraser, ignorer…).
    Policy,
    /// Écraser sans demander (copie de travail privée).
    Overwrite,
    /// Écraser si le fichier distant est toujours celui que l'on connaît
    /// (taille et date), sinon demander : il a été modifié entre-temps.
    Guarded { size: u64, mtime: Option<i64> },
}

/// Taille et date de modification d'un fichier distant.
pub type RemoteStamp = (u64, Option<i64>);

#[derive(Clone, Debug)]
pub struct TransferItem {
    pub src: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JobState {
    Queued,
    Connecting,
    Scanning,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        matches!(self, JobState::Done | JobState::Failed(_) | JobState::Cancelled)
    }
}

#[derive(Clone, Debug)]
pub struct JobProgress {
    pub state: JobState,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_files: u64,
    pub done_files: u64,
    pub skipped_files: u64,
    pub current: String,
    /// Octets par seconde (moyenne glissante).
    pub speed: f64,
    /// Erreurs non bloquantes (un fichier en échec n'arrête pas le travail).
    pub errors: Vec<String>,
    pub started: Option<Instant>,
    pub finished: Option<Instant>,
    /// Hors politique par défaut : état du fichier distant après le dernier
    /// fichier transféré (source d'un téléchargement, destination d'un envoi).
    pub remote_stamp: Option<RemoteStamp>,
    /// Fichiers transférés en même temps (connexions utilisées).
    pub lanes: usize,
}

impl Default for JobProgress {
    fn default() -> Self {
        Self {
            state: JobState::Queued,
            total_bytes: 0,
            done_bytes: 0,
            total_files: 0,
            done_files: 0,
            skipped_files: 0,
            current: String::new(),
            speed: 0.0,
            errors: Vec::new(),
            started: None,
            finished: None,
            remote_stamp: None,
            lanes: 1,
        }
    }
}

pub struct TransferJob {
    pub id: u64,
    pub src: Arc<TransferEnd>,
    pub dst: Arc<TransferEnd>,
    pub direction: Direction,
    pub mode: ConflictMode,
    pub items: Vec<TransferItem>,
    pub dst_dir: PathBuf,
    pub label: String,
    progress: Mutex<JobProgress>,
    cancel: AtomicBool,
}

impl TransferJob {
    pub fn progress(&self) -> JobProgress {
        self.lock().clone()
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, JobProgress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn set_state(&self, state: JobState) {
        let mut p = self.lock();
        if state.is_finished() {
            p.finished = Some(Instant::now());
            p.speed = 0.0;
            p.current.clear();
        }
        p.state = state;
    }
}

pub struct TransferManager {
    jobs: Vec<Arc<TransferJob>>,
    tx: Option<Sender<Arc<TransferJob>>>,
    ev_tx: Sender<SessionEvent>,
    /// Questions (conflits, identifiants) et fins de transfert.
    pub events: Receiver<SessionEvent>,
    notify: Notify,
    policy: Arc<Mutex<ConflictPolicy>>,
    /// Extrémités encore affichées : les connexions vers les autres sont fermées.
    live: Arc<Mutex<HashSet<u64>>>,
    /// Fichiers transférés en même temps au sein d'un travail.
    lanes: Arc<AtomicUsize>,
    next_id: u64,
}

impl TransferManager {
    pub fn new(notify: Notify, policy: ConflictPolicy) -> Self {
        let (ev_tx, events) = mpsc::channel();
        Self {
            jobs: Vec::new(),
            tx: None,
            ev_tx,
            events,
            notify,
            policy: Arc::new(Mutex::new(policy)),
            live: Arc::new(Mutex::new(HashSet::new())),
            lanes: Arc::new(AtomicUsize::new(DEFAULT_LANES)),
            next_id: 1,
        }
    }

    /// Nombre de fichiers transférés en même temps (1 : un par un).
    pub fn set_lanes(&self, n: usize) {
        self.lanes.store(n.clamp(1, MAX_LANES), Ordering::Relaxed);
    }

    pub fn set_policy(&self, policy: ConflictPolicy) {
        *self.policy.lock().unwrap_or_else(|e| e.into_inner()) = policy;
    }

    /// Indique les extrémités encore utilisées par l'onglet.
    pub fn set_live(&self, ids: &[u64]) {
        *self.live.lock().unwrap_or_else(|e| e.into_inner()) = ids.iter().copied().collect();
    }

    pub fn jobs(&self) -> &[Arc<TransferJob>] {
        &self.jobs
    }

    pub fn active_count(&self) -> usize {
        self.jobs.iter().filter(|j| !j.progress().state.is_finished()).count()
    }

    /// Ajoute un travail. `None` si la liste est vide ou si les deux
    /// extrémités sont locales.
    pub fn enqueue(
        &mut self,
        src: Arc<TransferEnd>,
        dst: Arc<TransferEnd>,
        items: Vec<TransferItem>,
        dst_dir: PathBuf,
    ) -> Option<u64> {
        self.enqueue_with(src, dst, items, dst_dir, ConflictMode::Policy)
    }

    pub fn enqueue_with(
        &mut self,
        src: Arc<TransferEnd>,
        dst: Arc<TransferEnd>,
        items: Vec<TransferItem>,
        dst_dir: PathBuf,
        mode: ConflictMode,
    ) -> Option<u64> {
        let direction = Direction::between(&src, &dst)?;
        if items.is_empty() {
            return None;
        }
        let label = if items.len() == 1 {
            items[0]
                .src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| items[0].src.display().to_string())
        } else {
            format!("{} éléments", items.len())
        };
        let job = Arc::new(TransferJob {
            id: self.next_id,
            src,
            dst,
            direction,
            mode,
            items,
            dst_dir,
            label,
            progress: Mutex::new(JobProgress::default()),
            cancel: AtomicBool::new(false),
        });
        self.next_id += 1;
        self.jobs.push(job.clone());
        let id = job.id;
        // (Re)lance le thread si nécessaire.
        let job = match &self.tx {
            Some(tx) => match tx.send(job) {
                Ok(()) => return Some(id),
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        let (tx, rx) = mpsc::channel();
        let ctx = WorkerCtx {
            prompter: EventPrompter { tx: self.ev_tx.clone(), notify: self.notify.clone() },
            events: self.ev_tx.clone(),
            notify: self.notify.clone(),
            policy: self.policy.clone(),
            live: self.live.clone(),
            lanes: self.lanes.clone(),
        };
        thread::Builder::new()
            .name("transferts".into())
            .spawn(move || worker(rx, ctx))
            .expect("création du thread de transfert");
        let _ = tx.send(job);
        self.tx = Some(tx);
        Some(id)
    }

    /// Relance un travail terminé (échec ou annulation) sous un nouveau numéro.
    pub fn retry(&mut self, id: u64) {
        if let Some(job) = self.jobs.iter().find(|j| j.id == id).cloned() {
            self.jobs.retain(|j| j.id != id);
            self.enqueue_with(job.src.clone(), job.dst.clone(), job.items.clone(), job.dst_dir.clone(), job.mode);
        }
    }

    pub fn cancel_all(&self) {
        for j in &self.jobs {
            j.cancel();
        }
    }

    pub fn clear_finished(&mut self) {
        self.jobs.retain(|j| !j.progress().state.is_finished());
    }

    pub fn remove(&mut self, id: u64) {
        self.jobs.retain(|j| j.id != id || !j.progress().state.is_finished());
    }

    pub fn job(&self, id: u64) -> Option<&Arc<TransferJob>> {
        self.jobs.iter().find(|j| j.id == id)
    }
}

impl Drop for TransferManager {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

struct WorkerCtx {
    prompter: EventPrompter,
    events: Sender<SessionEvent>,
    notify: Notify,
    policy: Arc<Mutex<ConflictPolicy>>,
    live: Arc<Mutex<HashSet<u64>>>,
    lanes: Arc<AtomicUsize>,
}

type Pool = HashMap<u64, Connection>;

fn close(conn: Connection) {
    let _ = conn.session.disconnect(None, "Fin des transferts", None);
}

/// Ferme les connexions vers des extrémités qui ne sont plus affichées
/// (sauf celles dont le travail en cours a besoin).
fn prune(pool: &mut Pool, live: &Mutex<HashSet<u64>>, job: Option<&TransferJob>) {
    let live = live.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let keep = |id: &u64| live.contains(id) || job.is_some_and(|j| j.src.id == *id || j.dst.id == *id);
    let stale: Vec<u64> = pool.keys().filter(|id| !keep(id)).copied().collect();
    for id in stale {
        if let Some(c) = pool.remove(&id) {
            close(c);
        }
    }
}

/// Ouvre les connexions manquantes pour les extrémités distantes du travail.
fn connect_ends(job: &TransferJob, pool: &mut Pool, ctx: &WorkerCtx) -> Result<(), String> {
    for end in [&job.src, &job.dst] {
        let Some(target) = &end.remote else { continue };
        if pool.contains_key(&end.id) {
            continue;
        }
        job.set_state(JobState::Connecting);
        (ctx.notify)();
        match ssh::connect(&target.params, &target.auth, &ctx.prompter) {
            Ok(c) => {
                pool.insert(end.id, c);
            }
            Err(e) => return Err(format!("Connexion de transfert à {} impossible : {e:#}", end.label)),
        }
    }
    Ok(())
}

fn worker(rx: Receiver<Arc<TransferJob>>, ctx: WorkerCtx) {
    let mut pool: Pool = HashMap::new();
    loop {
        let job = match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(j) => j,
            Err(RecvTimeoutError::Timeout) => {
                prune(&mut pool, &ctx.live, None);
                pool.retain(|_, c| c.session.keepalive_send().is_ok());
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if job.is_cancelled() {
            job.set_state(JobState::Cancelled);
            (ctx.notify)();
            continue;
        }
        job.lock().started = Some(Instant::now());
        prune(&mut pool, &ctx.live, Some(&job));
        let final_state = match connect_ends(&job, &mut pool, &ctx) {
            Err(msg) => JobState::Failed(msg),
            Ok(()) => match (Fs::of(&job.src, &pool), Fs::of(&job.dst, &pool)) {
                (Some(src), Some(dst)) => match JobRun::new(&job, src, dst, &ctx, &Shared::default()).run() {
                    Ok(()) => JobState::Done,
                    Err(JobError::Cancelled) => JobState::Cancelled,
                    Err(JobError::Fatal(msg)) => JobState::Failed(msg),
                },
                _ => JobState::Failed("Connexion de transfert indisponible".into()),
            },
        };
        // En cas d'échec, vérifie que les connexions sont toujours utilisables.
        if matches!(final_state, JobState::Failed(_)) {
            for end in [&job.src, &job.dst] {
                if pool.get(&end.id).is_some_and(|c| c.sftp.realpath(Path::new(".")).is_err())
                    && let Some(c) = pool.remove(&end.id)
                {
                    close(c);
                }
            }
        }
        job.set_state(final_state);
        let _ = ctx.events.send(SessionEvent::TransferFinished {
            job_id: job.id,
            dst: job.dst.clone(),
            dst_dir: job.dst_dir.clone(),
        });
        (ctx.notify)();
    }
    for (_, c) in pool {
        close(c);
    }
}

/// Système de fichiers d'une extrémité, pour la durée d'un travail.
#[derive(Clone, Copy)]
enum Fs<'a> {
    Local,
    Remote(&'a Sftp),
}

impl<'a> Fs<'a> {
    /// `None` si l'extrémité est distante sans connexion ouverte.
    fn of(end: &TransferEnd, pool: &'a Pool) -> Option<Self> {
        match &end.remote {
            None => Some(Fs::Local),
            Some(_) => pool.get(&end.id).map(|c| Fs::Remote(&c.sftp)),
        }
    }
}

enum JobError {
    Cancelled,
    Fatal(String),
}

/// Erreur sur un fichier : `Skip` est enregistrée et le travail continue.
enum FileError {
    Cancelled,
    Skip(String),
}

enum Op {
    Dir(PathBuf),
    File {
        src: PathBuf,
        dst: PathBuf,
        size: u64,
        mtime: Option<i64>,
        mode: Option<u32>,
    },
}

enum Decision {
    Write,
    Skip,
    Cancel,
}

/// État partagé par les voies (connexions) d'un même travail.
#[derive(Default)]
struct Shared {
    /// Réponse « pour tous » à un conflit, valable pour toutes les voies.
    sticky: Mutex<Option<ConflictPolicy>>,
    /// Une seule question de conflit à la fois.
    asking: Mutex<()>,
    /// Une voie a rencontré une erreur fatale : les autres s'arrêtent.
    stop: AtomicBool,
}

/// Connexions supplémentaires d'une voie (absentes pour cet ordinateur).
struct Lane {
    src: Option<Connection>,
    dst: Option<Connection>,
}

impl Lane {
    fn fs(c: &Option<Connection>) -> Fs<'_> {
        match c {
            Some(c) => Fs::Remote(&c.sftp),
            None => Fs::Local,
        }
    }
}

struct JobRun<'a> {
    job: &'a TransferJob,
    src: Fs<'a>,
    dst: Fs<'a>,
    /// Source et destination sur la même machine (même serveur des deux côtés).
    same_place: bool,
    ctx: &'a WorkerCtx,
    shared: &'a Shared,
    last_notify: Instant,
    sample_at: Instant,
    sample_bytes: u64,
    /// Octets comptés pour le fichier en cours (recalés sur sa taille à la fin).
    file_bytes: u64,
}

impl<'a> JobRun<'a> {
    fn new(job: &'a TransferJob, src: Fs<'a>, dst: Fs<'a>, ctx: &'a WorkerCtx, shared: &'a Shared) -> Self {
        let now = Instant::now();
        let same_place = job.src.same_place(&job.dst);
        Self { job, src, dst, same_place, ctx, shared, last_notify: now, sample_at: now, sample_bytes: 0, file_bytes: 0 }
    }

    /// Les connexions utilisées répondent-elles encore ?
    fn connections_alive(&self) -> bool {
        [self.src, self.dst].iter().all(|fs| match fs {
            Fs::Local => true,
            Fs::Remote(sftp) => sftp.realpath(Path::new(".")).is_ok(),
        })
    }

    fn conflict_info(&self, dst: &Path, src_size: u64, src_mtime: Option<i64>, dst_size: u64, dst_mtime: Option<i64>) -> ConflictInfo {
        ConflictInfo {
            src_label: format!("{} (source)", self.job.src.label),
            dst_label: format!("{} (existant)", self.job.dst.label),
            dest: dst.display().to_string(),
            src_size,
            src_mtime,
            dst_size,
            dst_mtime,
            changed_remotely: matches!(self.job.mode, ConflictMode::Guarded { .. }),
        }
    }

    fn notify_throttled(&mut self) {
        if self.last_notify.elapsed() >= Duration::from_millis(100) {
            self.last_notify = Instant::now();
            (self.ctx.notify)();
        }
    }

    fn add_bytes(&mut self, n: u64) {
        self.file_bytes += n;
        {
            let mut p = self.job.lock();
            p.done_bytes += n;
            let dt = self.sample_at.elapsed().as_secs_f64();
            if dt >= 0.5 {
                let inst = (p.done_bytes - self.sample_bytes.min(p.done_bytes)) as f64 / dt;
                p.speed = if p.speed == 0.0 { inst } else { 0.6 * p.speed + 0.4 * inst };
                self.sample_at = Instant::now();
                self.sample_bytes = p.done_bytes;
            }
        }
        self.notify_throttled();
    }

    /// Octets déjà présents (reprise d'un téléchargement) : comptés comme
    /// faits, sans fausser la vitesse affichée.
    fn skip_bytes(&mut self, n: u64) {
        self.file_bytes += n;
        self.job.lock().done_bytes += n;
        self.sample_bytes += n;
        self.notify_throttled();
    }

    fn record_error(&mut self, msg: String) {
        self.job.lock().errors.push(msg);
        (self.ctx.notify)();
    }

    fn check_cancel(&self) -> Result<(), JobError> {
        if self.job.is_cancelled() { Err(JobError::Cancelled) } else { Ok(()) }
    }

    fn run(&mut self) -> Result<(), JobError> {
        self.job.set_state(JobState::Scanning);
        (self.ctx.notify)();
        let mut ops = Vec::new();
        for item in &self.job.items {
            self.check_cancel()?;
            let Some(name) = item.src.file_name() else { continue };
            let dst = self.job.dst_dir.join(name);
            if self.same_place && dst.starts_with(&item.src) {
                self.record_error(format!(
                    "{} : la destination est la source elle-même ou l'un de ses sous-dossiers",
                    item.src.display()
                ));
                continue;
            }
            let res = match self.src {
                Fs::Local => self.scan_local(&item.src, dst, &mut ops, true),
                Fs::Remote(sftp) => match sftp.stat(&item.src) {
                    Ok(st) => self.scan_remote(sftp, &item.src, &st, dst, &mut ops, true),
                    Err(e) if ssh::is_connection_error(&e) => {
                        return Err(JobError::Fatal(format!("Connexion perdue : {}", ssh::describe(&e))));
                    }
                    Err(e) => {
                        self.record_error(format!("{} : {}", item.src.display(), ssh::describe(&e)));
                        Ok(())
                    }
                },
            };
            res?;
        }
        {
            let mut p = self.job.lock();
            p.total_files = ops.iter().filter(|o| matches!(o, Op::File { .. })).count() as u64;
            p.total_bytes = ops
                .iter()
                .map(|o| if let Op::File { size, .. } = o { *size } else { 0 })
                .sum();
            p.state = JobState::Running;
        }
        self.sample_at = Instant::now();
        (self.ctx.notify)();

        // Dossiers d'abord (dans l'ordre : parents avant enfants), puis les
        // fichiers, éventuellement plusieurs à la fois.
        let (dirs, files): (Vec<Op>, Vec<Op>) = ops.into_iter().partition(|o| matches!(o, Op::Dir(_)));
        for op in dirs {
            self.check_cancel()?;
            if let Op::Dir(dir) = op
                && let Err(msg) = self.ensure_dir(&dir)
            {
                self.record_error(msg);
            }
        }
        let bytes: u64 = files.iter().map(|o| if let Op::File { size, .. } = o { *size } else { 0 }).sum();
        let wanted = self.ctx.lanes.load(Ordering::Relaxed).clamp(1, MAX_LANES).min(files.len());
        // Quelques petits fichiers : ouvrir d'autres connexions n'en vaut pas la peine.
        let lanes = if wanted > 1 && (files.len() >= 4 || bytes >= 16 << 20) { self.open_lanes(wanted - 1) } else { Vec::new() };
        self.job.lock().lanes = 1 + lanes.len();
        let queue = Mutex::new(files.into_iter().collect::<VecDeque<Op>>());
        let result = if lanes.is_empty() {
            self.drain(&queue)
        } else {
            let (job, ctx, shared) = (self.job, self.ctx, self.shared);
            let queue = &queue;
            thread::scope(|s| {
                let others: Vec<_> = lanes
                    .iter()
                    .map(|lane| {
                        s.spawn(move || JobRun::new(job, Lane::fs(&lane.src), Lane::fs(&lane.dst), ctx, shared).drain(queue))
                    })
                    .collect();
                let mut result = self.drain(queue);
                for h in others {
                    let r = h.join().unwrap_or_else(|_| Err(JobError::Fatal("erreur interne de transfert".into())));
                    // Une erreur fatale l'emporte sur une annulation.
                    if matches!(result, Ok(()) | Err(JobError::Cancelled)) && r.is_err() {
                        result = r;
                    }
                }
                result
            })
        };
        for lane in lanes {
            for c in [lane.src, lane.dst].into_iter().flatten() {
                close(c);
            }
        }
        result?;
        let errors = self.job.lock().errors.len();
        if errors > 0 {
            return Err(JobError::Fatal(format!("{errors} erreur(s) : voir le détail")));
        }
        Ok(())
    }

    /// Connexions supplémentaires pour `n` voies de plus. Elles réutilisent les
    /// identifiants des volets et ne posent jamais de question : si l'une
    /// échoue, le travail continue avec les voies déjà ouvertes.
    fn open_lanes(&self, n: usize) -> Vec<Lane> {
        let open = |end: &TransferEnd| -> Result<Option<Connection>, ()> {
            match &end.remote {
                None => Ok(None),
                Some(t) => ssh::connect(&t.params, &t.auth, &NoPrompt).map(Some).map_err(|_| ()),
            }
        };
        let mut lanes = Vec::new();
        for _ in 0..n {
            if self.job.is_cancelled() {
                break;
            }
            let Ok(src) = open(&self.job.src) else { break };
            let Ok(dst) = open(&self.job.dst) else {
                if let Some(c) = src {
                    close(c);
                }
                break;
            };
            lanes.push(Lane { src, dst });
        }
        lanes
    }

    /// Transfère les fichiers de la file jusqu'à ce qu'elle soit vide (ou
    /// qu'une autre voie s'arrête sur une erreur fatale).
    fn drain(&mut self, queue: &Mutex<VecDeque<Op>>) -> Result<(), JobError> {
        loop {
            self.check_cancel()?;
            if self.shared.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let Some(op) = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front() else { return Ok(()) };
            if let Err(e) = self.run_file(op) {
                if matches!(e, JobError::Fatal(_)) {
                    self.shared.stop.store(true, Ordering::Relaxed);
                }
                return Err(e);
            }
        }
    }

    fn run_file(&mut self, op: Op) -> Result<(), JobError> {
        let Op::File { src, dst, size, mtime, mode } = op else { return Ok(()) };
        self.job.lock().current = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.file_bytes = 0;
        let res = match (self.src, self.dst) {
            (from, Fs::Remote(to)) => self.put_file(from, to, &src, &dst, size, mtime, mode),
            (Fs::Remote(from), Fs::Local) => self.download_file(from, &src, &dst, size, mtime, mode),
            (Fs::Local, Fs::Local) => Err(FileError::Skip("Copie locale non prise en charge".into())),
        };
        // Recale la progression sur la taille annoncée du fichier (les autres
        // voies avancent en même temps : on corrige seulement sa part).
        let account = |run: &mut Self| {
            let mut p = run.job.lock();
            p.done_bytes = p.done_bytes.saturating_sub(run.file_bytes) + size;
            run.file_bytes = 0;
        };
        match res {
            Ok(true) => {
                account(self);
                self.job.lock().done_files += 1;
            }
            Ok(false) => {
                account(self);
                self.job.lock().skipped_files += 1;
            }
            Err(FileError::Cancelled) => return Err(JobError::Cancelled),
            Err(FileError::Skip(msg)) => {
                account(self);
                // Si la connexion est tombée, inutile de continuer.
                if !self.connections_alive() {
                    return Err(JobError::Fatal(format!("{msg} (connexion perdue)")));
                }
                self.record_error(msg);
            }
        }
        self.notify_throttled();
        Ok(())
    }

    // ----- Analyse -----

    fn scan_local(&mut self, src: &Path, dst: PathBuf, ops: &mut Vec<Op>, top: bool) -> Result<(), JobError> {
        self.check_cancel()?;
        let lmeta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => {
                self.record_error(format!("{} : {e}", src.display()));
                return Ok(());
            }
        };
        let is_link = lmeta.file_type().is_symlink();
        let meta = if is_link {
            match fs::metadata(src) {
                Ok(m) => m,
                Err(_) => {
                    self.record_error(format!("{} : lien symbolique cassé, ignoré", src.display()));
                    return Ok(());
                }
            }
        } else {
            lmeta
        };
        if meta.is_dir() {
            if is_link && !top {
                self.record_error(format!("{} : lien vers un dossier, ignoré (évite les boucles)", src.display()));
                return Ok(());
            }
            ops.push(Op::Dir(dst.clone()));
            let mut children: Vec<_> = match fs::read_dir(src) {
                Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.path()).collect(),
                Err(e) => {
                    self.record_error(format!("{} : {e}", src.display()));
                    return Ok(());
                }
            };
            children.sort();
            for child in children {
                if let Some(name) = child.file_name() {
                    let d = dst.join(name);
                    self.scan_local(&child, d, ops, false)?;
                }
            }
        } else if meta.is_file() {
            ops.push(Op::File {
                src: src.to_path_buf(),
                dst,
                size: meta.len(),
                mtime: Some(crate::sys::mtime(&meta)),
                mode: crate::sys::mode(&meta),
            });
        } else {
            self.record_error(format!("{} : fichier spécial ignoré", src.display()));
        }
        Ok(())
    }

    fn scan_remote(&mut self, sftp: &Sftp, src: &Path, st: &FileStat, dst: PathBuf, ops: &mut Vec<Op>, top: bool) -> Result<(), JobError> {
        self.check_cancel()?;
        let mut st = st.clone();
        let is_link = st.perm.is_some_and(|p| p & S_IFMT == S_IFLNK);
        if is_link {
            match sftp.stat(src) {
                Ok(t) => st = t,
                Err(_) => {
                    self.record_error(format!("{} : lien symbolique cassé, ignoré", src.display()));
                    return Ok(());
                }
            }
        }
        let is_dir = st.perm.is_some_and(|p| p & S_IFMT == S_IFDIR);
        if is_dir {
            if is_link && !top {
                self.record_error(format!("{} : lien vers un dossier, ignoré (évite les boucles)", src.display()));
                return Ok(());
            }
            ops.push(Op::Dir(dst.clone()));
            let mut children = match sftp.readdir(src) {
                Ok(c) => c,
                Err(e) if ssh::is_connection_error(&e) => {
                    return Err(JobError::Fatal(format!("Connexion perdue : {}", ssh::describe(&e))));
                }
                Err(e) => {
                    self.record_error(format!("{} : {}", src.display(), ssh::describe(&e)));
                    return Ok(());
                }
            };
            children.sort_by(|a, b| a.0.cmp(&b.0));
            for (child, cst) in children {
                if let Some(name) = child.file_name() {
                    let d = dst.join(name);
                    self.scan_remote(sftp, &child, &cst, d, ops, false)?;
                }
            }
        } else if st.perm.is_none_or(|p| p & S_IFMT == 0o100000) {
            ops.push(Op::File {
                src: src.to_path_buf(),
                dst,
                size: st.size.unwrap_or(0),
                mtime: st.mtime.map(|m| m as i64),
                mode: st.perm,
            });
        } else {
            self.record_error(format!("{} : fichier spécial ignoré", src.display()));
        }
        Ok(())
    }

    // ----- Exécution -----

    fn ensure_dir(&mut self, dir: &Path) -> Result<(), String> {
        match self.dst {
            Fs::Remote(sftp) => match sftp.stat(dir) {
                Ok(st) if st.is_dir() => Ok(()),
                Ok(_) => Err(format!("{} : existe déjà et n'est pas un dossier", dir.display())),
                Err(_) => sftp
                    .mkdir(dir, 0o755)
                    .map_err(|e| format!("Création de {} : {}", dir.display(), ssh::describe(&e))),
            },
            Fs::Local => fs::create_dir_all(dir).map_err(|e| format!("Création de {} : {e}", dir.display())),
        }
    }

    fn sticky(&self) -> Option<ConflictPolicy> {
        *self.shared.sticky.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn decide(&mut self, info: ConflictInfo) -> Decision {
        let mut policy = match self.job.mode {
            ConflictMode::Overwrite => ConflictPolicy::Overwrite,
            ConflictMode::Guarded { size, mtime } => {
                if info.dst_size == size && info.dst_mtime == mtime {
                    ConflictPolicy::Overwrite
                } else {
                    ConflictPolicy::Ask
                }
            }
            ConflictMode::Policy => self.sticky().unwrap_or_else(|| *self.ctx.policy.lock().unwrap_or_else(|e| e.into_inner())),
        };
        // Une question à la fois ; une autre voie a pu répondre « pour tous »
        // pendant l'attente.
        let _asking = (policy == ConflictPolicy::Ask).then(|| self.shared.asking.lock().unwrap_or_else(|e| e.into_inner()));
        // « Annuler » répondu pendant l'attente : pas de nouvelle question.
        if policy == ConflictPolicy::Ask && self.job.is_cancelled() {
            return Decision::Cancel;
        }
        if policy == ConflictPolicy::Ask
            && self.job.mode == ConflictMode::Policy
            && let Some(p) = self.sticky()
        {
            policy = p;
        }
        match policy {
            ConflictPolicy::Overwrite => Decision::Write,
            ConflictPolicy::Skip => Decision::Skip,
            ConflictPolicy::OverwriteIfDifferent => {
                if info.src_size != info.dst_size || info.src_mtime.unwrap_or(0) > info.dst_mtime.unwrap_or(0) {
                    Decision::Write
                } else {
                    Decision::Skip
                }
            }
            ConflictPolicy::Ask => {
                let paused = Instant::now();
                let reply = self.ctx.prompter.ask(PromptKind::Conflict(info));
                // Le temps de réflexion ne compte pas dans la vitesse.
                self.sample_at += paused.elapsed();
                match reply {
                    PromptReply::Conflict(ConflictChoice::Overwrite) => Decision::Write,
                    PromptReply::Conflict(ConflictChoice::Skip) => Decision::Skip,
                    PromptReply::Conflict(ConflictChoice::OverwriteAll) => {
                        *self.shared.sticky.lock().unwrap_or_else(|e| e.into_inner()) = Some(ConflictPolicy::Overwrite);
                        Decision::Write
                    }
                    PromptReply::Conflict(ConflictChoice::SkipAll) => {
                        *self.shared.sticky.lock().unwrap_or_else(|e| e.into_inner()) = Some(ConflictPolicy::Skip);
                        Decision::Skip
                    }
                    _ => Decision::Cancel,
                }
            }
        }
    }

    /// Écrit un fichier sur un serveur, lu en local (envoi) ou sur un autre
    /// serveur (copie directe). `Ok(true)` transféré, `Ok(false)` ignoré.
    #[allow(clippy::too_many_arguments)]
    fn put_file(
        &mut self,
        from: Fs<'a>,
        sftp: &'a Sftp,
        src: &Path,
        dst: &Path,
        size: u64,
        mtime: Option<i64>,
        mode: Option<u32>,
    ) -> Result<bool, FileError> {
        // Droits du fichier distant existant, s'il y en a un à remplacer.
        let mut existing_perm: Option<Option<u32>> = None;
        if let Ok(st) = sftp.stat(dst) {
            if st.is_dir() {
                return Err(FileError::Skip(format!("{} : la destination est un dossier", dst.display())));
            }
            let info = self.conflict_info(dst, size, mtime, st.size.unwrap_or(0), st.mtime.map(|m| m as i64));
            match self.decide(info) {
                Decision::Write => {}
                Decision::Skip => return Ok(false),
                Decision::Cancel => {
                    self.job.cancel();
                    return Err(FileError::Cancelled);
                }
            }
            existing_perm = Some(st.perm);
        }
        // Pour remplacer un fichier, on écrit d'abord dans un fichier temporaire :
        // une annulation ou une erreur laisse l'original intact.
        let replacing = existing_perm.is_some();
        let target = if replacing {
            let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            dst.with_file_name(format!(".{name}.oxyterm-part"))
        } else {
            dst.to_path_buf()
        };
        let perm = existing_perm
            .flatten()
            .or(mode)
            .map(|m| m & 0o7777)
            .unwrap_or(0o644);

        let mut reader: Box<dyn Read + 'a> = match from {
            Fs::Local => Box::new(fs::File::open(src).map_err(|e| FileError::Skip(format!("{} : {e}", src.display())))?),
            Fs::Remote(s) => Box::new(
                s.open(src)
                    .map_err(|e| FileError::Skip(format!("{} : {}", src.display(), ssh::describe(&e))))?,
            ),
        };
        let mut remote = sftp
            .open_mode(&target, OpenFlags::WRITE | OpenFlags::TRUNCATE, (perm & 0o777) as i32, OpenType::File)
            .map_err(|e| FileError::Skip(format!("{} : {}", target.display(), ssh::describe(&e))))?;
        let abort = |remote: ssh2::File, msg: Option<String>| {
            drop(remote);
            let _ = sftp.unlink(&target);
            match msg {
                Some(m) => FileError::Skip(m),
                None => FileError::Cancelled,
            }
        };
        let mut buf = vec![0u8; CHUNK];
        loop {
            if self.job.is_cancelled() {
                return Err(abort(remote, None));
            }
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(abort(remote, Some(format!("Lecture de {} : {e}", src.display())))),
            };
            if let Err(e) = remote.write_all(&buf[..n]) {
                return Err(abort(remote, Some(format!("Écriture de {} : {e}", dst.display()))));
            }
            self.add_bytes(n as u64);
        }
        if let Err(e) = remote.close() {
            return Err(abort(remote, Some(format!("Fermeture de {} : {}", dst.display(), ssh::describe(&e)))));
        }
        drop(remote);
        if replacing {
            // SFTP v3 (OpenSSH) refuse de renommer par-dessus un fichier existant.
            let _ = sftp.unlink(dst);
            if let Err(e) = sftp.rename(&target, dst, None) {
                return Err(FileError::Skip(format!(
                    "{} : remplacement impossible ({}) ; le contenu envoyé est dans {}",
                    dst.display(),
                    ssh::describe(&e),
                    target.display()
                )));
            }
        }
        let _ = sftp.setstat(
            dst,
            FileStat {
                size: None,
                uid: None,
                gid: None,
                perm: Some(perm),
                atime: mtime.filter(|t| *t >= 0).map(|t| t as u64),
                mtime: mtime.filter(|t| *t >= 0).map(|t| t as u64),
            },
        );
        if self.job.mode != ConflictMode::Policy
            && let Ok(st) = sftp.stat(dst)
        {
            self.job.lock().remote_stamp = Some((st.size.unwrap_or(0), st.mtime.map(|m| m as i64)));
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn download_file(
        &mut self,
        sftp: &Sftp,
        src: &Path,
        dst: &Path,
        size: u64,
        mtime: Option<i64>,
        mode: Option<u32>,
    ) -> Result<bool, FileError> {
        if let Ok(meta) = fs::metadata(dst) {
            if meta.is_dir() {
                return Err(FileError::Skip(format!("{} : la destination est un dossier", dst.display())));
            }
            let info = self.conflict_info(dst, size, mtime, meta.len(), Some(crate::sys::mtime(&meta)));
            match self.decide(info) {
                Decision::Write => {}
                Decision::Skip => return Ok(false),
                Decision::Cancel => {
                    self.job.cancel();
                    return Err(FileError::Cancelled);
                }
            }
        }
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let part = dst.with_file_name(format!(".{name}.oxyterm-part"));
        let mut remote = sftp
            .open(src)
            .map_err(|e| FileError::Skip(format!("{} : {}", src.display(), ssh::describe(&e))))?;
        // Début déjà téléchargé par une tentative interrompue : on continue
        // après lui.
        let resume = fs::metadata(&part).ok().and_then(|m| resume_offset(m.len(), crate::sys::mtime(&m), size, mtime));
        let opened = match resume {
            Some(offset) => remote
                .seek(SeekFrom::Start(offset))
                .and_then(|_| fs::OpenOptions::new().append(true).open(&part))
                .map(|f| (f, offset)),
            None => fs::File::create(&part).map(|f| (f, 0)),
        };
        let (mut local, offset) = opened.map_err(|e| FileError::Skip(format!("{} : {e}", part.display())))?;
        if offset > 0 {
            self.skip_bytes(offset);
        }
        let mut buf = vec![0u8; CHUNK];
        let fail = |part: &Path, msg: String| {
            let _ = fs::remove_file(part);
            FileError::Skip(msg)
        };
        loop {
            if self.job.is_cancelled() {
                drop(local);
                let _ = fs::remove_file(&part);
                return Err(FileError::Cancelled);
            }
            let n = match remote.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // Connexion perdue : le début reste, « Relancer » reprendra à sa suite.
                Err(e) => {
                    return Err(FileError::Skip(format!(
                        "Lecture de {} : {e} (« Relancer » reprendra le téléchargement)",
                        src.display()
                    )));
                }
            };
            if let Err(e) = local.write_all(&buf[..n]) {
                return Err(fail(&part, format!("Écriture de {} : {e}", dst.display())));
            }
            self.add_bytes(n as u64);
        }
        if let Err(e) = local.flush() {
            return Err(fail(&part, format!("Écriture de {} : {e}", dst.display())));
        }
        if let Some(m) = mode {
            crate::sys::set_file_mode(&local, (m & 0o777) | 0o600);
        }
        if let Some(t) = mtime.filter(|t| *t >= 0) {
            let _ = local.set_modified(UNIX_EPOCH + Duration::from_secs(t as u64));
        }
        drop(local);
        // Une reprise doit donner exactement la taille attendue ; sinon le
        // fichier a changé entre-temps et la prochaine tentative repart de zéro.
        let got = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if offset > 0 && got != size {
            return Err(fail(&part, format!("{} : reprise incohérente ({got} octets sur {size})", src.display())));
        }
        fs::rename(&part, dst).map_err(|e| fail(&part, format!("Renommage vers {} : {e}", dst.display())))?;
        if self.job.mode != ConflictMode::Policy {
            self.job.lock().remote_stamp = Some((size, mtime));
        }
        Ok(true)
    }
}

/// Reprise d'un téléchargement interrompu : position où reprendre si le
/// fichier partiel (`part_len` octets, modifié à `part_mtime`) est plus court
/// que le fichier distant et que celui-ci n'a pas changé depuis.
fn resume_offset(part_len: u64, part_mtime: i64, size: u64, remote_mtime: Option<i64>) -> Option<u64> {
    let unchanged = remote_mtime.is_some_and(|m| m <= part_mtime);
    (part_len > 0 && part_len < size && unchanged).then_some(part_len)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_rules() {
        // Début de 400 octets sur 1000, fichier distant inchangé depuis.
        assert_eq!(resume_offset(400, 2_000, 1_000, Some(1_000)), Some(400));
        // Fichier distant modifié après le début du téléchargement.
        assert_eq!(resume_offset(400, 2_000, 1_000, Some(3_000)), None);
        // Date distante inconnue, partiel vide ou complet : on repart de zéro.
        assert_eq!(resume_offset(400, 2_000, 1_000, None), None);
        assert_eq!(resume_offset(0, 2_000, 1_000, Some(1_000)), None);
        assert_eq!(resume_offset(1_000, 2_000, 1_000, Some(1_000)), None);
    }
}
