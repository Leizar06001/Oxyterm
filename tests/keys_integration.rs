//! Clé SSH créée par Oxyterm, installée sur un `sshd` jetable puis utilisée
//! seule pour se connecter. Le fichier `authorized_keys` visé est celui du
//! dossier temporaire du test (jamais `~/.ssh`).
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::process::Command;

use common::{AutoPrompter, params, start_sshd_with};
use oxyterm::keys;
use oxyterm::ssh::{self, AuthCache};

#[test]
fn created_key_is_installed_then_used_alone() {
    if !common::sshd_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxyterm-keys-it-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let server = start_sshd_with(&dir, "");
    let known_hosts = dir.join("known_hosts");
    let authorized = dir.join("authorized_keys");

    // Clé chiffrée, lisible par OpenSSH.
    let key = keys::generate(&dir.join("mes-cles"), "id_oxyterm", "test@oxyterm", Some("phrase")).unwrap();
    let out = Command::new("ssh-keygen").arg("-y").arg("-P").arg("phrase").arg("-f").arg(&key.private).output().unwrap();
    assert!(out.status.success(), "ssh-keygen : {}", String::from_utf8_lossy(&out.stderr));
    assert!(key.public_line.starts_with(String::from_utf8_lossy(&out.stdout).trim()));

    // Avant : la nouvelle clé seule est refusée.
    let mut alone = params(&server, "client_key", &known_hosts);
    alone.profile.key_path = Some(key.private.clone());
    let prompter = AutoPrompter::default();
    let cache = AuthCache::default();
    ssh::connect_session(&params(&server, "client_key", &known_hosts), &cache, &prompter).expect("clé d'hôte acceptée");
    assert!(ssh::connect_session(&alone, &AuthCache::default(), &prompter).is_err(), "clé pas encore installée");

    // Installation (connexion par la clé habituelle), puis vérification.
    let before = fs::read_to_string(&authorized).unwrap();
    let res = keys::install_and_verify(
        &params(&server, "client_key", &known_hosts),
        &cache,
        &prompter,
        &key.private,
        Some("phrase"),
        Some(&authorized),
    )
    .unwrap();
    assert!(res.added);
    assert_eq!(res.verified, Ok(()));
    let after = fs::read_to_string(&authorized).unwrap();
    assert!(after.starts_with(&before), "les clés déjà présentes sont gardées");
    assert_eq!(after.lines().count(), before.lines().count() + 1);
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&authorized).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Une seconde fois : rien n'est ajouté.
    let again = keys::install_and_verify(
        &params(&server, "client_key", &known_hosts),
        &AuthCache::default(),
        &prompter,
        &key.private,
        Some("phrase"),
        Some(&authorized),
    )
    .unwrap();
    assert!(!again.added);
    assert_eq!(fs::read_to_string(&authorized).unwrap(), after);

    // Fichier sans saut de ligne final : la clé va sur une nouvelle ligne.
    fs::write(&authorized, before.trim_end()).unwrap();
    let conn = ssh::connect(&params(&server, "client_key", &known_hosts), &AuthCache::default(), &prompter).unwrap();
    assert!(keys::install(&conn.sftp, &authorized, &key.public_line).unwrap());
    let fixed = fs::read_to_string(&authorized).unwrap();
    assert_eq!(fixed, format!("{}\n{}\n", before.trim_end(), key.public_line));

    server.kill_all();
    let _ = fs::remove_dir_all(&dir);
}
