//! Ce qui dépend du système : attente sur des sockets, réveil d'un thread,
//! options TCP, droits des fichiers, ouverture d'un fichier avec
//! l'application par défaut. Le reste du code est le même partout.

use std::fs::{self, Metadata};
use std::io;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

// ----------------------------------------------------------------------
// Attente sur des sockets (poll / WSAPoll)
// ----------------------------------------------------------------------

#[cfg(unix)]
mod imp {
    pub type RawSock = std::os::fd::RawFd;

    pub fn raw<T: std::os::fd::AsRawFd + ?Sized>(t: &T) -> RawSock {
        t.as_raw_fd()
    }

    #[repr(transparent)]
    pub struct PollFd(libc::pollfd);

    impl PollFd {
        pub fn new(fd: RawSock, events: i16) -> Self {
            Self(libc::pollfd { fd, events, revents: 0 })
        }

        pub fn revents(&self) -> i16 {
            self.0.revents
        }
    }

    pub const IN: i16 = libc::POLLIN;
    pub const OUT: i16 = libc::POLLOUT;
    pub const HANGUP: i16 = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;

    pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> i32 {
        // `PollFd` a la même représentation que `libc::pollfd`.
        unsafe { libc::poll(fds.as_mut_ptr().cast(), fds.len() as libc::nfds_t, timeout_ms) }
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Networking::WinSock::{
        POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, POLLWRNORM, SOCKET, WSAPOLLFD, WSAPoll,
    };

    pub type RawSock = std::os::windows::io::RawSocket;

    pub fn raw<T: std::os::windows::io::AsRawSocket + ?Sized>(t: &T) -> RawSock {
        t.as_raw_socket()
    }

    #[repr(transparent)]
    pub struct PollFd(WSAPOLLFD);

    impl PollFd {
        pub fn new(fd: RawSock, events: i16) -> Self {
            Self(WSAPOLLFD { fd: fd as SOCKET, events, revents: 0 })
        }

        pub fn revents(&self) -> i16 {
            self.0.revents
        }
    }

    pub const IN: i16 = POLLRDNORM;
    pub const OUT: i16 = POLLWRNORM;
    pub const HANGUP: i16 = POLLHUP | POLLERR | POLLNVAL;

    pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> i32 {
        if fds.is_empty() {
            // WSAPoll refuse une liste vide.
            std::thread::sleep(std::time::Duration::from_millis(timeout_ms.max(0) as u64));
            return 0;
        }
        unsafe { WSAPoll(fds.as_mut_ptr().cast(), fds.len() as u32, timeout_ms) }
    }
}

pub use imp::{HANGUP, IN, OUT, PollFd, RawSock, poll, raw};

/// Socket (descripteur Unix ou SOCKET Windows) empruntée le temps d'un appel.
fn with_socket<R>(sock: RawSock, f: impl FnOnce(socket2::SockRef<'_>) -> R) -> R {
    #[cfg(unix)]
    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(sock) };
    #[cfg(windows)]
    let borrowed = unsafe { std::os::windows::io::BorrowedSocket::borrow_raw(sock) };
    f(socket2::SockRef::from(&borrowed))
}

/// Keepalives TCP : coupure détectée en deux minutes environ si le serveur
/// ou le réseau disparaît sans prévenir.
pub fn set_tcp_keepalive(sock: RawSock) {
    let ka = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(15))
        .with_retries(4);
    with_socket(sock, |s| {
        let _ = s.set_tcp_keepalive(&ka);
    });
}

/// Coupe la connexion dans les deux sens (débloque un appel en attente).
pub fn shutdown(sock: RawSock) {
    with_socket(sock, |s| {
        let _ = s.shutdown(std::net::Shutdown::Both);
    });
}

// ----------------------------------------------------------------------
// Réveil d'un thread qui attend dans `poll`
// ----------------------------------------------------------------------

/// Socket UDP locale reliée à elle-même : un octet envoyé la rend lisible,
/// ce qui réveille le thread qui la surveille. Fonctionne partout, y compris
/// sous Windows où `WSAPoll` n'accepte que des sockets.
pub struct Waker {
    sock: UdpSocket,
}

impl Waker {
    /// Renvoie deux extrémités : une pour réveiller, une pour attendre.
    pub fn pair() -> io::Result<(Waker, Waker)> {
        let sock = UdpSocket::bind("127.0.0.1:0")?;
        sock.connect(sock.local_addr()?)?;
        sock.set_nonblocking(true)?;
        let other = sock.try_clone()?;
        Ok((Waker { sock }, Waker { sock: other }))
    }

    pub fn wake(&self) {
        // Si la file est pleine, le thread a déjà de quoi se réveiller.
        let _ = self.sock.send(&[1]);
    }

    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        while self.sock.recv(&mut buf).is_ok() {}
    }

    pub fn raw(&self) -> RawSock {
        raw(&self.sock)
    }
}

/// Deux sockets TCP locales reliées l'une à l'autre (rebond SSH : libssh2
/// a besoin d'une vraie socket). Vérifie que l'autre bout est bien la
/// socket créée ici, et non un autre programme arrivé entre-temps.
pub fn loopback_pair() -> io::Result<(std::net::TcpStream, std::net::TcpStream)> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let a = std::net::TcpStream::connect(listener.local_addr()?)?;
    let (b, peer) = listener.accept()?;
    if peer != a.local_addr()? {
        return Err(io::Error::other("connexion locale inattendue"));
    }
    let _ = a.set_nodelay(true);
    let _ = b.set_nodelay(true);
    Ok((a, b))
}

// ----------------------------------------------------------------------
// Fichiers
// ----------------------------------------------------------------------

/// Chemin absolu résolu (liens, `.`, `..`) d'un dossier local, ou `path` tel
/// quel s'il ne se résout pas. Sous Windows, `canonicalize` rend un chemin
/// « verbatim » (`\\?\C:\Users\…`) : déroutant à l'écran, refusé par `cd`
/// dans un terminal, et où un `/` tapé ensuite n'est plus un séparateur. On
/// le ramène à la forme habituelle (`C:\Users\…`) ; la bibliothèque standard
/// ajoute d'elle-même le préfixe aux chemins trop longs.
pub fn canonical(path: &Path) -> PathBuf {
    let p = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if cfg!(windows)
        && let Some(plain) = p.to_str().and_then(strip_verbatim)
    {
        return PathBuf::from(plain);
    }
    p
}

/// `\\?\C:\x` → `C:\x` ; `\\?\UNC\serveur\partage` → `\\serveur\partage`.
/// `None` pour les autres formes (rien à retirer, ou volume sans lettre).
fn strip_verbatim(s: &str) -> Option<String> {
    let rest = s.strip_prefix(r"\\?\")?;
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        return Some(format!(r"\\{unc}"));
    }
    match rest.as_bytes() {
        [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic() => Some(rest.to_string()),
        [letter, b':'] if letter.is_ascii_alphabetic() => Some(format!("{rest}\\")),
        _ => None,
    }
}

/// Date de modification (secondes depuis 1970).
pub fn mtime(meta: &Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mtime()
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

/// Droits Unix (`None` ailleurs).
pub fn mode(meta: &Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Change les droits Unix d'un fichier local.
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Err(io::Error::new(io::ErrorKind::Unsupported, "droits Unix non pris en charge sur ce système"))
    }
}

/// Comme [`set_mode`], sur un fichier ouvert ; sans effet hors Unix.
pub fn set_file_mode(file: &fs::File, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (file, mode);
}

/// Options d'ouverture d'un fichier lisible par son seul propriétaire (0600).
pub fn private_file() -> fs::OpenOptions {
    #[allow(unused_mut)]
    let mut o = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

/// Crée un dossier accessible à son seul propriétaire (0700).
pub fn create_private_dir(path: &Path, recursive: bool) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(path)
}

// ----------------------------------------------------------------------
// Programmes externes
// ----------------------------------------------------------------------

/// Nom de la commande qui ouvre un fichier avec l'application par défaut.
pub const OPENER: &str = if cfg!(windows) {
    "start"
} else if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// Ouvre un fichier ou un dossier avec l'application par défaut du bureau.
pub fn open_with_default(path: &Path) -> io::Result<std::process::Child> {
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        // Le premier argument entre guillemets de `start` est le titre de la fenêtre.
        c.args(["/C", "start", ""]).arg(path);
        c
    } else {
        let mut c = Command::new(OPENER);
        c.arg(path);
        c
    };
    c.stdin(std::process::Stdio::null()).spawn()
}

/// macOS : une application ouverte depuis le Finder reçoit un `PATH` réduit
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), où `code` ou `subl` sont introuvables.
/// On reprend celui du shell de connexion de l'utilisateur. Modifie
/// l'environnement : à appeler au début de `main`, avant tout autre thread.
pub fn adopt_login_shell_path() {
    #[cfg(target_os = "macos")]
    {
        // Lancé depuis un terminal : le PATH est déjà le bon.
        if std::env::var_os("TERM").is_some() {
            return;
        }
        if let Some(path) = login_shell_path() {
            // SAFETY : appelé au début de `main`, aucun autre thread ne lit l'environnement.
            unsafe { std::env::set_var("PATH", path) };
        }
    }
}

/// `PATH` du shell de connexion de l'utilisateur (au plus 3 s d'attente).
#[cfg(target_os = "macos")]
fn login_shell_path() -> Option<String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    const MARK: &str = "__OXYTERM_PATH__=";
    let mut child = Command::new(user_shell())
        .args(["-l", "-c", &format!("printf '\\n{MARK}%s\\n' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Un profil de shell trop lent ne retarde pas le lancement plus de 3 s.
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(3) => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    out.lines().find_map(|l| l.strip_prefix(MARK)).map(|p| p.trim().to_string()).filter(|p| !p.is_empty())
}

/// Shell de connexion de l'utilisateur (`$SHELL`, sinon la base des comptes).
#[cfg(target_os = "macos")]
fn user_shell() -> std::ffi::OsString {
    if let Some(s) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) {
        return s;
    }
    // SAFETY : getpwuid renvoie un pointeur vers une zone statique, lue aussitôt.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_shell.is_null() {
            use std::os::unix::ffi::OsStrExt;
            return std::ffi::OsStr::from_bytes(std::ffi::CStr::from_ptr((*pw).pw_shell).to_bytes()).to_os_string();
        }
    }
    "/bin/zsh".into()
}

/// Commande saisie par l'utilisateur (« code -n », « gedit --new-window »…),
/// lancée par le shell avec `path` en dernier argument.
pub fn shell_command_with_file(command: &str, path: &Path) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Ligne passée telle quelle : `cmd` ne comprend pas les guillemets
        // échappés que Rust ajouterait (`\"`).
        let mut c = Command::new("cmd");
        c.raw_arg(format!("/C {command} \"{}\"", path.display()));
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.arg("-c").arg(format!("{command} \"$1\"")).arg("oxyterm").arg(path);
        c
    }
}

/// Octets aléatoires (sel des noms d'hôtes hachés).
pub fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waker_wakes_poll() {
        let (tx, rx) = Waker::pair().unwrap();
        let mut fds = [PollFd::new(rx.raw(), IN)];
        assert_eq!(poll(&mut fds, 0), 0, "rien à lire au départ");
        tx.wake();
        tx.wake();
        // macOS : un datagramme local arrive un peu après l'envoi ; sans cette
        // attente, le second pourrait arriver après `drain`.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut fds = [PollFd::new(rx.raw(), IN)];
        assert_eq!(poll(&mut fds, 1000), 1);
        assert!(fds[0].revents() & IN != 0);
        rx.drain();
        let mut fds = [PollFd::new(rx.raw(), IN)];
        assert_eq!(poll(&mut fds, 0), 0, "vidé");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn login_shell_path_is_read() {
        let path = login_shell_path().expect("PATH du shell de connexion");
        assert!(path.split(':').any(|d| d == "/usr/bin"), "{path}");
    }

    #[test]
    fn verbatim_paths() {
        assert_eq!(strip_verbatim(r"\\?\C:\Users\moi").as_deref(), Some(r"C:\Users\moi"));
        assert_eq!(strip_verbatim(r"\\?\D:\").as_deref(), Some(r"D:\"));
        assert_eq!(strip_verbatim(r"\\?\c:").as_deref(), Some(r"c:\"));
        assert_eq!(strip_verbatim(r"\\?\UNC\nas\partage\docs").as_deref(), Some(r"\\nas\partage\docs"));
        assert_eq!(strip_verbatim(r"\\?\Volume{0123}\x"), None);
        assert_eq!(strip_verbatim(r"C:\Users\moi"), None);
        assert_eq!(strip_verbatim("/home/moi"), None);
    }

    #[test]
    fn canonical_dir() {
        let dir = std::env::temp_dir();
        let c = canonical(&dir);
        assert!(c.is_absolute() && c.is_dir(), "{}", c.display());
        assert!(!c.to_string_lossy().starts_with(r"\\?\"), "{}", c.display());
        let missing = dir.join("oxyterm-absent-0f3a");
        assert_eq!(canonical(&missing), missing);
    }

    #[test]
    fn random() {
        let a = random_bytes(20).unwrap();
        let b = random_bytes(20).unwrap();
        assert_eq!(a.len(), 20);
        assert_ne!(a, b);
    }
}
