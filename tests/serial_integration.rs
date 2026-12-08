//! Liaison série de bout en bout sur un pseudo-terminal : le côté « maître »
//! joue l'appareil, Oxyterm ouvre le côté esclave comme un port série.
// sshd, pseudo-terminaux et /bin/sh : tests exécutés sous Linux.
#![cfg(target_os = "linux")]

use std::ffi::CStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use oxyterm::serial::{self, SerialCmd, SerialEvent, SerialSettings};

/// Paire de pseudo-terminaux : (maître, chemin de l'esclave).
fn pty() -> (File, String) {
    unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        assert!(fd >= 0, "posix_openpt");
        assert_eq!(libc::grantpt(fd), 0);
        assert_eq!(libc::unlockpt(fd), 0);
        let mut buf = [0 as libc::c_char; 128];
        assert_eq!(libc::ptsname_r(fd, buf.as_mut_ptr(), buf.len()), 0);
        let path = CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned();
        (File::from_raw_fd(fd), path)
    }
}

fn next(rx: &Receiver<SerialEvent>) -> SerialEvent {
    rx.recv_timeout(Duration::from_secs(5)).expect("événement série attendu")
}

/// Rassemble les données reçues jusqu'à en avoir `len` octets.
fn receive(rx: &Receiver<SerialEvent>, len: usize) -> Vec<u8> {
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while got.len() < len {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left).expect("données attendues") {
            SerialEvent::Data(d) => got.extend(d),
            SerialEvent::Warning(_) => {}
            SerialEvent::Opened => panic!("ouverture en double"),
            SerialEvent::Closed(e) => panic!("fermé : {e:?}"),
        }
    }
    got
}

fn read_master(master: &mut File, len: usize) -> Vec<u8> {
    let mut got = vec![0u8; len];
    let mut n = 0;
    while n < len {
        n += master.read(&mut got[n..]).expect("lecture côté appareil");
    }
    got
}

#[test]
fn serial_port_on_pty() {
    let (mut master, slave) = pty();
    let settings = SerialSettings { port: slave.clone(), baud: 115_200, ..SerialSettings::default() };
    let h = serial::open(settings, Arc::new(|| {}));
    assert!(matches!(next(&h.events), SerialEvent::Opened));

    // Appareil → Oxyterm, octets bruts (pas de traduction de fins de ligne).
    let msg: Vec<u8> = b"U-Boot 2024.01\r\n=> \x1b[6n".iter().copied().chain(0u8..=255).collect();
    master.write_all(&msg).unwrap();
    assert_eq!(receive(&h.events, msg.len()), msg);

    // Oxyterm → appareil.
    assert!(h.send(SerialCmd::Write(b"printenv\r".to_vec())));
    assert_eq!(read_master(&mut master, 9), b"printenv\r");
    let big: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    assert!(h.send(SerialCmd::Write(big.clone())));
    assert_eq!(read_master(&mut master, big.len()), big);

    // Lignes de contrôle et break : un pseudo-terminal ne les gère pas, la
    // liaison doit rester ouverte (avertissement seulement).
    h.send(SerialCmd::SetDtr(false));
    h.send(SerialCmd::SetRts(true));
    h.send(SerialCmd::Break);
    master.write_all(b"ok").unwrap();
    assert_eq!(receive(&h.events, 2), b"ok");

    // Changement de vitesse port ouvert : la liaison continue.
    h.send(SerialCmd::Configure(SerialSettings { port: slave.clone(), baud: 9600, ..SerialSettings::default() }));
    h.send(SerialCmd::Write(b"9600".to_vec()));
    assert_eq!(read_master(&mut master, 4), b"9600");

    // Appareil débranché : la liaison se termine avec une erreur.
    drop(master);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "fermeture non détectée");
        match next(&h.events) {
            SerialEvent::Closed(Some(e)) => {
                assert!(e.contains("débranché"), "{e}");
                break;
            }
            SerialEvent::Closed(None) => panic!("fermeture sans erreur"),
            _ => {}
        }
    }

    // Fermeture demandée : sans erreur.
    let (_master2, slave2) = pty();
    let h2 = serial::open(SerialSettings { port: slave2, ..SerialSettings::default() }, Arc::new(|| {}));
    assert!(matches!(next(&h2.events), SerialEvent::Opened));
    h2.send(SerialCmd::Close);
    assert!(matches!(next(&h2.events), SerialEvent::Closed(None)));

    // Port inexistant.
    let h3 = serial::open(SerialSettings { port: "/dev/ttyOXYTERM-absent".into(), ..SerialSettings::default() }, Arc::new(|| {}));
    match next(&h3.events) {
        SerialEvent::Closed(Some(e)) => assert!(e.contains("introuvable"), "{e}"),
        _ => panic!("ouverture d'un port absent"),
    }

    // La liste des ports ne contient pas de ttyS fantômes.
    for p in serial::list_ports() {
        assert!(!p.label.is_empty());
        if let Some(name) = p.path.strip_prefix("/dev/ttyS") {
            let ty = std::fs::read_to_string(format!("/sys/class/tty/ttyS{name}/type")).unwrap_or_default();
            assert_ne!(ty.trim(), "0", "{} listé", p.path);
        }
    }
}
