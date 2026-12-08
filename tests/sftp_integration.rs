//! Test de bout en bout contre un `sshd` jetable lancé sur 127.0.0.1 (port
//! libre) avec des clés générées pour l'occasion. Ne touche ni à `~/.ssh` ni
//! au serveur SSH du système. Ignoré si `/usr/sbin/sshd` est absent.

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxyterm::config::{AuthMethod, ConflictPolicy, ServerProfile, local_username};
use oxyterm::prompt::{HostKeyDecision, PromptKind, PromptReply, Prompter};
use oxyterm::session::{BrowseCmd, SessionEvent, spawn_session};
use oxyterm::ssh::{self, AuthCache, ConnectParams};
use oxyterm::transfer::{JobState, TransferEnd, TransferItem, TransferManager};

const SSHD: &str = "/usr/sbin/sshd";

struct Sshd {
    child: Child,
    port: u16,
    dir: PathBuf,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn keygen(path: &Path, passphrase: &str) {
    let st = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", passphrase, "-C", "oxyterm-test", "-f"])
        .arg(path)
        .status()
        .expect("ssh-keygen");
    assert!(st.success());
}

fn start_sshd(dir: &Path) -> Sshd {
    fs::create_dir_all(dir).unwrap();
    for f in ["host_key", "host_key.pub", "client_key", "client_key.pub", "client_enc", "client_enc.pub"] {
        let _ = fs::remove_file(dir.join(f));
    }
    keygen(&dir.join("host_key"), "");
    keygen(&dir.join("client_key"), "");
    keygen(&dir.join("client_enc"), "secret");
    let auth_keys = format!(
        "{}{}",
        fs::read_to_string(dir.join("client_key.pub")).unwrap(),
        fs::read_to_string(dir.join("client_enc.pub")).unwrap()
    );
    fs::write(dir.join("authorized_keys"), auth_keys).unwrap();

    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let config = format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/host_key\nPidFile {d}/sshd.pid\n\
         AuthorizedKeysFile {d}/authorized_keys\nUsePAM no\nStrictModes no\n\
         PasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\n\
         AllowUsers {user}\nSubsystem sftp internal-sftp\nLogLevel ERROR\n",
        d = dir.display(),
        user = local_username()
    );
    fs::write(dir.join("sshd_config"), config).unwrap();
    let child = Command::new(SSHD)
        .args(["-D", "-e", "-f"])
        .arg(dir.join("sshd_config"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("lancement de sshd");
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(10), "sshd ne démarre pas");
        std::thread::sleep(Duration::from_millis(50));
    }
    Sshd { child, port, dir: dir.to_path_buf() }
}

/// Répond automatiquement : accepte la clé d'hôte, fournit la phrase de passe.
#[derive(Default)]
struct AutoPrompter {
    asked: Mutex<Vec<String>>,
}

impl Prompter for AutoPrompter {
    fn ask(&self, kind: PromptKind) -> PromptReply {
        let tag = match &kind {
            PromptKind::HostKey(i) => format!("hostkey:{}", i.key_type),
            PromptKind::Secret { .. } => "secret".to_string(),
            PromptKind::KeyboardInteractive { .. } => "kbd".to_string(),
            PromptKind::Conflict(_) => "conflict".to_string(),
        };
        self.asked.lock().unwrap().push(tag);
        match kind {
            PromptKind::HostKey(_) => PromptReply::HostKey(HostKeyDecision::AcceptAndSave),
            PromptKind::Secret { .. } => PromptReply::Text(vec!["secret".into()]),
            _ => PromptReply::Cancel,
        }
    }
}

fn params(server: &Sshd, key: &str, known_hosts: &Path) -> ConnectParams {
    let mut p = ServerProfile::new(1);
    p.host = "127.0.0.1".into();
    p.port = server.port;
    p.auth = AuthMethod::Key;
    p.key_path = Some(server.dir.join(key));
    ConnectParams {
        profile: p,
        known_hosts: known_hosts.to_path_buf(),
        connect_timeout: Duration::from_secs(10),
        op_timeout: Duration::from_secs(30),
    }
}

fn wait_event(rx: &std::sync::mpsc::Receiver<SessionEvent>, mut pred: impl FnMut(&SessionEvent) -> bool) -> SessionEvent {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev = rx.recv_timeout(left).expect("événement attendu");
        if let SessionEvent::Disconnected(Some(e)) = &ev {
            panic!("déconnecté : {e}");
        }
        if pred(&ev) {
            return ev;
        }
    }
}

/// Attend la fin des transferts en répondant aux questions comme
/// `AutoPrompter` (les conflits sont refusés). Renvoie les questions posées.
fn wait_jobs(tm: &TransferManager) -> Vec<String> {
    let auto = AutoPrompter::default();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(Instant::now() < deadline, "transferts trop longs");
        while let Ok(ev) = tm.events.try_recv() {
            if let SessionEvent::Prompt(req) = ev {
                let reply = auto.ask(req.kind.clone());
                req.answer(reply);
            }
        }
        if tm.active_count() == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    auto.asked.into_inner().unwrap()
}

fn write_tree(root: &Path) {
    fs::create_dir_all(root.join("sous/dossier")).unwrap();
    fs::write(root.join("a.txt"), b"bonjour\n").unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(root.join("sous/gros.bin"), &big).unwrap();
    fs::write(root.join("sous/dossier/vide.txt"), b"").unwrap();
    fs::write(root.join("sous/dossier/é accentué.txt"), "contenu ✓".as_bytes()).unwrap();
}

fn assert_same_tree(a: &Path, b: &Path) {
    let mut names_a: Vec<_> = fs::read_dir(a).unwrap().map(|e| e.unwrap().file_name()).collect();
    let mut names_b: Vec<_> = fs::read_dir(b).unwrap().map(|e| e.unwrap().file_name()).collect();
    names_a.sort();
    names_b.sort();
    assert_eq!(names_a, names_b, "contenu de {} vs {}", a.display(), b.display());
    for n in names_a {
        let (pa, pb) = (a.join(&n), b.join(&n));
        if pa.is_dir() {
            assert_same_tree(&pa, &pb);
        } else {
            assert_eq!(fs::read(&pa).unwrap(), fs::read(&pb).unwrap(), "{}", pa.display());
        }
    }
}

#[test]
fn end_to_end_against_local_sshd() {
    if !Path::new(SSHD).exists() {
        eprintln!("{SSHD} absent : test ignoré");
        return;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oxyterm-e2e");
    let _ = fs::remove_dir_all(&base);
    let server = start_sshd(&base.join("sshd"));
    let known_hosts = base.join("known_hosts");

    // --- 1. Connexion directe : clé d'hôte inconnue acceptée puis enregistrée.
    let prompter = AutoPrompter::default();
    let cache = AuthCache::default();
    let conn = ssh::connect(&params(&server, "client_key", &known_hosts), &cache, &prompter).expect("connexion");
    assert_eq!(*prompter.asked.lock().unwrap(), vec!["hostkey:ssh-ed25519".to_string()]);
    assert!(fs::read_to_string(&known_hosts).unwrap().contains(&format!("[127.0.0.1]:{}", server.port)));
    assert!(conn.home.is_absolute());
    drop(conn);

    // Seconde connexion : la clé est connue, aucune question.
    let prompter2 = AutoPrompter::default();
    ssh::connect(&params(&server, "client_key", &known_hosts), &AuthCache::default(), &prompter2).expect("reconnexion");
    assert!(prompter2.asked.lock().unwrap().is_empty());

    // --- 2. Clé privée chiffrée : la phrase de passe est demandée une fois puis mémorisée.
    let prompter3 = AutoPrompter::default();
    let cache3 = AuthCache::default();
    ssh::connect(&params(&server, "client_enc", &known_hosts), &cache3, &prompter3).expect("clé chiffrée");
    assert_eq!(*prompter3.asked.lock().unwrap(), vec!["secret".to_string()]);
    let prompter3b = AutoPrompter::default();
    ssh::connect(&params(&server, "client_enc", &known_hosts), &cache3, &prompter3b).expect("clé chiffrée (cache)");
    assert!(prompter3b.asked.lock().unwrap().is_empty());

    // --- 3. Clé d'hôte modifiée : connexion refusée.
    let fake_kh = base.join("known_hosts_fake");
    let other = base.join("other_host_key");
    keygen(&other, "");
    let other_pub = fs::read_to_string(other.with_extension("pub")).unwrap();
    let mut parts = other_pub.split_whitespace();
    let (kt, kb) = (parts.next().unwrap(), parts.next().unwrap());
    fs::write(&fake_kh, format!("[127.0.0.1]:{} {kt} {kb}\n", server.port)).unwrap();
    let err = match ssh::connect(&params(&server, "client_key", &fake_kh), &AuthCache::default(), &AutoPrompter::default()) {
        Ok(_) => panic!("la connexion aurait dû être refusée"),
        Err(e) => format!("{e:#}"),
    };
    assert!(err.contains("A CHANGÉ"), "{err}");

    // --- 4. Session de navigation + transferts, comme le fait l'interface.
    let notify: oxyterm::session::Notify = Arc::new(|| {});
    let p = params(&server, "client_key", &known_hosts);
    let auth = Arc::new(AuthCache::default());
    let sess = spawn_session(p.clone(), auth.clone(), notify.clone());
    let home = match wait_event(&sess.events, |e| matches!(e, SessionEvent::Connected { .. })) {
        SessionEvent::Connected { home } => home,
        _ => unreachable!(),
    };
    assert!(home.is_absolute());
    // Le « serveur » est cette machine : on travaille dans le dossier du test.
    let remote_root = base.join("remote");
    sess.send(BrowseCmd::Mkdir(remote_root.clone()));
    wait_event(&sess.events, |e| matches!(e, SessionEvent::OpDone(_)));

    let local_src = base.join("src");
    write_tree(&local_src);
    let local_end = TransferEnd::local();
    let remote_end = TransferEnd::remote(p.clone(), auth.clone());
    let mut tm = TransferManager::new(notify.clone(), ConflictPolicy::Overwrite);
    tm.enqueue(
        local_end.clone(),
        remote_end.clone(),
        vec![TransferItem { src: local_src.join("a.txt") }, TransferItem { src: local_src.join("sous") }],
        remote_root.clone(),
    );
    wait_jobs(&tm);
    let prog = tm.jobs()[0].progress();
    assert_eq!(prog.state, JobState::Done, "{:?}", prog.errors);
    assert_eq!(prog.total_files, 4);
    assert_eq!(prog.done_bytes, prog.total_bytes);

    sess.send(BrowseCmd::List(remote_root.join("sous")));
    let entries = match wait_event(&sess.events, |e| matches!(e, SessionEvent::Listing { .. })) {
        SessionEvent::Listing { entries, .. } => entries,
        _ => unreachable!(),
    };
    let gros = entries.iter().find(|e| e.name == "gros.bin").expect("gros.bin");
    assert_eq!(gros.size, 3_000_000);
    assert!(entries.iter().any(|e| e.name == "dossier" && e.is_dir));

    // Téléchargement récursif et comparaison octet par octet.
    let local_dst = base.join("dst");
    fs::create_dir_all(&local_dst).unwrap();
    tm.enqueue(
        remote_end.clone(),
        local_end.clone(),
        vec![TransferItem { src: remote_root.join("a.txt") }, TransferItem { src: remote_root.join("sous") }],
        local_dst.clone(),
    );
    wait_jobs(&tm);
    assert_eq!(tm.jobs()[1].progress().state, JobState::Done, "{:?}", tm.jobs()[1].progress().errors);
    assert_same_tree(&local_src, &local_dst);
    // Les dates de modification sont conservées.
    let m1 = fs::metadata(local_src.join("sous/gros.bin")).unwrap().modified().unwrap();
    let m2 = fs::metadata(local_dst.join("sous/gros.bin")).unwrap().modified().unwrap();
    assert_eq!(m1.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), m2.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());

    // Conflit avec la politique « ignorer » : rien n'est réécrit.
    tm.set_policy(ConflictPolicy::Skip);
    tm.enqueue(local_end.clone(), remote_end.clone(), vec![TransferItem { src: local_src.join("a.txt") }], remote_root.clone());
    wait_jobs(&tm);
    let p3 = tm.jobs()[2].progress();
    assert_eq!((p3.state.clone(), p3.skipped_files, p3.done_files), (JobState::Done, 1, 0));

    // Conflit avec « demander » : la réponse Annuler annule le travail.
    tm.set_policy(ConflictPolicy::Ask);
    tm.enqueue(local_end.clone(), remote_end.clone(), vec![TransferItem { src: local_src.join("a.txt") }], remote_root.clone());
    wait_jobs(&tm);
    assert_eq!(tm.jobs()[3].progress().state, JobState::Cancelled);

    // Renommage, droits, suppression récursive.
    sess.send(BrowseCmd::Rename { from: remote_root.join("a.txt"), to: remote_root.join("b.txt") });
    wait_event(&sess.events, |e| matches!(e, SessionEvent::OpDone(_) | SessionEvent::OpError(_)));
    sess.send(BrowseCmd::Chmod { path: remote_root.join("b.txt"), mode: 0o600 });
    wait_event(&sess.events, |e| matches!(e, SessionEvent::OpDone(_) | SessionEvent::OpError(_)));
    sess.send(BrowseCmd::List(remote_root.clone()));
    let entries = match wait_event(&sess.events, |e| matches!(e, SessionEvent::Listing { .. })) {
        SessionEvent::Listing { entries, .. } => entries,
        _ => unreachable!(),
    };
    let b = entries.iter().find(|e| e.name == "b.txt").expect("b.txt après renommage");
    assert_eq!(b.mode.unwrap() & 0o777, 0o600);
    assert!(!entries.iter().any(|e| e.name == "a.txt"));

    // Remplacement d'un fichier existant : contenu remplacé, droits distants
    // conservés, aucun fichier temporaire laissé.
    let replacement = base.join("b.txt");
    fs::write(&replacement, b"nouveau contenu\n").unwrap();
    tm.set_policy(ConflictPolicy::Overwrite);
    tm.enqueue(local_end.clone(), remote_end.clone(), vec![TransferItem { src: replacement.clone() }], remote_root.clone());
    wait_jobs(&tm);
    assert_eq!(tm.jobs()[4].progress().state, JobState::Done, "{:?}", tm.jobs()[4].progress().errors);
    assert_eq!(fs::read(remote_root.join("b.txt")).unwrap(), b"nouveau contenu\n");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(remote_root.join("b.txt")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(!remote_root.join(".b.txt.oxyterm-part").exists());

    // --- 5. Copie directe entre deux serveurs (ici deux volets sur le même
    // sshd, chacun avec sa connexion et son cache d'identifiants ; le second
    // utilise la clé chiffrée : la phrase de passe est demandée une fois).
    let remote_b = TransferEnd::remote(params(&server, "client_enc", &known_hosts), Arc::new(AuthCache::default()));
    tm.set_live(&[local_end.id, remote_end.id, remote_b.id]);
    let relay = remote_root.join("relay");
    sess.send(BrowseCmd::Mkdir(relay.clone()));
    wait_event(&sess.events, |e| matches!(e, SessionEvent::OpDone(_)));
    tm.enqueue(
        remote_end.clone(),
        remote_b.clone(),
        vec![TransferItem { src: remote_root.join("b.txt") }, TransferItem { src: remote_root.join("sous") }],
        relay.clone(),
    );
    let asked = wait_jobs(&tm);
    assert_eq!(asked, vec!["secret".to_string()]);
    let pr = tm.jobs()[5].progress();
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert_eq!((pr.total_files, pr.done_files), (4, 4));
    assert_same_tree(&local_src.join("sous"), &relay.join("sous"));
    assert_eq!(fs::read(relay.join("b.txt")).unwrap(), b"nouveau contenu\n");
    let m3 = fs::metadata(relay.join("sous/gros.bin")).unwrap().modified().unwrap();
    assert_eq!(m1.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), m3.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());

    // Remplacement par copie directe : droits de la destination conservés,
    // pas de fichier temporaire, connexions réutilisées (aucune question).
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(remote_root.join("b.txt"), b"version 3\n").unwrap();
        fs::set_permissions(relay.join("b.txt"), fs::Permissions::from_mode(0o640)).unwrap();
        tm.enqueue(remote_end.clone(), remote_b.clone(), vec![TransferItem { src: remote_root.join("b.txt") }], relay.clone());
        assert!(wait_jobs(&tm).is_empty());
        assert_eq!(tm.jobs()[6].progress().state, JobState::Done, "{:?}", tm.jobs()[6].progress().errors);
        assert_eq!(fs::read(relay.join("b.txt")).unwrap(), b"version 3\n");
        assert_eq!(fs::metadata(relay.join("b.txt")).unwrap().permissions().mode() & 0o777, 0o640);
        assert!(!relay.join(".b.txt.oxyterm-part").exists());
    }

    // Conflit refusé (Annuler) : le fichier existant reste intact.
    fs::write(remote_root.join("b.txt"), b"version 4\n").unwrap();
    tm.set_policy(ConflictPolicy::Ask);
    tm.enqueue(remote_b.clone(), remote_end.clone(), vec![TransferItem { src: relay.join("b.txt") }], remote_root.clone());
    assert_eq!(wait_jobs(&tm), vec!["conflict".to_string()]);
    assert_eq!(tm.jobs()[7].progress().state, JobState::Cancelled);
    assert_eq!(fs::read(remote_root.join("b.txt")).unwrap(), b"version 4\n");

    // Même serveur des deux côtés : copier un dossier dans lui-même est refusé.
    tm.set_policy(ConflictPolicy::Overwrite);
    tm.enqueue(remote_end.clone(), remote_b.clone(), vec![TransferItem { src: remote_root.join("sous") }], remote_root.join("sous"));
    wait_jobs(&tm);
    let p8 = tm.jobs()[8].progress();
    assert!(matches!(p8.state, JobState::Failed(_)), "{:?}", p8.state);
    assert!(p8.errors.iter().any(|e| e.contains("sous-dossiers")), "{:?}", p8.errors);
    assert!(!remote_root.join("sous/sous").exists());

    // Aucune copie entre deux extrémités locales.
    assert!(tm.enqueue(local_end.clone(), TransferEnd::local(), vec![TransferItem { src: local_src.join("a.txt") }], base.clone()).is_none());

    // Erreur non fatale : lister un dossier inexistant.
    sess.send(BrowseCmd::List(remote_root.join("nope")));
    match wait_event(&sess.events, |e| matches!(e, SessionEvent::ListError { .. })) {
        SessionEvent::ListError { error, .. } => assert!(error.contains("introuvable"), "{error}"),
        _ => unreachable!(),
    }

    sess.send(BrowseCmd::Delete(vec![remote_root.clone()]));
    match wait_event(&sess.events, |e| matches!(e, SessionEvent::OpDone(_) | SessionEvent::OpError(_))) {
        SessionEvent::OpDone(msg) => assert!(msg.starts_with("14 élément"), "{msg}"),
        other => panic!("{other:?}"),
    }
    assert!(!remote_root.exists());
}
