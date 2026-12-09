//! Surveillance d'un serveur par une connexion à part : relevés lus dans
//! `/proc` d'un `sshd` jetable, et jamais de question (une clé chiffrée sans
//! phrase de passe en mémoire rend la surveillance indisponible).
#![cfg(target_os = "linux")]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{AutoPrompter, params, start_sshd_with};
use oxyterm::monitor::{Monitor, MonitorEvent};
use oxyterm::ssh::{self, AuthCache};

fn next_event(m: &Monitor, timeout: Duration) -> MonitorEvent {
    m.events.recv_timeout(timeout).expect("relevé attendu")
}

#[test]
fn stats_are_read_without_any_question() {
    if !common::sshd_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxyterm-monitor-{}", std::process::id()));
    let server = start_sshd_with(&dir, "ForceCommand /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n");
    let known_hosts = dir.join("known_hosts");
    // Clé d'hôte enregistrée par une première connexion (comme le terminal).
    ssh::connect_session(&params(&server, "client_key", &known_hosts), &AuthCache::default(), &AutoPrompter::default())
        .unwrap();

    let m = Monitor::spawn(params(&server, "client_key", &known_hosts), Arc::new(AuthCache::default()), Arc::new(|| {}));
    let MonitorEvent::Stats(first) = next_event(&m, Duration::from_secs(15)) else { panic!("surveillance indisponible") };
    assert!(first.mem_total > 0 && first.mem_available <= first.mem_total);
    assert!(first.disk_total > 0 && first.cores > 0);
    assert!(first.uptime > Duration::ZERO);
    assert_eq!(first.cpu, None);
    let t0 = Instant::now();
    let MonitorEvent::Stats(second) = next_event(&m, Duration::from_secs(15)) else { panic!("surveillance interrompue") };
    assert!(t0.elapsed() >= Duration::from_secs(2), "un relevé toutes les quelques secondes");
    assert!(second.cpu.is_some_and(|c| (0.0..=100.0).contains(&c)));
    drop(m);

    // Clé chiffrée, phrase de passe inconnue : pas de question, indisponible.
    let m = Monitor::spawn(params(&server, "client_enc", &known_hosts), Arc::new(AuthCache::default()), Arc::new(|| {}));
    assert!(matches!(next_event(&m, Duration::from_secs(15)), MonitorEvent::Unavailable(_)));

    server.kill_all();
    let _ = std::fs::remove_dir_all(&dir);
}
