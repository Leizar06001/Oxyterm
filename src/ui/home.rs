//! Page d'accueil (lanceur) et menu « ➕ Nouvelle session » : tous les types
//! de connexion au même endroit, avec les sessions récentes.

use std::collections::BTreeMap;

use eframe::egui::{self, Align2, Color32, FontId, RichText, Sense, TextEdit, Ui, vec2};

use crate::config::{Config, Recent, RecentKind, SerialProfile, ServerProfile};
use crate::fsentry;
use crate::serial::PortInfo;

use super::OxyApp;

/// Ce qui peut s'ouvrir depuis l'accueil, le menu ➕ ou les listes de gauche.
#[derive(Clone, Debug, PartialEq)]
pub enum Launch {
    /// Fichiers d'un serveur (SFTP ou SCP).
    Files(u64),
    /// Fichiers d'un serveur avec son terminal à côté.
    FilesTerminal(u64),
    /// Terminal SSH.
    Terminal(u64),
    /// Terminal de cette machine.
    Local,
    /// Configuration série enregistrée.
    Serial(u64),
    /// Port série détecté, avec les derniers réglages.
    SerialPort(String),
    /// Nouvelle configuration série (port éventuel déjà choisi).
    NewSerial(Option<String>),
    Tunnels,
    NewTunnel,
    NewServer,
    Import,
    Preferences,
}

/// Serveurs regroupés comme dans la liste de gauche.
fn grouped(servers: &[ServerProfile]) -> BTreeMap<&str, Vec<&ServerProfile>> {
    let mut groups: BTreeMap<&str, Vec<&ServerProfile>> = BTreeMap::new();
    for s in servers {
        groups.entry(s.group.as_str()).or_default().push(s);
    }
    for list in groups.values_mut() {
        list.sort_by(|a, b| fsentry::natural_cmp(&a.display_name(), &b.display_name()));
    }
    groups
}

/// Choix d'un serveur dans un menu : `make` donne l'action pour un serveur.
pub fn server_choices(ui: &mut Ui, servers: &[ServerProfile], make: fn(u64) -> Launch, out: &mut Option<Launch>) {
    if servers.is_empty() {
        ui.weak("Aucun serveur enregistré");
    }
    for (group, list) in grouped(servers) {
        if !group.is_empty() {
            ui.label(RichText::new(group).small().weak());
        }
        for s in list {
            if ui.button(format!("🖧 {}", s.display_name())).on_hover_text(s.target()).clicked() {
                *out = Some(make(s.id));
                ui.close();
            }
        }
    }
    ui.separator();
    if ui.button("➕ Nouveau serveur…").clicked() {
        *out = Some(Launch::NewServer);
        ui.close();
    }
}

/// Choix d'un port série : configurations enregistrées puis ports détectés.
pub fn serial_choices(ui: &mut Ui, profiles: &[SerialProfile], ports: &[PortInfo], out: &mut Option<Launch>) {
    if !profiles.is_empty() {
        ui.label(RichText::new("Configurations").small().weak());
    }
    let mut sorted: Vec<&SerialProfile> = profiles.iter().collect();
    sorted.sort_by(|a, b| a.group.cmp(&b.group).then_with(|| fsentry::natural_cmp(&a.name, &b.name)));
    for p in sorted {
        if ui.button(format!("🔌 {}", p.name)).on_hover_text(p.summary()).clicked() {
            *out = Some(Launch::Serial(p.id));
            ui.close();
        }
    }
    ui.label(RichText::new("Ports détectés").small().weak());
    if ports.is_empty() {
        ui.weak("Aucun port détecté");
    }
    for p in ports {
        if ui.button(&p.label).on_hover_text("Ouvrir avec les derniers réglages").clicked() {
            *out = Some(Launch::SerialPort(p.path.clone()));
            ui.close();
        }
    }
    ui.separator();
    if ui.button("➕ Nouvelle configuration…").clicked() {
        *out = Some(Launch::NewSerial(None));
        ui.close();
    }
}

/// Contenu du menu « ➕ Nouvelle session ».
pub fn new_session_menu(ui: &mut Ui, config: &Config, ports: &[PortInfo], out: &mut Option<Launch>) {
    let servers = &config.servers;
    ui.menu_button("📁 Fichiers", |ui| server_choices(ui, servers, Launch::Files, out));
    ui.menu_button("⊞ Fichiers + terminal", |ui| server_choices(ui, servers, Launch::FilesTerminal, out));
    ui.menu_button("🖥 Terminal SSH", |ui| server_choices(ui, servers, Launch::Terminal, out));
    if crate::shell::LOCAL_AVAILABLE && ui.button("💻 Terminal local").clicked() {
        *out = Some(Launch::Local);
        ui.close();
    }
    ui.menu_button("🔌 Port série", |ui| serial_choices(ui, &config.serial_profiles, ports, out));
    ui.separator();
    if ui.button("🔀 Tunnels SSH").clicked() {
        *out = Some(Launch::Tunnels);
        ui.close();
    }
    if ui.button("➕ Nouveau tunnel…").clicked() {
        *out = Some(Launch::NewTunnel);
        ui.close();
    }
}

/// Carte cliquable de la page d'accueil.
/// Écart entre les cartes, et entre les colonnes sous elles.
const CARD_GAP: f32 = 10.0;
/// Largeur minimale d'une carte.
const CARD_MIN_W: f32 = 170.0;

/// Largeur des cartes pour que chaque rangée (4 au plus) remplisse `width`.
fn card_width(width: f32) -> f32 {
    let per_row = ((width + CARD_GAP) / (CARD_MIN_W + CARD_GAP)).floor().clamp(1.0, 4.0);
    ((width - (per_row - 1.0) * CARD_GAP) / per_row).floor()
}

fn card(ui: &mut Ui, w: f32, icon: &str, title: &str, sub: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 92.0), Sense::click());
    let v = ui.style().interact(&resp);
    let painter = ui.painter();
    painter.rect(rect, 8.0, v.weak_bg_fill, v.bg_stroke, egui::StrokeKind::Inside);
    let text = ui.visuals().strong_text_color();
    let sub_color = ui.visuals().text_color();
    let at = |dy: f32| rect.left_top() + vec2(14.0, dy);
    painter.text(at(10.0), Align2::LEFT_TOP, icon, FontId::proportional(24.0), text);
    painter.text(at(44.0), Align2::LEFT_TOP, title, FontId::proportional(15.0), text);
    painter.text(at(66.0), Align2::LEFT_TOP, sub, FontId::proportional(12.0), sub_color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl OxyApp {
    /// Ouvre ce qui est demandé et le note dans les sessions récentes.
    pub(super) fn launch(&mut self, l: Launch) {
        let server = |app: &Self, id: u64| app.config.server(id).cloned();
        // Serveur sans explorateur de fichiers : son terminal à la place.
        let l = match l {
            Launch::Files(id) | Launch::FilesTerminal(id)
                if self.config.server(id).is_some_and(|p| p.files == crate::config::FileProtocol::None) =>
            {
                self.set_flash("Pas d'explorateur de fichiers pour ce serveur (réglé sur « Aucun ») : terminal ouvert", false);
                Launch::Terminal(id)
            }
            l => l,
        };
        let recent = match l {
            Launch::Files(id) => server(self, id).map(|p| {
                self.open_session(p);
                (RecentKind::Files, Some(id))
            }),
            Launch::FilesTerminal(id) => server(self, id).map(|p| {
                self.open_session(p);
                if let Some(t) = self.tabs.last_mut() {
                    // Après la connexion du volet : le mot de passe saisi sert aussi au terminal.
                    t.term_on_connect = true;
                }
                (RecentKind::FilesTerminal, Some(id))
            }),
            Launch::Terminal(id) => server(self, id).map(|p| {
                self.open_terminal(super::TermTarget::Ssh(Box::new(p)));
                (RecentKind::Terminal, Some(id))
            }),
            Launch::Local => {
                self.open_terminal(super::TermTarget::Local);
                Some((RecentKind::Local, None))
            }
            Launch::Serial(id) => {
                self.open_serial_profile(id);
                self.config.serial_profile(id).is_some().then_some((RecentKind::Serial, Some(id)))
            }
            Launch::SerialPort(port) => {
                self.open_serial_port(&port);
                None
            }
            Launch::NewSerial(port) => {
                self.new_serial_profile(port);
                None
            }
            Launch::Tunnels => {
                self.show_tunnels();
                None
            }
            Launch::NewTunnel => {
                self.show_tunnels();
                self.handle_tunnel_action(super::TunnelAction::New);
                None
            }
            Launch::NewServer => {
                self.handle_server_action(super::ServerAction::New);
                None
            }
            Launch::Import => {
                self.handle_server_action(super::ServerAction::Import);
                None
            }
            Launch::Preferences => {
                self.dialog = Some(super::Dialog::Preferences(Box::new(super::PrefsForm::new(&self.config.settings))));
                None
            }
        };
        if let Some((kind, id)) = recent {
            self.config.push_recent(Recent { kind, id });
            self.save_config();
        }
    }

    /// Libellé et action d'une session récente (si elle vise encore quelque chose).
    fn recent_entry(&self, r: &Recent) -> Option<(String, Launch)> {
        let server = |id: Option<u64>| id.and_then(|id| self.config.server(id)).map(|s| s.display_name());
        Some(match r.kind {
            RecentKind::Files => (format!("📁 {} — fichiers", server(r.id)?), Launch::Files(r.id?)),
            RecentKind::FilesTerminal => (format!("⊞ {} — fichiers + terminal", server(r.id)?), Launch::FilesTerminal(r.id?)),
            RecentKind::Terminal => (format!("🖥 {} — terminal", server(r.id)?), Launch::Terminal(r.id?)),
            RecentKind::Local if crate::shell::LOCAL_AVAILABLE => ("💻 Terminal local".into(), Launch::Local),
            RecentKind::Local => return None,
            RecentKind::Serial => {
                let p = self.config.serial_profile(r.id?)?;
                (format!("🔌 {} — {}", p.name, p.settings.format()), Launch::Serial(p.id))
            }
        })
    }

    /// Page d'accueil : nouvelle session de chaque type, sessions récentes,
    /// connexion rapide et astuces.
    pub(super) fn welcome(&mut self, ui: &mut Ui) {
        let mut launch = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width().min(780.0);
            let margin = ((ui.available_width() - width) / 2.0).max(0.0);
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.add_space(18.0);
                    ui.heading(RichText::new("Oxyterm").size(30.0).strong());
                    ui.label("Terminal SSH, fichiers SFTP, tunnels et port série");
                    ui.add_space(16.0);
                    ui.label(RichText::new("Nouvelle session").strong().size(16.0));
                    ui.add_space(4.0);
                    self.launch_cards(ui, &mut launch);
                    ui.add_space(14.0);

                    ui.horizontal(|ui| {
                        ui.label(RichText::new("⚡ Connexion rapide").strong());
                        let resp = ui.add(
                            TextEdit::singleline(&mut self.quick).hint_text("utilisateur@hôte:port").desired_width(240.0),
                        );
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if ui.button("📁 Fichiers").clicked() || enter {
                            self.quick_connect();
                        }
                    });
                    ui.add_space(14.0);

                    // Deux colonnes : la seconde commence au droit d'une carte.
                    let col_w = (width - CARD_GAP) / 2.0;
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = CARD_GAP;
                        ui.vertical(|ui| {
                            ui.set_width(col_w);
                            ui.label(RichText::new("Récents").strong().size(16.0));
                            let entries: Vec<(String, Launch)> =
                                self.config.recent.iter().filter_map(|r| self.recent_entry(r)).collect();
                            if entries.is_empty() {
                                ui.weak("Les sessions ouvertes apparaîtront ici.");
                            }
                            for (label, l) in entries {
                                if ui.link(label).clicked() {
                                    launch = Some(l);
                                }
                            }
                        });
                        ui.vertical(|ui| {
                            ui.set_width(col_w);
                            ui.label(RichText::new("Configurer").strong().size(16.0));
                            for (label, l) in [
                                ("➕ Nouveau serveur SSH…", Launch::NewServer),
                                ("📥 Importer ~/.ssh/config", Launch::Import),
                                ("➕ Nouvelle configuration série…", Launch::NewSerial(None)),
                                ("➕ Nouveau tunnel SSH…", Launch::NewTunnel),
                                ("⚙ Préférences…", Launch::Preferences),
                            ] {
                                if ui.link(label).clicked() {
                                    launch = Some(l);
                                }
                            }
                        });
                    });
                    ui.add_space(14.0);

                    egui::CollapsingHeader::new(RichText::new("💡 Astuces").strong().size(16.0)).default_open(false).show(ui, |ui| {
                        for tip in TIPS {
                            ui.label(RichText::new(format!("• {tip}")).weak());
                        }
                    });
                    ui.add_space(12.0);
                });
            });
        });
        if let Some(l) = launch {
            self.launch(l);
        }
    }

    /// Une carte par type de session ; un clic ouvre le choix du serveur ou du port.
    fn launch_cards(&mut self, ui: &mut Ui, launch: &mut Option<Launch>) {
        let w = card_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(CARD_GAP, CARD_GAP);
            let servers = &self.config.servers;
            let resp = card(ui, w, "📁", "Fichiers", "Parcourir, transférer");
            egui::Popup::menu(&resp).show(|ui| server_choices(ui, servers, Launch::Files, launch));
            let resp = card(ui, w, "⊞", "Fichiers + terminal", "Les deux côte à côte");
            egui::Popup::menu(&resp).show(|ui| server_choices(ui, servers, Launch::FilesTerminal, launch));
            let resp = card(ui, w, "🖥", "Terminal SSH", "Shell sur un serveur");
            egui::Popup::menu(&resp).show(|ui| server_choices(ui, servers, Launch::Terminal, launch));
            if crate::shell::LOCAL_AVAILABLE && card(ui, w, "💻", "Terminal local", "Shell de cet ordinateur").clicked() {
                *launch = Some(Launch::Local);
            }
            let resp = card(ui, w, "🔌", "Port série", "Arduino, ESP32, routeur…");
            if resp.clicked() {
                self.ports = crate::serial::list_ports();
            }
            egui::Popup::menu(&resp).show(|ui| serial_choices(ui, &self.config.serial_profiles, &self.ports, launch));
            let n = self.tunnels.running_count();
            let sub = if n > 0 { format!("{n} actif(s)") } else { "Redirections de ports".into() };
            if card(ui, w, "🔀", "Tunnels SSH", &sub).clicked() {
                *launch = Some(Launch::Tunnels);
            }
        });
    }
}

/// Astuces de la page d'accueil.
const TIPS: [&str; 10] = [
    "La liste de gauche a un onglet par type : serveurs SSH, ports série et tunnels.",
    "Double-clic sur un serveur : ses fichiers ; clic droit : terminal, fichiers + terminal, tunnel…",
    "Dans un onglet de fichiers, « 🖥 Terminal » ouvre un terminal à côté ; « 💻 Volet local » masque alors les fichiers de cet ordinateur.",
    "La poignée entre deux volets se glisse ; un double-clic redonne des parts égales.",
    "Cochez « Mémoriser » dans la fenêtre du mot de passe pour ne plus le taper (trousseau du système).",
    "Glissez des fichiers d'un volet à l'autre (dossiers compris), ou depuis le gestionnaire de fichiers.",
    "Deux serveurs côte à côte : la copie passe directement de l'un à l'autre.",
    "Port série : « 💾 » enregistre les réglages ; « Horodatage » ajoute l'heure à chaque ligne reçue.",
    "Clic du milieu sur un onglet : le fermer ; clic droit : dupliquer, reconnecter… ; Ctrl+Tab : onglet suivant.",
    "Raccourcis des volets : F5 actualiser · F2 renommer · Suppr supprimer · Retour arrière dossier parent · Ctrl+A tout sélectionner",
];

/// Couleur de la pastille d'un port : branché ou non.
pub fn port_color(present: bool) -> Color32 {
    if present { Color32::from_rgb(80, 190, 90) } else { Color32::GRAY }
}
