//! Entrées de fichiers (locales ou distantes) et utilitaires d'affichage.

use std::cmp::Ordering;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    /// Vrai aussi pour un lien symbolique pointant vers un dossier.
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    /// Secondes depuis l'epoch Unix.
    pub mtime: Option<i64>,
    /// Bits de mode Unix complets (type + droits) quand ils sont connus.
    pub mode: Option<u32>,
}

impl FileEntry {
    pub fn is_hidden(&self) -> bool {
        self.name.starts_with('.')
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    Mode,
}

pub fn sort_entries(entries: &mut [FileEntry], key: SortKey, ascending: bool) {
    entries.sort_by(|a, b| {
        // Les dossiers toujours en premier.
        let dirs = b.is_dir.cmp(&a.is_dir);
        if dirs != Ordering::Equal {
            return dirs;
        }
        let ord = match key {
            SortKey::Name => natural_cmp(&a.name, &b.name),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Modified => a.mtime.cmp(&b.mtime),
            SortKey::Mode => a.mode.cmp(&b.mode),
        }
        .then_with(|| natural_cmp(&a.name, &b.name));
        if ascending { ord } else { ord.reverse() }
    });
}

/// Comparaison insensible à la casse où « fichier2 » < « fichier10 ».
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.peek().copied().filter(char::is_ascii_digit) {
                    na.push(c);
                    ai.next();
                }
                let mut nb = String::new();
                while let Some(c) = bi.peek().copied().filter(char::is_ascii_digit) {
                    nb.push(c);
                    bi.next();
                }
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

/// Liste un dossier local. Les liens symboliques sont suivis pour savoir s'ils
/// désignent un dossier.
pub fn list_local(dir: &Path) -> io::Result<Vec<FileEntry>> {
    let mut out = Vec::new();
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let path = item.path();
        let Ok(lmeta) = fs::symlink_metadata(&path) else { continue };
        let is_link = lmeta.file_type().is_symlink();
        let meta = if is_link {
            fs::metadata(&path).unwrap_or(lmeta)
        } else {
            lmeta
        };
        out.push(FileEntry {
            name: item.file_name().to_string_lossy().into_owned(),
            path,
            is_dir: meta.is_dir(),
            is_link,
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime: Some(meta.mtime()),
            mode: Some(meta.permissions().mode()),
        });
    }
    Ok(out)
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["Ko", "Mo", "Go", "To", "Po"];
    if bytes < 1024 {
        return format!("{bytes} o");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit]).replace('.', ",")
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

pub fn format_time(secs: Option<i64>) -> String {
    use chrono::{Local, TimeZone};
    match secs.and_then(|s| Local.timestamp_opt(s, 0).single()) {
        Some(dt) => dt.format("%d/%m/%Y %H:%M").to_string(),
        None => String::new(),
    }
}

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "--:--".into();
    }
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// `drwxr-xr-x` à partir des bits de mode.
pub fn format_mode(mode: Option<u32>, is_dir: bool, is_link: bool) -> String {
    let Some(m) = mode else { return String::new() };
    let kind = match m & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        0o100000 => '-',
        _ if is_link => 'l',
        _ if is_dir => 'd',
        _ => '-',
    };
    let mut s = String::with_capacity(10);
    s.push(kind);
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (i, (bit, c)) in bits.iter().enumerate() {
        let set = m & bit != 0;
        let special = match i {
            2 => m & 0o4000 != 0,
            5 => m & 0o2000 != 0,
            8 => m & 0o1000 != 0,
            _ => false,
        };
        s.push(match (set, special, i) {
            (true, true, 8) => 't',
            (false, true, 8) => 'T',
            (true, true, _) => 's',
            (false, true, _) => 'S',
            (true, false, _) => *c,
            (false, false, _) => '-',
        });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 o");
        assert_eq!(format_size(1536), "1,5 Ko");
        assert_eq!(format_size(50 * 1024 * 1024), "50 Mo");
    }

    #[test]
    fn modes() {
        assert_eq!(format_mode(Some(0o040755), true, false), "drwxr-xr-x");
        assert_eq!(format_mode(Some(0o100644), false, false), "-rw-r--r--");
        assert_eq!(format_mode(Some(0o041777), true, false), "drwxrwxrwt");
        assert_eq!(format_mode(Some(0o104755), false, false), "-rwsr-xr-x");
    }

    #[test]
    fn natural() {
        let mut v = vec!["f10", "F2", "f1", "a"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["a", "f1", "F2", "f10"]);
    }
}
