//! Clés SSH dans l'interface : formulaire (nouvelle clé ou clé existante) et
//! tâche de fond qui la crée, l'installe sur le serveur et vérifie la
//! connexion. Les questions (mot de passe du serveur…) passent par les
//! fenêtres habituelles.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use eframe::egui::{self, RichText, TextEdit, Ui};

use crate::config::{AuthMethod, local_username};
use crate::keys::{self, Installed, NewKey};
use crate::prompt::{PromptKind, PromptReply, PromptRequest, Prompter};
use crate::session::Notify;
use crate::ssh::{AuthCache, ConnectParams};

use super::dialogs::DialogResult;
use super::style::FIELD_W;

/// Clé choisie dans le formulaire.
#[derive(Clone, Debug)]
pub enum KeyChoice {
    Create { dir: PathBuf, name: String, comment: String, passphrase: String },
    Existing(PathBuf),
}

pub struct KeyForm {
    /// Serveur où installer la clé : (identifiant, nom). `None` : création seule.
    pub server: Option<(u64, String)>,
    pub create: bool,
    pub dir: PathBuf,
    pub name: String,
    pub comment: String,
    pub passphrase: String,
    pub confirm: String,
    pub existing: Vec<PathBuf>,
    pub chosen: Option<PathBuf>,
    pub error: Option<String>,
}

impl KeyForm {
    pub fn new(server: Option<(u64, String)>, ssh_dir: PathBuf) -> Self {
        let existing = keys::existing(&ssh_dir);
        // Premier nom libre : id_ed25519_oxyterm, id_ed25519_oxyterm2…
        let name = (1..)
            .map(|i| if i == 1 { keys::DEFAULT_NAME.to_string() } else { format!("{}{i}", keys::DEFAULT_NAME) })
            .find(|n| !ssh_dir.join(n).exists() && !ssh_dir.join(format!("{n}.pub")).exists())
            .unwrap_or_default();
        let host = std::env::var("HOSTNAME")
            .ok()
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "oxyterm".into());
        Self {
            server,
            // Une clé déjà là sert souvent ; sinon on en crée une.
            create: true,
            dir: ssh_dir,
            name,
            comment: format!("{}@{host}", local_username()),
            passphrase: String::new(),
            confirm: String::new(),
            chosen: existing.first().cloned(),
            existing,
            error: None,
        }
    }

    fn validated(&self) -> Result<KeyChoice, String> {
        if self.create {
            if self.name.trim().is_empty() {
                return Err("Donnez un nom au fichier de la clé.".into());
            }
            if self.passphrase != self.confirm {
                return Err("Les deux phrases de passe diffèrent.".into());
            }
            Ok(KeyChoice::Create {
                dir: self.dir.clone(),
                name: self.name.trim().to_string(),
                comment: self.comment.trim().to_string(),
                passphrase: self.passphrase.clone(),
            })
        } else {
            self.chosen.clone().map(KeyChoice::Existing).ok_or_else(|| "Choisissez une clé.".into())
        }
    }
}

pub fn key_form(ui: &mut Ui, f: &mut KeyForm) -> DialogResult {
    let title = match &f.server {
        Some((_, name)) => format!("Clé SSH pour « {name} »"),
        None => "Créer une clé SSH".to_string(),
    };
    ui.heading(title);
    ui.add_space(6.0);
    if f.server.is_some() {
        ui.label(
            "La clé publique est ajoutée au fichier ~/.ssh/authorized_keys du serveur (votre mot de passe est \
             demandé une dernière fois). Une connexion par la clé seule est ensuite vérifiée, puis le serveur \
             est réglé pour l'utiliser.",
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.radio_value(&mut f.create, true, "Créer une nouvelle clé");
            ui.add_enabled_ui(!f.existing.is_empty(), |ui| {
                ui.radio_value(&mut f.create, false, "Utiliser une clé existante")
                    .on_disabled_hover_text(format!("Aucune clé dans {}", f.dir.display()));
            });
        });
        ui.add_space(4.0);
    }
    if f.create {
        super::style::form_grid("key-form").show(ui, |ui| {
            ui.label("Dossier");
            // Chemin long : coupé à la largeur du champ, en entier dans l'infobulle.
            let dir = f.dir.display().to_string();
            ui.add_sized([FIELD_W, ui.spacing().interact_size.y], egui::Label::new(RichText::new(&dir).monospace()).truncate())
                .on_hover_text(dir);
            ui.end_row();
            ui.label("Nom du fichier");
            ui.add(TextEdit::singleline(&mut f.name).desired_width(FIELD_W));
            ui.end_row();
            ui.label("Commentaire");
            ui.add(TextEdit::singleline(&mut f.comment).desired_width(FIELD_W));
            ui.end_row();
            ui.label("Phrase de passe");
            ui.add(TextEdit::singleline(&mut f.passphrase).password(true).hint_text("facultative").desired_width(FIELD_W));
            ui.end_row();
            ui.label("Confirmation");
            ui.add(TextEdit::singleline(&mut f.confirm).password(true).desired_width(FIELD_W));
            ui.end_row();
        });
        super::style::hint(
            ui,
            "Type Ed25519 (le plus répandu aujourd'hui). Sans phrase de passe, quiconque copie le fichier peut \
             se connecter ; avec, elle est demandée à l'usage (« Mémoriser » la garde dans le trousseau).",
        );
    } else {
        for k in &f.existing {
            let label = k.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if ui.radio(f.chosen.as_ref() == Some(k), label).on_hover_text(k.display().to_string()).clicked() {
                f.chosen = Some(k.clone());
            }
        }
    }
    if let Some(err) = &f.error {
        ui.colored_label(ui.visuals().error_fg_color, err);
    }
    let mut r = DialogResult::Keep;
    super::style::dialog_buttons(ui, |ui| {
        let label = match (&f.server, f.create) {
            (Some(_), true) => "Créer et installer",
            (Some(_), false) => "Installer",
            (None, _) => "Créer",
        };
        if super::style::primary(ui, true, label).clicked() {
            match f.validated() {
                Ok(key) => r = DialogResult::Key { server: f.server.as_ref().map(|s| s.0), key },
                Err(e) => f.error = Some(e),
            }
        }
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
    });
    r
}

enum KeyEvent {
    Status(String),
    Prompt(PromptRequest),
    Created(NewKey),
    Done(Result<Option<Installed>, String>),
}

struct JobPrompter {
    tx: Sender<KeyEvent>,
    notify: Notify,
}

impl Prompter for JobPrompter {
    fn ask(&self, kind: PromptKind) -> PromptReply {
        let (req, rx) = PromptRequest::new(kind);
        if self.tx.send(KeyEvent::Prompt(req)).is_err() {
            return PromptReply::Cancel;
        }
        (self.notify)();
        rx.recv().unwrap_or(PromptReply::Cancel)
    }

    fn status(&self, msg: &str) {
        let _ = self.tx.send(KeyEvent::Status(msg.to_string()));
        (self.notify)();
    }
}

/// Tâche en cours : création et installation d'une clé.
pub struct KeyJob {
    /// Serveur visé : (identifiant, nom).
    pub server: Option<(u64, String)>,
    events: Receiver<KeyEvent>,
    pub prompts: VecDeque<PromptRequest>,
    pub prompt_inputs: Vec<String>,
    pub prompt_fresh: bool,
    /// Clé utilisée (pour régler le serveur une fois vérifiée).
    key_path: Option<PathBuf>,
}

/// Ce que la tâche demande à l'application.
pub enum KeyUpdate {
    Flash(String, bool),
    /// Connexion par la clé vérifiée : régler le serveur pour l'utiliser.
    UseKey { server: u64, key: PathBuf },
    Finished,
}

impl KeyJob {
    pub fn start(choice: KeyChoice, server: Option<(u64, String, ConnectParams)>, notify: Notify) -> Self {
        let (tx, events) = mpsc::channel();
        let label = server.as_ref().map(|s| (s.0, s.1.clone()));
        let key_path = match &choice {
            KeyChoice::Create { dir, name, .. } => Some(dir.join(name)),
            KeyChoice::Existing(p) => Some(p.clone()),
        };
        let prompter = JobPrompter { tx: tx.clone(), notify: notify.clone() };
        std::thread::Builder::new()
            .name("clé SSH".into())
            .spawn(move || {
                let (private, passphrase) = match choice {
                    KeyChoice::Create { dir, name, comment, passphrase } => {
                        prompter.status("Création de la clé…");
                        let pass = (!passphrase.is_empty()).then_some(passphrase);
                        match keys::generate(&dir, &name, &comment, pass.as_deref()) {
                            Ok(k) => {
                                let path = k.private.clone();
                                let _ = tx.send(KeyEvent::Created(k));
                                (path, pass)
                            }
                            Err(e) => {
                                let _ = tx.send(KeyEvent::Done(Err(format!("{e:#}"))));
                                notify();
                                return;
                            }
                        }
                    }
                    KeyChoice::Existing(p) => (p, None),
                };
                let result = match server {
                    None => Ok(None),
                    Some((_, _, params)) => {
                        let cache = AuthCache::default();
                        keys::install_and_verify(&params, &cache, &prompter, &private, passphrase.as_deref(), None)
                            .map(Some)
                            .map_err(|e| format!("{e:#}"))
                    }
                };
                let _ = tx.send(KeyEvent::Done(result));
                notify();
            })
            .expect("création du thread de la clé");
        Self { server: label, events, prompts: VecDeque::new(), prompt_inputs: Vec::new(), prompt_fresh: true, key_path }
    }

    pub fn poll(&mut self) -> Vec<KeyUpdate> {
        let mut out = Vec::new();
        let name = self.server.as_ref().map(|s| s.1.clone()).unwrap_or_default();
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                KeyEvent::Status(s) => out.push(KeyUpdate::Flash(s, false)),
                KeyEvent::Prompt(req) => {
                    if self.prompts.is_empty() {
                        self.prompt_inputs.clear();
                        self.prompt_fresh = true;
                    }
                    self.prompts.push_back(req);
                }
                KeyEvent::Created(k) => {
                    out.push(KeyUpdate::Flash(format!("Clé créée : {} ({})", k.private.display(), k.fingerprint), false))
                }
                KeyEvent::Done(Err(e)) => {
                    out.push(KeyUpdate::Flash(e, true));
                    out.push(KeyUpdate::Finished);
                }
                KeyEvent::Done(Ok(None)) => out.push(KeyUpdate::Finished),
                KeyEvent::Done(Ok(Some(inst))) => {
                    let already = if inst.added { "ajoutée" } else { "déjà présente" };
                    match (inst.verified, &self.server, &self.key_path) {
                        (Ok(()), Some((id, _)), Some(key)) => {
                            out.push(KeyUpdate::UseKey { server: *id, key: key.clone() });
                            out.push(KeyUpdate::Flash(
                                format!("Clé {already} sur « {name} » : connexion par la clé vérifiée, le serveur l'utilise désormais"),
                                false,
                            ));
                        }
                        (Err(e), _, _) => out.push(KeyUpdate::Flash(
                            format!("Clé {already} sur « {name} », mais la connexion par la clé échoue : {e}"),
                            true,
                        )),
                        _ => {}
                    }
                    out.push(KeyUpdate::Finished);
                }
            }
        }
        out
    }
}

/// Paramètres de connexion d'un serveur enregistré.
pub fn connect_params(profile: crate::config::ServerProfile, settings: &crate::config::Settings) -> ConnectParams {
    ConnectParams {
        profile,
        known_hosts: settings.known_hosts_path(),
        connect_timeout: Duration::from_secs(settings.connect_timeout_secs.max(1)),
        op_timeout: Duration::from_secs(60),
        keepalive: settings.keepalive(),
    }
}

/// Règle un serveur pour la clé : authentification « Automatique » gardée
/// telle quelle (elle essaie d'abord la clé du profil), sinon « Clé ».
pub fn use_key(profile: &mut crate::config::ServerProfile, key: PathBuf) {
    profile.key_path = Some(key);
    if profile.auth != AuthMethod::Auto {
        profile.auth = AuthMethod::Key;
    }
}
