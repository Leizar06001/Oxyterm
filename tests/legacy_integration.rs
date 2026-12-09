//! Vieux serveur (comme dropbear 2019 sur un routeur) : clé d'hôte `ssh-rsa`
//! seule (SHA-1), contrôle `hmac-sha1`, clé RSA de l'utilisateur signée en
//! SHA-1. Le `sshd` jetable est restreint à ces seuls algorithmes.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::process::Command;

use common::{AutoPrompter, params, start_sshd_with};
use oxyterm::ssh::{self, AuthCache};
use ssh2::MethodType;

#[test]
fn ssh_rsa_only_server() {
    if !common::sshd_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxyterm-legacy-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for key in ["host_rsa", "client_rsa"] {
        let ok = Command::new("ssh-keygen")
            .args(["-q", "-t", "rsa", "-b", "2048", "-N", "", "-C", "test", "-f"])
            .arg(dir.join(key))
            .status()
            .unwrap()
            .success();
        assert!(ok, "ssh-keygen {key}");
    }
    let server = start_sshd_with(
        &dir,
        &format!(
            "HostKey {}\nHostKeyAlgorithms ssh-rsa\nPubkeyAcceptedAlgorithms ssh-rsa\nMACs hmac-sha1\n",
            dir.join("host_rsa").display()
        ),
    );
    // La clé RSA de l'utilisateur rejoint les clés autorisées.
    let pubkey = fs::read_to_string(dir.join("client_rsa.pub")).unwrap();
    let mut auth = fs::read_to_string(dir.join("authorized_keys")).unwrap();
    auth.push_str(&pubkey);
    fs::write(dir.join("authorized_keys"), auth).unwrap();

    let known_hosts = dir.join("known_hosts");
    let sess = ssh::connect_session(&params(&server, "client_rsa", &known_hosts), &AuthCache::default(), &AutoPrompter::default())
        .expect("connexion à un serveur ssh-rsa seulement");
    assert_eq!(sess.methods(MethodType::HostKey), Some("ssh-rsa"));
    assert_eq!(sess.methods(MethodType::MacSc), Some("hmac-sha1"));
    assert!(sess.authenticated());
    // La clé d'hôte enregistrée est reconnue à la connexion suivante.
    ssh::connect_session(&params(&server, "client_rsa", &known_hosts), &AuthCache::default(), &AutoPrompter::default())
        .expect("seconde connexion");

    server.kill_all();
    let _ = fs::remove_dir_all(&dir);
}
