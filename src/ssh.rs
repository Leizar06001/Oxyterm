//! Établissement d'une connexion SSH + SFTP : TCP, négociation, vérification
//! de la clé d'hôte, authentification ; et opérations SFTP de base.

use std::fs;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use ssh2::{ErrorCode, FileStat, HashType, KeyboardInteractivePrompt, MethodType, Session, Sftp};

use crate::config::{AuthMethod, ServerProfile, home_dir};
use crate::fsentry::FileEntry;
use crate::knownhosts::{self, HostKeyStatus, KnownHosts};
use crate::prompt::{HostKeyDecision, HostKeyInfo, PromptKind, PromptReply, Prompter};

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
const S_IFDIR: u32 = 0o040000;

#[derive(Clone, Debug)]
pub struct ConnectParams {
    pub profile: ServerProfile,
    pub known_hosts: PathBuf,
    pub connect_timeout: Duration,
    /// Délai maximal d'un appel libssh2 une fois connecté (0 = illimité).
    pub op_timeout: Duration,
}

/// Secrets et décisions conservés en mémoire pour la durée d'un onglet, afin
/// que la connexion dédiée aux transferts n'ait pas à les redemander.
#[derive(Default)]
pub struct AuthCache {
    inner: Mutex<AuthCacheInner>,
}

#[derive(Default)]
struct AuthCacheInner {
    password: Option<String>,
    passphrase: Option<String>,
    accepted_host_key: Option<Vec<u8>>,
}

impl AuthCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, AuthCacheInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn password(&self) -> Option<String> {
        self.lock().password.clone()
    }
    fn set_password(&self, p: String) {
        self.lock().password = Some(p);
    }
    fn passphrase(&self) -> Option<String> {
        self.lock().passphrase.clone()
    }
    fn set_passphrase(&self, p: Option<String>) {
        if p.is_some() {
            self.lock().passphrase = p;
        }
    }
    fn accepted_host_key(&self) -> Option<Vec<u8>> {
        self.lock().accepted_host_key.clone()
    }
    fn set_accepted_host_key(&self, k: Vec<u8>) {
        self.lock().accepted_host_key = Some(k);
    }
}

pub struct Connection {
    pub session: Session,
    pub sftp: Sftp,
    /// Dossier personnel distant (résolu par `realpath(".")`).
    pub home: PathBuf,
}

/// Connexion SSH avec SFTP (navigation et transferts).
pub fn connect(params: &ConnectParams, cache: &AuthCache, prompter: &dyn Prompter) -> Result<Connection> {
    let sess = connect_session(params, cache, prompter)?;
    prompter.status("Ouverture du canal SFTP…");
    let sftp = sess.sftp().map_err(|e| {
        anyhow!(
            "Impossible d'ouvrir le sous-système SFTP ({}). Le serveur l'a-t-il activé (Subsystem sftp) ?",
            describe(&e)
        )
    })?;
    let home = sftp.realpath(Path::new(".")).unwrap_or_else(|_| PathBuf::from("/"));
    Ok(Connection { session: sess, sftp, home })
}

/// Connexion SSH authentifiée, sans SFTP (tunnels, terminal…).
pub fn connect_session(params: &ConnectParams, cache: &AuthCache, prompter: &dyn Prompter) -> Result<Session> {
    let prof = &params.profile;
    let host = prof.host.trim();
    if host.is_empty() {
        bail!("Aucun hôte n'est renseigné pour ce serveur.");
    }
    let user = prof.effective_user();

    prompter.status(&format!("Résolution de {host}…"));
    let addrs: Vec<SocketAddr> = (host, prof.port)
        .to_socket_addrs()
        .with_context(|| format!("Impossible de résoudre le nom « {host} »"))?
        .collect();
    prompter.status(&format!("Connexion à {host}:{}…", prof.port));
    let mut last_err = None;
    let mut tcp = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, params.connect_timeout) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let tcp = tcp.ok_or_else(|| {
        anyhow!(
            "Connexion TCP impossible vers {host}:{} : {}",
            prof.port,
            last_err.map(|e| e.to_string()).unwrap_or_else(|| "aucune adresse".into())
        )
    })?;
    tcp.set_nodelay(true).ok();

    // Charge known_hosts avant la négociation pour privilégier les types de
    // clé déjà connus (sinon libssh2 pourrait négocier un autre algorithme).
    let known = KnownHosts::load(&params.known_hosts).unwrap_or_default();

    let mut sess = Session::new().context("Initialisation de libssh2")?;
    sess.set_timeout(params.connect_timeout.as_millis().min(u32::MAX as u128) as u32);
    let prefs = knownhosts::hostkey_preferences(&known.known_types(host, prof.port));
    let _ = sess.method_pref(MethodType::HostKey, &prefs);
    sess.set_tcp_stream(tcp);
    prompter.status("Négociation SSH…");
    sess.handshake().map_err(|e| anyhow!("Échec de la négociation SSH : {}", describe(&e)))?;

    verify_host_key(&sess, params, &known, cache, prompter)?;

    prompter.status(&format!("Authentification de {user}…"));
    authenticate(&sess, &user, prof, cache, prompter)?;

    sess.set_keepalive(true, 30);
    sess.set_timeout(params.op_timeout.as_millis().min(u32::MAX as u128) as u32);
    Ok(sess)
}

fn verify_host_key(
    sess: &Session,
    params: &ConnectParams,
    known: &KnownHosts,
    cache: &AuthCache,
    prompter: &dyn Prompter,
) -> Result<()> {
    let prof = &params.profile;
    let host = prof.host.trim();
    let (key, _) = sess.host_key().ok_or_else(|| anyhow!("Le serveur n'a présenté aucune clé d'hôte"))?;
    let key = key.to_vec();
    let key_type = knownhosts::key_type_of(&key).unwrap_or_else(|| "inconnu".into());
    let fingerprint = sess
        .host_key_hash(HashType::Sha256)
        .map(knownhosts::fingerprint_from_sha256)
        .unwrap_or_default();

    match known.check(host, prof.port, &key) {
        HostKeyStatus::Match => Ok(()),
        HostKeyStatus::Revoked => bail!(
            "La clé d'hôte de {host} ({key_type}, {fingerprint}) est marquée comme révoquée dans {}. Connexion refusée.",
            params.known_hosts.display()
        ),
        HostKeyStatus::Mismatch { line } => bail!(
            "ATTENTION : LA CLÉ D'HÔTE DE {host} A CHANGÉ !\n\n\
             Quelqu'un intercepte peut-être la connexion (attaque de l'homme du milieu), \
             ou bien la clé du serveur a été légitimement remplacée.\n\n\
             Clé reçue : {key_type} {fingerprint}\n\
             Clé enregistrée : {} ligne {line}\n\n\
             Connexion refusée. Si le changement est attendu, supprimez l'ancienne entrée avec :\n\
             ssh-keygen -R {}",
            params.known_hosts.display(),
            knownhosts::host_spec(host, prof.port)
        ),
        HostKeyStatus::NotFound { other_types } => {
            if cache.accepted_host_key().as_deref() == Some(key.as_slice()) {
                return Ok(());
            }
            let info = HostKeyInfo {
                host: host.to_string(),
                port: prof.port,
                key_type: key_type.clone(),
                fingerprint,
                other_types,
                known_hosts: params.known_hosts.clone(),
            };
            match prompter.ask(PromptKind::HostKey(info)) {
                PromptReply::HostKey(HostKeyDecision::AcceptAndSave) => {
                    let hashed = known.has_hashed_entries();
                    if let Err(e) = knownhosts::append_known_host(&params.known_hosts, host, prof.port, &key, hashed) {
                        prompter.status(&format!(
                            "Clé acceptée mais non enregistrée dans {} : {e}",
                            params.known_hosts.display()
                        ));
                    }
                    cache.set_accepted_host_key(key);
                    Ok(())
                }
                PromptReply::HostKey(HostKeyDecision::AcceptOnce) => {
                    cache.set_accepted_host_key(key);
                    Ok(())
                }
                _ => bail!("Clé d'hôte refusée : connexion annulée."),
            }
        }
    }
}

/// Indique si un fichier de clé privée est chiffré (formats PEM et OpenSSH).
pub fn key_is_encrypted(path: &Path) -> Option<bool> {
    let text = fs::read_to_string(path).ok()?;
    if text.contains("ENCRYPTED") {
        return Some(true);
    }
    if text.contains("BEGIN OPENSSH PRIVATE KEY") {
        let body: String = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("-----"))
            .collect();
        let data = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
        let rest = data.strip_prefix(b"openssh-key-v1\0")?;
        let len = u32::from_be_bytes(rest.get(0..4)?.try_into().ok()?) as usize;
        let cipher = rest.get(4..4 + len)?;
        return Some(cipher != b"none");
    }
    Some(false)
}

fn session_code(e: &ssh2::Error) -> Option<i32> {
    match e.code() {
        ErrorCode::Session(c) => Some(c),
        ErrorCode::SFTP(_) => None,
    }
}

/// L'erreur signifie-t-elle que la connexion est perdue ?
pub fn is_connection_error(e: &ssh2::Error) -> bool {
    match e.code() {
        // SOCKET_NONE, BANNER_RECV, BANNER_SEND, SOCKET_SEND, TIMEOUT,
        // SOCKET_DISCONNECT, PROTO, SOCKET_RECV, CHANNEL_CLOSED, CHANNEL_EOF_SENT
        ErrorCode::Session(c) => matches!(c, -1 | -2 | -3 | -7 | -9 | -13 | -14 | -43 | -26 | -27),
        ErrorCode::SFTP(c) => matches!(c, 6 | 7),
    }
}

/// Message d'erreur lisible (en français) pour une erreur libssh2.
pub fn describe(e: &ssh2::Error) -> String {
    let msg = match e.code() {
        ErrorCode::SFTP(code) => match code {
            1 => "fin de fichier inattendue",
            2 | 10 => "fichier ou dossier introuvable",
            3 => "permission refusée",
            4 => "le serveur a refusé l'opération (cible déjà existante ou dossier non vide ?)",
            5 => "message SFTP invalide",
            6 | 7 => "connexion perdue",
            8 => "opération non prise en charge par le serveur",
            11 => "le fichier existe déjà",
            12 => "système de fichiers en lecture seule",
            14 => "plus d'espace disque sur le serveur",
            15 => "quota dépassé",
            18 => "le dossier n'est pas vide",
            19 => "ce n'est pas un dossier",
            20 => "nom de fichier invalide",
            21 => "boucle de liens symboliques",
            _ => return format!("erreur SFTP {code} ({})", e.message()),
        },
        ErrorCode::Session(code) => match code {
            -9 => "délai d'attente dépassé",
            -13 | -43 | -7 => "connexion perdue",
            -5 => "échec de l'échange de clés (algorithmes incompatibles ?)",
            -18 => "authentification refusée",
            _ => return e.message().to_string(),
        },
    };
    msg.to_string()
}

/// Suivi des essais de clés : évite d'essayer deux fois la même clé (agent
/// puis fichier) et explique une coupure due à la limite `MaxAuthTries`.
#[derive(Default)]
struct AuthState {
    rejected: u32,
    tried: Vec<Vec<u8>>,
}

impl AuthState {
    /// Faux si cette clé publique a déjà été proposée au serveur.
    fn first_try(&mut self, blob: &[u8]) -> bool {
        if self.tried.iter().any(|b| b == blob) {
            false
        } else {
            self.tried.push(blob.to_vec());
            true
        }
    }

    fn lost(&self, e: &ssh2::Error) -> anyhow::Error {
        if self.rejected > 0 {
            anyhow!(
                "Le serveur a coupé la connexion pendant l'authentification, après {} clé(s) refusée(s) : \
                 il limite probablement le nombre d'essais (MaxAuthTries).\n\
                 Dans la fiche du serveur, choisissez la méthode « Clé privée » avec la bonne clé, \
                 ou « Mot de passe ». ({})",
                self.rejected,
                describe(e)
            )
        } else {
            anyhow!("Connexion perdue pendant l'authentification : {}", describe(e))
        }
    }
}

/// Clé publique (« blob ») du fichier `<clé>.pub`, s'il existe.
fn pub_blob(key: &Path) -> Option<Vec<u8>> {
    let text = fs::read_to_string(format!("{}.pub", key.display())).ok()?;
    let b64 = text.split_whitespace().nth(1)?;
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

fn authenticate(sess: &Session, user: &str, prof: &ServerProfile, cache: &AuthCache, prompter: &dyn Prompter) -> Result<()> {
    let mut st = AuthState::default();
    let methods = match sess.auth_methods(user) {
        Ok(m) => m.to_string(),
        Err(_) if sess.authenticated() => return Ok(()), // méthode « none » acceptée
        Err(e) => bail!("Le serveur a refusé l'utilisateur « {user} » : {}", describe(&e)),
    };
    let has = |m: &str| methods.split(',').any(|x| x.trim() == m);
    let mut notes: Vec<String> = Vec::new();
    let target = prof.target();

    let explicit_key = prof
        .key_path
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
        .cloned();

    match prof.auth {
        AuthMethod::Agent => {
            if has("publickey") {
                try_agent(sess, user, &mut st, &mut notes)?;
            }
        }
        AuthMethod::Key => {
            let key = explicit_key.ok_or_else(|| anyhow!("Aucune clé privée n'est configurée pour ce serveur."))?;
            if has("publickey") {
                try_key(sess, user, &key, cache, prompter, &mut st, &mut notes)?;
            }
        }
        AuthMethod::Password => {
            try_password(sess, user, &methods, &target, cache, prompter, &st, &mut notes)?;
        }
        AuthMethod::Auto => {
            if has("publickey") {
                if let Some(key) = &explicit_key {
                    try_key(sess, user, key, cache, prompter, &mut st, &mut notes)?;
                }
                if !sess.authenticated() {
                    try_agent(sess, user, &mut st, &mut notes)?;
                }
                if !sess.authenticated() {
                    for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
                        let key = home_dir().join(".ssh").join(name);
                        if explicit_key.as_ref() == Some(&key) || !key.exists() {
                            continue;
                        }
                        if try_key(sess, user, &key, cache, prompter, &mut st, &mut notes)? {
                            break;
                        }
                    }
                }
            }
            if !sess.authenticated() {
                try_password(sess, user, &methods, &target, cache, prompter, &st, &mut notes)?;
            }
        }
    }

    if sess.authenticated() {
        return Ok(());
    }
    let mut msg = format!("Authentification refusée pour {target}.\nMéthodes acceptées par le serveur : {methods}");
    if !notes.is_empty() {
        msg.push_str("\n\n");
        msg.push_str(&notes.join("\n"));
    }
    bail!(msg)
}

/// Essaie chaque identité de l'agent SSH (et pas seulement la première).
fn try_agent(sess: &Session, user: &str, st: &mut AuthState, notes: &mut Vec<String>) -> Result<bool> {
    if std::env::var_os("SSH_AUTH_SOCK").is_none() {
        notes.push("Agent SSH : aucun agent (SSH_AUTH_SOCK non défini).".into());
        return Ok(false);
    }
    let mut agent = match sess.agent() {
        Ok(a) => a,
        Err(e) => {
            notes.push(format!("Agent SSH : {}", describe(&e)));
            return Ok(false);
        }
    };
    if let Err(e) = agent.connect().and_then(|_| agent.list_identities()) {
        notes.push(format!("Agent SSH : {}", describe(&e)));
        return Ok(false);
    }
    let identities = agent.identities().unwrap_or_default();
    if identities.is_empty() {
        notes.push("Agent SSH : aucune clé chargée.".into());
        return Ok(false);
    }
    for id in &identities {
        if !st.first_try(id.blob()) {
            continue;
        }
        match agent.userauth(user, id) {
            Ok(()) => {
                let _ = agent.disconnect();
                return Ok(true);
            }
            Err(e) if is_connection_error(&e) => return Err(st.lost(&e)),
            Err(_) => st.rejected += 1,
        }
    }
    let _ = agent.disconnect();
    notes.push(format!("Agent SSH : aucune des {} clé(s) n'a été acceptée.", identities.len()));
    Ok(false)
}

fn try_key(
    sess: &Session,
    user: &str,
    key: &Path,
    cache: &AuthCache,
    prompter: &dyn Prompter,
    st: &mut AuthState,
    notes: &mut Vec<String>,
) -> Result<bool> {
    if !key.exists() {
        notes.push(format!("Clé {} : fichier introuvable.", key.display()));
        return Ok(false);
    }
    if let Some(blob) = pub_blob(key)
        && !st.first_try(&blob)
    {
        // Déjà proposée (par l'agent) : un nouvel essai consommerait une tentative pour rien.
        return Ok(false);
    }
    let pub_path = PathBuf::from(format!("{}.pub", key.display()));
    let pubkey = pub_path.exists().then_some(pub_path.as_path());
    let encrypted = key_is_encrypted(key).unwrap_or(false);

    let attempt = |pass: Option<&str>| sess.userauth_pubkey_file(user, pubkey, key, pass);

    // Premier essai : sans phrase de passe (ou avec celle déjà connue). Avec un
    // fichier .pub, le serveur dit d'abord s'il accepte la clé : on ne demande
    // donc la phrase de passe que si elle peut servir.
    let cached = if encrypted { cache.passphrase() } else { None };
    if !encrypted || cached.is_some() || pubkey.is_some() {
        match attempt(cached.as_deref()) {
            Ok(()) => {
                cache.set_passphrase(cached);
                return Ok(true);
            }
            Err(e) if is_connection_error(&e) => return Err(st.lost(&e)),
            Err(e) => {
                if !encrypted || session_code(&e) == Some(-18) {
                    st.rejected += 1;
                    notes.push(format!("Clé {} : {}", key.display(), describe(&e)));
                    return Ok(false);
                }
            }
        }
    }

    for i in 0..3 {
        let message = if i == 0 {
            format!("Phrase de passe de la clé {}", key.display())
        } else {
            format!("Phrase de passe incorrecte. Nouvel essai pour {}", key.display())
        };
        let pass = match prompter.ask(PromptKind::Secret { title: "Clé privée chiffrée".into(), message }) {
            PromptReply::Text(mut v) if !v.is_empty() => v.swap_remove(0),
            _ => {
                notes.push(format!("Clé {} : phrase de passe non fournie.", key.display()));
                return Ok(false);
            }
        };
        match attempt(Some(&pass)) {
            Ok(()) => {
                cache.set_passphrase(Some(pass));
                return Ok(true);
            }
            Err(e) if is_connection_error(&e) => return Err(st.lost(&e)),
            Err(e) if session_code(&e) == Some(-18) => {
                st.rejected += 1;
                notes.push(format!("Clé {} : refusée par le serveur.", key.display()));
                return Ok(false);
            }
            Err(_) => {}
        }
    }
    notes.push(format!("Clé {} : phrase de passe incorrecte.", key.display()));
    Ok(false)
}

fn is_password_prompt(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("password") || t.contains("mot de passe")
}

struct KbdPrompter<'a> {
    prompter: &'a dyn Prompter,
    title: String,
    cached: Option<String>,
    captured: Option<String>,
    cancelled: bool,
}

impl KeyboardInteractivePrompt for KbdPrompter<'_> {
    fn prompt<'b>(&mut self, _username: &str, instructions: &str, prompts: &[ssh2::Prompt<'b>]) -> Vec<String> {
        if prompts.is_empty() {
            return Vec::new();
        }
        let single_pw = prompts.len() == 1 && !prompts[0].echo && is_password_prompt(&prompts[0].text);
        if single_pw && let Some(p) = self.cached.take() {
            self.captured = Some(p.clone());
            return vec![p];
        }
        if self.cancelled {
            return vec![String::new(); prompts.len()];
        }
        let kind = PromptKind::KeyboardInteractive {
            title: self.title.clone(),
            instructions: instructions.to_string(),
            prompts: prompts.iter().map(|p| (p.text.to_string(), p.echo)).collect(),
        };
        match self.prompter.ask(kind) {
            PromptReply::Text(mut v) => {
                v.resize(prompts.len(), String::new());
                if single_pw {
                    self.captured = Some(v[0].clone());
                }
                v
            }
            _ => {
                self.cancelled = true;
                vec![String::new(); prompts.len()]
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_password(
    sess: &Session,
    user: &str,
    methods: &str,
    target: &str,
    cache: &AuthCache,
    prompter: &dyn Prompter,
    st: &AuthState,
    notes: &mut Vec<String>,
) -> Result<bool> {
    let has = |m: &str| methods.split(',').any(|x| x.trim() == m);
    if has("password") {
        let mut pw = cache.password();
        for i in 0..3 {
            let p = match pw.take() {
                Some(p) => p,
                None => {
                    let message = if i == 0 {
                        format!("Mot de passe pour {target}")
                    } else {
                        format!("Mot de passe incorrect. Nouvel essai pour {target}")
                    };
                    match prompter.ask(PromptKind::Secret { title: "Mot de passe".into(), message }) {
                        PromptReply::Text(mut v) if !v.is_empty() => v.swap_remove(0),
                        _ => {
                            notes.push("Mot de passe : saisie annulée.".into());
                            return Ok(false);
                        }
                    }
                }
            };
            match sess.userauth_password(user, &p) {
                Ok(()) => {
                    cache.set_password(p);
                    return Ok(true);
                }
                Err(e) if is_connection_error(&e) => return Err(st.lost(&e)),
                Err(_) => {}
            }
        }
        notes.push("Mot de passe : refusé.".into());
        Ok(false)
    } else if has("keyboard-interactive") {
        let mut kbd = KbdPrompter {
            prompter,
            title: format!("Authentification de {target}"),
            cached: cache.password(),
            captured: None,
            cancelled: false,
        };
        // La saisie (OTP…) peut être longue : pas de délai pendant cet appel.
        let previous_timeout = sess.timeout();
        sess.set_timeout(0);
        let mut ok = false;
        for _ in 0..3 {
            match sess.userauth_keyboard_interactive(user, &mut kbd) {
                Ok(()) => {
                    ok = true;
                    break;
                }
                Err(e) if is_connection_error(&e) => {
                    sess.set_timeout(previous_timeout);
                    return Err(st.lost(&e));
                }
                Err(_) if kbd.cancelled => break,
                Err(_) => {}
            }
        }
        sess.set_timeout(previous_timeout);
        if ok {
            if let Some(p) = kbd.captured {
                cache.set_password(p);
            }
            Ok(true)
        } else {
            notes.push("Authentification interactive : refusée ou annulée.".into());
            Ok(false)
        }
    } else {
        notes.push("Le serveur n'accepte pas l'authentification par mot de passe.".into());
        Ok(false)
    }
}

// ---------------------------------------------------------------------------
// Opérations SFTP
// ---------------------------------------------------------------------------

fn stat_is_link(st: &FileStat) -> bool {
    st.perm.is_some_and(|p| p & S_IFMT == S_IFLNK)
}

fn stat_is_dir(st: &FileStat) -> bool {
    st.perm.is_some_and(|p| p & S_IFMT == S_IFDIR)
}

/// Liste un dossier distant. Les liens symboliques sont résolus pour savoir
/// s'ils désignent un dossier.
pub fn list_remote(sftp: &Sftp, dir: &Path) -> Result<Vec<FileEntry>, ssh2::Error> {
    let items = sftp.readdir(dir)?;
    let mut out = Vec::with_capacity(items.len());
    for (path, st) in items {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_link = stat_is_link(&st);
        let (is_dir, size, mtime) = if is_link {
            match sftp.stat(&path) {
                Ok(t) => (stat_is_dir(&t), t.size.unwrap_or(0), t.mtime.or(st.mtime)),
                Err(_) => (false, st.size.unwrap_or(0), st.mtime),
            }
        } else {
            (stat_is_dir(&st), st.size.unwrap_or(0), st.mtime)
        };
        out.push(FileEntry {
            name,
            path,
            is_dir,
            is_link,
            size: if is_dir { 0 } else { size },
            mtime: mtime.map(|m| m as i64),
            mode: st.perm,
        });
    }
    Ok(out)
}

/// Supprime récursivement un fichier ou un dossier distant (sans suivre les
/// liens symboliques). Renvoie le nombre d'éléments supprimés.
pub fn remove_remote(sftp: &Sftp, path: &Path) -> Result<u64, ssh2::Error> {
    let st = sftp.lstat(path)?;
    if stat_is_dir(&st) {
        let mut n = 0;
        for (child, _) in sftp.readdir(path)? {
            n += remove_remote(sftp, &child)?;
        }
        sftp.rmdir(path)?;
        Ok(n + 1)
    } else {
        sftp.unlink(path)?;
        Ok(1)
    }
}

pub fn chmod_remote(sftp: &Sftp, path: &Path, mode: u32) -> Result<(), ssh2::Error> {
    sftp.setstat(
        path,
        FileStat {
            size: None,
            uid: None,
            gid: None,
            perm: Some(mode & 0o7777),
            atime: None,
            mtime: None,
        },
    )
}
