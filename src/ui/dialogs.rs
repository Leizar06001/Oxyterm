//! Boîtes de dialogue modales : édition de serveur, opérations sur les
//! fichiers, et questions posées par les threads réseau.

use std::path::PathBuf;

use eframe::egui::{self, Color32, Id, Key, RichText, TextEdit, Ui};

use crate::config::{AuthMethod, ServerProfile, local_username};
use crate::fsentry::{self, FileEntry};
use crate::prompt::{ConflictChoice, HostKeyDecision, PromptKind, PromptReply};

use super::pane::Side;
use super::tab::SessionTab;

pub struct ServerForm {
    pub profile: ServerProfile,
    pub is_new: bool,
    pub port: String,
    pub key: String,
    pub error: Option<String>,
}

impl ServerForm {
    pub fn new(profile: ServerProfile, is_new: bool) -> Self {
        Self {
            port: profile.port.to_string(),
            key: profile.key_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            profile,
            is_new,
            error: None,
        }
    }
}

pub enum Dialog {
    EditServer(Box<ServerForm>),
    DeleteServer { id: u64, name: String },
    NewFolder { tab: u64, side: Side, name: String, fresh: bool },
    Rename { tab: u64, side: Side, from: PathBuf, name: String, fresh: bool },
    /// `place` : « sur cet ordinateur », « sur serveur ».
    Delete { tab: u64, side: Side, entries: Vec<FileEntry>, place: String },
    Chmod { tab: u64, side: Side, path: PathBuf, mode: u32, octal: String },
    ConfirmQuit { transfers: usize },
    About,
}

pub enum DialogResult {
    Keep,
    Close,
    SaveServer { profile: ServerProfile, connect: bool },
    DeleteServer(u64),
    Mkdir { tab: u64, side: Side, path: PathBuf },
    Rename { tab: u64, side: Side, from: PathBuf, to: PathBuf },
    Delete { tab: u64, side: Side, paths: Vec<PathBuf> },
    Chmod { tab: u64, side: Side, path: PathBuf, mode: u32 },
    Quit,
}

fn enter_pressed(resp: &egui::Response, ui: &Ui) -> bool {
    resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}

fn valid_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        Err("Le nom ne peut pas être vide.")
    } else if name.contains('/') || name == "." || name == ".." {
        Err("Nom invalide (pas de « / », ni « . » ou « .. »).")
    } else {
        Ok(())
    }
}

pub fn show_dialog(ctx: &egui::Context, dialog: &mut Dialog) -> DialogResult {
    let modal = egui::Modal::new(Id::new("oxyterm-dialog")).show(ctx, |ui| {
        ui.set_min_width(380.0);
        ui.set_max_width(560.0);
        match dialog {
            Dialog::EditServer(form) => server_form(ui, form),
            Dialog::DeleteServer { id, name } => {
                ui.heading("Supprimer le serveur");
                ui.add_space(6.0);
                ui.label(format!("Supprimer « {name} » de la liste ? Aucun fichier n'est touché."));
                ui.add_space(10.0);
                let mut r = DialogResult::Keep;
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("🗑 Supprimer").color(ui.visuals().error_fg_color)).clicked() {
                        r = DialogResult::DeleteServer(*id);
                    }
                    if ui.button("Annuler").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::NewFolder { tab, side, name, fresh } => {
                ui.heading("Nouveau dossier");
                ui.add_space(6.0);
                let resp = ui.add(TextEdit::singleline(name).desired_width(f32::INFINITY).hint_text("Nom du dossier"));
                if std::mem::take(fresh) {
                    resp.request_focus();
                }
                let check = valid_name(name);
                if let (Err(msg), false) = (check, name.is_empty()) {
                    ui.colored_label(ui.visuals().error_fg_color, msg);
                }
                ui.add_space(8.0);
                let mut r = DialogResult::Keep;
                ui.horizontal(|ui| {
                    let ok = ui.add_enabled(check.is_ok(), egui::Button::new("Créer")).clicked();
                    if (ok || enter_pressed(&resp, ui)) && check.is_ok() {
                        r = DialogResult::Mkdir { tab: *tab, side: *side, path: PathBuf::from(name.trim()) };
                    }
                    if ui.button("Annuler").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::Rename { tab, side, from, name, fresh } => {
                ui.heading("Renommer");
                ui.add_space(6.0);
                ui.label(RichText::new(from.display().to_string()).weak());
                let resp = ui.add(TextEdit::singleline(name).desired_width(f32::INFINITY));
                if std::mem::take(fresh) {
                    resp.request_focus();
                }
                let check = valid_name(name);
                if let Err(msg) = check {
                    ui.colored_label(ui.visuals().error_fg_color, msg);
                }
                ui.add_space(8.0);
                let mut r = DialogResult::Keep;
                ui.horizontal(|ui| {
                    let ok = ui.add_enabled(check.is_ok(), egui::Button::new("Renommer")).clicked();
                    if (ok || enter_pressed(&resp, ui)) && check.is_ok() {
                        let to = from.with_file_name(name.trim());
                        r = if to == *from {
                            DialogResult::Close
                        } else {
                            DialogResult::Rename { tab: *tab, side: *side, from: from.clone(), to }
                        };
                    }
                    if ui.button("Annuler").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::Delete { tab, side, entries, place } => {
                ui.heading("Confirmer la suppression");
                ui.add_space(6.0);
                ui.label(format!("Supprimer définitivement {} élément(s) {place} ?", entries.len()));
                if entries.iter().any(|e| e.is_dir) {
                    ui.colored_label(ui.visuals().warn_fg_color, "⚠ Les dossiers sont supprimés avec tout leur contenu.");
                }
                egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                    for e in entries.iter() {
                        ui.label(format!("{} {}", if e.is_dir { "📁" } else { "📄" }, e.path.display()));
                    }
                });
                ui.add_space(10.0);
                let mut r = DialogResult::Keep;
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("🗑 Supprimer").color(ui.visuals().error_fg_color)).clicked() {
                        r = DialogResult::Delete {
                            tab: *tab,
                            side: *side,
                            paths: entries.iter().map(|e| e.path.clone()).collect(),
                        };
                    }
                    if ui.button("Annuler").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::Chmod { tab, side, path, mode, octal } => chmod_form(ui, *tab, *side, path, mode, octal),
            Dialog::ConfirmQuit { transfers } => {
                ui.heading("Quitter Oxyterm ?");
                ui.add_space(6.0);
                ui.label(format!("{transfers} transfert(s) en cours ou en attente seront interrompus."));
                ui.add_space(10.0);
                let mut r = DialogResult::Keep;
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Quitter").color(ui.visuals().error_fg_color)).clicked() {
                        r = DialogResult::Quit;
                    }
                    if ui.button("Continuer les transferts").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::About => {
                ui.heading("Oxyterm");
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                ui.add_space(6.0);
                ui.label("Client SSH/SFTP graphique pour Linux, écrit en Rust (egui + libssh2).");
                ui.label("Configuration : ~/.config/oxyterm/config.toml");
                ui.add_space(8.0);
                let mut r = DialogResult::Keep;
                if ui.button("Fermer").clicked() {
                    r = DialogResult::Close;
                }
                r
            }
        }
    });
    match modal.inner {
        DialogResult::Keep if modal.should_close() => DialogResult::Close,
        r => r,
    }
}

fn server_form(ui: &mut Ui, form: &mut ServerForm) -> DialogResult {
    ui.heading(if form.is_new { "Nouveau serveur" } else { "Modifier le serveur" });
    ui.add_space(8.0);
    let p = &mut form.profile;
    egui::Grid::new("server-form").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Nom");
        ui.add(TextEdit::singleline(&mut p.name).hint_text("ex. Production web").desired_width(300.0));
        ui.end_row();

        ui.label("Groupe");
        ui.add(TextEdit::singleline(&mut p.group).hint_text("facultatif").desired_width(300.0));
        ui.end_row();

        ui.label("Hôte *");
        ui.add(TextEdit::singleline(&mut p.host).hint_text("nom ou adresse IP").desired_width(300.0));
        ui.end_row();

        ui.label("Port");
        ui.add(TextEdit::singleline(&mut form.port).desired_width(70.0));
        ui.end_row();

        ui.label("Utilisateur");
        ui.add(TextEdit::singleline(&mut p.username).hint_text(local_username()).desired_width(300.0));
        ui.end_row();

        ui.label("Authentification");
        egui::ComboBox::from_id_salt("auth-method")
            .selected_text(p.auth.label())
            .width(300.0)
            .show_ui(ui, |ui| {
                for m in AuthMethod::ALL {
                    ui.selectable_value(&mut p.auth, m, m.label());
                }
            });
        ui.end_row();

        if matches!(p.auth, AuthMethod::Key | AuthMethod::Auto) {
            ui.label(if p.auth == AuthMethod::Key { "Clé privée *" } else { "Clé privée" });
            ui.add(TextEdit::singleline(&mut form.key).hint_text("~/.ssh/id_ed25519").desired_width(300.0));
            ui.end_row();
        }

        ui.label("Dossier distant");
        ui.add(TextEdit::singleline(&mut p.remote_dir).hint_text("dossier personnel").desired_width(300.0));
        ui.end_row();

        ui.label("Dossier local");
        ui.add(TextEdit::singleline(&mut p.local_dir).hint_text("dossier personnel").desired_width(300.0));
        ui.end_row();
    });
    ui.add_space(4.0);
    ui.label(
        RichText::new("Les mots de passe et phrases de passe ne sont jamais enregistrés : ils sont demandés à la connexion.")
            .small()
            .weak(),
    );
    if let Some(err) = &form.error {
        ui.colored_label(ui.visuals().error_fg_color, err);
    }
    ui.add_space(8.0);
    let mut r = DialogResult::Keep;
    ui.horizontal(|ui| {
        let save = ui.button("💾 Enregistrer").clicked();
        let save_connect = ui.button("🔌 Enregistrer et se connecter").clicked();
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
        if save || save_connect {
            match validate_form(form) {
                Ok(profile) => r = DialogResult::SaveServer { profile, connect: save_connect },
                Err(e) => form.error = Some(e),
            }
        }
    });
    r
}

fn validate_form(form: &ServerForm) -> Result<ServerProfile, String> {
    let mut p = form.profile.clone();
    p.host = p.host.trim().to_string();
    p.name = p.name.trim().to_string();
    p.username = p.username.trim().to_string();
    p.group = p.group.trim().to_string();
    if p.host.is_empty() {
        return Err("L'hôte est obligatoire.".into());
    }
    if p.host.contains(char::is_whitespace) {
        return Err("L'hôte ne doit pas contenir d'espace.".into());
    }
    p.port = form
        .port
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or("Port invalide (1 à 65535).")?;
    let key = form.key.trim();
    p.key_path = if key.is_empty() { None } else { Some(crate::config::expand_tilde(key)) };
    if p.auth == AuthMethod::Key && p.key_path.is_none() {
        return Err("Indiquez le fichier de clé privée.".into());
    }
    if let Some(k) = &p.key_path
        && !k.exists()
    {
        return Err(format!("Clé introuvable : {}", k.display()));
    }
    if p.name.is_empty() {
        p.name = p.host.clone();
    }
    Ok(p)
}

fn chmod_form(ui: &mut Ui, tab: u64, side: Side, path: &std::path::Path, mode: &mut u32, octal: &mut String) -> DialogResult {
    ui.heading("Permissions");
    ui.label(RichText::new(path.display().to_string()).weak());
    ui.add_space(6.0);
    let before = *mode;
    egui::Grid::new("chmod-grid").num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
        ui.label("");
        ui.label("Lecture");
        ui.label("Écriture");
        ui.label("Exécution");
        ui.end_row();
        for (who, shift) in [("Propriétaire", 6), ("Groupe", 3), ("Autres", 0)] {
            ui.label(who);
            for bit in [4u32, 2, 1] {
                let mask = bit << shift;
                let mut on = *mode & mask != 0;
                if ui.checkbox(&mut on, "").changed() {
                    if on {
                        *mode |= mask;
                    } else {
                        *mode &= !mask;
                    }
                }
            }
            ui.end_row();
        }
    });
    if *mode != before {
        *octal = format!("{:03o}", *mode & 0o7777);
    }
    ui.horizontal(|ui| {
        ui.label("Octal");
        if ui.add(TextEdit::singleline(octal).desired_width(60.0)).changed()
            && let Ok(m) = u32::from_str_radix(octal.trim(), 8)
            && m <= 0o7777
        {
            *mode = m;
        }
        ui.monospace(fsentry::format_mode(Some(*mode & 0o7777), false, false)[1..].to_string());
    });
    ui.add_space(8.0);
    let mut r = DialogResult::Keep;
    ui.horizontal(|ui| {
        if ui.button("Appliquer").clicked() {
            r = DialogResult::Chmod { tab, side, path: path.to_path_buf(), mode: *mode & 0o7777 };
        }
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
    });
    r
}

/// Affiche la question en tête de file d'un onglet. Renvoie la réponse
/// quand l'utilisateur a tranché.
pub fn show_prompt(ctx: &egui::Context, tab: &mut SessionTab) -> Option<PromptReply> {
    let front = tab.prompts.front()?;
    let kind = front.req.kind.clone();
    let title = front.label.clone();
    let n_inputs = match &kind {
        PromptKind::Secret { .. } => 1,
        PromptKind::KeyboardInteractive { prompts, .. } => prompts.len(),
        _ => 0,
    };
    if tab.prompt_inputs.len() != n_inputs {
        tab.prompt_inputs = vec![String::new(); n_inputs];
    }
    let fresh = std::mem::take(&mut tab.prompt_fresh);
    let inputs = &mut tab.prompt_inputs;

    let modal = egui::Modal::new(Id::new(("oxyterm-prompt", tab.id))).show(ctx, |ui| {
        ui.set_min_width(420.0);
        ui.set_max_width(600.0);
        ui.label(RichText::new(&title).weak());
        match &kind {
            PromptKind::Secret { title, message } => {
                ui.heading(format!("🔑 {title}"));
                ui.add_space(4.0);
                ui.label(message);
                let resp = ui.add(TextEdit::singleline(&mut inputs[0]).password(true).desired_width(f32::INFINITY));
                if fresh {
                    resp.request_focus();
                }
                ui.add_space(8.0);
                let mut r = None;
                ui.horizontal(|ui| {
                    if ui.button("Valider").clicked() || enter_pressed(&resp, ui) {
                        r = Some(PromptReply::Text(vec![std::mem::take(&mut inputs[0])]));
                    }
                    if ui.button("Annuler").clicked() {
                        r = Some(PromptReply::Cancel);
                    }
                });
                r
            }
            PromptKind::KeyboardInteractive { title, instructions, prompts } => {
                ui.heading(format!("🔑 {title}"));
                if !instructions.trim().is_empty() {
                    ui.label(instructions.trim());
                }
                ui.add_space(4.0);
                let mut submit = false;
                for (i, (label, echo)) in prompts.iter().enumerate() {
                    ui.label(label.trim());
                    let resp = ui.add(TextEdit::singleline(&mut inputs[i]).password(!echo).desired_width(f32::INFINITY));
                    if fresh && i == 0 {
                        resp.request_focus();
                    }
                    if i + 1 == prompts.len() && enter_pressed(&resp, ui) {
                        submit = true;
                    }
                }
                ui.add_space(8.0);
                let mut r = None;
                ui.horizontal(|ui| {
                    if ui.button("Valider").clicked() || submit {
                        r = Some(PromptReply::Text(std::mem::take(inputs)));
                    }
                    if ui.button("Annuler").clicked() {
                        r = Some(PromptReply::Cancel);
                    }
                });
                r
            }
            PromptKind::HostKey(info) => {
                ui.heading("🔐 Serveur inconnu");
                ui.add_space(4.0);
                let spec = if info.port == 22 { info.host.clone() } else { format!("{}:{}", info.host, info.port) };
                ui.label(format!("L'authenticité de l'hôte {spec} ne peut pas être établie."));
                if !info.other_types.is_empty() {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!(
                            "⚠ Cet hôte est déjà connu avec une clé d'un autre type ({}).",
                            info.other_types.join(", ")
                        ),
                    );
                }
                ui.add_space(4.0);
                egui::Grid::new("hostkey").num_columns(2).show(ui, |ui| {
                    ui.label("Type de clé");
                    ui.monospace(&info.key_type);
                    ui.end_row();
                    ui.label("Empreinte");
                    ui.monospace(&info.fingerprint);
                    ui.end_row();
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Vérifiez cette empreinte auprès de l'administrateur du serveur avant d'accepter.")
                        .small()
                        .weak(),
                );
                ui.add_space(8.0);
                let mut r = None;
                ui.horizontal(|ui| {
                    if ui
                        .button("✔ Accepter et enregistrer")
                        .on_hover_text(format!("Ajoute la clé à {}", info.known_hosts.display()))
                        .clicked()
                    {
                        r = Some(PromptReply::HostKey(HostKeyDecision::AcceptAndSave));
                    }
                    if ui.button("Accepter pour cette session").clicked() {
                        r = Some(PromptReply::HostKey(HostKeyDecision::AcceptOnce));
                    }
                    if ui.button("Refuser").clicked() {
                        r = Some(PromptReply::HostKey(HostKeyDecision::Reject));
                    }
                });
                r
            }
            PromptKind::Conflict(info) => {
                ui.heading("Le fichier existe déjà");
                ui.add_space(4.0);
                ui.label(RichText::new(&info.dest).monospace());
                ui.add_space(4.0);
                let (src_name, dst_name) = (info.src_label.as_str(), info.dst_label.as_str());
                egui::Grid::new("conflict").num_columns(3).spacing([16.0, 4.0]).show(ui, |ui| {
                    ui.label("");
                    ui.label(RichText::new("Taille").strong());
                    ui.label(RichText::new("Modifié").strong());
                    ui.end_row();
                    ui.label(src_name);
                    ui.label(fsentry::format_size(info.src_size));
                    ui.label(fsentry::format_time(info.src_mtime));
                    ui.end_row();
                    ui.label(dst_name);
                    ui.label(fsentry::format_size(info.dst_size));
                    let newer = info.dst_mtime.unwrap_or(0) > info.src_mtime.unwrap_or(0);
                    let t = fsentry::format_time(info.dst_mtime);
                    if newer {
                        ui.colored_label(Color32::from_rgb(220, 160, 40), format!("{t} (plus récent)"));
                    } else {
                        ui.label(t);
                    }
                    ui.end_row();
                });
                ui.add_space(8.0);
                let mut r = None;
                ui.horizontal_wrapped(|ui| {
                    for (label, choice) in [
                        ("Écraser", ConflictChoice::Overwrite),
                        ("Ignorer", ConflictChoice::Skip),
                        ("Tout écraser", ConflictChoice::OverwriteAll),
                        ("Tout ignorer", ConflictChoice::SkipAll),
                        ("Annuler le transfert", ConflictChoice::Cancel),
                    ] {
                        if ui.button(label).clicked() {
                            r = Some(PromptReply::Conflict(choice));
                        }
                    }
                });
                r
            }
        }
    });
    modal.inner
}
