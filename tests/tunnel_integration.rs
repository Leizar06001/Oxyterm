//! Tunnels SSH de bout en bout contre un `sshd` jetable (127.0.0.1, port
//! libre). Le serveur sonde le client chaque seconde (ClientAliveInterval) :
//! un tunnel inactif doit lui répondre pour rester ouvert.
// sshd, pseudo-terminaux et /bin/sh : tests exécutés sous Linux.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::{AutoPrompter, Sshd, params, start_sshd_with};
use oxyterm::prompt::{PromptKind, PromptReply};
use oxyterm::session::SessionEvent;
use oxyterm::ssh::{self, AuthCache, ConnectParams};
use oxyterm::tunnel::{TunnelInfo, TunnelKind, TunnelManager, TunnelSpec, TunnelStatus};

/// Serveur d'écho : renvoie tout ce qu'il reçoit, puis ferme son sens
/// d'envoi quand le client a fini d'envoyer.
fn echo_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            thread::spawn(move || {
                let mut buf = [0u8; 65536];
                loop {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if s.write_all(&buf[..n]).is_err() {
                                return;
                            }
                        }
                    }
                }
                let _ = s.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn pattern(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// Envoie `len` octets, ferme le sens d'envoi, et vérifie que l'écho revient
/// à l'identique, suivi de la fin de flux.
fn echo_roundtrip(stream: TcpStream, seed: u64, len: usize) {
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let data = pattern(seed, len);
    let mut w = stream.try_clone().unwrap();
    let to_send = data.clone();
    let writer = thread::spawn(move || {
        w.write_all(&to_send).unwrap();
        w.shutdown(Shutdown::Write).unwrap();
    });
    let mut got = Vec::with_capacity(len);
    let mut r = stream;
    r.read_to_end(&mut got).expect("lecture de l'écho");
    writer.join().unwrap();
    assert_eq!(got.len(), len, "taille de l'écho (graine {seed})");
    assert!(got == data, "contenu de l'écho différent (graine {seed})");
}

fn connect_local(port: u16) -> TcpStream {
    TcpStream::connect(("127.0.0.1", port)).expect("connexion au tunnel")
}

/// Négociation SOCKS 5 (sans authentification) vers `host:port` par nom.
/// Renvoie le flux, ou le code d'erreur de la réponse.
fn socks5(proxy: u16, host: &str, port: u16) -> Result<TcpStream, u8> {
    let mut s = connect_local(proxy);
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(&[5, 1, 0]).unwrap();
    let mut r = [0u8; 2];
    s.read_exact(&mut r).unwrap();
    assert_eq!(r, [5, 0], "méthode SOCKS 5");
    let mut req = vec![5, 1, 0, 3, host.len() as u8];
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).unwrap();
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).unwrap();
    assert_eq!(rep[0], 5);
    if rep[1] == 0 { Ok(s) } else { Err(rep[1]) }
}

fn cpu_time() -> Duration {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let tv = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

/// Le gestionnaire de tunnels, avec son journal et les questions posées.
struct Harness {
    tm: TunnelManager,
    logs: Vec<String>,
    asked: Vec<String>,
}

impl Harness {
    fn new() -> Self {
        Self { tm: TunnelManager::new(Arc::new(|| {})), logs: Vec::new(), asked: Vec::new() }
    }

    /// Lit les événements ; répond « secret » aux phrases de passe.
    fn pump(&mut self) {
        for (id, ev) in self.tm.drain_events() {
            match ev {
                SessionEvent::Log(m)
                | SessionEvent::Status(m)
                | SessionEvent::OpDone(m)
                | SessionEvent::OpError(m) => self.logs.push(format!("[{id}] {m}")),
                SessionEvent::Prompt(req) => match &req.kind {
                    PromptKind::Secret { .. } => {
                        self.asked.push(format!("[{id}] secret"));
                        req.answer(PromptReply::Text(vec!["secret".into()]));
                    }
                    other => {
                        let what = format!("{other:?}");
                        req.answer(PromptReply::Cancel);
                        panic!("question inattendue : {what}");
                    }
                },
                _ => {}
            }
        }
    }

    fn wait(&mut self, id: u64, what: &str, pred: impl Fn(&TunnelInfo) -> bool) -> TunnelInfo {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.pump();
            let info = self.tm.info(id);
            if let Some(i) = &info
                && pred(i)
            {
                return i.clone();
            }
            assert!(
                Instant::now() < deadline,
                "{what} : état {info:?}\njournal :\n{}",
                self.logs.join("\n")
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_log(&mut self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.logs.iter().any(|l| l.contains(needle)) {
            assert!(Instant::now() < deadline, "« {needle} » absent du journal :\n{}", self.logs.join("\n"));
            thread::sleep(Duration::from_millis(20));
            self.pump();
        }
    }

    fn start(&mut self, spec: &TunnelSpec, p: &ConnectParams) -> TunnelInfo {
        self.tm.start(spec, p.clone());
        self.wait(spec.id, &format!("démarrage de « {} »", spec.name), |i| {
            i.status == TunnelStatus::Running || matches!(i.status, TunnelStatus::Failed(_))
        })
    }

    fn running(&mut self, spec: &TunnelSpec, p: &ConnectParams) -> u16 {
        let info = self.start(spec, p);
        assert_eq!(info.status, TunnelStatus::Running, "« {} » : {:?}\n{}", spec.name, info, self.logs.join("\n"));
        info.port.expect("port ouvert")
    }

    fn idle(&mut self, id: u64) -> TunnelInfo {
        self.wait(id, "retour à zéro connexion", |i| i.active == 0)
    }
}

fn spec(id: u64, name: &str, kind: TunnelKind, listen_port: u16, dest_port: u16) -> TunnelSpec {
    TunnelSpec {
        id,
        name: name.into(),
        kind,
        server_id: 1,
        listen_host: "127.0.0.1".into(),
        listen_port,
        dest_host: "localhost".into(),
        dest_port,
        autostart: false,
    }
}

fn setup(base: &Path) -> (Sshd, PathBuf) {
    let _ = fs::remove_dir_all(base);
    let server = start_sshd_with(&base.join("sshd"), "ClientAliveInterval 1\nClientAliveCountMax 2\n");
    let known_hosts = base.join("known_hosts");
    // Clé d'hôte acceptée une fois pour toutes.
    ssh::connect_session(&params(&server, "client_key", &known_hosts), &AuthCache::default(), &AutoPrompter::default())
        .expect("première connexion");
    (server, known_hosts)
}

#[test]
fn tunnels_against_local_sshd() {
    if !common::sshd_available() {
        return;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oxyterm-tunnels");
    let (server, known_hosts) = setup(&base);
    // Clé chiffrée : la phrase de passe passe par les événements du tunnel.
    let p = params(&server, "client_enc", &known_hosts);
    let echo = echo_server();
    let mut h = Harness::new();

    // --- 1. Tunnel local : 4 connexions simultanées, 4 Mo dans chaque sens.
    let local = spec(1, "local", TunnelKind::Local, 0, echo);
    let lport = h.running(&local, &p);
    assert_eq!(h.asked.len(), 1, "phrase de passe demandée une fois : {:?}", h.asked);
    const LEN: usize = 4 << 20;
    let clients: Vec<_> = (0..4).map(|i| thread::spawn(move || echo_roundtrip(connect_local(lport), i, LEN))).collect();
    for c in clients {
        c.join().expect("client du tunnel local");
    }
    let info = h.idle(local.id);
    assert_eq!(info.total, 4);
    assert!(info.sent >= 4 * LEN as u64 && info.received >= 4 * LEN as u64, "{info:?}");
    // Connexion fermée par le client sans rien envoyer.
    drop(connect_local(lport));
    h.idle(local.id);

    // --- 2. Proxy SOCKS : v5 par nom, v5 « tout d'un coup », v4a, refus.
    let dynamic = spec(2, "socks", TunnelKind::Dynamic, 0, 0);
    let sport = h.running(&dynamic, &p);
    assert_eq!(h.asked.len(), 1, "phrase de passe mémorisée pour le serveur : {:?}", h.asked);
    echo_roundtrip(socks5(sport, "localhost", echo).expect("SOCKS 5"), 10, 1 << 20);

    // Salut, requête et données envoyés avant toute réponse.
    let mut s = connect_local(sport);
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut burst = vec![5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1];
    burst.extend_from_slice(&echo.to_be_bytes());
    burst.extend_from_slice(b"bonjour");
    s.write_all(&burst).unwrap();
    s.shutdown(Shutdown::Write).unwrap();
    let mut got = Vec::new();
    s.read_to_end(&mut got).unwrap();
    assert_eq!(&got[..2], &[5, 0]);
    assert_eq!(got[2..4], [5, 0], "réponse SOCKS 5 : {got:?}");
    assert_eq!(&got[12..], b"bonjour");

    // SOCKS 4a : destination par nom.
    let mut s = connect_local(sport);
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut req = vec![4, 1];
    req.extend_from_slice(&echo.to_be_bytes());
    req.extend_from_slice(&[0, 0, 0, 1]);
    req.extend_from_slice(b"moi\0localhost\0");
    s.write_all(&req).unwrap();
    let mut rep = [0u8; 8];
    s.read_exact(&mut rep).unwrap();
    assert_eq!(rep[1], 0x5a, "SOCKS 4a accepté");
    echo_roundtrip(s, 11, 64 << 10);

    // Destination fermée : refus propre, puis fin de connexion.
    let closed = free_port();
    match socks5(sport, "127.0.0.1", closed) {
        Err(code) => assert_ne!(code, 0),
        Ok(_) => panic!("connexion vers un port fermé acceptée"),
    }
    let info = h.idle(dynamic.id);
    assert_eq!(info.total, 4);
    h.wait_log("n'a pas pu joindre");

    // --- 3. Tunnel distant : port ouvert sur le serveur → écho local.
    let remote = TunnelSpec { dest_host: "127.0.0.1".into(), ..spec(3, "distant", TunnelKind::Remote, 0, echo) };
    let rport = h.running(&remote, &p);
    let clients: Vec<_> =
        (0..3).map(|i| thread::spawn(move || echo_roundtrip(connect_local(rport), 20 + i, 2 << 20))).collect();
    for c in clients {
        c.join().expect("client du tunnel distant");
    }
    let info = h.idle(remote.id);
    assert_eq!(info.total, 3);

    // Destination locale fermée : la connexion distante est refermée.
    let dead = TunnelSpec { dest_host: "127.0.0.1".into(), ..spec(4, "distant-mort", TunnelKind::Remote, 0, closed) };
    let dport = h.running(&dead, &p);
    let mut s = connect_local(dport);
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut buf = [0u8; 16];
    assert_eq!(s.read(&mut buf).unwrap_or(0), 0, "fermée sans données");
    h.wait_log("connexion locale impossible");
    h.tm.stop(dead.id);

    // --- 4. Inactivité : le serveur sonde chaque seconde et coupe au bout de
    // deux sondes sans réponse ; les tunnels doivent tenir, sans tourner à vide.
    let cpu = cpu_time();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(4) {
        h.pump();
        thread::sleep(Duration::from_millis(100));
    }
    let used = cpu_time() - cpu;
    assert!(used < Duration::from_millis(400), "{used:?} de processeur pendant 4 s d'inactivité");
    for t in [&local, &dynamic, &remote] {
        let i = h.tm.info(t.id).unwrap();
        assert_eq!(i.status, TunnelStatus::Running, "« {} » après inactivité\n{}", t.name, h.logs.join("\n"));
    }
    echo_roundtrip(connect_local(lport), 30, 256 << 10);
    echo_roundtrip(socks5(sport, "localhost", echo).expect("SOCKS après inactivité"), 31, 256 << 10);
    echo_roundtrip(connect_local(rport), 32, 256 << 10);

    // --- 5. Arrêt : le port local est libéré, le port distant fermé.
    h.tm.stop(local.id);
    let t0 = Instant::now();
    while TcpListener::bind(("127.0.0.1", lport)).is_err() {
        assert!(t0.elapsed() < Duration::from_secs(3), "port {lport} toujours pris après l'arrêt");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(h.tm.info(local.id).is_none());
    h.tm.stop(remote.id);
    let t0 = Instant::now();
    while TcpStream::connect(("127.0.0.1", rport)).is_ok() {
        assert!(t0.elapsed() < Duration::from_secs(5), "port distant {rport} toujours ouvert");
        thread::sleep(Duration::from_millis(50));
    }

    // Port fixe, arrêt puis redémarrage immédiat : l'écoute est reprise.
    let fixed = spec(5, "fixe", TunnelKind::Local, free_port(), echo);
    let fport = h.running(&fixed, &p);
    assert_eq!(fport, fixed.listen_port);
    h.tm.stop(fixed.id);
    let fport2 = h.running(&fixed, &p);
    assert_eq!(fport2, fport);
    echo_roundtrip(connect_local(fport), 40, 64 << 10);
    h.tm.stop(fixed.id);

    // --- 6. Port déjà pris : échec clair, sans connexion SSH.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = spec(6, "occupé", TunnelKind::Local, taken.local_addr().unwrap().port(), echo);
    let info = h.start(&busy, &p);
    match info.status {
        TunnelStatus::Failed(e) => assert!(e.contains("écoute impossible"), "{e}"),
        other => panic!("port occupé accepté : {other:?}"),
    }
    assert!(!h.tm.is_started(busy.id));

    // --- 7. Plusieurs tunnels démarrés ensemble (démarrage automatique) sur
    // un serveur sans identifiants mémorisés : une seule question.
    let mut h2 = Harness::new();
    let batch: Vec<_> = (0..3).map(|i| spec(10 + i, "groupe", TunnelKind::Local, 0, echo)).collect();
    for t in &batch {
        h2.tm.start(t, p.clone());
    }
    for t in &batch {
        let port = h2.wait(t.id, "démarrage groupé", |i| i.status == TunnelStatus::Running).port.unwrap();
        echo_roundtrip(connect_local(port), 50 + t.id, 64 << 10);
    }
    assert_eq!(h2.asked.len(), 1, "une seule phrase de passe : {:?}", h2.asked);
    h2.tm.stop_all();

    // Arrêt pendant une question restée sans réponse : le port est libéré.
    let mut tm3 = TunnelManager::new(Arc::new(|| {}));
    let held = spec(20, "en-attente", TunnelKind::Local, free_port(), echo);
    tm3.start(&held, p.clone());
    let t0 = Instant::now();
    let pending = loop {
        assert!(t0.elapsed() < Duration::from_secs(10), "question attendue");
        if let Some((_, SessionEvent::Prompt(req))) = tm3.drain_events().into_iter().find(|(_, e)| matches!(e, SessionEvent::Prompt(_))) {
            break req;
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(TcpListener::bind(("127.0.0.1", held.listen_port)).is_err(), "port tenu pendant la question");
    tm3.stop(held.id);
    let t0 = Instant::now();
    while TcpListener::bind(("127.0.0.1", held.listen_port)).is_err() {
        assert!(t0.elapsed() < Duration::from_secs(2), "port toujours pris après l'arrêt pendant une question");
        thread::sleep(Duration::from_millis(20));
    }
    drop(pending);

    // --- 8. Serveur arrêté (connexions comprises) : les tunnels restants
    // passent en échec.
    server.kill_all();
    let info = h.wait(dynamic.id, "échec après l'arrêt du serveur", |i| matches!(i.status, TunnelStatus::Failed(_)));
    assert_eq!(info.active, 0);
    h.tm.stop_all();
    assert_eq!(h.tm.running_count(), 0);
}
