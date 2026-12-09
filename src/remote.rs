//! Accès aux fichiers d'un serveur, par SFTP ou par SCP.
//!
//! SFTP (le sous-système de fichiers de SSH) fait tout : lister, renommer,
//! supprimer, transférer. Certains serveurs ne l'ont pas (routeurs, OpenWrt
//! avec dropbear, systèmes embarqués) : en mode SCP, les fichiers passent par
//! le protocole `scp` et le reste par des commandes du shell (`ls`, `stat`,
//! `mkdir`, `mv`, `rm`, `chmod`), lancées par `sh -c` pour fonctionner quel
//! que soit le shell de connexion du compte.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use ssh2::{FileStat, OpenFlags, OpenType, Session, Sftp};

use crate::fsentry::FileEntry;
use crate::ssh;

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

/// Erreur d'accès : `lost` si la connexion elle-même est perdue.
#[derive(Debug, Clone)]
pub struct RemoteError {
    pub lost: bool,
    pub msg: String,
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<ssh2::Error> for RemoteError {
    fn from(e: ssh2::Error) -> Self {
        Self { lost: ssh::is_connection_error(&e), msg: ssh::describe(&e) }
    }
}

impl RemoteError {
    fn op(msg: impl Into<String>) -> Self {
        Self { lost: false, msg: msg.into() }
    }
}

/// Description d'un fichier distant (liens suivis pour `is_dir` et la taille).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub mtime: Option<i64>,
    /// Bits de mode complets (type + droits) quand ils sont connus.
    pub mode: Option<u32>,
}

impl Meta {
    pub fn of(e: &FileEntry) -> Self {
        Self { is_dir: e.is_dir, is_link: e.is_link, size: e.size, mtime: e.mtime, mode: e.mode }
    }

    /// Fichier ordinaire (ou lien vers un fichier) : transférable.
    pub fn is_regular(&self) -> bool {
        !self.is_dir && self.mode.is_none_or(|m| matches!(m & S_IFMT, 0 | S_IFREG | S_IFLNK))
    }
}

/// Chemin entre apostrophes pour `sh`.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn q(p: &Path) -> String {
    sh_quote(&p.to_string_lossy())
}

/// Accès aux fichiers d'une connexion.
pub enum RemoteFs {
    Sftp(Sftp),
    Scp(Scp),
}

/// Lecture d'un fichier distant.
pub type RemoteReader = Box<dyn Read + Send>;

/// Écriture d'un fichier distant ; `finish` termine proprement le transfert.
pub enum RemoteWriter {
    Sftp(ssh2::File),
    Scp { ch: ssh2::Channel, remaining: u64 },
}

impl Write for RemoteWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            RemoteWriter::Sftp(f) => f.write(buf),
            RemoteWriter::Scp { ch, remaining } => {
                if buf.len() as u64 > *remaining {
                    return Err(io::Error::other("le fichier source a grandi pendant l'envoi"));
                }
                let n = ch.write(buf)?;
                *remaining -= n as u64;
                Ok(n)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            RemoteWriter::Sftp(f) => f.flush(),
            RemoteWriter::Scp { ch, .. } => ch.flush(),
        }
    }
}

impl RemoteWriter {
    pub fn finish(self) -> Result<(), RemoteError> {
        match self {
            RemoteWriter::Sftp(mut f) => f.close().map_err(RemoteError::from),
            RemoteWriter::Scp { mut ch, remaining } => {
                if remaining > 0 {
                    return Err(RemoteError::op(format!("fichier source plus court que prévu ({remaining} octets manquants)")));
                }
                ch.send_eof()?;
                ch.wait_eof()?;
                ch.close()?;
                ch.wait_close()?;
                Ok(())
            }
        }
    }
}

/// Lecture d'un fichier reçu par `scp` (exactement sa taille).
struct ScpReader {
    ch: ssh2::Channel,
    remaining: u64,
}

impl Read for ScpReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let max = buf.len().min(self.remaining.min(usize::MAX as u64) as usize);
        let n = self.ch.read(&mut buf[..max])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "transfert scp interrompu"));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

impl Drop for ScpReader {
    fn drop(&mut self) {
        let _ = self.ch.send_eof();
        let _ = self.ch.close();
    }
}

fn sftp_meta(st: &FileStat) -> Meta {
    let perm = st.perm;
    Meta {
        is_dir: perm.is_some_and(|p| p & S_IFMT == S_IFDIR),
        is_link: perm.is_some_and(|p| p & S_IFMT == S_IFLNK),
        size: st.size.unwrap_or(0),
        mtime: st.mtime.map(|m| m as i64),
        mode: perm,
    }
}

impl RemoteFs {
    pub fn is_scp(&self) -> bool {
        matches!(self, RemoteFs::Scp(_))
    }

    /// Contenu d'un dossier.
    pub fn list(&self, dir: &Path) -> Result<Vec<FileEntry>, RemoteError> {
        match self {
            RemoteFs::Sftp(s) => ssh::list_remote(s, dir).map_err(RemoteError::from),
            RemoteFs::Scp(s) => s.list(dir),
        }
    }

    /// Description d'un chemin (liens suivis) ; `None` s'il n'existe pas.
    pub fn stat(&self, path: &Path) -> Result<Option<Meta>, RemoteError> {
        match self {
            RemoteFs::Sftp(s) => match s.stat(path) {
                Ok(st) => Ok(Some(sftp_meta(&st))),
                Err(e) if ssh::is_connection_error(&e) => Err(e.into()),
                Err(_) => Ok(None),
            },
            RemoteFs::Scp(s) => s.stat(path),
        }
    }

    pub fn mkdir(&self, path: &Path, mode: u32) -> Result<(), RemoteError> {
        match self {
            RemoteFs::Sftp(s) => s.mkdir(path, mode as i32).map_err(RemoteError::from),
            RemoteFs::Scp(s) => s.run(&format!("mkdir -- {p} && chmod {mode:o} -- {p}", p = q(path))).map(|_| ()),
        }
    }

    /// Renomme ; refuse si la destination existe déjà.
    pub fn rename(&self, from: &Path, to: &Path) -> Result<(), RemoteError> {
        match self {
            RemoteFs::Sftp(s) => s.rename(from, to, None).map_err(RemoteError::from),
            RemoteFs::Scp(s) => s
                .run(&format!(
                    "if [ -e {t} ] || [ -L {t} ]; then echo 'la destination existe déjà' >&2; exit 1; fi; mv -- {f} {t}",
                    f = q(from),
                    t = q(to)
                ))
                .map(|_| ()),
        }
    }

    /// Remplace `to` par `from` (fichier temporaire d'un envoi).
    pub fn replace(&self, from: &Path, to: &Path) -> Result<(), RemoteError> {
        match self {
            RemoteFs::Sftp(s) => {
                // SFTP v3 (OpenSSH) refuse de renommer par-dessus un fichier existant.
                let _ = s.unlink(to);
                s.rename(from, to, None).map_err(RemoteError::from)
            }
            RemoteFs::Scp(s) => s.run(&format!("mv -f -- {} {}", q(from), q(to))).map(|_| ()),
        }
    }

    pub fn unlink(&self, path: &Path) -> Result<(), RemoteError> {
        match self {
            RemoteFs::Sftp(s) => s.unlink(path).map_err(RemoteError::from),
            RemoteFs::Scp(s) => s.run(&format!("rm -f -- {}", q(path))).map(|_| ()),
        }
    }

    /// Supprime un fichier ou un dossier et son contenu (sans suivre les
    /// liens). Renvoie le nombre d'éléments supprimés.
    pub fn remove_all(&self, path: &Path) -> Result<u64, RemoteError> {
        match self {
            RemoteFs::Sftp(s) => ssh::remove_remote(s, path).map_err(RemoteError::from),
            RemoteFs::Scp(s) => {
                let out = s.run(&format!("n=$(find {p} 2>/dev/null | wc -l); rm -rf -- {p} && echo \"$n\"", p = q(path)))?;
                Ok(out.trim().parse().unwrap_or(1))
            }
        }
    }

    pub fn chmod(&self, path: &Path, mode: u32) -> Result<(), RemoteError> {
        match self {
            RemoteFs::Sftp(s) => ssh::chmod_remote(s, path, mode).map_err(RemoteError::from),
            RemoteFs::Scp(s) => s.run(&format!("chmod {:o} -- {}", mode & 0o7777, q(path))).map(|_| ()),
        }
    }

    /// Droits et date d'un fichier envoyé (SCP les transmet avec le fichier).
    pub fn set_meta(&self, path: &Path, perm: u32, mtime: Option<i64>) {
        if let RemoteFs::Sftp(s) = self {
            let t = mtime.filter(|t| *t >= 0).map(|t| t as u64);
            let _ = s.setstat(path, FileStat { size: None, uid: None, gid: None, perm: Some(perm), atime: t, mtime: t });
        }
    }

    /// La connexion répond-elle encore ?
    pub fn alive(&self) -> bool {
        match self {
            RemoteFs::Sftp(s) => s.realpath(Path::new(".")).is_ok(),
            RemoteFs::Scp(s) => s.run("true").is_ok(),
        }
    }

    /// Lit un fichier à partir de `offset` (reprise). Renvoie le lecteur et la
    /// position réelle (SCP ne sait pas reprendre : toujours 0).
    pub fn open_read(&self, path: &Path, offset: u64) -> Result<(RemoteReader, u64), RemoteError> {
        match self {
            RemoteFs::Sftp(s) => {
                let mut f = s.open(path)?;
                if offset > 0 {
                    f.seek(SeekFrom::Start(offset)).map_err(|e| RemoteError::op(e.to_string()))?;
                }
                Ok((Box::new(f), offset))
            }
            RemoteFs::Scp(s) => {
                let (ch, st) = s.sess.scp_recv(path).map_err(|e| s.scp_error(e, path))?;
                Ok((Box::new(ScpReader { ch, remaining: st.size() }), 0))
            }
        }
    }

    /// Crée (ou tronque) un fichier de `size` octets, à écrire ensuite.
    pub fn create(&self, path: &Path, perm: u32, size: u64, mtime: Option<i64>) -> Result<RemoteWriter, RemoteError> {
        match self {
            RemoteFs::Sftp(s) => {
                let f = s.open_mode(path, OpenFlags::WRITE | OpenFlags::TRUNCATE, (perm & 0o777) as i32, OpenType::File)?;
                Ok(RemoteWriter::Sftp(f))
            }
            RemoteFs::Scp(s) => {
                let t = mtime.filter(|t| *t >= 0).map(|t| (t as u64, t as u64));
                let ch = s.sess.scp_send(path, (perm & 0o777) as i32, size, t).map_err(|e| s.scp_error(e, path))?;
                Ok(RemoteWriter::Scp { ch, remaining: size })
            }
        }
    }
}

/// Accès par SCP et commandes du shell.
pub struct Scp {
    pub sess: Session,
}

impl Scp {
    /// Lance `script` par `sh -c` ; renvoie la sortie standard, ou l'erreur
    /// (message d'erreur de la commande) si elle échoue.
    pub fn run(&self, script: &str) -> Result<String, RemoteError> {
        let mut ch = self.sess.channel_session()?;
        ch.exec(&format!("sh -c {}", sh_quote(script)))?;
        let mut out = Vec::new();
        ch.read_to_end(&mut out).map_err(|e| RemoteError { lost: true, msg: e.to_string() })?;
        let mut err = String::new();
        let _ = ch.stderr().read_to_string(&mut err);
        let _ = ch.wait_close();
        let status = ch.exit_status().unwrap_or(-1);
        if status != 0 {
            let msg = err.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string);
            return Err(RemoteError::op(msg.unwrap_or_else(|| format!("commande en échec (code {status})"))));
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn scp_error(&self, e: ssh2::Error, path: &Path) -> RemoteError {
        if ssh::is_connection_error(&e) {
            return e.into();
        }
        let present = self.run("command -v scp >/dev/null 2>&1").is_ok();
        RemoteError::op(if present {
            format!("{} : transfert scp refusé ({})", path.display(), ssh::describe(&e))
        } else {
            "la commande scp est absente du serveur : choisissez SFTP dans la fiche du serveur".into()
        })
    }

    /// Dossier personnel ; vérifie aussi que `scp` est présent.
    pub fn home(&self) -> Result<PathBuf, RemoteError> {
        let out = self.run("command -v scp >/dev/null 2>&1 || { echo 'scp absent' >&2; exit 9; }; pwd").map_err(|e| {
            if e.msg.contains("scp absent") {
                RemoteError::op("la commande scp est absente du serveur : choisissez SFTP dans la fiche du serveur")
            } else {
                e
            }
        })?;
        Ok(PathBuf::from(out.trim()))
    }

    fn list(&self, dir: &Path) -> Result<Vec<FileEntry>, RemoteError> {
        let script = format!(
            "cd -- {d} || exit 1\n\
             if stat -c %f . >/dev/null 2>&1; then echo @S\n\
             for f in .* *; do case \"$f\" in .|..) continue;; esac\n\
             [ -e \"$f\" ] || [ -L \"$f\" ] || continue\n\
             if [ -d \"$f\" ]; then d=1; else d=0; fi\n\
             printf '%s ' \"$d\"; stat -c '%f %s %Y %n' -- \"$f\"; done\n\
             else echo @L; ls -la; fi",
            d = q(dir)
        );
        let out = self.run(&script)?;
        Ok(parse_listing(&out, dir, chrono::Utc::now().timestamp()))
    }

    fn stat(&self, path: &Path) -> Result<Option<Meta>, RemoteError> {
        let p = q(path);
        let script = format!(
            "if [ -e {p} ] || [ -L {p} ]; then if [ -d {p} ]; then d=1; else d=0; fi\n\
             if s=$(stat -c '%f %s %Y %n' -- {p} 2>/dev/null); then echo \"@S $d $s\"; else echo \"@L $d\"; ls -ld -- {p}; fi\n\
             else echo @NONE; fi"
        );
        let out = self.run(&script)?;
        Ok(parse_stat(&out, chrono::Utc::now().timestamp()))
    }
}

/// Ligne `d mode_hex taille mtime nom` (sortie de `stat -c`).
fn parse_stat_line(line: &str) -> Option<(String, Meta)> {
    let mut it = line.splitn(5, ' ');
    let d = it.next()? == "1";
    let mode = u32::from_str_radix(it.next()?, 16).ok()?;
    let size = it.next()?.parse().ok()?;
    let mtime = it.next()?.parse().ok();
    let name = it.next()?.to_string();
    let is_link = mode & S_IFMT == S_IFLNK;
    Some((name, Meta { is_dir: d, is_link, size: if d { 0 } else { size }, mtime, mode: Some(mode) }))
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Bits de mode d'après `drwxr-xr-x`.
fn mode_of(perms: &str) -> Option<u32> {
    let b = perms.as_bytes();
    if b.len() < 10 {
        return None;
    }
    let kind = match b[0] {
        b'd' => S_IFDIR,
        b'l' => S_IFLNK,
        b'-' => S_IFREG,
        b'c' => 0o020000,
        b'b' => 0o060000,
        b'p' => 0o010000,
        b's' => 0o140000,
        _ => return None,
    };
    let mut m = 0u32;
    for (i, &c) in b[1..10].iter().enumerate() {
        let bit = 1 << (8 - i);
        match c {
            b'-' => {}
            b'S' | b'T' => {}
            _ => m |= bit,
        }
        // setuid / setgid / sticky.
        match (i, c) {
            (2, b's' | b'S') => m |= 0o4000,
            (5, b's' | b'S') => m |= 0o2000,
            (8, b't' | b'T') => m |= 0o1000,
            _ => {}
        }
        if matches!(c, b'S' | b'T') {
            m &= !bit;
        }
    }
    Some(kind | m)
}

/// Date de `ls -l` : `Dec  9 10:43` (année en cours, ou passée si cette date
/// est à venir) ou `Dec  9  2024`. Précision : la minute, ou le jour.
fn ls_time(month: &str, day: &str, time_or_year: &str, now: i64) -> Option<i64> {
    use chrono::{Datelike, NaiveDate, TimeZone, Utc};
    let m = MONTHS.iter().position(|x| *x == month)? as u32 + 1;
    let d: u32 = day.parse().ok()?;
    let now_dt = Utc.timestamp_opt(now, 0).single()?;
    let (year, h, min) = match time_or_year.split_once(':') {
        Some((h, mi)) => (now_dt.year(), h.parse().ok()?, mi.parse().ok()?),
        None => (time_or_year.parse().ok()?, 0, 0),
    };
    let t = NaiveDate::from_ymd_opt(year, m, d)?.and_hms_opt(h, min, 0)?.and_utc().timestamp();
    // « Dec 31 23:59 » lu en janvier : c'était l'an dernier.
    if time_or_year.contains(':') && t > now + 86_400 {
        return Some(NaiveDate::from_ymd_opt(year - 1, m, d)?.and_hms_opt(h, min, 0)?.and_utc().timestamp());
    }
    Some(t)
}

/// Ligne de `ls -l` : (nom, description). Lignes de total et noms `.`/`..` : `None`.
fn parse_ls_line(line: &str, now: i64) -> Option<(String, Meta)> {
    // Champs : droits, liens, propriétaire, groupe, taille, mois, jour, heure/année, nom.
    let mut rest = line;
    let mut fields = Vec::with_capacity(8);
    for _ in 0..8 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        fields.push(&rest[..end]);
        rest = &rest[end..];
    }
    let name_part = rest.strip_prefix(' ').unwrap_or(rest).trim_start();
    let mode = mode_of(fields[0])?;
    // Périphérique (« 4, 64 » au lieu de la taille) : décalage d'un champ.
    let (size, month, day, tm, name_part) = if fields[4].ends_with(',') {
        let mut r = name_part;
        r = r.trim_start();
        let end = r.find(char::is_whitespace)?;
        let tm2 = &r[..end];
        (0, fields[6], fields[7], tm2, r[end..].trim_start())
    } else {
        (fields[4].parse().ok()?, fields[5], fields[6], fields[7], name_part)
    };
    let is_link = mode & S_IFMT == S_IFLNK;
    let name = if is_link { name_part.split(" -> ").next().unwrap_or(name_part) } else { name_part };
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    let is_dir = mode & S_IFMT == S_IFDIR;
    let mtime = ls_time(month, day, tm, now);
    Some((name.to_string(), Meta { is_dir, is_link, size: if is_dir { 0 } else { size }, mtime, mode: Some(mode) }))
}

/// Sortie du script de liste : `@S` puis des lignes `stat`, ou `@L` puis `ls -la`.
fn parse_listing(out: &str, dir: &Path, now: i64) -> Vec<FileEntry> {
    let mut lines = out.lines();
    let mode = lines.next().unwrap_or("");
    let parse: fn(&str, i64) -> Option<(String, Meta)> =
        if mode == "@S" { |l, _| parse_stat_line(l) } else { parse_ls_line };
    lines
        .filter_map(|l| parse(l, now))
        .map(|(name, m)| FileEntry {
            path: dir.join(&name),
            name,
            is_dir: m.is_dir,
            is_link: m.is_link,
            size: m.size,
            mtime: m.mtime,
            mode: m.mode,
        })
        .collect()
}

fn parse_stat(out: &str, now: i64) -> Option<Meta> {
    let mut lines = out.lines();
    let first = lines.next()?;
    if let Some(rest) = first.strip_prefix("@S ") {
        return parse_stat_line(rest).map(|(_, m)| m);
    }
    if let Some(d) = first.strip_prefix("@L ") {
        let (_, mut m) = parse_ls_line(lines.next()?, now)?;
        // `ls -ld` d'un lien : `[ -d ]` sait s'il mène à un dossier.
        m.is_dir = d.trim() == "1";
        return Some(m);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_765_272_000; // 2025-12-09 09:20 UTC

    #[test]
    fn stat_listing() {
        let out = "@S\n1 41ed 4096 1765200000 src\n0 81a4 45 1765100000 nginx conf.txt\n\
                   0 a1ff 7 1765000000 lien\n1 a1ff 9 1765000000 vers-dossier\nligne illisible\n";
        let e = parse_listing(out, Path::new("/srv"), NOW);
        assert_eq!(e.len(), 4);
        assert!(e[0].is_dir && e[0].size == 0 && e[0].path == Path::new("/srv/src"));
        assert_eq!((e[1].name.as_str(), e[1].size, e[1].mtime), ("nginx conf.txt", 45, Some(1_765_100_000)));
        assert!(e[2].is_link && !e[2].is_dir);
        assert!(e[3].is_link && e[3].is_dir, "lien vers un dossier");
        assert_eq!(e[1].mode, Some(0o100644));
    }

    #[test]
    fn ls_listing_gnu_and_busybox() {
        let gnu = "@L\ntotal 12\ndrwxr-xr-x 3 moi moi 4096 Dec  9 08:51 .\ndrwxr-xr-x 9 moi moi 4096 Dec  1  2024 ..\n\
                   -rw-r--r-- 1 moi moi   45 Dec  9 08:51 nginx.conf\n-rwsr-xr-x 1 root root 1000 Jan 31  2024 a b\n\
                   lrwxrwxrwx 1 moi moi    7 Dec 10 23:59 lien -> cible\ncrw-rw-rw- 1 root root 1, 3 Dec  1 10:00 null\n";
        let e = parse_listing(gnu, Path::new("/x"), NOW);
        let names: Vec<&str> = e.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["nginx.conf", "a b", "lien", "null"]);
        assert_eq!(e[0].size, 45);
        assert_eq!(e[0].mtime, Some(1_765_270_260), "9 déc. 08:51 de l'année en cours");
        assert_eq!(e[1].mode, Some(0o104755), "setuid");
        assert_eq!(e[1].mtime, Some(1_706_659_200), "31 janv. 2024");
        // « Dec 10 23:59 » est dans plus d'un jour : l'an dernier.
        assert!(e[2].mtime.unwrap() < NOW - 300 * 86_400);
        assert!(e[2].is_link);
        assert!(!Meta::of(&e[3]).is_regular(), "périphérique ignoré");
        let busybox = "@L\n-rw-r--r--    1 root     root           123 Nov  3 12:00 config\n";
        let e = parse_listing(busybox, Path::new("/etc"), NOW);
        assert_eq!((e[0].name.as_str(), e[0].size), ("config", 123));
    }

    #[test]
    fn single_stat() {
        assert_eq!(parse_stat("@NONE\n", NOW), None);
        let m = parse_stat("@S 0 81ed 10 1765000000 ./f\n", NOW).unwrap();
        assert_eq!((m.size, m.mode, m.is_dir), (10, Some(0o100755), false));
        let m = parse_stat("@L 1\nlrwxrwxrwx 1 r r 4 Dec  1  2024 d -> /tmp\n", NOW).unwrap();
        assert!(m.is_dir && m.is_link);
        assert_eq!(sh_quote("l'été -x"), "'l'\\''été -x'");
    }
}
