//! Établissement d'une connexion SSH + SFTP : TCP, négociation, vérification
//! de la clé d'hôte, authentification ; et opérations SFTP de base.

use std::fs;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use ssh2::{ErrorCode, FileStat, HashType, KeyboardInteractivePrompt, MethodType, Session, Sftp};

use crate::config::{AuthMethod, ServerProfile, home_dir};
use crate::fsentry::FileEntry;
use crate::knownhosts::{self, HostKeyStatus, KnownHosts};
use crate::prompt::{ChangedKey, HostKeyDecision, HostKeyInfo, PromptKind, PromptReply, Prompter};
use crate::secrets::{self, SecretId};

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
    /// Message de maintien (keepalive) toutes les N secondes sans trafic,
    /// pour que box et pare-feu ne coupent pas une connexion inactive
    /// (0 : aucun). Envoyé par la boucle de chaque connexion (`keepalive_send`).
    pub keepalive: u32,
}

/// Secrets et décisions conservés en mémoire pour la durée d'un onglet, afin
/// que la connexion dédiée aux transferts n'ait pas à les redemander.
#[derive(Default)]
pub struct AuthCache {
    inner: Mutex<AuthCacheInner>,
    /// Celui du serveur de rebond (ProxyJump), partagé de la même façon.
    jump: OnceLock<Arc<AuthCache>>,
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
    fn jump(&self) -> Arc<AuthCache> {
        self.jump.get_or_init(Default::default).clone()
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
    pub(crate) fn set_passphrase(&self, p: Option<String>) {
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
    /// Accès aux fichiers (SFTP ou SCP, selon le serveur).
    pub fs: crate::remote::RemoteFs,
    /// Dossier personnel distant (résolu par `realpath(".")` ou `pwd`).
    pub home: PathBuf,
}

/// Connexion SSH avec accès aux fichiers (navigation et transferts) : SFTP
/// ou SCP selon la fiche du serveur ; en mode auto (le défaut), SFTP, et SCP
/// sur la même session si le serveur n'offre pas SFTP.
pub fn connect(params: &ConnectParams, cache: &AuthCache, prompter: &dyn Prompter) -> Result<Connection> {
    use crate::config::FileProtocol;
    let sess = connect_session(params, cache, prompter)?;
    match params.profile.files {
        FileProtocol::Scp => open_scp(sess, prompter).map_err(|e| {
            anyhow!(
                "Accès aux fichiers par SCP impossible ({e}). Si le serveur offre SFTP, choisissez « Auto » ou \
                 SFTP dans la fiche du serveur (« Explorateur de fichiers »)."
            )
        }),
        FileProtocol::Auto => match open_sftp(&sess, prompter) {
            Ok(conn) => Ok(conn),
            Err(sftp_err) => {
                prompter.status("SFTP indisponible : passage en SCP…");
                open_scp(sess, prompter).map_err(|scp_err| {
                    anyhow!(
                        "Ce serveur n'offre ni SFTP ({sftp_err}) ni SCP ({scp_err}). Pour le terminal seulement, \
                         choisissez « Aucun » dans la fiche du serveur (« Explorateur de fichiers »)."
                    )
                })
            }
        },
        FileProtocol::Sftp | FileProtocol::None => open_sftp(&sess, prompter).map_err(|e| {
            anyhow!(
                "Impossible d'ouvrir le sous-système SFTP ({e}). Le serveur l'a-t-il activé (Subsystem sftp) ? \
                 Sinon, choisissez « Auto » ou SCP dans la fiche du serveur (« Explorateur de fichiers »)."
            )
        }),
    }
}

/// Fichiers par le sous-système SFTP ; l'erreur est la cause, sans conseil.
fn open_sftp(sess: &Session, prompter: &dyn Prompter) -> std::result::Result<Connection, String> {
    prompter.status("Ouverture du canal SFTP…");
    let sftp = sess.sftp().map_err(|e| describe(&e))?;
    let home = sftp.realpath(Path::new(".")).unwrap_or_else(|_| PathBuf::from("/"));
    Ok(Connection { session: sess.clone(), fs: crate::remote::RemoteFs::Sftp(sftp), home })
}

/// Fichiers par scp et les commandes du shell (serveurs sans SFTP).
fn open_scp(sess: Session, prompter: &dyn Prompter) -> std::result::Result<Connection, crate::remote::RemoteError> {
    prompter.status("Vérification de scp…");
    let scp = crate::remote::Scp { sess: sess.clone() };
    let home = scp.home()?;
    Ok(Connection { session: sess, fs: crate::remote::RemoteFs::Scp(scp), home })
}

/// Connexion SSH authentifiée, sans SFTP (tunnels, terminal…).
pub fn connect_session(params: &ConnectParams, cache: &AuthCache, prompter: &dyn Prompter) -> Result<Session> {
    let prof = &params.profile;
    let host = prof.host.trim();
    if host.is_empty() {
        bail!("Aucun hôte n'est renseigné pour ce serveur.");
    }
    let user = prof.effective_user();

    let tcp = match &prof.jump_via {
        Some(jump) => connect_via_jump(jump, host, prof.port, params, cache, prompter)?,
        None => connect_tcp(host, prof.port, params, prompter)?,
    };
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
    if let Err(e) = sess.handshake() {
        let mut msg = format!("Échec de la négociation SSH : {}", describe(&e));
        // Aucun algorithme commun : dire lesquels le serveur propose (par
        // une connexion directe, impossible derrière un rebond).
        if e.code() == ErrorCode::Session(-5)
            && prof.jump_via.is_none()
            && let Some(detail) = explain_kex_failure(&sess, host, prof.port, params.connect_timeout)
        {
            msg.push('\n');
            msg.push_str(&detail);
        }
        bail!(msg);
    }

    verify_host_key(&sess, params, &known, cache, prompter)?;

    prompter.status(&format!("Authentification de {user}…"));
    authenticate(&sess, &user, prof, cache, prompter)?;

    sess.set_keepalive(true, params.keepalive);
    sess.set_timeout(params.op_timeout.as_millis().min(u32::MAX as u128) as u32);
    Ok(sess)
}

/// Connexion TCP directe au serveur.
fn connect_tcp(host: &str, port: u16, params: &ConnectParams, prompter: &dyn Prompter) -> Result<TcpStream> {
    prompter.status(&format!("Résolution de {host}…"));
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("Impossible de résoudre le nom « {host} »"))?
        .collect();
    prompter.status(&format!("Connexion à {host}:{port}…"));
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
    tcp.ok_or_else(|| {
        anyhow!(
            "Connexion TCP impossible vers {host}:{port} : {}",
            last_err.map(|e| e.to_string()).unwrap_or_else(|| "aucune adresse".into())
        )
    })
}

/// Rebond (ProxyJump) : connexion au serveur intermédiaire, canal vers
/// `host:port` ouvert par lui, relayé jusqu'à une socket locale. La session
/// SSH vers la cible passe par cette socket.
fn connect_via_jump(
    jump: &ServerProfile,
    host: &str,
    port: u16,
    params: &ConnectParams,
    cache: &AuthCache,
    prompter: &dyn Prompter,
) -> Result<TcpStream> {
    let name = jump.display_name();
    prompter.status(&format!("Rebond par {name}…"));
    let jump_params = ConnectParams { profile: jump.clone(), ..params.clone() };
    let jump_sess = connect_session(&jump_params, &cache.jump(), prompter).with_context(|| format!("Rebond par {name}"))?;
    prompter.status(&format!("Canal vers {host}:{port} par {name}…"));
    let chan = jump_sess
        .channel_direct_tcpip(host, port, None)
        .map_err(|e| anyhow!("Le rebond {name} n'a pas pu joindre {host}:{port} : {}", describe(&e)))?;
    let (inner, outer) = crate::sys::loopback_pair().context("Paire de sockets locale du rebond")?;
    std::thread::Builder::new()
        .name(format!("rebond-{name}"))
        .spawn(move || crate::tunnel::relay(jump_sess, chan, inner))
        .context("Lancement du relais du rebond")?;
    Ok(outer)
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
        // Clé changée : alerte ; accepter remplace l'ancienne clé dans le
        // fichier (comme ssh-keygen -R puis un nouvel ajout).
        HostKeyStatus::Mismatch { line, old_key } => {
            if cache.accepted_host_key().as_deref() == Some(key.as_slice()) {
                return Ok(());
            }
            let info = HostKeyInfo {
                host: host.to_string(),
                port: prof.port,
                key_type,
                fingerprint: fingerprint.clone(),
                other_types: Vec::new(),
                known_hosts: params.known_hosts.clone(),
                changed: Some(ChangedKey { old_fingerprint: knownhosts::fingerprint(&old_key), line }),
            };
            match prompter.ask(PromptKind::HostKey(info)) {
                PromptReply::HostKey(HostKeyDecision::AcceptAndSave) => {
                    let hashed = known.has_hashed_entries();
                    match knownhosts::replace_known_host(&params.known_hosts, host, prof.port, &key, hashed) {
                        Ok(()) => prompter.status(&format!(
                            "Nouvelle clé de {host} enregistrée ({fingerprint}) ; ancien fichier gardé en {}.old",
                            params.known_hosts.display()
                        )),
                        Err(e) => prompter.status(&format!(
                            "Nouvelle clé acceptée pour cette session, mais non enregistrée dans {} : {e}",
                            params.known_hosts.display()
                        )),
                    }
                    cache.set_accepted_host_key(key);
                    Ok(())
                }
                _ => bail!(
                    "La clé d'hôte de {host} a changé (reçue : {fingerprint}) : connexion annulée.\n\
                     Pour se connecter, accepter la nouvelle clé dans la fenêtre d'alerte \
                     (ou retirer l'ancienne : ssh-keygen -R {})",
                    knownhosts::host_spec(host, prof.port)
                ),
            }
        }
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
                changed: None,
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

/// Algorithmes annoncés par un serveur SSH : échange de clés, clé d'hôte,
/// chiffrement et intégrité (sens client → serveur).
#[derive(Debug, PartialEq)]
pub struct ServerAlgorithms {
    pub kex: Vec<String>,
    pub host_key: Vec<String>,
    pub cipher: Vec<String>,
    pub mac: Vec<String>,
}

/// Lit le message KEXINIT du serveur, envoyé en clair avant toute
/// négociation : la liste des algorithmes qu'il accepte.
pub fn server_algorithms(host: &str, port: u16, timeout: Duration) -> Option<ServerAlgorithms> {
    use std::io::{Read, Write};
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let mut tcp = TcpStream::connect_timeout(&addr, timeout).ok()?;
    tcp.set_read_timeout(Some(timeout)).ok()?;
    tcp.set_write_timeout(Some(timeout)).ok()?;
    // Bannière du serveur (des lignes peuvent la précéder).
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    for _ in 0..16 * 1024 {
        tcp.read_exact(&mut byte).ok()?;
        line.push(byte[0]);
        if byte[0] == b'\n' {
            if line.starts_with(b"SSH-") {
                break;
            }
            line.clear();
        }
    }
    if !line.starts_with(b"SSH-") {
        return None;
    }
    tcp.write_all(b"SSH-2.0-Oxyterm\r\n").ok()?;
    let mut len = [0u8; 4];
    tcp.read_exact(&mut len).ok()?;
    let len = u32::from_be_bytes(len) as usize;
    if !(6..=256 * 1024).contains(&len) {
        return None;
    }
    let mut packet = vec![0u8; len];
    tcp.read_exact(&mut packet).ok()?;
    parse_kexinit(&packet)
}

/// Paquet SSH non chiffré (longueur de bourrage, contenu, bourrage) portant
/// un SSH_MSG_KEXINIT.
fn parse_kexinit(packet: &[u8]) -> Option<ServerAlgorithms> {
    let padding = *packet.first()? as usize;
    let payload = packet.get(1..packet.len().checked_sub(padding)?)?;
    if *payload.first()? != 20 {
        return None;
    }
    let mut rest = payload.get(17..)?; // type + 16 octets aléatoires
    let mut lists = Vec::new();
    for _ in 0..6 {
        let n = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let text = std::str::from_utf8(rest.get(4..4 + n)?).ok()?;
        lists.push(text.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>());
        rest = &rest[4 + n..];
    }
    let mut it = lists.into_iter();
    let kex = it.next()?;
    let host_key = it.next()?;
    let cipher = it.next()?;
    let _cipher_sc = it.next()?;
    let mac = it.next()?;
    Some(ServerAlgorithms { kex, host_key, cipher, mac })
}

/// Explication d'un échec de l'échange de clés : catégories sans algorithme
/// commun entre le serveur et Oxyterm.
fn explain_kex_failure(sess: &Session, host: &str, port: u16, timeout: Duration) -> Option<String> {
    let server = server_algorithms(host, port, timeout)?;
    let lines = missing_algorithms(&server, |m| sess.supported_algs(m).map(|v| v.iter().map(|s| s.to_string()).collect()).unwrap_or_default());
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn missing_algorithms(server: &ServerAlgorithms, ours: impl Fn(MethodType) -> Vec<String>) -> Vec<String> {
    let mut lines = Vec::new();
    // AEAD (chacha20-poly1305, aes-gcm) : pas de MAC séparé à comparer.
    let mut categories = vec![
        ("échange de clés", &server.kex, MethodType::Kex),
        ("clé d'hôte", &server.host_key, MethodType::HostKey),
        ("chiffrement", &server.cipher, MethodType::CryptCs),
    ];
    let ours_cipher = ours(MethodType::CryptCs);
    let aead = server.cipher.iter().any(|c| ours_cipher.contains(c) && (c.contains("gcm") || c.contains("poly1305")));
    if !aead {
        categories.push(("intégrité (MAC)", &server.mac, MethodType::MacCs));
    }
    // Marqueurs d'extensions du protocole, pas de vrais algorithmes.
    let real = |list: &[String]| -> Vec<String> {
        list.iter().filter(|a| !a.starts_with("ext-info-") && !a.starts_with("kex-strict-")).cloned().collect()
    };
    for (label, theirs, method) in categories {
        let (theirs, ours) = (real(theirs), real(&ours(method)));
        if !theirs.is_empty() && !theirs.iter().any(|a| ours.contains(a)) {
            lines.push(format!(
                "• {label} : le serveur accepte {} ; Oxyterm connaît {}",
                theirs.join(", "),
                ours.join(", ")
            ));
        }
    }
    lines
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
            try_password(sess, user, &methods, prof, cache, prompter, &st, &mut notes)?;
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
                try_password(sess, user, &methods, prof, cache, prompter, &st, &mut notes)?;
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
    // Windows : libssh2 essaie Pageant puis le service ssh-agent d'OpenSSH
    // (tube \\.\pipe\openssh-ssh-agent), sans variable d'environnement.
    if cfg!(unix) && std::env::var_os("SSH_AUTH_SOCK").is_none() {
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
        let hint = if cfg!(windows) {
            " (ni Pageant ni le service « OpenSSH Authentication Agent » de Windows ne répond)"
        } else {
            ""
        };
        notes.push(format!("Agent SSH : {}{hint}", describe(&e)));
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

    if !encrypted {
        return match attempt(None) {
            Ok(()) => Ok(true),
            Err(e) if is_connection_error(&e) => Err(st.lost(&e)),
            Err(e) => {
                st.rejected += 1;
                notes.push(format!("Clé {} : {}", key.display(), describe(&e)));
                Ok(false)
            }
        };
    }

    // Clé chiffrée. Sans phrase de passe connue mais avec le fichier .pub,
    // le serveur dit d'abord s'il accepte la clé : la phrase de passe n'est
    // demandée que si elle peut servir.
    let id = SecretId::Passphrase(key.to_path_buf());
    let known = known_secret(cache.passphrase(), &id);
    if known.is_none() && pubkey.is_some() {
        match attempt(None) {
            Ok(()) => return Ok(true),
            Err(e) if is_connection_error(&e) => return Err(st.lost(&e)),
            Err(e) if session_code(&e) == Some(-18) => {
                st.rejected += 1;
                notes.push(format!("Clé {} : {}", key.display(), describe(&e)));
                return Ok(false);
            }
            Err(_) => {}
        }
    }
    let texts = SecretTexts {
        title: "Clé privée chiffrée".into(),
        first: format!("Phrase de passe de la clé {}", key.display()),
        retry: format!("Phrase de passe incorrecte. Nouvel essai pour {}", key.display()),
        password: false,
    };
    let outcome = use_secret(&id, known, &texts, prompter, |pass| match attempt(Some(pass)) {
        Ok(()) => Ok(Outcome::Accepted),
        Err(e) if is_connection_error(&e) => Err(st.lost(&e)),
        Err(e) if session_code(&e) == Some(-18) => Ok(Outcome::Refused),
        Err(_) => Ok(Outcome::Wrong),
    })?;
    match outcome {
        SecretUse::Accepted(pass) => {
            cache.set_passphrase(Some(pass));
            Ok(true)
        }
        SecretUse::Refused => {
            st.rejected += 1;
            notes.push(format!("Clé {} : refusée par le serveur.", key.display()));
            Ok(false)
        }
        SecretUse::Cancelled => {
            notes.push(format!("Clé {} : phrase de passe non fournie.", key.display()));
            Ok(false)
        }
        SecretUse::Failed => {
            notes.push(format!("Clé {} : phrase de passe incorrecte.", key.display()));
            Ok(false)
        }
    }
}

/// Résultat d'un essai d'authentification avec un secret.
enum Outcome {
    Accepted,
    /// Secret incorrect : un autre peut réussir.
    Wrong,
    /// Refusé quel que soit le secret (clé inconnue du serveur…).
    Refused,
}

enum SecretUse {
    Accepted(String),
    Refused,
    Cancelled,
    Failed,
}

struct SecretTexts {
    title: String,
    first: String,
    retry: String,
    /// Mot de passe (sinon phrase de passe), pour les messages.
    password: bool,
}

/// Secret déjà connu : celui de la session (cache), sinon celui du trousseau
/// (le booléen l'indique).
fn known_secret(cached: Option<String>, id: &SecretId) -> Option<(String, bool)> {
    cached.map(|c| (c, false)).or_else(|| secrets::load(id).map(|s| (s, true)))
}

/// Essaie le secret connu, puis le demande ; trois essais en tout. Un secret
/// du trousseau refusé en est retiré ; un secret saisi avec « Mémoriser »
/// coché y est enregistré une fois accepté.
fn use_secret(
    id: &SecretId,
    known: Option<(String, bool)>,
    texts: &SecretTexts,
    prompter: &dyn Prompter,
    mut attempt: impl FnMut(&str) -> Result<Outcome>,
) -> Result<SecretUse> {
    let mut tries = 3;
    let mut failed = false;
    if let Some((value, from_store)) = known {
        tries -= 1;
        match attempt(&value)? {
            Outcome::Accepted => return Ok(SecretUse::Accepted(value)),
            Outcome::Refused => return Ok(SecretUse::Refused),
            Outcome::Wrong => {
                failed = true;
                if from_store {
                    let _ = secrets::forget(id);
                    prompter.status(if texts.password {
                        "Le mot de passe mémorisé a été refusé : il est retiré du trousseau."
                    } else {
                        "La phrase de passe mémorisée a été refusée : elle est retirée du trousseau."
                    });
                }
            }
        }
    }
    let can_remember = secrets::available();
    for _ in 0..tries {
        let message = if failed { &texts.retry } else { &texts.first };
        let reply = prompter.ask(PromptKind::Secret { title: texts.title.clone(), message: message.clone(), can_remember });
        let (value, remember) = match reply.into_text() {
            Some((mut v, remember)) if !v.is_empty() => (v.swap_remove(0), remember),
            _ => return Ok(SecretUse::Cancelled),
        };
        match attempt(&value)? {
            Outcome::Accepted => {
                if remember {
                    remember_secret(id, &value, texts.password, prompter);
                }
                return Ok(SecretUse::Accepted(value));
            }
            Outcome::Refused => return Ok(SecretUse::Refused),
            Outcome::Wrong => failed = true,
        }
    }
    Ok(SecretUse::Failed)
}

fn remember_secret(id: &SecretId, value: &str, password: bool, prompter: &dyn Prompter) {
    let msg = match (secrets::save(id, value), password) {
        (Ok(()), true) => "Mot de passe mémorisé dans le trousseau du système.".to_string(),
        (Ok(()), false) => "Phrase de passe mémorisée dans le trousseau du système.".to_string(),
        (Err(e), true) => format!("Mot de passe non mémorisé : {e}"),
        (Err(e), false) => format!("Phrase de passe non mémorisée : {e}"),
    };
    prompter.status(&msg);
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
    can_remember: bool,
    /// « Mémoriser » coché pour le mot de passe saisi.
    remember: bool,
    /// Le mot de passe connu (`cached`) a été envoyé.
    used_cached: bool,
    /// … puis le serveur a redemandé le mot de passe : il était refusé.
    cached_rejected: bool,
}

impl KeyboardInteractivePrompt for KbdPrompter<'_> {
    fn prompt<'b>(&mut self, _username: &str, instructions: &str, prompts: &[ssh2::Prompt<'b>]) -> Vec<String> {
        if prompts.is_empty() {
            return Vec::new();
        }
        let single_pw = prompts.len() == 1 && !prompts[0].echo && is_password_prompt(&prompts[0].text);
        if single_pw {
            if let Some(p) = self.cached.take() {
                self.used_cached = true;
                self.captured = Some(p.clone());
                return vec![p];
            }
            if self.used_cached {
                self.cached_rejected = true;
            }
        }
        if self.cancelled {
            return vec![String::new(); prompts.len()];
        }
        let kind = PromptKind::KeyboardInteractive {
            title: self.title.clone(),
            instructions: instructions.to_string(),
            prompts: prompts.iter().map(|p| (p.text.to_string(), p.echo)).collect(),
            can_remember: single_pw && self.can_remember,
        };
        match self.prompter.ask(kind).into_text() {
            Some((mut v, remember)) => {
                v.resize(prompts.len(), String::new());
                if single_pw {
                    self.captured = Some(v[0].clone());
                    self.remember = remember;
                }
                v
            }
            None => {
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
    prof: &ServerProfile,
    cache: &AuthCache,
    prompter: &dyn Prompter,
    st: &AuthState,
    notes: &mut Vec<String>,
) -> Result<bool> {
    let has = |m: &str| methods.split(',').any(|x| x.trim() == m);
    let target = prof.target();
    let id = SecretId::password(user, &prof.host, prof.port);
    if has("password") {
        let texts = SecretTexts {
            title: "Mot de passe".into(),
            first: format!("Mot de passe pour {target}"),
            retry: format!("Mot de passe incorrect. Nouvel essai pour {target}"),
            password: true,
        };
        let known = known_secret(cache.password(), &id);
        let outcome = use_secret(&id, known, &texts, prompter, |p| match sess.userauth_password(user, p) {
            Ok(()) => Ok(Outcome::Accepted),
            Err(e) if is_connection_error(&e) => Err(st.lost(&e)),
            Err(_) => Ok(Outcome::Wrong),
        })?;
        match outcome {
            SecretUse::Accepted(p) => {
                cache.set_password(p);
                Ok(true)
            }
            SecretUse::Cancelled => {
                notes.push("Mot de passe : saisie annulée.".into());
                Ok(false)
            }
            SecretUse::Refused | SecretUse::Failed => {
                notes.push("Mot de passe : refusé.".into());
                Ok(false)
            }
        }
    } else if has("keyboard-interactive") {
        let known = known_secret(cache.password(), &id);
        let stored = known.as_ref().filter(|k| k.1).map(|k| k.0.clone());
        let mut kbd = KbdPrompter {
            prompter,
            title: format!("Authentification de {target}"),
            cached: known.map(|k| k.0),
            captured: None,
            cancelled: false,
            can_remember: secrets::available(),
            remember: false,
            used_cached: false,
            cached_rejected: false,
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
        // Mot de passe du trousseau redemandé par le serveur : périmé. (Un
        // échec du code à usage unique qui suit ne le met pas en cause.)
        if stored.is_some() && kbd.cached_rejected {
            let _ = secrets::forget(&id);
            prompter.status("Le mot de passe mémorisé a été refusé : il est retiré du trousseau.");
        }
        if ok {
            if let Some(p) = kbd.captured {
                if kbd.remember {
                    remember_secret(&id, &p, true, prompter);
                }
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

/// Contenu d'un dossier distant (sans `.` ni `..`) : nom, chemin, description.
/// Comme `Sftp::readdir`, mais le chemin est construit avec des `/` (sous
/// Windows, `readdir` le joint par un `\`) et le nom est celui du serveur.
fn read_dir(sftp: &Sftp, dir: &Path) -> Result<Vec<(String, PathBuf, FileStat)>, ssh2::Error> {
    let mut handle = sftp.opendir(dir)?;
    let mut out = Vec::new();
    loop {
        match handle.readdir() {
            Ok((raw, st)) => {
                let name = raw.to_string_lossy().into_owned();
                if name != "." && name != ".." {
                    // Nom brut (octets du serveur hors de Windows) pour le chemin.
                    out.push((name, crate::rpath::join(dir, &raw), st));
                }
            }
            // LIBSSH2_ERROR_FILE : fin du dossier.
            Err(e) if e.code() == ErrorCode::Session(-16) => break,
            // LIBSSH2_ERROR_EAGAIN : session non bloquante, on recommence.
            Err(e) if e.code() == ErrorCode::Session(-37) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// Liste un dossier distant. Les liens symboliques sont résolus pour savoir
/// s'ils désignent un dossier.
pub fn list_remote(sftp: &Sftp, dir: &Path) -> Result<Vec<FileEntry>, ssh2::Error> {
    let items = read_dir(sftp, dir)?;
    let mut out = Vec::with_capacity(items.len());
    for (name, path, st) in items {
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
        for (_, child, _) in read_dir(sftp, path)? {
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

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    /// Répond toujours « saisi », avec « Mémoriser » coché.
    struct Typing;

    impl Prompter for Typing {
        fn ask(&self, _kind: PromptKind) -> PromptReply {
            PromptReply::TextRemember(vec!["saisi".into()])
        }
    }

    fn kbd(prompter: &dyn Prompter) -> KbdPrompter<'_> {
        KbdPrompter {
            prompter,
            title: "test".into(),
            cached: Some("mémorisé".into()),
            captured: None,
            cancelled: false,
            can_remember: true,
            remember: false,
            used_cached: false,
            cached_rejected: false,
        }
    }

    fn ask(k: &mut KbdPrompter, text: &'static str, echo: bool) -> Vec<String> {
        k.prompt("alice", "", &[ssh2::Prompt { text: Cow::Borrowed(text), echo }])
    }

    /// Paquet KEXINIT construit à la main : listes relues, et catégories
    /// sans algorithme commun signalées.
    #[test]
    fn kexinit_parsing() {
        let lists = [
            "sntrup761x25519-sha512@openssh.com,curve25519-sha256",
            "ssh-ed25519",
            "chacha20-poly1305@openssh.com",
            "chacha20-poly1305@openssh.com",
            "hmac-sha2-256-etm@openssh.com",
            "hmac-sha2-256-etm@openssh.com",
            "none",
            "none",
            "",
            "",
        ];
        let mut payload = vec![20u8];
        payload.extend_from_slice(&[0u8; 16]);
        for l in lists {
            payload.extend_from_slice(&(l.len() as u32).to_be_bytes());
            payload.extend_from_slice(l.as_bytes());
        }
        payload.extend_from_slice(&[0, 0, 0, 0, 0]);
        let mut packet = vec![4u8];
        packet.extend_from_slice(&payload);
        packet.extend_from_slice(&[0u8; 4]);
        let algos = parse_kexinit(&packet).unwrap();
        assert_eq!(algos.kex, ["sntrup761x25519-sha512@openssh.com", "curve25519-sha256"]);
        assert_eq!(algos.host_key, ["ssh-ed25519"]);
        // Comme libssh2 avec WinCNG : ni curve25519, ni ed25519, ni chacha20.
        let wincng = |m: MethodType| -> Vec<String> {
            match m {
                MethodType::Kex => vec!["diffie-hellman-group14-sha256".into()],
                MethodType::HostKey => vec!["rsa-sha2-512".into(), "ssh-rsa".into()],
                MethodType::CryptCs => vec!["aes256-ctr".into()],
                _ => vec!["hmac-sha2-256".into()],
            }
        };
        let lines = missing_algorithms(&algos, wincng);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].starts_with("• échange de clés") && lines[0].contains("curve25519-sha256"));
        assert!(lines[1].contains("ssh-ed25519"));
        // Avec curve25519 et chacha20 connus : plus que la clé d'hôte (et pas de MAC à comparer).
        let openssl = |m: MethodType| -> Vec<String> {
            match m {
                MethodType::Kex => vec!["curve25519-sha256".into()],
                MethodType::HostKey => vec!["rsa-sha2-512".into()],
                MethodType::CryptCs => vec!["chacha20-poly1305@openssh.com".into()],
                _ => vec!["hmac-sha2-256".into()],
            }
        };
        let lines = missing_algorithms(&algos, openssl);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("• clé d'hôte"));
        assert!(parse_kexinit(&[0, 21, 0]).is_none(), "autre message que KEXINIT");
    }

    /// Vieux serveurs (dropbear des routeurs) : ssh-rsa et hmac-sha1 doivent
    /// rester disponibles (voir .cargo/config.toml), en dernier choix.
    #[test]
    fn legacy_algorithms_are_compiled_in() {
        let s = Session::new().unwrap();
        let hostkeys = s.supported_algs(MethodType::HostKey).unwrap();
        assert!(hostkeys.contains(&"ssh-rsa"), "ssh-rsa absent de libssh2 : {hostkeys:?}");
        let macs = s.supported_algs(MethodType::MacCs).unwrap();
        assert!(macs.contains(&"hmac-sha1"), "hmac-sha1 absent de libssh2 : {macs:?}");
        let prefs = knownhosts::hostkey_preferences(&[]);
        assert!(prefs.ends_with("ssh-rsa"), "ssh-rsa en dernier : {prefs}");
    }

    #[test]
    fn stored_password_is_only_blamed_when_asked_again() {
        // Mot de passe puis code à usage unique : le mot de passe mémorisé
        // n'est pas mis en cause, même si le code échoue ensuite.
        let p = Typing;
        let mut k = kbd(&p);
        assert_eq!(ask(&mut k, "Password: ", false), ["mémorisé"]);
        assert_eq!(ask(&mut k, "Verification code: ", true), ["saisi"]);
        assert!(!k.cached_rejected);

        // Code seul : le mot de passe mémorisé ne sert pas, n'est pas en cause.
        let mut k = kbd(&p);
        ask(&mut k, "Verification code: ", true);
        assert!(!k.used_cached && !k.cached_rejected);

        // Mot de passe redemandé après l'envoi du mot de passe mémorisé : refusé.
        let mut k = kbd(&p);
        ask(&mut k, "Password: ", false);
        assert_eq!(ask(&mut k, "Password: ", false), ["saisi"]);
        assert!(k.cached_rejected);
        assert!(k.remember, "« Mémoriser » coché pour le nouveau mot de passe");
        assert_eq!(k.captured.as_deref(), Some("saisi"));
    }
}
