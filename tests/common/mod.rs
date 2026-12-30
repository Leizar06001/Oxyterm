//! Outils partagés des tests d'intégration : un `sshd` jetable lancé sur
//! 127.0.0.1 (port libre) avec des clés générées pour l'occasion.
#![allow(dead_code)]

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use oxyterm::config::{AuthMethod, ServerProfile, local_username};
use oxyterm::prompt::{HostKeyDecision, PromptKind, PromptReply, Prompter};
use oxyterm::ssh::ConnectParams;

pub const SSHD: &str = "/usr/sbin/sshd";

/// `sshd` est-il installé ? Sans lui, le test est ignoré, sauf en
/// intégration continue (variable `CI`) où il doit échouer : un test ignoré
/// en silence passerait pour réussi.
pub fn sshd_available() -> bool {
    if Path::new(SSHD).exists() {
        return true;
    }
    assert!(std::env::var_os("CI").is_none(), "{SSHD} absent : installez openssh-server");
    eprintln!("{SSHD} absent : test ignoré");
    false
}

pub struct Sshd {
    child: Child,
    pub port: u16,
    pub dir: PathBuf,
}

impl Sshd {
    /// Arrête sshd et les processus de ses connexions en cours.
    pub fn kill_all(self) {
        let mut pids = vec![self.child.id() as i32];
        let mut i = 0;
        while i < pids.len() {
            pids.extend(children_of(pids[i]));
            i += 1;
        }
        for pid in pids.iter().rev() {
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
    }
}

impl Sshd {
    /// Fige (SIGSTOP) les processus des connexions en cours : le système
    /// garde les connexions TCP, mais le serveur ne répond plus à rien.
    pub fn freeze_sessions(&self) {
        let mut pids = children_of(self.child.id() as i32);
        let mut i = 0;
        while i < pids.len() {
            pids.extend(children_of(pids[i]));
            i += 1;
        }
        assert!(!pids.is_empty(), "aucune connexion à figer");
        for pid in pids {
            unsafe { libc::kill(pid, libc::SIGSTOP) };
        }
    }
}

fn children_of(parent: i32) -> Vec<i32> {
    let Ok(dir) = fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // pid (comm) state ppid ...
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse::<i32>().ok())
                == Some(parent)
        })
        .collect()
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn keygen(path: &Path, passphrase: &str) {
    let st = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", passphrase, "-C", "oxyterm-test", "-f"])
        .arg(path)
        .status()
        .expect("ssh-keygen");
    assert!(st.success());
}

pub fn start_sshd(dir: &Path) -> Sshd {
    start_sshd_with(dir, "")
}

/// Comme [`start_sshd`], avec des lignes de configuration en plus.
pub fn start_sshd_with(dir: &Path, extra: &str) -> Sshd {
    start_sshd_opts(dir, extra, true)
}

/// `sftp` faux : serveur sans sous-système SFTP (comme dropbear sur un routeur).
pub fn start_sshd_opts(dir: &Path, extra: &str, sftp: bool) -> Sshd {
    // Jamais le trousseau réel de l'utilisateur pendant les tests.
    oxyterm::secrets::use_memory_store();
    fs::create_dir_all(dir).unwrap();
    for f in ["host_key", "host_key.pub", "client_key", "client_key.pub", "client_enc", "client_enc.pub"] {
        let _ = fs::remove_file(dir.join(f));
    }
    keygen(&dir.join("host_key"), "");
    keygen(&dir.join("client_key"), "");
    keygen(&dir.join("client_enc"), "secret");
    let auth_keys = format!(
        "{}{}",
        fs::read_to_string(dir.join("client_key.pub")).unwrap(),
        fs::read_to_string(dir.join("client_enc.pub")).unwrap()
    );
    fs::write(dir.join("authorized_keys"), auth_keys).unwrap();

    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let config = format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/host_key\nPidFile {d}/sshd.pid\n\
         AuthorizedKeysFile {d}/authorized_keys\nUsePAM no\nStrictModes no\n\
         PasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\n\
         AllowUsers {user}\n{subsystem}LogLevel ERROR\n{extra}",
        subsystem = if sftp { "Subsystem sftp internal-sftp\n" } else { "" },
        d = dir.display(),
        user = local_username()
    );
    fs::write(dir.join("sshd_config"), config).unwrap();
    let child = Command::new(SSHD)
        .args(["-D", "-e", "-f"])
        .arg(dir.join("sshd_config"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("lancement de sshd");
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(10), "sshd ne démarre pas");
        std::thread::sleep(Duration::from_millis(50));
    }
    Sshd { child, port, dir: dir.to_path_buf() }
}

/// Répond automatiquement : accepte la clé d'hôte, fournit la phrase de passe.
#[derive(Default)]
pub struct AutoPrompter {
    pub asked: Mutex<Vec<String>>,
}

impl Prompter for AutoPrompter {
    fn ask(&self, kind: PromptKind) -> PromptReply {
        let tag = match &kind {
            PromptKind::HostKey(i) if i.changed.is_some() => format!("hostkey-changed:{}", i.key_type),
            PromptKind::HostKey(i) => format!("hostkey:{}", i.key_type),
            PromptKind::Secret { .. } => "secret".to_string(),
            PromptKind::KeyboardInteractive { .. } => "kbd".to_string(),
            PromptKind::Conflict(_) => "conflict".to_string(),
        };
        self.asked.lock().unwrap().push(tag);
        match kind {
            PromptKind::HostKey(_) => PromptReply::HostKey(HostKeyDecision::AcceptAndSave),
            PromptKind::Secret { .. } => PromptReply::Text(vec!["secret".into()]),
            _ => PromptReply::Cancel,
        }
    }
}

pub fn params(server: &Sshd, key: &str, known_hosts: &Path) -> ConnectParams {
    oxyterm::secrets::use_memory_store();
    let mut p = ServerProfile::new(1);
    p.host = "127.0.0.1".into();
    p.port = server.port;
    p.auth = AuthMethod::Key;
    p.key_path = Some(server.dir.join(key));
    ConnectParams {
        profile: p,
        known_hosts: known_hosts.to_path_buf(),
        connect_timeout: Duration::from_secs(10),
        op_timeout: Duration::from_secs(30),
        keepalive: 30,
    }
}
