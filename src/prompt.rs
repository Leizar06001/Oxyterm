//! Questions posées à l'utilisateur par les threads réseau (mot de passe, clé
//! d'hôte inconnue, fichier déjà existant…). Le thread envoie une
//! [`PromptRequest`] puis attend la réponse ; si la demande est abandonnée
//! (onglet fermé), la réponse vaut [`PromptReply::Cancel`].

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Debug, Clone)]
pub struct HostKeyInfo {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint: String,
    /// Types de clés déjà connus pour cet hôte (autre algorithme).
    pub other_types: Vec<String>,
    pub known_hosts: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ConflictInfo {
    /// Libellés des deux côtés, par exemple « Local (source) ».
    pub src_label: String,
    pub dst_label: String,
    pub dest: String,
    pub src_size: u64,
    pub src_mtime: Option<i64>,
    pub dst_size: u64,
    pub dst_mtime: Option<i64>,
    /// Le fichier distant a changé depuis son ouverture pour édition.
    pub changed_remotely: bool,
}

#[derive(Debug, Clone)]
pub enum PromptKind {
    /// Saisie masquée (mot de passe, phrase de passe).
    Secret { title: String, message: String },
    /// Authentification « keyboard-interactive » (OTP, 2FA…) : (libellé, écho).
    KeyboardInteractive {
        title: String,
        instructions: String,
        prompts: Vec<(String, bool)>,
    },
    HostKey(HostKeyInfo),
    Conflict(ConflictInfo),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    AcceptAndSave,
    AcceptOnce,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Overwrite,
    Skip,
    OverwriteAll,
    SkipAll,
    Cancel,
}

#[derive(Debug, Clone)]
pub enum PromptReply {
    Text(Vec<String>),
    HostKey(HostKeyDecision),
    Conflict(ConflictChoice),
    Cancel,
}

pub struct PromptRequest {
    pub kind: PromptKind,
    reply: Sender<PromptReply>,
}

impl PromptRequest {
    pub fn new(kind: PromptKind) -> (Self, Receiver<PromptReply>) {
        let (tx, rx) = mpsc::channel();
        (Self { kind, reply: tx }, rx)
    }

    pub fn answer(self, reply: PromptReply) {
        let _ = self.reply.send(reply);
    }
}

impl std::fmt::Debug for PromptRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptRequest").field("kind", &self.kind).finish()
    }
}

/// Canal par lequel le code réseau interroge l'utilisateur.
pub trait Prompter: Send + Sync {
    /// Bloque jusqu'à la réponse.
    fn ask(&self, kind: PromptKind) -> PromptReply;
    /// Message d'état informatif (« Connexion… », « Authentification… »).
    fn status(&self, _msg: &str) {}
}
