//! Mots de passe et phrases de passe mémorisés à la demande dans le trousseau
//! du système : Secret Service sous Linux (GNOME Keyring, KWallet…),
//! Trousseau sous macOS, Gestionnaire d'identification sous Windows. Jamais
//! dans le fichier de configuration.
//!
//! Les appels au trousseau peuvent bloquer (déverrouillage demandé à
//! l'utilisateur) : ils se font depuis les threads réseau, jamais depuis
//! l'interface.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const SERVICE: &str = "oxyterm";

/// Ce qui est mémorisé.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretId {
    /// Mot de passe d'un utilisateur sur un serveur.
    Password { user: String, host: String, port: u16 },
    /// Phrase de passe d'une clé privée.
    Passphrase(PathBuf),
}

impl SecretId {
    pub fn password(user: &str, host: &str, port: u16) -> Self {
        SecretId::Password { user: user.to_string(), host: host.trim().to_lowercase(), port }
    }

    fn account(&self) -> String {
        match self {
            SecretId::Password { user, host, port } => format!("password:{user}@{host}:{port}"),
            SecretId::Passphrase(path) => format!("passphrase:{}", path.display()),
        }
    }
}

enum Store {
    System,
    /// Tests et démonstrations : rien n'est écrit dans le trousseau réel.
    Memory(Mutex<HashMap<String, String>>),
}

static STORE: OnceLock<Store> = OnceLock::new();

fn store() -> &'static Store {
    STORE.get_or_init(|| {
        let memory = cfg!(test) || std::env::var("OXYTERM_KEYRING").is_ok_and(|v| v == "memory");
        if memory { Store::Memory(Mutex::default()) } else { Store::System }
    })
}

/// Utilise un trousseau en mémoire (tests, démonstrations). À appeler avant
/// tout autre accès.
pub fn use_memory_store() {
    let _ = STORE.set(Store::Memory(Mutex::default()));
    assert!(matches!(store(), Store::Memory(_)), "le trousseau du système est déjà utilisé");
}

fn memory(m: &Mutex<HashMap<String, String>>) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn entry(id: &SecretId) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, &id.account()).map_err(|e| e.to_string())
}

/// Le trousseau est-il utilisable (service présent et joignable) ?
pub fn available() -> bool {
    match store() {
        Store::Memory(_) => true,
        Store::System => keyring::Entry::store_status().is_ok(),
    }
}

pub fn load(id: &SecretId) -> Option<String> {
    match store() {
        Store::Memory(m) => memory(m).get(&id.account()).cloned(),
        Store::System => entry(id).ok()?.get_password().ok(),
    }
}

pub fn save(id: &SecretId, secret: &str) -> Result<(), String> {
    match store() {
        Store::Memory(m) => {
            memory(m).insert(id.account(), secret.to_string());
            Ok(())
        }
        Store::System => entry(id)?.set_password(secret).map_err(|e| e.to_string()),
    }
}

/// Supprime l'entrée (sans erreur si elle n'existe pas).
pub fn forget(id: &SecretId) -> Result<(), String> {
    match store() {
        Store::Memory(m) => {
            memory(m).remove(&id.account());
            Ok(())
        }
        Store::System => match entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_roundtrip() {
        let id = SecretId::password("alice", " Example.COM ", 2222);
        assert_eq!(id, SecretId::password("alice", "example.com", 2222));
        assert_eq!(load(&id), None);
        save(&id, "s3cret").unwrap();
        assert_eq!(load(&id).as_deref(), Some("s3cret"));
        let key = SecretId::Passphrase("/home/alice/.ssh/id_ed25519".into());
        assert_eq!(load(&key), None, "entrées distinctes");
        forget(&id).unwrap();
        forget(&id).unwrap();
        assert_eq!(load(&id), None);
    }
}
