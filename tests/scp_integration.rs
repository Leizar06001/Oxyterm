//! Mode SCP contre un `sshd` jetable **sans SFTP** (comme dropbear sur un
//! routeur) : liste, création, renommage, droits, suppression, envoi et
//! téléchargement d'une arborescence (noms avec espaces, apostrophe, tiret
//! initial), remplacement, transferts parallèles et annulation.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{AutoPrompter, params, start_sshd_opts};
use oxyterm::config::{ConflictPolicy, FileProtocol};
use oxyterm::prompt::{PromptReply, Prompter};
use oxyterm::session::SessionEvent;
use oxyterm::ssh::{self, AuthCache};
use oxyterm::transfer::{JobState, TransferEnd, TransferItem, TransferManager};

fn wait(tm: &TransferManager, cancel_after: Option<u64>) {
    let auto = AutoPrompter::default();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "transferts trop longs");
        while let Ok(ev) = tm.events.try_recv() {
            if let SessionEvent::Prompt(req) = ev {
                let r = auto.ask(req.kind.clone());
                req.answer(if matches!(r, PromptReply::Cancel) { PromptReply::Cancel } else { r });
            }
        }
        if let Some(limit) = cancel_after {
            let j = tm.jobs().last().unwrap();
            if j.progress().done_bytes >= limit {
                j.cancel();
            }
        }
        if tm.active_count() == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn same_tree(a: &Path, b: &Path) {
    let mut na: Vec<_> = fs::read_dir(a).unwrap().map(|e| e.unwrap().file_name()).collect();
    let mut nb: Vec<_> = fs::read_dir(b).unwrap().map(|e| e.unwrap().file_name()).collect();
    na.sort();
    nb.sort();
    assert_eq!(na, nb, "{} / {}", a.display(), b.display());
    for n in na {
        let (pa, pb) = (a.join(&n), b.join(&n));
        if pa.is_dir() {
            same_tree(&pa, &pb);
        } else {
            assert!(fs::read(&pa).unwrap() == fs::read(&pb).unwrap(), "contenu différent : {}", pa.display());
        }
    }
}

#[test]
fn scp_mode_without_sftp() {
    if !common::sshd_available() {
        return;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oxyterm-scp");
    let _ = fs::remove_dir_all(&base);
    let server = start_sshd_opts(&base.join("sshd"), "ForceCommand /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n", false);
    let known_hosts = base.join("known_hosts");
    let auth = Arc::new(AuthCache::default());
    let prompter = AutoPrompter::default();
    ssh::connect_session(&params(&server, "client_key", &known_hosts), &auth, &prompter).unwrap();

    // En SFTP seulement, ce serveur est refusé, avec le conseil de passer en
    // auto ou en SCP.
    let mut p = params(&server, "client_key", &known_hosts);
    p.profile.files = FileProtocol::Sftp;
    let err = ssh::connect(&p, &auth, &prompter).err().expect("pas de SFTP");
    assert!(format!("{err:#}").contains("SCP"), "{err:#}");

    // En auto (le défaut), la connexion passe en SCP sur la même session.
    let p = params(&server, "client_key", &known_hosts);
    assert_eq!(p.profile.files, FileProtocol::Auto);
    let auto = ssh::connect(&p, &auth, &prompter).expect("connexion auto");
    assert!(auto.fs.is_scp());
    assert!(auto.home.is_absolute());
    assert!(auto.fs.list(&auto.home).is_ok());
    drop(auto);

    let mut p = params(&server, "client_key", &known_hosts);
    p.profile.files = FileProtocol::Scp;
    let conn = ssh::connect(&p, &auth, &prompter).expect("connexion SCP");
    assert!(conn.fs.is_scp());
    assert!(conn.home.is_absolute());

    // Opérations de navigation.
    let root = base.join("remote");
    fs::create_dir_all(&root).unwrap();
    conn.fs.mkdir(&root.join("nouveau dossier"), 0o750).unwrap();
    fs::write(root.join("l'été.txt"), "abc").unwrap();
    fs::write(root.join("-tiret"), "x").unwrap();
    let mut names: Vec<(String, bool, u64)> =
        conn.fs.list(&root).unwrap().into_iter().map(|e| (e.name, e.is_dir, e.size)).collect();
    names.sort();
    assert_eq!(
        names,
        [("-tiret".to_string(), false, 1), ("l'été.txt".into(), false, 3), ("nouveau dossier".into(), true, 0)]
    );
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(root.join("nouveau dossier")).unwrap().permissions().mode() & 0o777, 0o750);
        conn.fs.chmod(&root.join("-tiret"), 0o600).unwrap();
        assert_eq!(fs::metadata(root.join("-tiret")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    conn.fs.rename(&root.join("l'été.txt"), &root.join("renommé.txt")).unwrap();
    assert!(root.join("renommé.txt").exists());
    assert!(conn.fs.rename(&root.join("renommé.txt"), &root.join("-tiret")).is_err(), "pas d'écrasement");
    let st = conn.fs.stat(&root.join("renommé.txt")).unwrap().unwrap();
    assert_eq!((st.size, st.is_dir), (3, false));
    assert!(conn.fs.stat(&root.join("absent")).unwrap().is_none());
    assert_eq!(conn.fs.remove_all(&root.join("nouveau dossier")).unwrap(), 1);
    assert!(!root.join("nouveau dossier").exists());

    // Envoi d'une arborescence sur plusieurs connexions, puis téléchargement.
    let src = base.join("src");
    fs::create_dir_all(src.join("sous dossier/profond")).unwrap();
    for (i, name) in ["a b.txt", "l'apostrophe.txt", "-tiret.txt", "vide.txt"].iter().enumerate() {
        fs::write(src.join(name), "contenu ".repeat(i * 3)).unwrap();
    }
    let big: Vec<u8> = (0..1_500_000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
    fs::write(src.join("sous dossier/gros.bin"), &big).unwrap();
    fs::write(src.join("sous dossier/profond/x"), "x").unwrap();
    let (local, remote) = (TransferEnd::local(), TransferEnd::remote(p.clone(), auth.clone()));
    let mut tm = TransferManager::new(Arc::new(|| {}), ConflictPolicy::Overwrite);
    tm.set_lanes(3);
    tm.enqueue(local.clone(), remote.clone(), vec![TransferItem { src: src.clone() }], root.clone());
    wait(&tm, None);
    let pr = tm.jobs()[0].progress();
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert!(pr.lanes > 1, "plusieurs connexions SCP");
    assert_eq!(pr.done_bytes, pr.total_bytes);
    same_tree(&src, &root.join("src"));

    let back = base.join("back");
    fs::create_dir_all(&back).unwrap();
    tm.enqueue(remote.clone(), local.clone(), vec![TransferItem { src: root.join("src") }], back.clone());
    wait(&tm, None);
    assert_eq!(tm.jobs()[1].progress().state, JobState::Done, "{:?}", tm.jobs()[1].progress().errors);
    same_tree(&src, &back.join("src"));

    // Remplacement : nouveau contenu, aucun fichier temporaire laissé.
    fs::write(src.join("a b.txt"), "nouvelle version").unwrap();
    tm.enqueue(local.clone(), remote.clone(), vec![TransferItem { src: src.join("a b.txt") }], root.join("src"));
    wait(&tm, None);
    assert_eq!(tm.jobs()[2].progress().state, JobState::Done, "{:?}", tm.jobs()[2].progress().errors);
    assert_eq!(fs::read_to_string(root.join("src/a b.txt")).unwrap(), "nouvelle version");
    let leftovers: Vec<_> = fs::read_dir(root.join("src")).unwrap().filter_map(|e| e.ok()).filter(|e| {
        e.file_name().to_string_lossy().contains("oxyterm-part")
    }).collect();
    assert!(leftovers.is_empty());

    // Annulation : aucun fichier incomplet à l'arrivée.
    let many = base.join("many");
    fs::create_dir_all(&many).unwrap();
    for i in 0..20 {
        fs::write(many.join(format!("m{i:02}.bin")), &big).unwrap();
    }
    let dest = base.join("cancel-dest");
    fs::create_dir_all(&dest).unwrap();
    tm.enqueue(local.clone(), remote.clone(), vec![TransferItem { src: many.clone() }], dest.clone());
    wait(&tm, Some(4_000_000));
    assert_eq!(tm.jobs()[3].progress().state, JobState::Cancelled);
    // Laisse au serveur le temps de fermer les canaux interrompus.
    std::thread::sleep(Duration::from_millis(300));
    for e in fs::read_dir(dest.join("many")).unwrap() {
        let e = e.unwrap();
        assert_eq!(fs::read(e.path()).unwrap(), big, "fichier incomplet laissé : {:?}", e.file_name());
    }

    // Clé SSH installée par des commandes du shell (pas de SFTP), puis utilisée seule.
    let authorized = base.join("sshd/authorized_keys");
    let before = fs::read_to_string(&authorized).unwrap();
    fs::write(&authorized, before.trim_end()).unwrap(); // sans saut de ligne final
    let key = oxyterm::keys::generate(&base.join("cles"), "id_scp", "scp@test", None).unwrap();
    assert!(oxyterm::keys::install(&conn.fs, &authorized, &key.public_line).unwrap());
    assert!(!oxyterm::keys::install(&conn.fs, &authorized, &key.public_line).unwrap(), "déjà présente");
    assert_eq!(fs::read_to_string(&authorized).unwrap(), format!("{}\n{}\n", before.trim_end(), key.public_line));
    let mut alone = p.clone();
    alone.profile.key_path = Some(key.private.clone());
    ssh::connect(&alone, &AuthCache::default(), &prompter).expect("connexion par la nouvelle clé");

    server.kill_all();
    let _ = fs::remove_dir_all(&base);
}
