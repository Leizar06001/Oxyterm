//! Vérification des clés d'hôte au format OpenSSH `known_hosts`.
//!
//! Implémentée ici plutôt qu'avec `ssh2::KnownHosts` : ce dernier compare les
//! clés sans tenir compte de leur type, ce qui produit de fausses alertes
//! « clé changée » quand l'hôte est connu avec un autre algorithme. On gère
//! aussi les entrées hachées (`HashKnownHosts yes`, défaut sur Debian/Ubuntu),
//! les jokers, les négations et les marqueurs `@revoked` / `@cert-authority`.
//!
//! Le fichier de l'utilisateur n'est jamais réécrit : on ne fait qu'y ajouter
//! des lignes.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, Mac};
use sha1::Sha1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    Match,
    /// L'hôte est connu avec une clé du même type, mais différente.
    Mismatch { line: usize },
    /// L'hôte est inconnu pour ce type de clé (`other_types` : types déjà connus).
    NotFound { other_types: Vec<String> },
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Marker {
    None,
    CertAuthority,
    Revoked,
}

#[derive(Debug, Clone)]
enum Hosts {
    Hashed { salt: Vec<u8>, hash: Vec<u8> },
    Patterns(Vec<String>),
}

#[derive(Debug, Clone)]
struct Entry {
    line: usize,
    marker: Marker,
    hosts: Hosts,
    key_type: String,
    key: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct KnownHosts {
    entries: Vec<Entry>,
}

/// `hôte` pour le port 22, `[hôte]:port` sinon (convention OpenSSH).
pub fn host_spec(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

/// Type d'une clé publique au format « blob » SSH (`ssh-ed25519`, `ssh-rsa`…).
pub fn key_type_of(blob: &[u8]) -> Option<String> {
    let len = u32::from_be_bytes(blob.get(0..4)?.try_into().ok()?) as usize;
    let name = blob.get(4..4 + len)?;
    String::from_utf8(name.to_vec()).ok()
}

pub fn encode_b64(data: &[u8]) -> String {
    B64.encode(data)
}

/// Empreinte façon OpenSSH à partir d'un condensat SHA-256 : `SHA256:xxxx` (sans `=`).
pub fn fingerprint_from_sha256(digest: &[u8]) -> String {
    format!("SHA256:{}", B64.encode(digest).trim_end_matches('='))
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(key).expect("HMAC accepte toute taille de clé");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Correspondance de motif OpenSSH (`*` et `?`), insensible à la casse.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

impl KnownHosts {
    pub fn load(path: &Path) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut entries = Vec::new();
        for (idx, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split_whitespace();
            let mut first = fields.next().unwrap_or_default();
            let marker = match first {
                "@cert-authority" => Marker::CertAuthority,
                "@revoked" => Marker::Revoked,
                _ => Marker::None,
            };
            if marker != Marker::None {
                first = fields.next().unwrap_or_default();
            }
            let (Some(key_type), Some(key_b64)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Ok(key) = B64.decode(key_b64) else { continue };
            let hosts = if let Some(rest) = first.strip_prefix("|1|") {
                let Some((salt, hash)) = rest.split_once('|') else { continue };
                let (Ok(salt), Ok(hash)) = (B64.decode(salt), B64.decode(hash)) else {
                    continue;
                };
                Hosts::Hashed { salt, hash }
            } else {
                Hosts::Patterns(first.split(',').map(str::to_string).collect())
            };
            entries.push(Entry {
                line: idx + 1,
                marker,
                hosts,
                key_type: key_type.to_string(),
                key,
            });
        }
        Self { entries }
    }

    pub fn has_hashed_entries(&self) -> bool {
        self.entries.iter().any(|e| matches!(e.hosts, Hosts::Hashed { .. }))
    }

    fn matches(entry: &Entry, spec: &str) -> bool {
        match &entry.hosts {
            Hosts::Hashed { salt, hash } => hmac_sha1(salt, spec.as_bytes()) == *hash,
            Hosts::Patterns(patterns) => {
                let mut positive = false;
                for pat in patterns {
                    if let Some(neg) = pat.strip_prefix('!') {
                        if glob_match(neg, spec) {
                            return false;
                        }
                    } else if glob_match(pat, spec) {
                        positive = true;
                    }
                }
                positive
            }
        }
    }

    fn entries_for<'a>(&'a self, host: &str, port: u16) -> impl Iterator<Item = &'a Entry> + 'a {
        let spec = host_spec(host, port);
        self.entries.iter().filter(move |e| Self::matches(e, &spec))
    }

    /// Types de clés déjà connus pour cet hôte, dans l'ordre du fichier.
    pub fn known_types(&self, host: &str, port: u16) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in self.entries_for(host, port) {
            if e.marker == Marker::None && !out.contains(&e.key_type) {
                out.push(e.key_type.clone());
            }
        }
        out
    }

    pub fn check(&self, host: &str, port: u16, key: &[u8]) -> HostKeyStatus {
        let key_type = key_type_of(key).unwrap_or_default();
        let mut matched = false;
        let mut mismatch = None;
        let mut other_types = Vec::new();
        for e in self.entries_for(host, port) {
            match e.marker {
                Marker::Revoked if e.key == key => return HostKeyStatus::Revoked,
                Marker::Revoked | Marker::CertAuthority => {}
                Marker::None => {
                    if e.key == key {
                        matched = true;
                    } else if e.key_type == key_type {
                        mismatch.get_or_insert(e.line);
                    } else if !other_types.contains(&e.key_type) {
                        other_types.push(e.key_type.clone());
                    }
                }
            }
        }
        if matched {
            HostKeyStatus::Match
        } else if let Some(line) = mismatch {
            HostKeyStatus::Mismatch { line }
        } else {
            HostKeyStatus::NotFound { other_types }
        }
    }
}

/// Liste d'algorithmes de clé d'hôte pour libssh2, en privilégiant ceux déjà
/// connus pour l'hôte (comme le fait OpenSSH).
pub fn hostkey_preferences(known_types: &[String]) -> String {
    let defaults = [
        "ssh-ed25519",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
        "rsa-sha2-512",
        "rsa-sha2-256",
        "ssh-rsa",
    ];
    let mut prefs: Vec<&str> = Vec::new();
    for t in known_types {
        let algos: &[&str] = match t.as_str() {
            "ssh-rsa" => &["rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"],
            "ssh-ed25519" => &["ssh-ed25519"],
            "ecdsa-sha2-nistp256" => &["ecdsa-sha2-nistp256"],
            "ecdsa-sha2-nistp384" => &["ecdsa-sha2-nistp384"],
            "ecdsa-sha2-nistp521" => &["ecdsa-sha2-nistp521"],
            "ssh-dss" => &["ssh-dss"],
            _ => &[],
        };
        for a in algos {
            if !prefs.contains(a) {
                prefs.push(a);
            }
        }
    }
    for a in defaults {
        if !prefs.contains(&a) {
            prefs.push(a);
        }
    }
    prefs.join(",")
}

fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf)
}

/// Ajoute une ligne au fichier `known_hosts` (créé au besoin, avec son dossier
/// en 0700). L'entrée est hachée si `hashed` est vrai.
pub fn append_known_host(path: &Path, host: &str, port: u16, key: &[u8], hashed: bool) -> io::Result<()> {
    let key_type = key_type_of(key)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "clé d'hôte illisible"))?;
    let spec = host_spec(host, port);
    let host_field = if hashed {
        let salt = random_bytes(20)?;
        let hash = hmac_sha1(&salt, spec.as_bytes());
        format!("|1|{}|{}", B64.encode(&salt), B64.encode(&hash))
    } else {
        spec
    };
    if let Some(dir) = path.parent()
        && !dir.exists()
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    // Garantit qu'on commence sur une nouvelle ligne.
    let needs_newline = match fs::read(path) {
        Ok(bytes) => !bytes.is_empty() && !bytes.ends_with(b"\n"),
        Err(_) => false,
    };
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    let mut line = String::new();
    if needs_newline {
        line.push('\n');
    }
    line.push_str(&format!("{host_field} {key_type} {}\n", B64.encode(key)));
    f.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(kind: &str, payload: &[u8]) -> Vec<u8> {
        let mut v = (kind.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind.as_bytes());
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn plain_and_port_entries() {
        let ed = blob("ssh-ed25519", b"AAAA");
        let rsa = blob("ssh-rsa", b"BBBB");
        let text = format!(
            "# commentaire\nserver.lan,10.0.0.5 ssh-ed25519 {}\n[server.lan]:2222 ssh-rsa {}\n",
            encode_b64(&ed),
            encode_b64(&rsa)
        );
        let kh = KnownHosts::parse(&text);
        assert_eq!(kh.check("server.lan", 22, &ed), HostKeyStatus::Match);
        assert_eq!(kh.check("SERVER.lan", 22, &ed), HostKeyStatus::Match);
        assert_eq!(kh.check("10.0.0.5", 22, &ed), HostKeyStatus::Match);
        assert_eq!(kh.check("server.lan", 2222, &rsa), HostKeyStatus::Match);
        // Même type, clé différente : alerte.
        let other_ed = blob("ssh-ed25519", b"ZZZZ");
        assert_eq!(kh.check("server.lan", 22, &other_ed), HostKeyStatus::Mismatch { line: 2 });
        // Type différent : simplement inconnu (pas de fausse alerte).
        let ecdsa = blob("ecdsa-sha2-nistp256", b"CCCC");
        assert_eq!(
            kh.check("server.lan", 22, &ecdsa),
            HostKeyStatus::NotFound { other_types: vec!["ssh-ed25519".into()] }
        );
        assert_eq!(kh.known_types("server.lan", 22), vec!["ssh-ed25519".to_string()]);
        assert!(hostkey_preferences(&kh.known_types("server.lan", 2222)).starts_with("rsa-sha2-512,"));
    }

    #[test]
    fn hashed_wildcard_negation_revoked() {
        let ed = blob("ssh-ed25519", b"AAAA");
        let salt = b"0123456789abcdefghij";
        let hash = hmac_sha1(salt, b"[h.example]:2200");
        let text = format!(
            "|1|{}|{} ssh-ed25519 {}\n*.corp,!bad.corp ssh-ed25519 {k}\n@revoked * ssh-ed25519 {r}\n",
            encode_b64(salt),
            encode_b64(&hash),
            encode_b64(&ed),
            k = encode_b64(&ed),
            r = encode_b64(&blob("ssh-ed25519", b"EVIL")),
        );
        let kh = KnownHosts::parse(&text);
        assert!(kh.has_hashed_entries());
        assert_eq!(kh.check("h.example", 2200, &ed), HostKeyStatus::Match);
        assert_eq!(kh.check("h.example", 22, &ed), HostKeyStatus::NotFound { other_types: vec![] });
        assert_eq!(kh.check("a.corp", 22, &ed), HostKeyStatus::Match);
        assert!(matches!(kh.check("bad.corp", 22, &ed), HostKeyStatus::NotFound { .. }));
        assert_eq!(kh.check("x", 22, &blob("ssh-ed25519", b"EVIL")), HostKeyStatus::Revoked);
    }

    #[test]
    fn append_then_match() {
        let dir = std::env::temp_dir().join(format!("oxyterm-kh-{}", std::process::id()));
        let path = dir.join("sub").join("known_hosts");
        let ed = blob("ssh-ed25519", b"KEY1");
        append_known_host(&path, "Host.Test", 2222, &ed, true).unwrap();
        append_known_host(&path, "plain.test", 22, &ed, false).unwrap();
        let kh = KnownHosts::load(&path).unwrap();
        assert_eq!(kh.check("host.test", 2222, &ed), HostKeyStatus::Match);
        assert_eq!(kh.check("plain.test", 22, &ed), HostKeyStatus::Match);
        fs::remove_dir_all(&dir).ok();
    }
}
