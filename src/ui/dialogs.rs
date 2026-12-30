//! Boîtes de dialogue modales : édition de serveur, opérations sur les
//! fichiers, et questions posées par les threads réseau.

use std::path::PathBuf;

use eframe::egui::{self, Color32, Id, Key, RichText, TextEdit, Ui};

use crate::config::{
    AuthMethod, FileProtocol, SerialProfile, ServerProfile, Settings, Snippet, TERMINAL_FONT_RANGE, TermTheme,
    local_username,
};
use crate::fsentry::{self, FileEntry};
use crate::prompt::{ConflictChoice, HostKeyDecision, HostKeyInfo, PromptKind, PromptReply};
use crate::serial::{self, BAUD_RATES, LineEnding, PortInfo};
use crate::tunnel::{TunnelKind, TunnelSpec};

use super::pane::Side;
use super::style::{self, FIELD_W};
use super::tab::SessionTab;

pub struct ServerForm {
    pub profile: ServerProfile,
    pub is_new: bool,
    pub port: String,
    pub key: String,
    /// Serveurs proposés comme rebond (identifiant, nom).
    pub jumps: Vec<(u64, String)>,
    pub error: Option<String>,
}

impl ServerForm {
    pub fn new(profile: ServerProfile, is_new: bool, jumps: Vec<(u64, String)>) -> Self {
        Self {
            port: profile.port.to_string(),
            key: profile.key_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            profile,
            is_new,
            jumps,
            error: None,
        }
    }
}

/// Formulaire d'un tunnel SSH.
pub struct TunnelForm {
    pub spec: TunnelSpec,
    pub is_new: bool,
    pub listen_port: String,
    pub dest_port: String,
    /// Serveurs proposés : (identifiant, nom).
    pub servers: Vec<(u64, String)>,
    pub error: Option<String>,
}

impl TunnelForm {
    pub fn new(spec: TunnelSpec, is_new: bool, servers: Vec<(u64, String)>) -> Self {
        let port = |p: u16| if p == 0 && is_new { String::new() } else { p.to_string() };
        Self { listen_port: port(spec.listen_port), dest_port: port(spec.dest_port), spec, is_new, servers, error: None }
    }

    /// Tunnel décrit par le formulaire, ou l'erreur à afficher.
    fn validated(&self) -> Result<TunnelSpec, &'static str> {
        let mut s = self.spec.clone();
        s.name = s.name.trim().to_string();
        s.listen_host = s.listen_host.trim().to_string();
        s.dest_host = s.dest_host.trim().to_string();
        if s.name.is_empty() {
            return Err("Donnez un nom au tunnel.");
        }
        if !self.servers.iter().any(|(id, _)| *id == s.server_id) {
            return Err("Choisissez le serveur SSH.");
        }
        if s.listen_host.is_empty() {
            return Err("Adresse d'écoute manquante (127.0.0.1 en général).");
        }
        s.listen_port = self.listen_port.trim().parse().map_err(|_| "Port d'écoute : nombre entre 0 et 65535.")?;
        if s.kind != TunnelKind::Dynamic {
            if s.dest_host.is_empty() {
                return Err("Hôte de destination manquant.");
            }
            s.dest_port = match self.dest_port.trim().parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => return Err("Port de destination : nombre entre 1 et 65535."),
            };
        }
        Ok(s)
    }
}

fn tunnel_form(ui: &mut Ui, f: &mut TunnelForm) -> DialogResult {
    ui.heading(if f.is_new { "Nouveau tunnel SSH" } else { "Modifier le tunnel SSH" });
    ui.add_space(6.0);
    style::form_grid("tunnel-form").show(ui, |ui| {
        ui.label("Nom");
        ui.add(TextEdit::singleline(&mut f.spec.name).hint_text("ex. : base de données de prod").desired_width(FIELD_W));
        ui.end_row();

        style::top_label(ui, "Type");
        ui.vertical(|ui| {
            for k in TunnelKind::ALL {
                ui.radio_value(&mut f.spec.kind, k, k.label());
            }
        });
        ui.end_row();

        ui.label("Serveur SSH");
        let current = f
            .servers
            .iter()
            .find(|(id, _)| *id == f.spec.server_id)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| "— choisir —".into());
        egui::ComboBox::from_id_salt("tunnel-server").selected_text(current).width(FIELD_W).show_ui(ui, |ui| {
            for (id, name) in &f.servers {
                ui.selectable_value(&mut f.spec.server_id, *id, name);
            }
        });
        ui.end_row();

        ui.label(if f.spec.kind == TunnelKind::Remote { "Écoute sur le serveur" } else { "Écoute sur cette machine" });
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut f.spec.listen_host).desired_width(FIELD_W - 86.0));
            ui.label(":");
            ui.add(TextEdit::singleline(&mut f.listen_port).hint_text("port").desired_width(70.0))
                .on_hover_text("0 : port libre choisi au démarrage");
        });
        ui.end_row();

        if f.spec.kind != TunnelKind::Dynamic {
            ui.label(if f.spec.kind == TunnelKind::Local {
                "Destination (vue du serveur)"
            } else {
                "Destination (vue de cette machine)"
            });
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut f.spec.dest_host).desired_width(FIELD_W - 86.0));
                ui.label(":");
                ui.add(TextEdit::singleline(&mut f.dest_port).hint_text("port").desired_width(70.0));
            });
            ui.end_row();
        }

        ui.label("");
        ui.checkbox(&mut f.spec.autostart, "Démarrer au lancement d'Oxyterm");
        ui.end_row();
    });
    ui.add_space(4.0);
    let help = match f.spec.kind {
        TunnelKind::Local => {
            "Les connexions reçues sur l'adresse d'écoute sont transmises, par le serveur, à la destination. \
             Exemple : écouter sur 127.0.0.1:5433 vers localhost:5432 donne accès à la base PostgreSQL du serveur."
        }
        TunnelKind::Remote => {
            "Le serveur ouvre le port d'écoute ; les connexions qu'il y reçoit arrivent, par ce tunnel, \
             sur la destination vue depuis cette machine. Exemple : montrer au serveur un service local."
        }
        TunnelKind::Dynamic => {
            "Proxy SOCKS 4/5 : réglez le navigateur ou les outils sur l'adresse d'écoute ; chaque connexion \
             sort du serveur vers la destination demandée."
        }
    };
    style::hint(ui, help);
    if f.spec.listens_publicly() {
        let warn = match f.spec.kind {
            TunnelKind::Remote => {
                "⚠ Le serveur n'écoute sur une autre adresse que localhost que si sa configuration \
                 (GatewayPorts) l'autorise ; par défaut, il reste limité à lui-même."
            }
            TunnelKind::Dynamic => {
                "⚠ Adresse réseau : d'autres machines pourront utiliser ce proxy, sans authentification, \
                 et sortir par le serveur."
            }
            TunnelKind::Local => "⚠ Adresse réseau : d'autres machines pourront passer par ce tunnel.",
        };
        ui.colored_label(ui.visuals().warn_fg_color, warn);
    }
    if let Some(err) = &f.error {
        ui.colored_label(ui.visuals().error_fg_color, err);
    }
    let mut r = DialogResult::Keep;
    style::dialog_buttons(ui, |ui| {
        let save = style::primary(ui, true, "Enregistrer").clicked();
        let start = ui.button("Enregistrer et démarrer").clicked();
        if save || start {
            match f.validated() {
                Ok(spec) => r = DialogResult::SaveTunnel { spec, start },
                Err(e) => f.error = Some(e.into()),
            }
        }
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
    });
    r
}

/// Formulaire d'une configuration de port série.
pub struct SerialForm {
    pub profile: SerialProfile,
    pub is_new: bool,
    pub ports: Vec<PortInfo>,
    pub baud: String,
    /// Onglet série d'où vient la demande (relié à la configuration enregistrée).
    pub tab: Option<u64>,
    pub error: Option<String>,
}

impl SerialForm {
    pub fn new(profile: SerialProfile, is_new: bool, tab: Option<u64>) -> Self {
        Self {
            baud: profile.settings.baud.to_string(),
            profile,
            is_new,
            ports: serial::list_ports(),
            tab,
            error: None,
        }
    }

    fn validated(&self) -> Result<SerialProfile, &'static str> {
        let mut p = self.profile.clone();
        p.name = p.name.trim().to_string();
        p.group = p.group.trim().to_string();
        p.settings.port = p.settings.port.trim().to_string();
        if p.name.is_empty() {
            return Err("Donnez un nom à la configuration.");
        }
        if p.settings.port.is_empty() {
            return Err("Choisissez le port (ou saisissez son chemin).");
        }
        p.settings.baud = match self.baud.trim().parse::<u32>() {
            Ok(b) if (50..=20_000_000).contains(&b) => b,
            _ => return Err("Vitesse : nombre de bauds entre 50 et 20 000 000."),
        };
        Ok(p)
    }
}

fn serial_form(ui: &mut Ui, f: &mut SerialForm) -> DialogResult {
    ui.heading(if f.is_new { "Nouvelle configuration série" } else { "Modifier la configuration série" });
    ui.add_space(8.0);
    let s = &mut f.profile.settings;
    style::form_grid("serial-form").show(ui, |ui| {
        ui.label("Nom *");
        ui.add(TextEdit::singleline(&mut f.profile.name).hint_text("ex. ESP32 atelier").desired_width(FIELD_W));
        ui.end_row();

        ui.label("Groupe");
        ui.add(TextEdit::singleline(&mut f.profile.group).hint_text("facultatif").desired_width(FIELD_W));
        ui.end_row();

        ui.label("Port *");
        ui.horizontal(|ui| {
            let shown = f.ports.iter().find(|p| p.path == s.port).map(|p| p.label.clone()).unwrap_or_else(|| s.port.clone());
            egui::ComboBox::from_id_salt("serial-form-port")
                .selected_text(if shown.is_empty() { "— choisir —".to_string() } else { shown })
                .width(FIELD_W - 28.0)
                .show_ui(ui, |ui| {
                    if f.ports.is_empty() {
                        ui.weak("Aucun port détecté");
                    }
                    for p in &f.ports {
                        ui.selectable_value(&mut s.port, p.path.clone(), &p.label);
                    }
                });
            if ui.button("🔄").on_hover_text("Actualiser la liste des ports").clicked() {
                f.ports = serial::list_ports();
            }
        });
        ui.end_row();
        ui.label("");
        ui.add(TextEdit::singleline(&mut s.port).hint_text(if cfg!(windows) { "COM3" } else { "/dev/ttyUSB0" }).desired_width(FIELD_W))
            .on_hover_text("Chemin du port : gardé même si l'appareil est débranché");
        ui.end_row();

        ui.label("Vitesse (bauds)");
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("serial-form-baud").selected_text(f.baud.clone()).width(100.0).show_ui(ui, |ui| {
                for b in BAUD_RATES {
                    ui.selectable_value(&mut f.baud, b.to_string(), b.to_string());
                }
            });
            ui.add(TextEdit::singleline(&mut f.baud).desired_width(90.0)).on_hover_text("Autre vitesse");
        });
        ui.end_row();

        super::serial_tab::format_rows(ui, s);

        ui.label("Touche Entrée");
        ui.horizontal(|ui| {
            for e in LineEnding::ALL {
                ui.radio_value(&mut s.enter, e, e.label());
            }
        });
        ui.end_row();

        ui.label("Affichage");
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.local_echo, "Écho local");
            ui.checkbox(&mut s.timestamps, "Horodatage");
        });
        ui.end_row();
    });
    if let Some(err) = &f.error {
        ui.colored_label(ui.visuals().error_fg_color, err);
    }
    let mut r = DialogResult::Keep;
    style::dialog_buttons(ui, |ui| {
        let save = style::primary(ui, true, "Enregistrer").clicked();
        let open = f.tab.is_none() && ui.button("Enregistrer et ouvrir").clicked();
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
        if save || open {
            match f.validated() {
                Ok(profile) => r = DialogResult::SaveSerial { profile, open, tab: f.tab },
                Err(e) => f.error = Some(e.into()),
            }
        }
    });
    r
}

/// Formulaire des préférences : une copie des réglages, modifiée puis
/// recopiée à l'enregistrement.
pub struct PrefsForm {
    pub s: Settings,
}

impl PrefsForm {
    pub fn new(settings: &Settings) -> Self {
        Self { s: settings.clone() }
    }
}

/// Une section des préférences : titre et grille de réglages.
fn prefs_section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(RichText::new(title).strong()).default_open(true).show(ui, |ui| {
        style::form_grid(("prefs", title)).show(ui, add);
    });
}

fn prefs_form(ui: &mut Ui, form: &mut PrefsForm) -> DialogResult {
    use crate::config::{ConflictPolicy, SCROLLBACK_RANGE, UI_ZOOM_RANGE, UiTheme};
    ui.heading("Préférences");
    ui.add_space(4.0);
    let s = &mut form.s;
    egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
        prefs_section(ui, "Interface", |ui| {
            ui.label("Thème");
            egui::ComboBox::from_id_salt("prefs-ui-theme").width(FIELD_W).selected_text(s.ui_theme.label()).show_ui(ui, |ui| {
                for t in UiTheme::ALL {
                    ui.selectable_value(&mut s.ui_theme, t, t.label());
                }
            });
            ui.end_row();
            ui.label("Taille de l'interface");
            ui.add(egui::Slider::new(&mut s.ui_zoom, UI_ZOOM_RANGE).step_by(0.05).custom_formatter(|v, _| format!("{:.0} %", v * 100.0)));
            ui.end_row();
            ui.label("Liste de gauche");
            ui.checkbox(&mut s.sidebar_pinned, "Fixée : ne se replie pas à l'ouverture d'un onglet");
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut s.sidebar_hover, "Repliée : s'affiche au survol de son bandeau d'icônes");
            ui.end_row();
            ui.label("Double-clic sur un serveur");
            egui::ComboBox::from_id_salt("prefs-server-dblclick").width(FIELD_W).selected_text(s.server_double_click.label()).show_ui(ui, |ui| {
                for o in crate::config::ServerOpen::ALL {
                    ui.selectable_value(&mut s.server_double_click, o, o.label());
                }
            });
            ui.end_row();
        });
        prefs_section(ui, "Terminal", |ui| {
            ui.label("Couleurs");
            egui::ComboBox::from_id_salt("prefs-theme").width(FIELD_W).selected_text(s.terminal_theme.label()).show_ui(ui, |ui| {
                for t in TermTheme::ALL {
                    ui.selectable_value(&mut s.terminal_theme, t, t.label());
                }
            });
            ui.end_row();
            ui.label("Police");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut s.terminal_font_size).range(TERMINAL_FONT_RANGE).speed(0.2).suffix(" pt"));
                ui.weak("(aussi Cmd/Ctrl + / − / 0 dans un terminal)");
            });
            ui.end_row();
            ui.label("Historique");
            ui.add(egui::DragValue::new(&mut s.scrollback).range(SCROLLBACK_RANGE).speed(500).suffix(" lignes"));
            ui.end_row();
            ui.label("Sélection");
            ui.checkbox(&mut s.copy_on_select, "Copier la sélection dès qu'elle est faite (comme PuTTY)");
            ui.end_row();
            ui.label("Surveillance");
            ui.checkbox(&mut s.remote_monitor, "Barre processeur / mémoire / disque sous les terminaux SSH");
            ui.end_row();
        });
        prefs_section(ui, "Fichiers et transferts", |ui| {
            ui.label("Fichiers cachés");
            ui.checkbox(&mut s.show_hidden, "Afficher les fichiers commençant par un point");
            ui.end_row();
            ui.label("Si le fichier existe");
            egui::ComboBox::from_id_salt("prefs-conflict").selected_text(s.conflict_policy.label()).width(FIELD_W).show_ui(ui, |ui| {
                for p in ConflictPolicy::ALL {
                    ui.selectable_value(&mut s.conflict_policy, p, p.label());
                }
            });
            ui.end_row();
            ui.label("Transferts simultanés");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut s.parallel_transfers).range(1..=crate::transfer::MAX_LANES).suffix(" fichier(s)"));
                ui.weak("à la fois (une connexion chacun)");
            });
            ui.end_row();
            ui.label("Nouveaux serveurs");
            egui::ComboBox::from_id_salt("prefs-files").selected_text(s.default_files.label()).width(FIELD_W).show_ui(ui, |ui| {
                for f in FileProtocol::ALL {
                    ui.selectable_value(&mut s.default_files, f, f.label());
                }
            })
            .response
            .on_hover_text("Explorateur de fichiers proposé dans la fiche d'un nouveau serveur");
            ui.end_row();
            ui.label("Éditeur de texte");
            ui.add(
                TextEdit::singleline(&mut s.editor)
                    .hint_text(format!("vide = application par défaut ({})", crate::sys::OPENER))
                    .desired_width(FIELD_W),
            )
            .on_hover_text("Commande lancée avec le fichier en argument, par exemple : code -n, gedit, kate, subl");
            ui.end_row();
            ui.label("Dossier des journaux");
            ui.add(TextEdit::singleline(&mut s.logs_dir).hint_text("~/oxyterm-logs").desired_width(FIELD_W))
                .on_hover_text("Journaux des terminaux (⏺) et des ports série");
            ui.end_row();
        });
        prefs_section(ui, "Connexion", |ui| {
            ui.label("Délai de connexion");
            ui.add(egui::DragValue::new(&mut s.connect_timeout_secs).range(1..=600).suffix(" s"));
            ui.end_row();
            ui.label("Maintien de la connexion");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut s.keepalive_secs).range(0..=crate::config::KEEPALIVE_MAX).suffix(" s"));
                ui.weak(if s.keepalive_secs == 0 { "jamais" } else { "sans trafic, un message au serveur" });
            })
            .response
            .on_hover_text(
                "Garde ouvertes les connexions inactives (box, pare-feu, serveur qui coupe au bout d'un \
                 moment), et signale une connexion perdue quand le serveur ne répond plus. 0 : désactivé. \
                 Pour les nouvelles connexions.",
            );
            ui.end_row();
            ui.label("~/.ssh/config");
            ui.checkbox(&mut s.follow_ssh_config, "Ajouter à la liste les serveurs qui y apparaissent")
                .on_hover_text("Un serveur supprimé dans Oxyterm ne revient pas ; 📥 Importer les reprend tous");
            ui.end_row();
        });
        prefs_section(ui, "Démarrage", |ui| {
            ui.label("Onglets");
            ui.checkbox(&mut s.restore_tabs, "Rouvrir les onglets ouverts à la fermeture");
            ui.end_row();
            ui.label("Mises à jour");
            ui.checkbox(&mut s.check_updates, "Rechercher une nouvelle version au lancement (sur GitHub)");
            ui.end_row();
        });
    });
    let mut r = DialogResult::Keep;
    style::dialog_buttons(ui, |ui| {
        if style::primary(ui, true, "Enregistrer").clicked() {
            let mut s = form.s.clone();
            s.terminal_font_size = s.terminal_font_size.round();
            s.editor = s.editor.trim().to_string();
            s.logs_dir = s.logs_dir.trim().to_string();
            r = DialogResult::SavePreferences(Box::new(s));
        }
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
    });
    r
}

pub enum Dialog {
    EditServer(Box<ServerForm>),
    Preferences(Box<PrefsForm>),
    DeleteServer { id: u64, name: String },
    NewFolder { tab: u64, side: Side, name: String, fresh: bool },
    Rename { tab: u64, side: Side, from: PathBuf, name: String, fresh: bool },
    /// `place` : « sur cet ordinateur », « sur serveur ».
    Delete { tab: u64, side: Side, entries: Vec<FileEntry>, place: String },
    Chmod { tab: u64, side: Side, path: PathBuf, mode: u32, octal: String },
    ConfirmQuit { transfers: usize },
    Tunnel(Box<TunnelForm>),
    DeleteTunnel { id: u64, name: String },
    Serial(Box<SerialForm>),
    DeleteSerial { id: u64, name: String },
    About { config: PathBuf },
    /// Commandes enregistrées, modifiées dans le dialogue.
    Snippets(Vec<Snippet>),
    /// Export ou import de la configuration (`import` : sens).
    Portable(Box<PortableForm>),
    /// Création ou installation d'une clé SSH.
    Key(Box<super::keys::KeyForm>),
}

/// Formulaire d'export ou d'import de la configuration.
pub struct PortableForm {
    pub import: bool,
    pub path: String,
    pub parts: crate::portable::Parts,
    /// Fichiers proposés (exports trouvés dans le dossier personnel…).
    pub candidates: Vec<PathBuf>,
    /// Contenu du fichier choisi (import), ou erreur de lecture.
    pub preview: Option<Result<String, String>>,
    pub error: Option<String>,
    /// Configuration en cours : jamais remplacée par un export.
    config_path: PathBuf,
    /// Export : remplacement d'un fichier existant confirmé (second clic).
    overwrite_ok: Option<PathBuf>,
}

impl PortableForm {
    pub fn export(home: &std::path::Path, config_path: &std::path::Path) -> Self {
        Self {
            import: false,
            path: crate::portable::default_export_path(home).display().to_string(),
            parts: crate::portable::Parts::ALL,
            candidates: Vec::new(),
            preview: None,
            error: None,
            config_path: config_path.to_path_buf(),
            overwrite_ok: None,
        }
    }

    pub fn import(home: &std::path::Path, config_path: &std::path::Path) -> Self {
        let candidates = crate::portable::candidates(home);
        let mut f = Self {
            import: true,
            path: candidates.first().map(|p| p.display().to_string()).unwrap_or_default(),
            parts: crate::portable::Parts::ALL,
            candidates,
            preview: None,
            error: None,
            config_path: config_path.to_path_buf(),
            overwrite_ok: None,
        };
        f.refresh_preview();
        f
    }

    fn refresh_preview(&mut self) {
        let path = crate::config::expand_tilde(self.path.trim());
        self.preview = (!self.path.trim().is_empty())
            .then(|| crate::portable::read(&path).map(|b| b.summary()).map_err(|e| format!("{e:#}")));
    }
}

fn portable_form(ui: &mut Ui, f: &mut PortableForm) -> DialogResult {
    ui.heading(if f.import { "Importer une configuration" } else { "Exporter la configuration" });
    ui.add_space(6.0);
    ui.label(if f.import {
        "Ajoute les serveurs, tunnels, configurations série et commandes d'un export (ou du config.toml d'un \
         autre ordinateur). Ce qui existe déjà ici n'est pas modifié."
    } else {
        "Pour retrouver vos serveurs sur un autre ordinateur : Fichier > Importer une configuration… là-bas. \
         Aucun mot de passe n'est exporté (il n'y en a jamais dans la configuration)."
    });
    ui.add_space(8.0);
    ui.label(RichText::new("Fichier").strong());
    let resp = ui.add(TextEdit::singleline(&mut f.path).desired_width(f32::INFINITY));
    if f.import && resp.changed() {
        f.refresh_preview();
    }
    if f.import && !f.candidates.is_empty() {
        style::hint(ui, "Trouvés :");
        let mut chosen = None;
        for c in &f.candidates {
            if ui.selectable_label(f.path == c.display().to_string(), c.display().to_string()).clicked() {
                chosen = Some(c.display().to_string());
            }
        }
        if let Some(c) = chosen {
            f.path = c;
            f.refresh_preview();
        }
    }
    match &f.preview {
        Some(Ok(summary)) => {
            ui.label(RichText::new(format!("Contenu : {summary}")).color(Color32::from_rgb(90, 180, 90)));
        }
        Some(Err(e)) => {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        None => {}
    }
    ui.add_space(8.0);
    ui.label(RichText::new(if f.import { "Importer" } else { "Exporter" }).strong());
    ui.checkbox(&mut f.parts.servers, "Serveurs SSH (avec leurs rebonds) et tunnels");
    ui.checkbox(&mut f.parts.serial, "Configurations série");
    ui.checkbox(&mut f.parts.snippets, "Commandes enregistrées");
    if let Some(err) = &f.error {
        ui.colored_label(ui.visuals().error_fg_color, err);
    }
    let mut r = DialogResult::Keep;
    style::dialog_buttons(ui, |ui| {
        let label = if f.import { "Importer" } else { "Exporter" };
        let ready = f.parts.any() && !f.path.trim().is_empty() && (!f.import || matches!(f.preview, Some(Ok(_))));
        if style::primary(ui, ready, label).clicked() {
            let path = crate::config::expand_tilde(f.path.trim());
            let same = |a: &std::path::Path, b: &std::path::Path| {
                a == b || a.canonicalize().ok().is_some_and(|a| b.canonicalize().ok().is_some_and(|b| a == b))
            };
            if !f.import && same(&path, &f.config_path) {
                f.error = Some("C'est le fichier de configuration d'Oxyterm : choisissez un autre nom.".into());
            } else if !f.import && path.exists() && f.overwrite_ok.as_ref() != Some(&path) {
                f.error = Some(format!("{} existe déjà : cliquez de nouveau sur « Exporter » pour le remplacer.", path.display()));
                f.overwrite_ok = Some(path);
            } else {
                r = DialogResult::Portable { import: f.import, path, parts: f.parts };
            }
        }
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
    });
    r
}

pub enum DialogResult {
    Keep,
    Close,
    SaveSnippets(Vec<Snippet>),
    SaveServer { profile: ServerProfile, connect: bool },
    SavePreferences(Box<Settings>),
    DeleteServer(u64),
    Mkdir { tab: u64, side: Side, path: PathBuf },
    Rename { tab: u64, side: Side, from: PathBuf, to: PathBuf },
    Delete { tab: u64, side: Side, paths: Vec<PathBuf> },
    Chmod { tab: u64, side: Side, path: PathBuf, mode: u32 },
    SaveTunnel { spec: TunnelSpec, start: bool },
    DeleteTunnel(u64),
    SaveSerial { profile: SerialProfile, open: bool, tab: Option<u64> },
    DeleteSerial(u64),
    Portable { import: bool, path: PathBuf, parts: crate::portable::Parts },
    Key { server: Option<u64>, key: super::keys::KeyChoice },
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
                let mut r = DialogResult::Keep;
                style::dialog_buttons(ui, |ui| {
                    if style::danger(ui, "Supprimer").clicked() {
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
                let mut r = DialogResult::Keep;
                style::dialog_buttons(ui, |ui| {
                    let ok = style::primary(ui, check.is_ok(), "Créer").clicked();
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
                let mut r = DialogResult::Keep;
                style::dialog_buttons(ui, |ui| {
                    let ok = style::primary(ui, check.is_ok(), "Renommer").clicked();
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
                let mut r = DialogResult::Keep;
                // Entrée confirme, Échap annule (fermeture de la fenêtre).
                let enter = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
                style::dialog_buttons(ui, |ui| {
                    let confirm = style::danger(ui, "Supprimer (Entrée)").on_hover_text("Entrée : supprimer · Échap : annuler");
                    if confirm.clicked() || enter {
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
                let mut r = DialogResult::Keep;
                style::dialog_buttons(ui, |ui| {
                    if style::danger(ui, "Quitter").clicked() {
                        r = DialogResult::Quit;
                    }
                    if ui.button("Continuer les transferts").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::Preferences(form) => prefs_form(ui, form),
            Dialog::Tunnel(form) => tunnel_form(ui, form),
            Dialog::Serial(form) => serial_form(ui, form),
            Dialog::DeleteSerial { id, name } => {
                ui.heading("Supprimer la configuration série");
                ui.add_space(6.0);
                ui.label(format!("Supprimer « {name} » de la liste ? Les onglets ouverts restent ouverts."));
                let mut r = DialogResult::Keep;
                style::dialog_buttons(ui, |ui| {
                    if style::danger(ui, "Supprimer").clicked() {
                        r = DialogResult::DeleteSerial(*id);
                    }
                    if ui.button("Annuler").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::DeleteTunnel { id, name } => {
                ui.heading("Supprimer le tunnel");
                ui.add_space(6.0);
                ui.label(format!("Supprimer « {name} » ? S'il est actif, il est arrêté."));
                let mut r = DialogResult::Keep;
                style::dialog_buttons(ui, |ui| {
                    if style::danger(ui, "Supprimer").clicked() {
                        r = DialogResult::DeleteTunnel(*id);
                    }
                    if ui.button("Annuler").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
            Dialog::Snippets(list) => snippets_form(ui, list),
            Dialog::Portable(form) => portable_form(ui, form),
            Dialog::Key(form) => super::keys::key_form(ui, form),
            Dialog::About { config } => {
                ui.heading("Oxyterm");
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                ui.add_space(6.0);
                ui.label("Client SSH/SFTP, terminal, tunnels et port série, écrit en Rust (egui + libssh2).");
                ui.label("Logiciel libre sous licence GPL version 3 ou ultérieure.");
                ui.horizontal(|ui| {
                    ui.label("Configuration :");
                    ui.monospace(config.display().to_string());
                });
                let mut r = DialogResult::Keep;
                style::dialog_buttons(ui, |ui| {
                    if ui.button("Fermer").clicked() {
                        r = DialogResult::Close;
                    }
                });
                r
            }
        }
    });
    match modal.inner {
        DialogResult::Keep if modal.should_close() => DialogResult::Close,
        r => r,
    }
}

/// Commandes enregistrées : nom, texte, exécution ; ajout et suppression.
fn snippets_form(ui: &mut Ui, list: &mut Vec<Snippet>) -> DialogResult {
    ui.heading("Commandes enregistrées");
    style::hint(ui, "Envoyées d'un clic depuis le menu ⚡ des terminaux. Plusieurs lignes : une commande par ligne.");
    ui.add_space(6.0);
    let mut remove = None;
    egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
        for (i, s) in list.iter_mut().enumerate() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut s.name).hint_text("Nom").desired_width(220.0));
                    ui.checkbox(&mut s.run, "Exécuter (Entrée)")
                        .on_hover_text("Sinon, le texte est seulement tapé, à compléter avant de valider.");
                    if ui.button("🗑").on_hover_text("Supprimer cette commande").clicked() {
                        remove = Some(i);
                    }
                });
                ui.add(
                    TextEdit::multiline(&mut s.command)
                        .hint_text("ex. sudo systemctl status nginx")
                        .code_editor()
                        .desired_rows(2)
                        .desired_width(460.0),
                );
            });
        }
    });
    if let Some(i) = remove {
        list.remove(i);
    }
    if ui.button("➕ Nouvelle commande").clicked() {
        list.push(Snippet { name: String::new(), command: String::new(), run: true });
    }
    let mut r = DialogResult::Keep;
    style::dialog_buttons(ui, |ui| {
        if style::primary(ui, true, "Enregistrer").clicked() {
            let kept: Vec<Snippet> = list
                .iter()
                .filter(|s| !s.command.trim().is_empty())
                .map(|s| {
                    let mut s = s.clone();
                    if s.name.trim().is_empty() {
                        s.name = s.command.lines().next().unwrap_or("").chars().take(40).collect();
                    }
                    s
                })
                .collect();
            r = DialogResult::SaveSnippets(kept);
        }
        if ui.button("Annuler").clicked() {
            r = DialogResult::Close;
        }
    });
    r
}

fn server_form(ui: &mut Ui, form: &mut ServerForm) -> DialogResult {
    ui.heading(if form.is_new { "Nouveau serveur" } else { "Modifier le serveur" });
    ui.add_space(8.0);
    let p = &mut form.profile;
    style::form_grid("server-form").show(ui, |ui| {
        ui.label("Nom");
        ui.add(TextEdit::singleline(&mut p.name).hint_text("ex. Production web").desired_width(FIELD_W));
        ui.end_row();

        ui.label("Groupe");
        ui.add(TextEdit::singleline(&mut p.group).hint_text("facultatif").desired_width(FIELD_W));
        ui.end_row();

        ui.label("Hôte *");
        ui.add(TextEdit::singleline(&mut p.host).hint_text("nom ou adresse IP").desired_width(FIELD_W));
        ui.end_row();

        ui.label("Port");
        ui.add(TextEdit::singleline(&mut form.port).desired_width(70.0));
        ui.end_row();

        ui.label("Utilisateur");
        ui.add(TextEdit::singleline(&mut p.username).hint_text(local_username()).desired_width(FIELD_W));
        ui.end_row();

        ui.label("Authentification");
        egui::ComboBox::from_id_salt("auth-method")
            .selected_text(p.auth.label())
            .width(FIELD_W)
            .show_ui(ui, |ui| {
                for m in AuthMethod::ALL {
                    ui.selectable_value(&mut p.auth, m, m.label());
                }
            });
        ui.end_row();

        if matches!(p.auth, AuthMethod::Key | AuthMethod::Auto) {
            ui.label(if p.auth == AuthMethod::Key { "Clé privée *" } else { "Clé privée" });
            ui.add(TextEdit::singleline(&mut form.key).hint_text("~/.ssh/id_ed25519").desired_width(FIELD_W));
            ui.end_row();
        }

        ui.label("Rebond (ProxyJump)");
        let jump_name = |id: Option<u64>| match id {
            None => "Aucun (connexion directe)".to_string(),
            Some(id) => form.jumps.iter().find(|(j, _)| *j == id).map(|(_, n)| n.clone()).unwrap_or_else(|| "?".into()),
        };
        egui::ComboBox::from_id_salt("jump-host")
            .selected_text(jump_name(p.jump))
            .width(FIELD_W)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut p.jump, None, jump_name(None));
                for (id, name) in &form.jumps {
                    ui.selectable_value(&mut p.jump, Some(*id), format!("🖧 {name}"));
                }
            })
            .response
            .on_hover_text("Serveur enregistré par lequel passer pour joindre celui-ci (bastion).");
        ui.end_row();

        ui.label("Explorateur de fichiers");
        egui::ComboBox::from_id_salt("server-files")
            .selected_text(p.files.label())
            .width(FIELD_W)
            .show_ui(ui, |ui| {
                for f in FileProtocol::ALL {
                    ui.selectable_value(&mut p.files, f, f.label());
                }
            })
            .response
            .on_hover_text(
                "Auto essaie SFTP, puis SCP si le serveur n'offre pas SFTP : il convient presque toujours. \
                 SFTP fait tout. SCP sert aux serveurs sans SFTP (routeurs, OpenWrt avec dropbear, systèmes \
                 embarqués) : fichiers par scp, le reste par des commandes du shell ; pas de reprise des \
                 téléchargements. « Aucun » : double-clic ouvre le terminal.",
            );
        ui.end_row();

        ui.label("Agent SSH");
        let agent_tip = "Les programmes lancés dans le terminal sur ce serveur (git, ssh…) utilisent les clés de \
            l'agent de cet ordinateur, sans les copier. N'activez cela que pour des serveurs de confiance : \
            leur administrateur pourrait s'en servir pendant la session.";
        ui.add_enabled(cfg!(unix), egui::Checkbox::new(&mut p.forward_agent, "Transférer l'agent au terminal (ssh -A)"))
            .on_hover_text(agent_tip)
            .on_disabled_hover_text("Pas encore disponible sous Windows.");
        ui.end_row();

        ui.label("Dossier distant");
        ui.add(TextEdit::singleline(&mut p.remote_dir).hint_text("dossier personnel").desired_width(FIELD_W));
        ui.end_row();

        ui.label("Dossier local");
        ui.add(TextEdit::singleline(&mut p.local_dir).hint_text("dossier personnel").desired_width(FIELD_W));
        ui.end_row();
    });
    ui.add_space(4.0);
    style::hint(
        ui,
        "Les mots de passe ne sont jamais écrits dans la configuration. Pour ne plus les taper, cochez « Mémoriser » \
         à la connexion : ils vont dans le trousseau du système.",
    );
    if let Some(err) = &form.error {
        ui.colored_label(ui.visuals().error_fg_color, err);
    }
    let mut r = DialogResult::Keep;
    style::dialog_buttons(ui, |ui| {
        let save = style::primary(ui, true, "Enregistrer").clicked();
        let save_connect = ui.button("Enregistrer et se connecter").clicked();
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
    let mut r = DialogResult::Keep;
    style::dialog_buttons(ui, |ui| {
        if style::primary(ui, true, "Appliquer").clicked() {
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
    prompt_modal(ctx, Id::new(("oxyterm-prompt", tab.id)), &title, &kind, &mut tab.prompt_inputs, &mut tab.prompt_fresh)
}

/// Clé d'hôte changée : alerte, puis annuler ou remplacer l'ancienne clé.
fn host_key_changed(ui: &mut Ui, info: &HostKeyInfo) -> Option<PromptReply> {
    let changed = info.changed.as_ref()?;
    let spec = if info.port == 22 { info.host.clone() } else { format!("{}:{}", info.host, info.port) };
    ui.heading(RichText::new("⚠ La clé du serveur a changé").color(ui.visuals().error_fg_color));
    ui.add_space(4.0);
    ui.label(format!("{spec} ne présente plus la clé enregistrée pour lui."));
    ui.label(
        "Soit la machine a changé (réinstallée, remplacée, ou une autre a pris cette adresse), \
         soit quelqu'un intercepte la connexion.",
    );
    ui.add_space(4.0);
    egui::Grid::new("hostkey-changed").num_columns(2).show(ui, |ui| {
        ui.label("Clé reçue");
        ui.monospace(format!("{} {}", info.key_type, info.fingerprint));
        ui.end_row();
        ui.label("Clé enregistrée");
        ui.monospace(&changed.old_fingerprint);
        ui.end_row();
        ui.label("Fichier");
        ui.monospace(format!("{}, ligne {}", info.known_hosts.display(), changed.line));
        ui.end_row();
    });
    ui.add_space(4.0);
    style::hint(
        ui,
        "Ne continuez que si vous savez pourquoi la clé a changé. En cas de doute, vérifiez l'empreinte \
         reçue auprès de l'administrateur du serveur.",
    );
    let mut r = None;
    style::dialog_buttons(ui, |ui| {
        if style::danger(ui, "Remplacer la clé et se connecter")
            .on_hover_text(format!(
                "Retire l'ancienne clé de {} (copie gardée en .old) et enregistre la nouvelle",
                info.known_hosts.display()
            ))
            .clicked()
        {
            r = Some(PromptReply::HostKey(HostKeyDecision::AcceptAndSave));
        }
        if ui.button("Annuler").clicked() {
            r = Some(PromptReply::HostKey(HostKeyDecision::Reject));
        }
    });
    r
}

fn remember_checkbox(ui: &mut Ui, remember: &mut bool) {
    ui.checkbox(remember, "Mémoriser dans le trousseau du système").on_hover_text(
        "Enregistré par le système (GNOME Keyring, KWallet, Trousseau macOS, Gestionnaire \
         d'identification Windows), jamais dans le fichier de configuration. Il ne sera plus demandé.",
    );
}

/// Fenêtre d'une question (mot de passe, clé d'hôte, conflit…). `title`
/// indique qui la pose ; `fresh` donne le focus au premier champ.
pub fn prompt_modal(
    ctx: &egui::Context,
    id: Id,
    title: &str,
    kind: &PromptKind,
    inputs: &mut Vec<String>,
    fresh: &mut bool,
) -> Option<PromptReply> {
    let n_inputs = match kind {
        PromptKind::Secret { .. } => 1,
        PromptKind::KeyboardInteractive { prompts, .. } => prompts.len(),
        _ => 0,
    };
    if inputs.len() != n_inputs {
        *inputs = vec![String::new(); n_inputs];
    }
    let fresh = std::mem::take(fresh);
    // Case « Mémoriser » : décochée à chaque nouvelle question.
    let remember_id = id.with("remember");
    let mut remember = !fresh && ctx.data(|d| d.get_temp::<bool>(remember_id)).unwrap_or(false);
    let reply_text = |values: Vec<String>, remember: bool| {
        if remember { PromptReply::TextRemember(values) } else { PromptReply::Text(values) }
    };

    let modal = egui::Modal::new(id).show(ctx, |ui| {
        ui.set_min_width(420.0);
        ui.set_max_width(600.0);
        ui.label(RichText::new(title).weak());
        match kind {
            PromptKind::Secret { title, message, can_remember } => {
                ui.heading(format!("🔑 {title}"));
                ui.add_space(4.0);
                ui.label(message);
                let resp = ui.add(TextEdit::singleline(&mut inputs[0]).password(true).desired_width(f32::INFINITY));
                if fresh {
                    resp.request_focus();
                }
                if *can_remember {
                    remember_checkbox(ui, &mut remember);
                }
                let mut r = None;
                style::dialog_buttons(ui, |ui| {
                    if style::primary(ui, true, "Valider").clicked() || enter_pressed(&resp, ui) {
                        r = Some(reply_text(vec![std::mem::take(&mut inputs[0])], remember));
                    }
                    if ui.button("Annuler").clicked() {
                        r = Some(PromptReply::Cancel);
                    }
                });
                r
            }
            PromptKind::KeyboardInteractive { title, instructions, prompts, can_remember } => {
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
                if *can_remember {
                    remember_checkbox(ui, &mut remember);
                }
                let mut r = None;
                style::dialog_buttons(ui, |ui| {
                    if style::primary(ui, true, "Valider").clicked() || submit {
                        r = Some(reply_text(std::mem::take(inputs), remember));
                    }
                    if ui.button("Annuler").clicked() {
                        r = Some(PromptReply::Cancel);
                    }
                });
                r
            }
            PromptKind::HostKey(info) if info.changed.is_some() => host_key_changed(ui, info),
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
                style::hint(ui, "Vérifiez cette empreinte auprès de l'administrateur du serveur avant d'accepter.");
                let mut r = None;
                style::dialog_buttons(ui, |ui| {
                    if style::primary(ui, true, "Accepter et enregistrer")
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
                if info.changed_remotely {
                    ui.heading("⚠ Le fichier a été modifié sur le serveur");
                    ui.label("Il a changé depuis que vous l'avez ouvert. L'écraser effacera ces modifications.");
                } else {
                    ui.heading("Le fichier existe déjà");
                }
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
                ui.add_space(4.0);
                ui.separator();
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
    ctx.data_mut(|d| d.insert_temp(remember_id, remember));
    modal.inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Modifiers, Pos2, RawInput, Rect, vec2};

    fn key(key: Key) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
    }

    /// Une image du dialogue avec ces événements ; renvoie sa réponse.
    fn frame(ctx: &egui::Context, dialog: &mut Dialog, events: Vec<Event>) -> DialogResult {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))), events, ..Default::default() };
        let mut out = DialogResult::Keep;
        let _ = ctx.run_ui(input, |ui| out = show_dialog(ui.ctx(), dialog));
        out
    }

    /// Suppression de fichiers : Entrée confirme, Échap annule, rien sinon.
    #[test]
    fn delete_confirms_with_enter() {
        let entry = FileEntry {
            name: "a.txt".into(),
            path: PathBuf::from("/tmp/a.txt"),
            is_dir: false,
            is_link: false,
            size: 1,
            mtime: None,
            mode: None,
        };
        let new = || Dialog::Delete { tab: 1, side: Side::Left, entries: vec![entry.clone()], place: "sur cet ordinateur".into() };
        let ctx = egui::Context::default();
        let mut d = new();
        assert!(matches!(frame(&ctx, &mut d, vec![]), DialogResult::Keep));
        match frame(&ctx, &mut d, vec![key(Key::Enter)]) {
            DialogResult::Delete { tab: 1, paths, .. } => assert_eq!(paths, [PathBuf::from("/tmp/a.txt")]),
            _ => panic!("Entrée doit confirmer la suppression"),
        }
        let ctx = egui::Context::default();
        let mut d = new();
        frame(&ctx, &mut d, vec![]);
        assert!(matches!(frame(&ctx, &mut d, vec![key(Key::Escape)]), DialogResult::Close), "Échap annule");
    }
}
