//! Terminaux de bout en bout : shell sur un `sshd` jetable et shell local.
//! Le shell est toujours un `/bin/sh` sans historique (ForceCommand côté
//! serveur) : ni le shell de l'utilisateur ni ses fichiers ne sont utilisés.
// sshd, pseudo-terminaux et /bin/sh : tests exécutés sous Linux.
#![cfg(target_os = "linux")]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::{AutoPrompter, params, start_sshd_with};
use oxyterm::shell::{self, LocalShell, ShellEvent, ShellHandle};
use oxyterm::ssh::{self, AuthCache};

/// Lit la sortie jusqu'à voir `needle`. Renvoie la fin de ce qui a été lu
/// et le nombre total de « x » reçus.
fn read_until(h: &ShellHandle, needle: &str) -> (String, usize) {
    let mut tail = String::new();
    let mut xs = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    while !tail.contains(needle) {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "« {needle} » attendu, reçu en dernier :\n{tail}");
        match h.events.recv_timeout(left) {
            Ok(ShellEvent::Data(d)) => {
                xs += d.iter().filter(|&&b| b == b'x').count();
                tail.push_str(&String::from_utf8_lossy(&d));
                if tail.len() > 4096 {
                    let mut cut = tail.len() - 2048;
                    while !tail.is_char_boundary(cut) {
                        cut += 1;
                    }
                    tail.drain(..cut);
                }
                h.resume();
            }
            Ok(ShellEvent::Closed(e)) => panic!("session fermée ({e:?}) avant « {needle} » :\n{tail}"),
            Ok(ShellEvent::Prompt(_)) => panic!("question inattendue"),
            Ok(_) => {}
            Err(_) => panic!("« {needle} » attendu, reçu en dernier :\n{tail}"),
        }
    }
    (tail, xs)
}

/// Attend la fin de session ; renvoie (erreur, sortie).
fn wait_closed(h: &ShellHandle) -> (Option<String>, String) {
    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match h.events.recv_timeout(left).expect("fin de session attendue") {
            ShellEvent::Data(d) => out.push_str(&String::from_utf8_lossy(&d)),
            ShellEvent::Closed(e) => return (e, out),
            _ => {}
        }
    }
}

fn wait_started(h: &ShellHandle) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match h.events.recv_timeout(left).expect("démarrage attendu") {
            ShellEvent::Started => return,
            ShellEvent::Closed(e) => panic!("échec : {e:?}"),
            ShellEvent::Prompt(_) => panic!("question inattendue"),
            _ => {}
        }
    }
}

/// Commandes communes aux deux terminaux.
fn exercise(h: &ShellHandle) {
    read_until(h, "$ ");
    h.write(b"echo $((6*7))\r");
    read_until(h, "42");
    h.write(b"stty size\r");
    read_until(h, "24 80");
    h.resize(100, 30);
    h.write(b"stty size\r");
    read_until(h, "30 100");

    // Beaucoup de sortie sans lire : le thread doit attendre, sans rien perdre.
    h.write(b"head -c 20000000 /dev/zero | tr '\\000' x; echo; echo F''IN\r");
    thread::sleep(Duration::from_secs(1));
    let t = Instant::now();
    let (_, xs) = read_until(h, "FIN");
    assert!(xs > 20_000_000, "{xs} « x » reçus");
    eprintln!("20 Mo reçus en {:?}", t.elapsed());
}

#[test]
fn ssh_shell() {
    if !common::sshd_available() {
        return;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oxyterm-shell");
    let _ = std::fs::remove_dir_all(&base);
    let server = start_sshd_with(
        &base.join("sshd"),
        "ForceCommand env HISTFILE=/dev/null ENV= PS1='$ ' /bin/sh -i\n\
         PermitUserRC no\nPrintMotd no\nPrintLastLog no\n",
    );
    let known_hosts = base.join("known_hosts");
    ssh::connect_session(&params(&server, "client_key", &known_hosts), &AuthCache::default(), &AutoPrompter::default())
        .expect("clé d'hôte acceptée");

    let p = params(&server, "client_key", &known_hosts);
    let h = shell::spawn_ssh(p.clone(), Arc::new(AuthCache::default()), 80, 24, Arc::new(|| {}));
    wait_started(&h);
    exercise(&h);
    h.write(b"exit 3\r");
    let (err, out) = wait_closed(&h);
    assert_eq!(err, None);
    assert!(out.contains("session terminée (code 3)"), "{out}");

    // Connexion coupée : fin de session avec une erreur.
    let h = shell::spawn_ssh(p, Arc::new(AuthCache::default()), 80, 24, Arc::new(|| {}));
    wait_started(&h);
    read_until(&h, "$ ");
    server.kill_all();
    let (err, out) = wait_closed(&h);
    assert!(err.as_ref().is_some_and(|e| e.contains("connexion perdue")), "{err:?} / {out:?}");
}

/// Messages de maintien : un terminal inactif reste ouvert ; un serveur qui
/// ne répond plus est signalé (connexion perdue) au bout de quelques messages.
#[test]
fn ssh_shell_keepalive() {
    if !common::sshd_available() {
        return;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oxyterm-keepalive");
    let _ = std::fs::remove_dir_all(&base);
    let server = start_sshd_with(
        &base.join("sshd"),
        "ForceCommand env HISTFILE=/dev/null ENV= PS1='$ ' /bin/sh -i\n\
         PermitUserRC no\nPrintMotd no\nPrintLastLog no\n",
    );
    let known_hosts = base.join("known_hosts");
    ssh::connect_session(&params(&server, "client_key", &known_hosts), &AuthCache::default(), &AutoPrompter::default())
        .expect("clé d'hôte acceptée");
    let mut p = params(&server, "client_key", &known_hosts);
    p.keepalive = 2;

    // Inactif pendant cinq intervalles : les réponses du serveur sont vues,
    // la session reste ouverte.
    let h = shell::spawn_ssh(p, Arc::new(AuthCache::default()), 80, 24, Arc::new(|| {}));
    wait_started(&h);
    read_until(&h, "$ ");
    let idle = Instant::now();
    while idle.elapsed() < Duration::from_secs(10) {
        match h.events.recv_timeout(Duration::from_millis(200)) {
            Ok(ShellEvent::Closed(e)) => panic!("session fermée pendant l'inactivité : {e:?}"),
            Ok(ShellEvent::Data(_)) => h.resume(),
            _ => {}
        }
    }
    h.write(b"echo $((6*7))\r");
    read_until(&h, "42");

    // Serveur figé : plus de réponse, connexion déclarée perdue.
    server.freeze_sessions();
    let frozen = Instant::now();
    let (err, out) = wait_closed(&h);
    assert!(err.as_ref().is_some_and(|e| e.contains("ne répond plus")), "{err:?} / {out:?}");
    assert!(frozen.elapsed() < Duration::from_secs(12), "détectée en {:?}", frozen.elapsed());
    eprintln!("serveur figé détecté en {:?} : {err:?}", frozen.elapsed());
    server.kill_all();
}

#[test]
fn local_shell() {
    let sh = LocalShell {
        program: "/bin/sh".into(),
        args: vec!["-i".into()],
        env: vec![("PS1".into(), "$ ".into()), ("HISTFILE".into(), "/dev/null".into()), ("ENV".into(), String::new())],
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let h = shell::spawn_local(Some(sh.clone()), dir.clone(), 80, 24, Arc::new(|| {}));
    wait_started(&h);
    exercise(&h);
    h.write(b"pwd\r");
    read_until(&h, dir.to_str().unwrap());
    h.write(b"exit\r");
    let (err, out) = wait_closed(&h);
    assert_eq!(err, None);
    assert!(out.contains("processus terminé"), "{out}");

    // Fermeture de l'onglet pendant que le shell tourne : rien ne bloque.
    let h = shell::spawn_local(Some(sh), dir, 80, 24, Arc::new(|| {}));
    wait_started(&h);
    read_until(&h, "$ ");
    let t = Instant::now();
    drop(h);
    assert!(t.elapsed() < Duration::from_millis(200));
}
