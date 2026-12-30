//! Page « Tunnels » : liste des tunnels SSH, démarrage et arrêt, journal et
//! questions (phrase de passe, clé d'hôte…) des tunnels.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use chrono::Local;
use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};

use crate::config::Config;
use crate::fsentry::format_size;
use crate::prompt::PromptRequest;
use crate::session::{Notify, SessionEvent};
use crate::ssh::ConnectParams;
use crate::tunnel::{TunnelInfo, TunnelKind, TunnelManager, TunnelSpec, TunnelStatus};

use super::status_dot;
use super::tab::{LogLevel, LogLine};

pub struct TunnelPrompt {
    pub tunnel: u64,
    pub label: String,
    pub req: PromptRequest,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TunnelAction {
    New,
    Edit(u64),
    Delete(u64),
    Start(u64),
    Stop(u64),
}

pub struct Tunnels {
    pub manager: TunnelManager,
    pub log: Vec<LogLine>,
    pub prompts: VecDeque<TunnelPrompt>,
    pub prompt_inputs: Vec<String>,
    pub prompt_fresh: bool,
    /// Dernière étape annoncée (« Authentification… ») par tunnel.
    step: HashMap<u64, String>,
    /// Échecs déjà signalés, pour ne les annoncer qu'une fois.
    failed: HashMap<u64, String>,
}

impl Tunnels {
    pub fn new(notify: Notify) -> Self {
        Self {
            manager: TunnelManager::new(notify),
            log: Vec::new(),
            prompts: VecDeque::new(),
            prompt_inputs: Vec::new(),
            prompt_fresh: true,
            step: HashMap::new(),
            failed: HashMap::new(),
        }
    }

    pub fn push_log(&mut self, level: LogLevel, text: impl Into<String>) {
        self.log.push(LogLine { time: Local::now().format("%H:%M:%S").to_string(), level, text: text.into() });
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }

    /// Démarre (ou redémarre) un tunnel de la configuration.
    pub fn start(&mut self, spec: &TunnelSpec, config: &Config) -> Result<(), String> {
        let Some(profile) = config.server(spec.server_id) else {
            return Err(format!("Tunnel « {} » : son serveur a été supprimé.", spec.name));
        };
        self.drop_prompts(spec.id);
        self.step.remove(&spec.id);
        self.failed.remove(&spec.id);
        let settings = &config.settings;
        let params = ConnectParams {
            profile: profile.clone(),
            known_hosts: settings.known_hosts_path(),
            connect_timeout: Duration::from_secs(settings.connect_timeout_secs),
            op_timeout: Duration::from_secs(60),
            keepalive: settings.keepalive(),
        };
        self.manager.start(spec, params);
        Ok(())
    }

    pub fn stop(&mut self, spec: &TunnelSpec) {
        let was = self.manager.is_started(spec.id);
        self.manager.stop(spec.id);
        self.drop_prompts(spec.id);
        if was {
            self.push_log(LogLevel::Info, format!("Tunnel « {} » : arrêté", spec.name));
        }
    }

    /// Abandonne les questions d'un tunnel (il cesse de les attendre).
    fn drop_prompts(&mut self, id: u64) {
        let front = self.prompts.front().map(|p| p.tunnel);
        self.prompts.retain(|p| p.tunnel != id);
        if front == Some(id) {
            self.prompt_inputs.clear();
            self.prompt_fresh = true;
        }
    }

    /// Lit les événements des tunnels. Renvoie les messages à afficher dans
    /// la barre d'état (échecs).
    pub fn poll(&mut self, config: &Config) -> Vec<(String, bool)> {
        for (id, ev) in self.manager.drain_events() {
            match ev {
                SessionEvent::Log(m) => self.push_log(LogLevel::Info, m),
                SessionEvent::OpDone(m) => self.push_log(LogLevel::Ok, m),
                SessionEvent::OpError(m) => self.push_log(LogLevel::Error, m),
                SessionEvent::Status(m) => {
                    self.step.insert(id, m);
                }
                SessionEvent::Prompt(req) => {
                    let label = match config.tunnels.iter().find(|t| t.id == id) {
                        Some(t) => {
                            let server = config.server(t.server_id).map(|s| s.name.as_str()).unwrap_or("?");
                            format!("Tunnel « {} » — serveur {server}", t.name)
                        }
                        None => "Tunnel SSH".into(),
                    };
                    if self.prompts.is_empty() {
                        self.prompt_fresh = true;
                    }
                    self.prompts.push_back(TunnelPrompt { tunnel: id, label, req });
                }
                _ => {}
            }
        }
        let mut flashes = Vec::new();
        for t in &config.tunnels {
            match self.manager.info(t.id).map(|i| i.status) {
                Some(TunnelStatus::Failed(e)) => {
                    if self.failed.get(&t.id) != Some(&e) {
                        flashes.push((format!("Tunnel « {} » en échec : {e}", t.name), true));
                        self.failed.insert(t.id, e);
                    }
                }
                _ => {
                    self.failed.remove(&t.id);
                }
            }
        }
        flashes
    }

    /// Tunnels en connexion ou actifs.
    pub fn running_count(&self) -> usize {
        self.manager.running_count()
    }

    pub fn page(&mut self, ui: &mut Ui, config: &Config) -> Vec<TunnelAction> {
        let mut actions = Vec::new();
        ui.horizontal(|ui| {
            ui.heading("🔀 Tunnels SSH");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("➕ Nouveau tunnel").clicked() {
                    actions.push(TunnelAction::New);
                }
            });
        });
        ui.add_space(4.0);
        if config.tunnels.is_empty() {
            ui.add_space(12.0);
            ui.label("Aucun tunnel. Un tunnel fait passer des connexions TCP par un serveur SSH :");
            ui.add_space(4.0);
            for line in [
                "• Local (-L) : un port de cette machine mène à un service vu depuis le serveur (base de données, interface web interne…).",
                "• Distant (-R) : un port ouvert sur le serveur mène à un service de cette machine.",
                "• Dynamique (-D) : un proxy SOCKS local ; tout ce qui l'utilise sort par le serveur.",
            ] {
                ui.label(RichText::new(line).weak());
            }
            ui.add_space(8.0);
            if config.servers.is_empty() {
                ui.label(RichText::new("Ajoutez d'abord un serveur dans la liste de gauche.").weak());
            }
            return actions;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for spec in &config.tunnels {
                let info = self.manager.info(spec.id);
                self.row(ui, spec, info.as_ref(), config, &mut actions);
                ui.add_space(4.0);
            }
        });
        actions
    }

    fn row(&self, ui: &mut Ui, spec: &TunnelSpec, info: Option<&TunnelInfo>, config: &Config, actions: &mut Vec<TunnelAction>) {
        let server = config.server(spec.server_id);
        let status = info.map(|i| i.status.clone()).unwrap_or(TunnelStatus::Stopped);
        let started = status.is_active();
        let (color, text) = match &status {
            _ if server.is_none() => (ui.visuals().error_fg_color, "Serveur supprimé : modifiez le tunnel".to_string()),
            TunnelStatus::Stopped => (Color32::GRAY, "Arrêté".to_string()),
            TunnelStatus::Connecting => (
                Color32::from_rgb(230, 170, 40),
                self.step.get(&spec.id).cloned().unwrap_or_else(|| "Connexion…".into()),
            ),
            TunnelStatus::Running => {
                let i = info.expect("tunnel actif");
                (
                    Color32::from_rgb(80, 190, 90),
                    format!(
                        "Actif · {} connexion(s) ouverte(s), {} au total · envoyé {}, reçu {}",
                        i.active,
                        i.total,
                        format_size(i.sent),
                        format_size(i.received)
                    ),
                )
            }
            TunnelStatus::Failed(e) => (ui.visuals().error_fg_color, format!("Échec : {e}")),
        };
        // Port réellement ouvert (utile quand 0 a été demandé).
        let mut shown = spec.clone();
        if let Some(p) = info.and_then(|i| i.port).filter(|_| status == TunnelStatus::Running) {
            shown.listen_port = p;
        }
        let server_name = server.map(|s| s.name.as_str()).unwrap_or("serveur supprimé");

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                status_dot(ui, color);
                ui.label(RichText::new(&spec.name).strong());
                ui.label(RichText::new(spec.kind.label()).weak());
                if spec.autostart {
                    ui.label(RichText::new("· au lancement").weak()).on_hover_text("Démarré au lancement d'Oxyterm");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("🗑").on_hover_text("Supprimer").clicked() {
                        actions.push(TunnelAction::Delete(spec.id));
                    }
                    if ui.button("✏").on_hover_text("Modifier").clicked() {
                        actions.push(TunnelAction::Edit(spec.id));
                    }
                    if started {
                        if ui.button("⏹ Arrêter").clicked() {
                            actions.push(TunnelAction::Stop(spec.id));
                        }
                    } else if ui.add_enabled(server.is_some(), egui::Button::new("▶ Démarrer")).clicked() {
                        actions.push(TunnelAction::Start(spec.id));
                    }
                    if status == TunnelStatus::Running && spec.kind != TunnelKind::Remote {
                        let addr = format!("{}:{}", shown.listen_host, shown.listen_port);
                        if ui.small_button("📋").on_hover_text(format!("Copier {addr}")).clicked() {
                            ui.ctx().copy_text(addr);
                        }
                    }
                });
            });
            ui.label(RichText::new(shown.summary(server_name)).monospace());
            ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
        });
    }
}
