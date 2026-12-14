//! Chemins sur un serveur : toujours séparés par `/`.
//!
//! Les chemins distants sont gardés dans des `PathBuf`, mais sous Windows
//! `Path::join` et `with_file_name` y mettent des `\` (`/home/moi\docs`).
//! SFTP s'en accommode (libssh2 les convertit), pas les commandes du shell
//! (mode SCP), ni `cd` dans le terminal, ni l'affichage. Tout chemin distant
//! se construit donc ici. Hors de Windows, ces fonctions reviennent à celles
//! de `Path` (un `\` y est un caractère de nom comme un autre).

use std::path::{Component, Path, PathBuf};

/// Remplace les `\` par des `/`.
fn slashes(s: &str) -> String {
    s.replace('\\', "/")
}

/// `base/rel` en texte ; un `rel` absolu remplace `base` (comme `Path::join`).
fn join_text(base: &str, rel: &str) -> String {
    if base.is_empty() || rel.starts_with('/') {
        rel.to_string()
    } else if rel.is_empty() {
        base.to_string()
    } else if base.ends_with('/') {
        format!("{base}{rel}")
    } else {
        format!("{base}/{rel}")
    }
}

/// Texte d'un chemin distant, séparé par `/`.
pub fn text(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) { slashes(&s) } else { s.into_owned() }
}

/// Le même chemin, séparé par `/` (sans effet hors de Windows).
pub fn fix(p: PathBuf) -> PathBuf {
    if cfg!(windows) { PathBuf::from(text(&p)) } else { p }
}

/// `base/rel` sur le serveur.
pub fn join(base: &Path, rel: impl AsRef<Path>) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(join_text(&text(base), &text(rel.as_ref())))
    } else {
        base.join(rel)
    }
}

/// `base/rel`, sur le serveur (`remote`) ou sur cet ordinateur.
pub fn join_on(remote: bool, base: &Path, rel: impl AsRef<Path>) -> PathBuf {
    if remote { join(base, rel) } else { base.join(rel) }
}

/// `name` dans le dossier de `path` (remplace son dernier élément).
pub fn sibling(path: &Path, name: &str) -> PathBuf {
    join(path.parent().unwrap_or(Path::new("")), name)
}

/// Résout `.` et `..` dans un chemin distant absolu (sans accès réseau). Un
/// chemin relatif est seulement remis aux `/`.
pub fn normalize(p: &Path) -> PathBuf {
    // `has_root` : sous Windows, `/home` n'est pas « absolu » (pas de lecteur).
    if !p.has_root() {
        return fix(p.to_path_buf());
    }
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(n) => parts.push(n),
            _ => {}
        }
    }
    parts.into_iter().fold(PathBuf::from("/"), |out, n| join(&out, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_join() {
        assert_eq!(slashes(r"/home/moi\docs\a b"), "/home/moi/docs/a b");
        assert_eq!(join_text("/home/moi", "docs"), "/home/moi/docs");
        assert_eq!(join_text("/", "etc"), "/etc");
        assert_eq!(join_text("/home/moi/", "docs"), "/home/moi/docs");
        assert_eq!(join_text("/home/moi", "/etc"), "/etc", "chemin absolu : remplace");
        assert_eq!(join_text("", "sub/deep"), "sub/deep");
        assert_eq!(join_text("/srv", "sub/deep"), "/srv/sub/deep");
    }

    #[test]
    fn remote_paths() {
        assert_eq!(text(&join(Path::new("/home/moi"), "docs")), "/home/moi/docs");
        assert_eq!(text(&join(Path::new("/"), "etc")), "/etc");
        assert_eq!(text(&join(&join(Path::new("/srv"), "www"), Path::new("site"))), "/srv/www/site");
        assert_eq!(text(&sibling(Path::new("/srv/a.txt"), ".a.txt.part")), "/srv/.a.txt.part");
        assert_eq!(text(&sibling(Path::new("/a.txt"), "b.txt")), "/b.txt");
        assert_eq!(text(&normalize(Path::new("/home/moi/../toi/./docs"))), "/home/toi/docs");
        assert_eq!(text(&normalize(Path::new("/../.."))), "/");
        assert_eq!(text(&normalize(Path::new("/"))), "/");
        assert_eq!(text(&normalize(Path::new("docs"))), "docs");
        // Un chemin local relatif (séparé par `\` sous Windows) posé sur un
        // dossier du serveur.
        let rel = Path::new("sub").join("deep");
        assert_eq!(text(&join(Path::new("/srv"), &rel)), "/srv/sub/deep");
        assert_eq!(join_on(false, Path::new("x"), "y"), Path::new("x").join("y"));
    }

    /// Sous Windows, les `\` laissés par `Path::join` deviennent des `/`.
    #[cfg(windows)]
    #[test]
    fn windows_separators() {
        let mixed = Path::new("/home/moi").join("docs");
        assert_eq!(mixed.to_str(), Some(r"/home/moi\docs"));
        assert_eq!(text(&mixed), "/home/moi/docs");
        assert_eq!(fix(mixed).to_str(), Some("/home/moi/docs"));
        assert_eq!(normalize(Path::new(r"/home\moi\..\toi")).to_str(), Some("/home/toi"));
        assert_eq!(join(Path::new(r"/srv\www"), r"a\b").to_str(), Some("/srv/www/a/b"));
    }
}
