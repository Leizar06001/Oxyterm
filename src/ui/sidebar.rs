//! Liste de gauche : un onglet par type de connexion (serveurs SSH, ports
//! série, tunnels), chacun avec sa recherche et ses actions.

use std::collections::BTreeMap;

use eframe::egui::{self, Align, Id, Layout, RichText, TextEdit, Ui};

use crate::config::{SerialProfile, ServerProfile};
use crate::fsentry;
use crate::tunnel::TunnelStatus;

use super::home::{Launch, port_color};
use super::pane::Side;
use super::tunnels::TunnelAction;
use super::{HEADER_H, OxyApp, ServerAction, SideTab, badge_width, header_row, side_top_pad, status_dot, tab_badge};

/// Champ de recherche suivi de boutons (à droite).
fn search_row(ui: &mut Ui, filter: &mut String, buttons: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            buttons(ui);
            ui.add(TextEdit::singleline(filter).hint_text("🔍 Rechercher").desired_width(f32::INFINITY));
        });
    });
    ui.add_space(4.0);
}

/// Hauteur réservée sous la liste pour la barre de boutons.
fn bottom_height(ui: &Ui) -> f32 {
    2.0 * ui.spacing().interact_size.y + 16.0
}

enum SerialAction {
    Launch(Launch),
    Edit(u64),
    Duplicate(u64),
    Delete(u64),
    Refresh,
}

impl OxyApp {
    pub(super) fn side_panel(&mut self, ui: &mut Ui) {
        let mut select = None;
        // Même hauteur et même trait que la barre des onglets, à côté.
        ui.add_space(side_top_pad(ui));
        header_row(ui, Layout::left_to_right(Align::Center), |ui| {
            // Onglets de la liste, pareils à ceux de la barre des onglets. Quand
            // la liste se rétrécit, ils perdent d'abord leurs icônes, puis leurs
            // noms (gardés dans l'infobulle), seulement s'ils ne tiennent plus à
            // côté des boutons de droite.
            let big = egui::vec2(30.0, HEADER_H);
            let n = self.tunnels.running_count();
            let count = if n > 0 { format!(" ({n})") } else { String::new() };
            let tabs = [
                (SideTab::Ssh, "🖧", "SSH", String::new(), "Serveurs SSH : fichiers (SFTP ou SCP) et terminal"),
                (SideTab::Serial, "🔌", "Série", String::new(), "Ports série : configurations enregistrées et ports détectés"),
                (SideTab::Tunnels, "🔀", "Tunnels", count, "Tunnels SSH : redirections de ports et proxy SOCKS"),
            ];
            let gap = ui.spacing().item_spacing.x;
            let room = ui.available_width() - 2.0 * (big.x + gap);
            let fits = |labels: &[String]| labels.iter().map(|l| badge_width(ui, l) + gap).sum::<f32>() <= room;
            let full: Vec<String> = tabs.iter().map(|(_, icon, name, n, _)| format!("{icon} {name}{n}")).collect();
            let names: Vec<String> = tabs.iter().map(|(_, _, name, n, _)| format!("{name}{n}")).collect();
            let icons_only = !fits(&full) && !fits(&names);
            let labels = if fits(&full) {
                full
            } else if !icons_only {
                names
            } else {
                tabs.iter().map(|(_, icon, _, n, _)| format!("{icon}{n}")).collect()
            };
            for (i, ((tab, _, name, n, tip), label)) in tabs.iter().zip(&labels).enumerate() {
                let tip = if icons_only { format!("{name}{n}\n{tip}") } else { tip.to_string() };
                let (resp, _) = tab_badge(ui, Id::new(("side-tab", i)), self.side_tab == *tab, None, None, label, &tip, None);
                if resp.clicked() {
                    select = Some(*tab);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new(RichText::new("«").size(18.0)).min_size(big))
                    .on_hover_text("Replier la liste (Affichage > Liste de gauche)")
                    .clicked()
                {
                    self.sidebar_open = false;
                    self.close_peek();
                }
                let pinned = self.config.settings.sidebar_pinned;
                let tip = if pinned {
                    "Fixée : reste ouverte à l'ouverture d'un onglet. Cliquer pour qu'elle se replie d'elle-même."
                } else {
                    "Se replie à l'ouverture d'un onglet. Cliquer pour la fixer."
                };
                if ui.add(egui::Button::selectable(pinned, RichText::new("📌").size(15.0)).min_size(big)).on_hover_text(tip).clicked() {
                    self.config.settings.sidebar_pinned = !pinned;
                    // Fixée pendant l'affichage au survol : elle reste dépliée.
                    if !pinned && self.sidebar_peek {
                        self.sidebar_open = true;
                    }
                    self.save_config();
                }
            });
        });
        if let Some(tab) = select {
            // Affichée au survol : change d'onglet sans se déplier.
            if self.sidebar_peek {
                self.switch_side_tab(tab);
            } else {
                self.open_sidebar(tab);
            }
        }
        ui.separator();
        match self.side_tab {
            SideTab::Ssh => self.servers_panel(ui),
            SideTab::Serial => self.serial_panel(ui),
            SideTab::Tunnels => self.tunnels_panel(ui),
        }
    }

    /// Liste repliée : un bandeau d'icônes qui la rouvre sur l'onglet voulu.
    pub(super) fn sidebar_strip(&mut self, ui: &mut Ui) {
        let mut select = None;
        ui.vertical_centered(|ui| {
            // « » » à hauteur des onglets.
            ui.add_space(side_top_pad(ui));
            let big = egui::vec2(30.0, 28.0);
            let unfold = egui::Button::new(egui::RichText::new("»").size(18.0)).min_size(egui::vec2(30.0, HEADER_H));
            if ui.add(unfold).on_hover_text("Déplier la liste de gauche").clicked() {
                select = Some(self.side_tab);
            }
            ui.add_space(6.0);
            let n = self.tunnels.running_count();
            let tunnels = if n > 0 { format!("Tunnels SSH ({n} actif(s))") } else { "Tunnels SSH".into() };
            for (tab, icon, tip) in [
                (SideTab::Ssh, "🖧", "Serveurs SSH".to_string()),
                (SideTab::Serial, "🔌", "Ports série".to_string()),
                (SideTab::Tunnels, "🔀", tunnels),
            ] {
                if ui.add(egui::Button::new(egui::RichText::new(icon).size(17.0)).frame(false).min_size(big)).on_hover_text(tip).clicked() {
                    select = Some(tab);
                }
            }
            if self.config.settings.sidebar_pinned {
                ui.add_space(6.0);
                ui.label("📌").on_hover_text("Liste fixée : elle ne se repliera pas d'elle-même");
            }
        });
        if let Some(tab) = select {
            self.open_sidebar(tab);
        }
    }

    /// Serveurs SSH, par groupe.
    fn servers_panel(&mut self, ui: &mut Ui) {
        let mut action = None;
        search_row(ui, &mut self.server_filter, |ui| {
            if ui.button("📥").on_hover_text("Importer depuis ~/.ssh/config").clicked() {
                action = Some(ServerAction::Import);
            }
            if ui.button("➕").on_hover_text("Nouveau serveur SSH").clicked() {
                action = Some(ServerAction::New);
            }
        });

        let filter = self.server_filter.to_lowercase();
        let mut groups: BTreeMap<String, Vec<&ServerProfile>> = BTreeMap::new();
        for s in &self.config.servers {
            let hay = format!("{} {} {} {}", s.name, s.host, s.username, s.group).to_lowercase();
            if filter.is_empty() || hay.contains(&filter) {
                groups.entry(s.group.clone()).or_default().push(s);
            }
        }
        for list in groups.values_mut() {
            list.sort_by(|a, b| fsentry::natural_cmp(&a.display_name(), &b.display_name()));
        }

        let bottom_h = 2.0 * ui.spacing().interact_size.y + 16.0;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height((ui.available_height() - bottom_h).max(50.0))
            .show(ui, |ui| {
                if self.config.servers.is_empty() {
                    ui.weak("Aucun serveur enregistré.");
                    ui.add_space(4.0);
                    if ui.link("➕ Ajouter un serveur").clicked() {
                        action = Some(ServerAction::New);
                    }
                    if ui.link("📥 Importer ~/.ssh/config").clicked() {
                        action = Some(ServerAction::Import);
                    }
                }
                let selected = self.selected_server;
                let has_tab = self.active.is_some();
                let double_click = self.config.settings.server_double_click;
                let row = |ui: &mut Ui, s: &ServerProfile, action: &mut Option<ServerAction>, sel: &mut Option<u64>| {
                    let files = s.files != crate::config::FileProtocol::None;
                    // Survol de la ligne entière : deux boutons tout à droite
                    // (terminal, fichiers).
                    let line = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), ui.spacing().interact_size.y));
                    let hovered = ui.rect_contains_pointer(line);
                    let opens = if files { double_click.label() } else { "terminal (pas d'explorateur)" };
                    let protocol = match s.files {
                        crate::config::FileProtocol::Scp => "Fichiers par SCP · ",
                        crate::config::FileProtocol::None => "Terminal seulement · ",
                        _ => "",
                    };
                    let resp = ui
                        .horizontal(|ui| {
                            let resp = ui.selectable_label(selected == Some(s.id), format!("🖧 {}", s.display_name())).on_hover_text(
                                format!("{}\n{protocol}Double-clic : {} · clic droit : autres actions", s.target(), opens.to_lowercase()),
                            );
                            if hovered {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if files && ui.small_button("📁").on_hover_text("Ouvrir les fichiers").clicked() {
                                        *action = Some(ServerAction::Connect(s.id));
                                    }
                                    if ui.small_button("🖥").on_hover_text("Ouvrir un terminal SSH").clicked() {
                                        *action = Some(ServerAction::Terminal(s.id));
                                    }
                                });
                            }
                            resp
                        })
                        .inner;
                    if resp.clicked() {
                        *sel = Some(s.id);
                    }
                    if resp.double_clicked() {
                        *action = Some(ServerAction::Open(s.id));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("📁 Fichiers").clicked() {
                            *action = Some(ServerAction::Connect(s.id));
                            ui.close();
                        }
                        if ui.button("⊞ Fichiers + terminal").clicked() {
                            *action = Some(ServerAction::FilesTerminal(s.id));
                            ui.close();
                        }
                        if ui.button("🖥 Terminal SSH").clicked() {
                            *action = Some(ServerAction::Terminal(s.id));
                            ui.close();
                        }
                        ui.separator();
                        for side in Side::BOTH {
                            let label = match side {
                                Side::Left => "⬅ Afficher dans le volet gauche",
                                Side::Right => "➡ Afficher dans le volet droit",
                            };
                            if ui
                                .add_enabled(has_tab, egui::Button::new(label))
                                .on_hover_text("Dans l'onglet actif : deux serveurs côte à côte permettent la copie directe")
                                .on_disabled_hover_text("Ouvrez d'abord un onglet")
                                .clicked()
                            {
                                *action = Some(ServerAction::ShowIn(s.id, side));
                                ui.close();
                            }
                        }
                        if ui.button("✏ Modifier…").clicked() {
                            *action = Some(ServerAction::Edit(s.id));
                            ui.close();
                        }
                        if ui.button("🗐 Dupliquer").clicked() {
                            *action = Some(ServerAction::Duplicate(s.id));
                            ui.close();
                        }
                        if ui.button("🔀 Nouveau tunnel…").clicked() {
                            *action = Some(ServerAction::NewTunnel(s.id));
                            ui.close();
                        }
                        if ui
                            .button("🔑 Installer une clé SSH…")
                            .on_hover_text("Crée (ou choisit) une clé et l'installe sur ce serveur : plus de mot de passe à taper")
                            .clicked()
                        {
                            *action = Some(ServerAction::InstallKey(s.id));
                            ui.close();
                        }
                        if ui
                            .button("🔑 Oublier le mot de passe mémorisé")
                            .on_hover_text("Retire du trousseau du système le mot de passe de ce serveur et la phrase de passe de sa clé")
                            .clicked()
                        {
                            *action = Some(ServerAction::ForgetSecrets(s.id));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("🗑 Supprimer").clicked() {
                            *action = Some(ServerAction::Delete(s.id));
                            ui.close();
                        }
                    });
                };
                let mut sel = self.selected_server;
                for (group, list) in &groups {
                    if group.is_empty() {
                        for s in list {
                            row(ui, s, &mut action, &mut sel);
                        }
                    } else {
                        egui::CollapsingHeader::new(format!("📂 {group}"))
                            .id_salt(("group", group))
                            .default_open(true)
                            .show(ui, |ui| {
                                for s in list {
                                    row(ui, s, &mut action, &mut sel);
                                }
                            });
                    }
                }
                self.selected_server = sel;
            });

        ui.separator();
        let sel = self.selected_server.filter(|id| self.config.server(*id).is_some());
        ui.horizontal(|ui| {
            if ui.add_enabled(sel.is_some(), egui::Button::new("📁 Fichiers")).on_hover_text("Ouvrir les fichiers (SFTP ou SCP)").clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Connect(id));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("🖥")).on_hover_text("Terminal SSH").clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Terminal(id));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("✏")).on_hover_text("Modifier").clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Edit(id));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("🗑")).on_hover_text("Supprimer").clicked()
                && let Some(id) = sel
            {
                action = Some(ServerAction::Delete(id));
            }
        });
        if let Some(a) = action {
            self.handle_server_action(a);
        }
    }

    /// Configurations série enregistrées, puis ports détectés.
    fn serial_panel(&mut self, ui: &mut Ui) {
        let mut action = None;
        search_row(ui, &mut self.serial_filter, |ui| {
            if ui.button("➕").on_hover_text("Nouvelle configuration série").clicked() {
                action = Some(SerialAction::Launch(Launch::NewSerial(None)));
            }
        });
        let filter = self.serial_filter.to_lowercase();
        let mut groups: BTreeMap<&str, Vec<&SerialProfile>> = BTreeMap::new();
        for p in &self.config.serial_profiles {
            let hay = format!("{} {} {}", p.name, p.settings.port, p.group).to_lowercase();
            if filter.is_empty() || hay.contains(&filter) {
                groups.entry(p.group.as_str()).or_default().push(p);
            }
        }
        for list in groups.values_mut() {
            list.sort_by(|a, b| fsentry::natural_cmp(&a.name, &b.name));
        }
        let ports = &self.ports;
        let selected = self.selected_serial;
        let mut sel = selected;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height((ui.available_height() - bottom_height(ui)).max(50.0))
            .show(ui, |ui| {
                if self.config.serial_profiles.is_empty() {
                    ui.weak("Aucune configuration enregistrée.");
                    if ui.link("➕ Nouvelle configuration").clicked() {
                        action = Some(SerialAction::Launch(Launch::NewSerial(None)));
                    }
                    ui.weak("Ou ouvrez un port ci-dessous puis cliquez sur « 💾 ».");
                    ui.add_space(4.0);
                }
                let row = |ui: &mut Ui, p: &SerialProfile, action: &mut Option<SerialAction>, sel: &mut Option<u64>| {
                    let present = crate::serial::port_present(&p.settings.port, ports);
                    ui.horizontal(|ui| {
                        status_dot(ui, port_color(present)).on_hover_text(if present { "Port branché" } else { "Port absent" });
                        let resp = ui
                            .selectable_label(selected == Some(p.id), format!("🔌 {}", p.name))
                            .on_hover_text(format!("{}\nDouble-clic : ouvrir et se connecter", p.summary()));
                        if resp.clicked() {
                            *sel = Some(p.id);
                        }
                        if resp.double_clicked() {
                            *action = Some(SerialAction::Launch(Launch::Serial(p.id)));
                        }
                        resp.context_menu(|ui| {
                            if ui.button("🔌 Ouvrir et se connecter").clicked() {
                                *action = Some(SerialAction::Launch(Launch::Serial(p.id)));
                                ui.close();
                            }
                            if ui.button("✏ Modifier…").clicked() {
                                *action = Some(SerialAction::Edit(p.id));
                                ui.close();
                            }
                            if ui.button("🗐 Dupliquer").clicked() {
                                *action = Some(SerialAction::Duplicate(p.id));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("🗑 Supprimer").clicked() {
                                *action = Some(SerialAction::Delete(p.id));
                                ui.close();
                            }
                        });
                    });
                };
                for (group, list) in &groups {
                    if group.is_empty() {
                        for p in list {
                            row(ui, p, &mut action, &mut sel);
                        }
                    } else {
                        egui::CollapsingHeader::new(format!("📂 {group}"))
                            .id_salt(("serial-group", group))
                            .default_open(true)
                            .show(ui, |ui| {
                                for p in list {
                                    row(ui, p, &mut action, &mut sel);
                                }
                            });
                    }
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Ports détectés").strong());
                    if ui.small_button("🔄").on_hover_text("Actualiser la liste des ports").clicked() {
                        action = Some(SerialAction::Refresh);
                    }
                });
                if ports.is_empty() {
                    ui.weak("Aucun port détecté. Branchez l'appareil puis cliquez sur 🔄.");
                }
                for p in ports {
                    let resp = ui
                        .selectable_label(false, &p.label)
                        .on_hover_text(format!("{}\nDouble-clic : ouvrir avec les derniers réglages", p.path));
                    if resp.double_clicked() {
                        action = Some(SerialAction::Launch(Launch::SerialPort(p.path.clone())));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("🔌 Ouvrir").clicked() {
                            action = Some(SerialAction::Launch(Launch::SerialPort(p.path.clone())));
                            ui.close();
                        }
                        if ui.button("💾 Enregistrer une configuration…").clicked() {
                            action = Some(SerialAction::Launch(Launch::NewSerial(Some(p.path.clone()))));
                            ui.close();
                        }
                    });
                }
            });
        self.selected_serial = sel;

        ui.separator();
        let sel = self.selected_serial.filter(|id| self.config.serial_profile(*id).is_some());
        ui.horizontal(|ui| {
            if ui.add_enabled(sel.is_some(), egui::Button::new("🔌 Ouvrir")).on_hover_text("Ouvrir et se connecter").clicked()
                && let Some(id) = sel
            {
                action = Some(SerialAction::Launch(Launch::Serial(id)));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("✏")).on_hover_text("Modifier").clicked()
                && let Some(id) = sel
            {
                action = Some(SerialAction::Edit(id));
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("🗑")).on_hover_text("Supprimer").clicked()
                && let Some(id) = sel
            {
                action = Some(SerialAction::Delete(id));
            }
        });

        match action {
            Some(SerialAction::Launch(l)) => self.launch(l),
            Some(SerialAction::Edit(id)) => self.edit_serial_profile(id, false),
            Some(SerialAction::Duplicate(id)) => self.edit_serial_profile(id, true),
            Some(SerialAction::Delete(id)) => {
                if let Some(p) = self.config.serial_profile(id) {
                    self.dialog = Some(super::Dialog::DeleteSerial { id, name: p.name.clone() });
                }
            }
            Some(SerialAction::Refresh) => self.ports = crate::serial::list_ports(),
            None => {}
        }
    }

    /// Tunnels : état, démarrage et arrêt ; le détail est sur la page des tunnels.
    fn tunnels_panel(&mut self, ui: &mut Ui) {
        let mut action = None;
        let mut page = false;
        search_row(ui, &mut self.tunnel_filter, |ui| {
            if ui.button("➕").on_hover_text("Nouveau tunnel").clicked() {
                action = Some(TunnelAction::New);
            }
        });
        let filter = self.tunnel_filter.to_lowercase();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height((ui.available_height() - bottom_height(ui)).max(50.0))
            .show(ui, |ui| {
                if self.config.tunnels.is_empty() {
                    ui.weak("Aucun tunnel.");
                    if ui.link("➕ Nouveau tunnel").clicked() {
                        action = Some(TunnelAction::New);
                    }
                    ui.weak("Un tunnel fait passer des connexions TCP par un serveur SSH (-L, -R, -D).");
                }
                for spec in &self.config.tunnels {
                    let server = self.config.server(spec.server_id).map(|s| s.display_name());
                    let hay = format!("{} {}", spec.name, server.as_deref().unwrap_or("")).to_lowercase();
                    if !filter.is_empty() && !hay.contains(&filter) {
                        continue;
                    }
                    let status = self.tunnels.manager.info(spec.id).map(|i| i.status).unwrap_or(TunnelStatus::Stopped);
                    let started = status.is_active();
                    let (color, state) = match &status {
                        TunnelStatus::Stopped => (egui::Color32::GRAY, "arrêté".to_string()),
                        TunnelStatus::Connecting => (egui::Color32::from_rgb(230, 170, 40), "connexion…".to_string()),
                        TunnelStatus::Running => (egui::Color32::from_rgb(80, 190, 90), "actif".to_string()),
                        TunnelStatus::Failed(e) => (ui.visuals().error_fg_color, format!("échec : {e}")),
                    };
                    let summary = spec.summary(server.as_deref().unwrap_or("serveur supprimé"));
                    ui.horizontal(|ui| {
                        status_dot(ui, color).on_hover_text(&state);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let (icon, tip) = if started { ("⏹", "Arrêter") } else { ("▶", "Démarrer") };
                            if ui.add_enabled(server.is_some() || started, egui::Button::new(icon).small()).on_hover_text(tip).clicked() {
                                action = Some(if started { TunnelAction::Stop(spec.id) } else { TunnelAction::Start(spec.id) });
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let resp = ui
                                    .add(egui::Button::selectable(false, format!("🔀 {}", spec.name)).truncate())
                                    .on_hover_text(format!("{summary}\n{} · double-clic : démarrer / arrêter", state));
                                if resp.double_clicked() && (server.is_some() || started) {
                                    action = Some(if started { TunnelAction::Stop(spec.id) } else { TunnelAction::Start(spec.id) });
                                }
                                resp.context_menu(|ui| {
                                    if started {
                                        if ui.button("⏹ Arrêter").clicked() {
                                            action = Some(TunnelAction::Stop(spec.id));
                                            ui.close();
                                        }
                                    } else if ui.add_enabled(server.is_some(), egui::Button::new("▶ Démarrer")).clicked() {
                                        action = Some(TunnelAction::Start(spec.id));
                                        ui.close();
                                    }
                                    if ui.button("✏ Modifier…").clicked() {
                                        action = Some(TunnelAction::Edit(spec.id));
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui.button("🗑 Supprimer").clicked() {
                                        action = Some(TunnelAction::Delete(spec.id));
                                        ui.close();
                                    }
                                });
                            });
                        });
                    });
                }
            });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("📜 Détails et journal").on_hover_text("Page des tunnels : trafic, erreurs, journal").clicked() {
                page = true;
            }
        });
        if page {
            self.show_tunnels();
        }
        if let Some(a) = action {
            self.handle_tunnel_action(a);
        }
    }
}
