//! Rebond SSH (ProxyJump) de bout en bout : un `sshd` jetable sert à la fois
//! de rebond et de cible (le rebond ouvre un canal direct-tcpip vers
//! lui-même). Ignoré si `/usr/sbin/sshd` est absent.
#![cfg(unix)]

mod common;

use std::fs;
use std::io::{Read, Write};

use common::{AutoPrompter, params, start_sshd};
use oxyterm::ssh::{self, AuthCache};

#[test]
fn connects_through_jump_host() {
    if !common::sshd_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxyterm-jump-{}", std::process::id()));
    let server = start_sshd(&dir);
    let known = dir.join("known_hosts");
    let mut target = params(&server, "client_key", &known);
    target.profile.jump_via = Some(Box::new(target.profile.clone()));
    let prompter = AutoPrompter::default();
    let cache = AuthCache::default();

    // Envoi puis relecture d'1 Mio : les données traversent le relais dans
    // les deux sens.
    let data: Vec<u8> = (0..1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let path = dir.join("par-le-rebond.bin");
    {
        let conn = ssh::connect(&target, &cache, &prompter).expect("connexion par le rebond");
        let mut f = conn.fs.create(&path, 0o644, data.len() as u64, None).expect("création distante");
        f.write_all(&data).unwrap();
        f.finish().unwrap();
        let mut back = Vec::new();
        conn.fs.open_read(&path, 0).unwrap().0.read_to_end(&mut back).unwrap();
        assert_eq!(back, data);
    }
    assert_eq!(fs::read(&path).unwrap(), data);

    // Seconde connexion avec le même cache (comme la connexion des transferts).
    let conn = ssh::connect(&target, &cache, &prompter).expect("seconde connexion par le rebond");
    assert!(conn.fs.stat(&path).unwrap().is_some());
    drop(conn);
    server.kill_all();
    let _ = fs::remove_dir_all(&dir);
}
