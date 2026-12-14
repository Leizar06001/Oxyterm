//! Clés SSH : création d'une paire Ed25519 et installation de la clé
//! publique sur un serveur (comme `ssh-copy-id`), puis vérification qu'une
//! connexion par cette seule clé fonctionne.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use ssh_key::{HashAlg, LineEnding, PrivateKey, private::Ed25519Keypair};
use ssh2::{OpenFlags, OpenType};

use crate::config::AuthMethod;
use crate::prompt::Prompter;
use crate::remote::{RemoteFs, Scp, sh_quote};
use crate::ssh::{self, AuthCache, ConnectParams};

/// Paire créée.
#[derive(Debug, Clone)]
pub struct NewKey {
    pub private: PathBuf,
    pub public: PathBuf,
    /// Ligne de la clé publique (`ssh-ed25519 AAAA… commentaire`).
    pub public_line: String,
    pub fingerprint: String,
}

/// Nom de fichier proposé pour une nouvelle clé.
pub const DEFAULT_NAME: &str = "id_ed25519_oxyterm";

fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.contains(['/', '\\']) || name.starts_with('.') || name.ends_with(".pub") {
        bail!("Nom de fichier invalide : « {name} »");
    }
    Ok(())
}

/// Crée une paire Ed25519 `dir/name` et `dir/name.pub`. Refuse d'écraser un
/// fichier existant. Avec une phrase de passe, la clé privée est chiffrée
/// (format OpenSSH, bcrypt + AES-256).
pub fn generate(dir: &Path, name: &str, comment: &str, passphrase: Option<&str>) -> Result<NewKey> {
    check_name(name)?;
    let private = dir.join(name);
    let public = dir.join(format!("{name}.pub"));
    for p in [&private, &public] {
        if p.exists() {
            bail!("{} existe déjà : choisissez un autre nom (aucune clé n'est jamais écrasée).", p.display());
        }
    }
    crate::sys::create_private_dir(dir, true).with_context(|| format!("Création de {}", dir.display()))?;

    let seed: [u8; 32] = crate::sys::random_bytes(32)
        .context("Générateur aléatoire du système")?
        .try_into()
        .map_err(|_| anyhow!("Générateur aléatoire du système"))?;
    let mut key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    key.set_comment(comment);
    let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
    let public_line = key.public_key().to_openssh().map_err(|e| anyhow!("Clé publique : {e}"))?;
    if let Some(pass) = passphrase.filter(|p| !p.is_empty()) {
        key = key.encrypt(&mut ssh_key::rand_core::OsRng, pass).map_err(|e| anyhow!("Chiffrement de la clé : {e}"))?;
    }
    let text = key.to_openssh(LineEnding::LF).map_err(|e| anyhow!("Clé privée : {e}"))?;

    let mut f = crate::sys::private_file()
        .write(true)
        .create_new(true)
        .open(&private)
        .with_context(|| format!("Écriture de {}", private.display()))?;
    f.write_all(text.as_bytes()).with_context(|| format!("Écriture de {}", private.display()))?;
    fs::write(&public, format!("{public_line}\n")).with_context(|| format!("Écriture de {}", public.display()))?;
    Ok(NewKey { private, public, public_line, fingerprint })
}

/// Clés existantes de `dir` (une clé privée accompagnée de son `.pub`).
pub fn existing(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut keys: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "pub"))
        .map(|p| p.with_extension(""))
        .filter(|p| p.is_file())
        .collect();
    keys.sort();
    keys
}

/// Ligne de la clé publique qui accompagne une clé privée (`clé.pub`).
pub fn public_line_of(private: &Path) -> Result<String> {
    let mut name = private.as_os_str().to_owned();
    name.push(".pub");
    let path = PathBuf::from(name);
    let text = fs::read_to_string(&path).with_context(|| format!("Clé publique introuvable : {}", path.display()))?;
    let line = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'));
    line.map(str::to_string).ok_or_else(|| anyhow!("{} est vide", path.display()))
}

/// Partie base64 d'une ligne de clé publique (ce qui identifie la clé).
fn key_blob(line: &str) -> Option<&str> {
    let mut fields = line.split_whitespace();
    // Des options peuvent précéder le type (`command="…" ssh-ed25519 AAAA…`).
    while let Some(f) = fields.next() {
        if f.starts_with("ssh-") || f.starts_with("ecdsa-") || f.starts_with("sk-") {
            return fields.next();
        }
    }
    None
}

/// Ajoute la clé à `authorized_keys` sur le serveur (dossier créé en 0700,
/// fichier en 0600). Renvoie `false` si elle y était déjà.
pub fn install(fs: &RemoteFs, authorized_keys: &Path, public_line: &str) -> Result<bool> {
    let blob = key_blob(public_line).ok_or_else(|| anyhow!("Ligne de clé publique invalide"))?;
    let sftp = match fs {
        RemoteFs::Sftp(s) => s,
        RemoteFs::Scp(s) => return install_by_shell(s, authorized_keys, public_line, blob),
    };
    let describe = |e: ssh2::Error| ssh::describe(&e);
    if let Some(dir) = authorized_keys.parent()
        && sftp.stat(dir).is_err()
    {
        sftp.mkdir(dir, 0o700).map_err(|e| anyhow!("Création de {} : {}", dir.display(), describe(e)))?;
    }
    let mut existing = String::new();
    if let Ok(mut f) = sftp.open(authorized_keys) {
        f.read_to_string(&mut existing).map_err(|e| anyhow!("Lecture de {} : {e}", authorized_keys.display()))?;
    }
    if existing.lines().any(|l| key_blob(l) == Some(blob)) {
        return Ok(false);
    }
    let mut f = sftp
        .open_mode(authorized_keys, OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::APPEND, 0o600, OpenType::File)
        .map_err(|e| anyhow!("Écriture de {} : {}", authorized_keys.display(), describe(e)))?;
    f.seek(SeekFrom::Start(existing.len() as u64)).map_err(|e| anyhow!("Écriture de {} : {e}", authorized_keys.display()))?;
    let mut text = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(public_line.trim());
    text.push('\n');
    f.write_all(text.as_bytes()).map_err(|e| anyhow!("Écriture de {} : {e}", authorized_keys.display()))?;
    drop(f);
    // Droits stricts : sshd refuse souvent un fichier lisible par d'autres.
    let mut st = sftp.stat(authorized_keys).map_err(|e| anyhow!("{}", describe(e)))?;
    st.perm = Some(0o600);
    sftp.setstat(authorized_keys, st).map_err(|e| anyhow!("Droits de {} : {}", authorized_keys.display(), describe(e)))?;
    Ok(true)
}

/// Installation par des commandes du shell (serveur sans SFTP).
fn install_by_shell(scp: &Scp, authorized_keys: &Path, public_line: &str, blob: &str) -> Result<bool> {
    let file = sh_quote(&crate::rpath::text(authorized_keys));
    let dir = authorized_keys.parent().map(|d| sh_quote(&crate::rpath::text(d))).unwrap_or_else(|| "'.'".into());
    let script = format!(
        "umask 077; [ -d {dir} ] || mkdir -p -- {dir} || exit 1\n\
         if [ -f {file} ] && grep -qF -- {b} {file}; then echo present; exit 0; fi\n\
         if [ -s {file} ] && [ \"$(tail -c 1 {file} | od -An -c | tr -d ' ')\" != '\\n' ]; then echo >> {file}; fi\n\
         printf '%s\\n' {line} >> {file} && chmod 600 -- {file} && echo added",
        b = sh_quote(blob),
        line = sh_quote(public_line.trim()),
    );
    let out = scp.run(&script).map_err(|e| anyhow!("Écriture de {} : {e}", authorized_keys.display()))?;
    Ok(out.trim() == "added")
}

/// Résultat d'une installation.
#[derive(Debug)]
pub struct Installed {
    /// La clé a été ajoutée (sinon elle y était déjà).
    pub added: bool,
    /// Connexion par la seule clé : réussie, ou l'erreur.
    pub verified: Result<(), String>,
}

/// Se connecte au serveur (identifiants habituels, questions posées par
/// `prompter`), ajoute la clé à `authorized_keys` (par défaut
/// `~/.ssh/authorized_keys` du compte distant), puis vérifie qu'une
/// connexion par cette seule clé fonctionne.
pub fn install_and_verify(
    params: &ConnectParams,
    cache: &AuthCache,
    prompter: &dyn Prompter,
    private_key: &Path,
    passphrase: Option<&str>,
    authorized_keys: Option<&Path>,
) -> Result<Installed> {
    let public_line = public_line_of(private_key)?;
    let conn = ssh::connect(params, cache, prompter)?;
    let target = authorized_keys.map(Path::to_path_buf).unwrap_or_else(|| crate::rpath::join(&conn.home, ".ssh/authorized_keys"));
    prompter.status(&format!("Ajout de la clé dans {}…", target.display()));
    let added = install(&conn.fs, &target, &public_line)?;
    let _ = conn.session.disconnect(None, "Clé installée", None);
    drop(conn);

    prompter.status("Vérification de la connexion par la clé…");
    let mut check = params.clone();
    check.profile.auth = AuthMethod::Key;
    check.profile.key_path = Some(private_key.to_path_buf());
    if let Some(p) = passphrase.filter(|p| !p.is_empty()) {
        cache.set_passphrase(Some(p.to_string()));
    }
    let verified = match ssh::connect_session(&check, cache, prompter) {
        Ok(sess) => {
            let _ = sess.disconnect(None, "Vérification terminée", None);
            Ok(())
        }
        Err(e) => Err(format!("{e:#}")),
    };
    Ok(Installed { added, verified })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keys_are_valid_and_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("oxyterm-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let k = generate(&dir, "id_test", "moi@pc", None).unwrap();
        assert!(k.public_line.starts_with("ssh-ed25519 AAAA") && k.public_line.ends_with(" moi@pc"), "{}", k.public_line);
        assert!(k.fingerprint.starts_with("SHA256:"));
        let text = fs::read_to_string(&k.private).unwrap();
        assert!(text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
        let parsed = PrivateKey::from_openssh(&text).unwrap();
        assert!(!parsed.is_encrypted());
        assert_eq!(public_line_of(&k.private).unwrap(), k.public_line);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&k.private).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // Jamais d'écrasement.
        let before = fs::read(&k.private).unwrap();
        assert!(generate(&dir, "id_test", "x", None).is_err());
        assert_eq!(fs::read(&k.private).unwrap(), before);
        assert!(generate(&dir, "../evil", "x", None).is_err());

        // Chiffrée par une phrase de passe.
        let enc = generate(&dir, "id_enc", "moi@pc", Some("phrase")).unwrap();
        let parsed = PrivateKey::from_openssh(fs::read_to_string(&enc.private).unwrap()).unwrap();
        assert!(parsed.is_encrypted());
        assert!(parsed.decrypt("phrase").is_ok());
        assert_eq!(existing(&dir), vec![dir.join("id_enc"), dir.join("id_test")]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_blob_ignores_options_and_comment() {
        assert_eq!(key_blob("ssh-ed25519 AAAAC3 moi@pc"), Some("AAAAC3"));
        assert_eq!(key_blob("from=\"10.0.0.0/8\" ssh-rsa AAAAB3 x"), Some("AAAAB3"));
        assert_eq!(key_blob("# commentaire"), None);
    }
}
