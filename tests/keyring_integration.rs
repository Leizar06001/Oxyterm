//! Phrase de passe mémorisée (trousseau en mémoire : le trousseau réel de
//! l'utilisateur n'est jamais touché) : enregistrée sur demande, réutilisée
//! sans question, retirée si elle est refusée.
// sshd : tests exécutés sous Linux.
#![cfg(target_os = "linux")]

mod common;

use std::path::PathBuf;
use std::sync::Mutex;

use common::{params, start_sshd};
use oxyterm::prompt::{HostKeyDecision, PromptKind, PromptReply, Prompter};
use oxyterm::secrets::{self, SecretId};
use oxyterm::ssh::{self, AuthCache};

/// Réponse donnée aux demandes de phrase de passe.
#[derive(Clone, Copy)]
enum Answer {
    Remember,
    Plain,
    Cancel,
}

struct TestPrompter {
    answer: Answer,
    /// Nombre de demandes de phrase de passe, et si « Mémoriser » était proposé.
    asked: Mutex<Vec<bool>>,
}

impl TestPrompter {
    fn new(answer: Answer) -> Self {
        Self { answer, asked: Mutex::new(Vec::new()) }
    }

    fn asked(&self) -> Vec<bool> {
        self.asked.lock().unwrap().clone()
    }
}

impl Prompter for TestPrompter {
    fn ask(&self, kind: PromptKind) -> PromptReply {
        match kind {
            PromptKind::HostKey(_) => PromptReply::HostKey(HostKeyDecision::AcceptAndSave),
            PromptKind::Secret { can_remember, .. } => {
                self.asked.lock().unwrap().push(can_remember);
                match self.answer {
                    Answer::Remember => PromptReply::TextRemember(vec!["secret".into()]),
                    Answer::Plain => PromptReply::Text(vec!["secret".into()]),
                    Answer::Cancel => PromptReply::Cancel,
                }
            }
            _ => PromptReply::Cancel,
        }
    }
}

#[test]
fn remembered_passphrase() {
    if !common::sshd_available() {
        return;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oxyterm-keyring");
    let _ = std::fs::remove_dir_all(&base);
    let server = start_sshd(&base.join("sshd"));
    let known_hosts = base.join("known_hosts");
    let p = params(&server, "client_enc", &known_hosts);
    let id = SecretId::Passphrase(server.dir.join("client_enc"));
    let connect = |answer| {
        let prompter = TestPrompter::new(answer);
        let r = ssh::connect_session(&p, &AuthCache::default(), &prompter).map(|_| ());
        (r, prompter.asked())
    };

    // Sans « Mémoriser » : rien n'est enregistré.
    let (r, asked) = connect(Answer::Plain);
    r.expect("connexion avec la phrase de passe saisie");
    assert_eq!(asked, [true], "une question, avec la case « Mémoriser »");
    assert_eq!(secrets::load(&id), None);

    // Avec « Mémoriser » : enregistrée une fois acceptée.
    let (r, asked) = connect(Answer::Remember);
    r.unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(secrets::load(&id).as_deref(), Some("secret"));

    // Connexion suivante (nouvelle session, cache vide) : aucune question.
    let (r, asked) = connect(Answer::Cancel);
    r.expect("phrase de passe reprise du trousseau");
    assert!(asked.is_empty(), "rien ne doit être demandé");

    // Phrase mémorisée périmée : retirée, puis demandée.
    secrets::save(&id, "ancienne").unwrap();
    let (r, asked) = connect(Answer::Plain);
    r.unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(secrets::load(&id), None, "la phrase refusée est retirée du trousseau");

    // Phrase périmée et saisie annulée : échec, entrée retirée quand même.
    secrets::save(&id, "ancienne").unwrap();
    let (r, _) = connect(Answer::Cancel);
    assert!(r.is_err());
    assert_eq!(secrets::load(&id), None);
}
