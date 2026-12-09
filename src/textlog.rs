//! Journal de session en texte brut : ce qu'affiche un terminal, sans les
//! séquences d'échappement (couleurs, déplacements du curseur, titres…).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Text,
    Esc,
    /// `ESC (` et semblables : un octet de plus à ignorer.
    EscArg,
    Csi,
    /// OSC, DCS… jusqu'à BEL ou `ESC \`.
    Str,
    StrEsc,
}

/// Retire les séquences d'échappement, ligne par ligne : un retour chariot
/// seul (barre de progression) recommence la ligne, un retour arrière
/// efface le caractère précédent.
#[derive(Debug)]
pub struct Stripper {
    state: State,
    line: Vec<u8>,
}

impl Default for Stripper {
    fn default() -> Self {
        Self { state: State::Text, line: Vec::new() }
    }
}

impl Stripper {
    /// Traite `data` ; les lignes terminées sont ajoutées à `out`.
    pub fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) {
        for &b in data {
            self.state = match (self.state, b) {
                (State::Text, 0x1b) => State::Esc,
                (State::Text, b'\n') => {
                    self.line.retain(|&b| b != b'\r');
                    out.append(&mut self.line);
                    out.push(b'\n');
                    State::Text
                }
                (State::Text, b'\r') => {
                    // CR LF habituel : la ligne est gardée jusqu'au LF ; CR seul :
                    // la suite la réécrit (voir `pending_cr`).
                    self.line.push(b'\r');
                    State::Text
                }
                (State::Text, 0x08) => {
                    // Retour arrière : retire un caractère UTF-8 entier.
                    while let Some(c) = self.line.pop() {
                        if c & 0xC0 != 0x80 {
                            break;
                        }
                    }
                    State::Text
                }
                (State::Text, b'\t') => {
                    self.push(b'\t');
                    State::Text
                }
                (State::Text, c) if c < 0x20 || c == 0x7f => State::Text,
                (State::Text, c) => {
                    self.push(c);
                    State::Text
                }
                (State::Esc, b'[') => State::Csi,
                (State::Esc, b']' | b'P' | b'X' | b'^' | b'_') => State::Str,
                (State::Esc, b'(' | b')' | b'*' | b'+' | b'#' | b'%') => State::EscArg,
                (State::Esc, _) | (State::EscArg, _) => State::Text,
                (State::Csi, 0x40..=0x7e) => State::Text,
                (State::Csi, _) => State::Csi,
                (State::Str, 0x07) => State::Text,
                (State::Str, 0x1b) => State::StrEsc,
                (State::Str, _) => State::Str,
                (State::StrEsc, b'\\') => State::Text,
                (State::StrEsc, _) => State::Str,
            };
        }
    }

    /// Ajoute un caractère visible ; après un CR seul, la ligne repart de zéro.
    fn push(&mut self, c: u8) {
        if let Some(cr) = self.line.iter().rposition(|&b| b == b'\r') {
            self.line.drain(..=cr);
        }
        self.line.push(c);
    }

    /// Ligne en cours (à la fermeture du journal).
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        self.line.retain(|&b| b != b'\r');
        out.append(&mut self.line);
    }
}

/// Fichier journal ouvert.
pub struct TextLog {
    pub path: PathBuf,
    file: BufWriter<File>,
    strip: Stripper,
}

impl TextLog {
    /// Crée `dir/<préfixe>-<nom>-AAAAMMJJ-HHMMSS.log`.
    pub fn create(dir: &Path, prefix: &str, name: &str) -> std::io::Result<Self> {
        let safe: String = name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '.' { c } else { '_' })
            .collect();
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{prefix}-{safe}-{stamp}.log"));
        let file = crate::sys::private_file().write(true).create_new(true).open(&path)?;
        Ok(Self { path, file: BufWriter::new(file), strip: Stripper::default() })
    }

    pub fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        let mut out = Vec::new();
        self.strip.feed(data, &mut out);
        self.file.write_all(&out)
    }

    pub fn flush(&mut self) {
        let _ = self.file.flush();
    }
}

impl Drop for TextLog {
    fn drop(&mut self) {
        let mut out = Vec::new();
        self.strip.finish(&mut out);
        let _ = self.file.write_all(&out);
        let _ = self.file.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(chunks: &[&[u8]]) -> String {
        let mut s = Stripper::default();
        let mut out = Vec::new();
        for c in chunks {
            s.feed(c, &mut out);
        }
        s.finish(&mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn colors_titles_and_cursor_moves_are_removed() {
        let raw: &[u8] = b"\x1b]0;moi@srv: ~\x07\x1b[01;32mmoi@srv\x1b[00m:~$ ls\r\n\x1b[0m\x1b[01;34mdossier\x1b[0m  f\xc3\xa9\r\n";
        assert_eq!(strip(&[raw]), "moi@srv:~$ ls\ndossier  fé\n");
        // Séquence coupée entre deux lectures.
        assert_eq!(strip(&[b"a\x1b[3", b"1mb\x1b]2;t", b"itre\x1b\\c\n"]), "abc\n");
        // Jeu de caractères, mode application.
        assert_eq!(strip(&[b"\x1b(B\x1b=x\n"]), "x\n");
    }

    #[test]
    fn progress_bars_and_backspace() {
        assert_eq!(strip(&[b"10%\r50%\r100%\r\n"]), "100%\n");
        assert_eq!(strip(&[b"lz\x08s -l\n"]), "ls -l\n");
        assert_eq!(strip(&[b"\xc3\xa9\x08e\n"]), "e\n", "retour arrière sur un caractère accentué");
        assert_eq!(strip(&[b"fin sans retour"]), "fin sans retour");
    }

    #[test]
    fn log_file_is_private_and_named() {
        let dir = std::env::temp_dir().join(format!("oxyterm-textlog-{}", std::process::id()));
        let mut log = TextLog::create(&dir, "ssh", "web prod/1").unwrap();
        log.write(b"\x1b[1mok\x1b[0m\r\n").unwrap();
        let path = log.path.clone();
        drop(log);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("ssh-web_prod_1-") && name.ends_with(".log"), "{name}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ok\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
