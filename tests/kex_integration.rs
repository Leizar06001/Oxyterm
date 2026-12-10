//! Échec de l'échange de clés expliqué : un `sshd` jetable n'accepte qu'un
//! algorithme que libssh2 ne connaît pas (sntrup761x25519) ; le message
//! d'erreur doit le nommer. Ignoré si `/usr/sbin/sshd` est absent.
#![cfg(unix)]

mod common;

use std::time::Duration;

use common::{AutoPrompter, params, start_sshd_with};
use oxyterm::ssh::{self, AuthCache};

#[test]
fn key_exchange_failure_names_the_algorithms() {
    if !common::sshd_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxyterm-kex-{}", std::process::id()));
    let server = start_sshd_with(&dir, "KexAlgorithms sntrup761x25519-sha512@openssh.com\n");
    let algos = ssh::server_algorithms("127.0.0.1", server.port, Duration::from_secs(5)).expect("KEXINIT du serveur");
    assert_eq!(algos.kex.first().map(String::as_str), Some("sntrup761x25519-sha512@openssh.com"), "{algos:?}");

    let p = params(&server, "client_key", &dir.join("known_hosts"));
    let err = match ssh::connect_session(&p, &AuthCache::default(), &AutoPrompter::default()) {
        Ok(_) => panic!("la négociation aurait dû échouer"),
        Err(e) => format!("{e:#}"),
    };
    eprintln!("message affiché :\n{err}");
    server.kill_all();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(err.contains("échange de clés") && err.contains("sntrup761x25519-sha512@openssh.com"), "{err}");
}
