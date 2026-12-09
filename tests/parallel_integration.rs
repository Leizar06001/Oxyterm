//! Transferts parallèles contre un `sshd` jetable : beaucoup de petits
//! fichiers et un gros, envoyés puis téléchargés sur plusieurs connexions,
//! comparés octet par octet ; un « écraser tout » vaut pour toutes les
//! connexions ; une annulation ne laisse aucun fichier incomplet.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{params, start_sshd};
use oxyterm::config::ConflictPolicy;
use oxyterm::prompt::{ConflictChoice, PromptKind, PromptReply};
use oxyterm::session::SessionEvent;
use oxyterm::ssh::{self, AuthCache};
use oxyterm::transfer::{JobState, TransferEnd, TransferItem, TransferManager};

/// Attend la fin des travaux ; les conflits reçoivent `reply`. Renvoie le
/// nombre de conflits posés.
fn wait(tm: &TransferManager, reply: ConflictChoice, cancel_after: Option<u64>) -> usize {
    let mut conflicts = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "transferts trop longs");
        while let Ok(ev) = tm.events.try_recv() {
            if let SessionEvent::Prompt(req) = ev {
                match req.kind {
                    PromptKind::Conflict(_) => {
                        conflicts += 1;
                        req.answer(PromptReply::Conflict(reply));
                    }
                    _ => req.answer(PromptReply::Cancel),
                }
            }
        }
        if let Some(limit) = cancel_after {
            let j = tm.jobs().last().unwrap();
            if j.progress().done_bytes >= limit {
                j.cancel();
            }
        }
        if tm.active_count() == 0 {
            return conflicts;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn tree(root: &Path, small: usize) {
    fs::create_dir_all(root.join("petits/sous")).unwrap();
    for i in 0..small {
        let dir = if i % 3 == 0 { "petits/sous" } else { "petits" };
        fs::write(root.join(dir).join(format!("f{i:03}.txt")), format!("fichier {i}\n").repeat(i + 1)).unwrap();
    }
    let big: Vec<u8> = (0..8_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    fs::write(root.join("gros.bin"), big).unwrap();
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
fn many_files_over_several_connections() {
    if !common::sshd_available() {
        return;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oxyterm-parallel");
    let _ = fs::remove_dir_all(&base);
    let server = start_sshd(&base.join("sshd"));
    let known_hosts = base.join("known_hosts");
    let p = params(&server, "client_key", &known_hosts);
    let auth = Arc::new(AuthCache::default());
    // Clé d'hôte enregistrée d'abord : les connexions supplémentaires ne posent pas de question.
    ssh::connect_session(&p, &auth, &common::AutoPrompter::default()).unwrap();

    let src = base.join("src");
    tree(&src, 60);
    let remote = base.join("remote");
    fs::create_dir_all(&remote).unwrap();
    let (local_end, remote_end) = (TransferEnd::local(), TransferEnd::remote(p.clone(), auth.clone()));
    let notify: oxyterm::session::Notify = Arc::new(|| {});
    let items = || vec![TransferItem { src: src.join("petits") }, TransferItem { src: src.join("gros.bin") }];

    // Envoi sur 4 connexions.
    let mut tm = TransferManager::new(notify.clone(), ConflictPolicy::Ask);
    tm.set_lanes(4);
    tm.enqueue(local_end.clone(), remote_end.clone(), items(), remote.clone());
    assert_eq!(wait(&tm, ConflictChoice::Cancel, None), 0);
    let pr = tm.jobs()[0].progress();
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert_eq!(pr.lanes, 4, "plusieurs connexions");
    assert_eq!((pr.done_files, pr.total_files), (61, 61));
    assert_eq!(pr.done_bytes, pr.total_bytes, "progression exacte malgré le parallélisme");
    same_tree(&src.join("petits"), &remote.join("petits"));
    assert_eq!(fs::read(src.join("gros.bin")).unwrap(), fs::read(remote.join("gros.bin")).unwrap());

    // Réenvoi : un seul « écraser tout » vaut pour toutes les connexions.
    tm.enqueue(local_end.clone(), remote_end.clone(), items(), remote.clone());
    let asked = wait(&tm, ConflictChoice::OverwriteAll, None);
    let pr = tm.jobs()[1].progress();
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert_eq!(asked, 1, "une seule question pour tout le travail");
    assert_eq!(pr.done_files, 61);

    // Réenvoi, « Annuler » à la première question : aucune autre question.
    tm.enqueue(local_end.clone(), remote_end.clone(), items(), remote.clone());
    let asked = wait(&tm, ConflictChoice::Cancel, None);
    assert_eq!(tm.jobs()[2].progress().state, JobState::Cancelled);
    assert_eq!(asked, 1, "après « Annuler », les autres connexions ne redemandent pas");
    tm.remove(tm.jobs()[2].id);

    // Téléchargement sur plusieurs connexions.
    let back = base.join("back");
    fs::create_dir_all(&back).unwrap();
    tm.enqueue(remote_end.clone(), local_end.clone(), vec![TransferItem { src: remote.join("petits") }], back.clone());
    wait(&tm, ConflictChoice::Cancel, None);
    let pr = tm.jobs()[2].progress();
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert!(pr.lanes > 1);
    same_tree(&src.join("petits"), &back.join("petits"));

    // Annulation en cours : aucun fichier incomplet à l'arrivée.
    let many = base.join("many");
    fs::create_dir_all(&many).unwrap();
    let chunk: Vec<u8> = (0..1_500_000u32).map(|i| (i % 253) as u8).collect();
    for i in 0..30 {
        fs::write(many.join(format!("m{i:02}.bin")), &chunk).unwrap();
    }
    let dest = base.join("cancel-dest");
    fs::create_dir_all(&dest).unwrap();
    tm.enqueue(local_end.clone(), remote_end.clone(), vec![TransferItem { src: many.clone() }], dest.clone());
    wait(&tm, ConflictChoice::Cancel, Some(5_000_000));
    assert_eq!(tm.jobs()[3].progress().state, JobState::Cancelled);
    for e in fs::read_dir(dest.join("many")).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().to_string_lossy().into_owned();
        assert!(!name.contains("oxyterm-part"), "fichier temporaire laissé : {name}");
        assert_eq!(fs::read(e.path()).unwrap(), chunk, "fichier incomplet laissé : {name}");
    }

    server.kill_all();
    let _ = fs::remove_dir_all(&base);
}
