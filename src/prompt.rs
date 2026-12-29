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
    /// Hôte déjà connu avec une autre clé du même type : la machine a changé,
    /// ou la connexion est interceptée. Accepter remplace l'ancienne clé.
    pub changed: Option<ChangedKey>,
}

#[derive(Debug, Clone)]
pub struct ChangedKey {
    /// Empreinte de la clé enregistrée.
    pub old_fingerprint: String,
    /// Sa ligne dans `known_hosts` (1 = première).
    pub line: usize,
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
    /// Saisie masquée (mot de passe, phrase de passe). `can_remember` :
    /// proposer de la mémoriser dans le trousseau du système.
    Secret { title: String, message: String, can_remember: bool },
    /// Authentification « keyboard-interactive » (OTP, 2FA…) : (libellé, écho).
    /// `can_remember` : un seul champ, de mot de passe.
    KeyboardInteractive {
        title: String,
        instructions: String,
        prompts: Vec<(String, bool)>,
        can_remember: bool,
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
    /// Saisie validée avec « Mémoriser » coché.
    TextRemember(Vec<String>),
    HostKey(HostKeyDecision),
    Conflict(ConflictChoice),
    Cancel,
}

impl PromptReply {
    /// Saisie et choix « Mémoriser », pour une réponse de saisie.
    pub fn into_text(self) -> Option<(Vec<String>, bool)> {
        match self {
            PromptReply::Text(v) => Some((v, false)),
            PromptReply::TextRemember(v) => Some((v, true)),
            _ => None,
        }
    }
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

/// Ne pose jamais de question (« Annuler » à tout) : pour les connexions
/// d'appoint (surveillance, comparaison, transferts parallèles) qui doivent
/// se contenter des identifiants déjà donnés.
pub struct NoPrompt;

impl Prompter for NoPrompt {
    fn ask(&self, _kind: PromptKind) -> PromptReply {
        PromptReply::Cancel
    }
}

/// Canal par lequel le code réseau interroge l'utilisateur.
pub trait Prompter: Send + Sync {
    /// Bloque jusqu'à la réponse.
    fn ask(&self, kind: PromptKind) -> PromptReply;
    /// Message d'état informatif (« Connexion… », « Authentification… »).
    fn status(&self, _msg: &str) {}
}
