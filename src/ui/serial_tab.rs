//! Onglet « port série » : réglages, terminal, lignes de contrôle et
//! enregistrement de ce qui est reçu.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use chrono::Local;
use eframe::egui::{self, Align, Color32, Layout, TextEdit, Ui};

use crate::config::SerialProfile;
use crate::serial::{self, BAUD_RATES, FlowOpt, LineEnding, ParityOpt, PortInfo, SerialCmd, SerialEvent, SerialHandle, SerialSettings};
use crate::session::Notify;

use super::status_dot;
use super::terminal::{KeyOpts, Terminal};

#[derive(Clone, Debug, PartialEq)]
pub enum SerialState {
    Closed,
    Opening,
    Open,
    Failed(String),
}

pub struct SerialTab {
    pub id: u64,
    pub settings: SerialSettings,
    /// Réglages en vigueur sur le port ouvert.
    applied: SerialSettings,
    handle: Option<SerialHandle>,
    pub state: SerialState,
    term: Terminal,
    ports: Vec<PortInfo>,
    dtr: bool,
    rts: bool,
    log: Option<(PathBuf, BufWriter<File>)>,
    rx: u64,
    tx: u64,
    notify: Notify,
    /// Configuration enregistrée dont vient l'onglet : (identifiant, nom).
    pub profile: Option<(u64, String)>,
    /// Horodatage : la prochaine donnée reçue commence une ligne.
    line_start: bool,
    /// Affichage hexadécimal : octets de la ligne en cours.
    hex_line: Vec<u8>,
    /// Saisie hexadécimale à envoyer.
    hex_input: String,
    /// Appareil débranché : dernière recherche de son retour.
    reconnect_wait: Option<std::time::Instant>,
    /// Courbes des nombres reçus.
    plot: super::plot::Plotter,
    /// Traceur affiché sous le terminal ; part de la hauteur laissée au terminal.
    plot_visible: bool,
    plot_split: f32,
}

/// Ce que l'application doit faire après l'affichage de l'onglet.
#[derive(Default)]
pub struct SerialOutput {
    pub flash: Option<(String, bool)>,
    /// Connexion lancée avec ces réglages (à mémoriser).
    pub connected: Option<SerialSettings>,
    /// « 💾 » : enregistrer les réglages (dans la configuration de l'onglet
    /// ou dans une nouvelle).
    pub save: bool,
    /// Ouvrir la gestion des commandes enregistrées.
    pub manage_snippets: bool,
}

impl SerialTab {
    /// Nouvel onglet avec les derniers réglages : si leur port a disparu, le
    /// premier port détecté le remplace.
    pub fn new(id: u64, mut settings: SerialSettings, notify: Notify) -> Self {
        let ports = serial::list_ports();
        if !serial::port_present(&settings.port, &ports)
            && let Some(first) = ports.first()
        {
            settings.port = first.path.clone();
        }
        Self::with_ports(id, settings, ports, notify)
    }

    /// Onglet d'une configuration enregistrée : son port est gardé même absent
    /// (jamais remplacé par un autre appareil).
    pub fn from_profile(id: u64, profile: &SerialProfile, notify: Notify) -> Self {
        let mut tab = Self::with_ports(id, profile.settings.clone(), serial::list_ports(), notify);
        tab.profile = Some((profile.id, profile.name.clone()));
        tab
    }

    /// Le port choisi est-il branché ?
    pub fn port_present(&self) -> bool {
        serial::port_present(&self.settings.port, &self.ports)
    }

    /// Se connecte si le port est présent ; sinon l'explique dans le terminal
    /// et renvoie le message d'erreur.
    pub fn connect_if_present(&mut self) -> Result<(), String> {
        if self.port_present() {
            self.connect();
            return Ok(());
        }
        let msg = format!("Port {} absent : branchez l'appareil puis cliquez sur « Connecter ».", self.settings.port.trim());
        self.term.feed(format!("\x1b[33m[{msg}]\x1b[0m\r\n").as_bytes());
        Err(msg)
    }

    fn with_ports(id: u64, settings: SerialSettings, ports: Vec<PortInfo>, notify: Notify) -> Self {
        Self {
            id,
            applied: settings.clone(),
            settings,
            handle: None,
            state: SerialState::Closed,
            term: Terminal::new(),
            ports,
            dtr: true,
            rts: true,
            log: None,
            rx: 0,
            tx: 0,
            notify,
            profile: None,
            line_start: true,
            hex_line: Vec::new(),
            hex_input: String::new(),
            reconnect_wait: None,
            plot: super::plot::Plotter::default(),
            plot_visible: false,
            plot_split: 0.55,
        }
    }

    fn port_name(&self) -> String {
        let p = self.settings.port.trim();
        p.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("port série").to_string()
    }

    pub fn title(&self) -> String {
        match &self.profile {
            Some((_, name)) => format!("🔌 {name}"),
            None => format!("🔌 {}", self.port_name()),
        }
    }

    pub fn tooltip(&self) -> String {
        let state = match &self.state {
            SerialState::Closed => "fermé".to_string(),
            SerialState::Opening => "ouverture…".to_string(),
            SerialState::Open => "ouvert".to_string(),
            SerialState::Failed(e) => format!("erreur : {e}"),
        };
        let what = match &self.profile {
            Some((_, name)) => format!("{name} : {}", self.settings.port),
            None => self.settings.port.clone(),
        };
        format!("{what} — {} — {state}", self.settings.format())
    }

    pub fn status_color(&self) -> Color32 {
        match self.state {
            SerialState::Open => Color32::from_rgb(80, 190, 90),
            SerialState::Opening => Color32::from_rgb(230, 170, 40),
            SerialState::Closed => Color32::GRAY,
            SerialState::Failed(_) => Color32::from_rgb(200, 70, 70),
        }
    }

    pub fn is_open(&self) -> bool {
        self.state == SerialState::Open
    }

    pub fn connect(&mut self) {
        self.reconnect_wait = None;
        self.handle = Some(serial::open(self.settings.clone(), self.notify.clone()));
        self.applied = self.settings.clone();
        self.state = SerialState::Opening;
    }

    pub fn disconnect(&mut self) {
        self.reconnect_wait = None;
        self.handle = None; // ferme le port
        self.state = SerialState::Closed;
        self.term.feed(b"\r\n\x1b[33m[port ferm\xc3\xa9]\x1b[0m\r\n");
    }

    fn send(&mut self, bytes: &[u8]) {
        let Some(h) = &self.handle else { return };
        if self.state != SerialState::Open || bytes.is_empty() {
            return;
        }
        h.send(SerialCmd::Write(bytes.to_vec()));
        self.tx += bytes.len() as u64;
    }

    /// En attente du retour de l'appareil débranché (à revérifier chaque seconde).
    pub fn waiting_reconnect(&self) -> bool {
        self.reconnect_wait.is_some()
    }

    /// Données reçues, en texte ou en hexadécimal, horodatées si demandé.
    fn show_received(&mut self, d: &[u8]) {
        let now = Local::now().format("%H:%M:%S%.3f").to_string();
        if self.settings.hex {
            let stamp = self.settings.timestamps.then_some(now.as_str());
            let text = hex_lines(d, &mut self.hex_line, stamp);
            self.term.feed(&text);
        } else if self.settings.timestamps {
            self.term.feed(&stamp(d, &mut self.line_start, &now));
        } else {
            self.term.feed(d);
        }
    }

    /// Lit les événements du port. Renvoie les messages pour la barre d'état.
    pub fn poll(&mut self) -> Vec<(String, bool)> {
        let mut flashes = Vec::new();
        // Appareil débranché : il est cherché chaque seconde, et le port rouvert à son retour.
        if let Some(t) = self.reconnect_wait
            && t.elapsed() >= std::time::Duration::from_secs(1)
        {
            self.ports = serial::list_ports();
            if self.port_present() {
                self.term.feed(b"\x1b[32m[appareil revenu : reconnexion]\x1b[0m\r\n");
                self.connect();
            } else {
                self.reconnect_wait = Some(std::time::Instant::now());
            }
        }
        let Some(h) = &self.handle else { return flashes };
        let events: Vec<SerialEvent> = h.events.try_iter().collect();
        let mut replies = Vec::new();
        for ev in events {
            match ev {
                SerialEvent::Opened => {
                    self.state = SerialState::Open;
                    self.dtr = true;
                    self.rts = true;
                    let msg = format!("[{} ouvert, {}]", self.settings.port, self.settings.format());
                    self.term.feed(format!("\x1b[32m{msg}\x1b[0m\r\n").as_bytes());
                }
                SerialEvent::Data(d) => {
                    self.rx += d.len() as u64;
                    self.show_received(&d);
                    self.plot.feed(&d);
                    replies.extend(self.term.take_replies());
                    if let Some((path, w)) = &mut self.log
                        && let Err(e) = w.write_all(&d)
                    {
                        flashes.push((format!("Enregistrement dans {} interrompu : {e}", path.display()), true));
                        self.log = None;
                    }
                }
                SerialEvent::Warning(w) => flashes.push((format!("{} : {w}", self.port_name()), true)),
                SerialEvent::Closed(err) => {
                    self.handle = None;
                    match err {
                        Some(e) => {
                            self.term.feed(format!("\r\n\x1b[31m[{e}]\x1b[0m\r\n").as_bytes());
                            flashes.push((e.clone(), true));
                            self.state = SerialState::Failed(e);
                            // Appareil débranché (et non réglage refusé) : on attend son retour.
                            self.ports = serial::list_ports();
                            if self.settings.reconnect && !self.port_present() {
                                self.term.feed(b"\x1b[33m[en attente du retour de l'appareil...]\x1b[0m\r\n");
                                self.reconnect_wait = Some(std::time::Instant::now());
                            }
                        }
                        None => self.state = SerialState::Closed,
                    }
                    break;
                }
            }
        }
        self.send(&replies);
        if let Some((_, w)) = &mut self.log {
            let _ = w.flush();
        }
        flashes
    }

    fn toggle_log(&mut self, dir: PathBuf) -> (String, bool) {
        if let Some((path, mut w)) = self.log.take() {
            let _ = w.flush();
            return (format!("Enregistrement terminé : {}", path.display()), false);
        }

        let name = format!("serie-{}-{}.log", self.port_name(), Local::now().format("%Y%m%d-%H%M%S"));
        let path = dir.join(name);
        match std::fs::create_dir_all(&dir).and_then(|_| File::create(&path)) {
            Ok(f) => {
                let msg = format!("Enregistrement des données reçues dans {}", path.display());
                self.log = Some((path, BufWriter::new(f)));
                (msg, false)
            }
            Err(e) => (format!("Enregistrement impossible dans {} : {e}", path.display()), true),
        }
    }

    pub fn show(&mut self, ui: &mut Ui) -> SerialOutput {
        let mut out = SerialOutput::default();
        let open = self.is_open();
        let busy = matches!(self.state, SerialState::Open | SerialState::Opening);

        // Ligne 1 : port, vitesse, format, connexion.
        ui.horizontal(|ui| {
            status_dot(ui, self.status_color());
            ui.label("Port");
            let selected = self
                .ports
                .iter()
                .find(|p| p.path == self.settings.port)
                .map(|p| p.label.clone())
                .unwrap_or_else(|| if self.settings.port.is_empty() { "— aucun —".into() } else { self.settings.port.clone() });
            ui.add_enabled_ui(!busy, |ui| {
                egui::ComboBox::from_id_salt(("serial-port", self.id)).selected_text(selected).width(300.0).show_ui(ui, |ui| {
                    if self.ports.is_empty() {
                        ui.weak("Aucun port détecté");
                    }
                    for p in &self.ports {
                        ui.selectable_value(&mut self.settings.port, p.path.clone(), &p.label);
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Autre :");
                        ui.add(TextEdit::singleline(&mut self.settings.port).hint_text("/dev/ttyS0").desired_width(180.0));
                    });
                });
                if ui.button("🔄").on_hover_text("Actualiser la liste des ports").clicked() {
                    self.ports = serial::list_ports();
                }
            });

            ui.label("Vitesse");
            egui::ComboBox::from_id_salt(("serial-baud", self.id)).selected_text(self.settings.baud.to_string()).width(90.0).show_ui(
                ui,
                |ui| {
                    for b in BAUD_RATES {
                        ui.selectable_value(&mut self.settings.baud, b, b.to_string());
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Autre :");
                        ui.add(egui::DragValue::new(&mut self.settings.baud).range(50..=20_000_000));
                    });
                },
            );
            let s = &mut self.settings;
            ui.menu_button(format!("⚙ {}", s.format().split_once(' ').map(|x| x.1).unwrap_or("")), |ui| {
                format_ui(ui, s);
            })
            .response
            .on_hover_text("Format de la liaison");

            if busy {
                if ui.button("⏏ Déconnecter").clicked() {
                    self.disconnect();
                }
            } else if ui.add_enabled(!self.settings.port.trim().is_empty(), egui::Button::new("🔌 Connecter")).clicked() {
                self.connect();
                out.connected = Some(self.settings.clone());
            }
            let tip = match &self.profile {
                Some((_, name)) => format!("Enregistrer ces réglages dans la configuration « {name} »"),
                None => "Enregistrer ces réglages comme configuration (liste « Série » à gauche)".into(),
            };
            if ui.button("💾").on_hover_text(tip).clicked() {
                out.save = true;
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.weak(format!("reçu {} · envoyé {}", crate::fsentry::format_size(self.rx), crate::fsentry::format_size(self.tx)));
            });
        });

        // Vitesse ou format changés port ouvert : appliqués sans le rouvrir.
        let format_changed = |a: &SerialSettings, b: &SerialSettings| {
            (a.baud, a.data_bits, a.parity, a.stop_bits, a.flow) != (b.baud, b.data_bits, b.parity, b.stop_bits, b.flow)
        };
        if busy && format_changed(&self.settings, &self.applied) {
            if let Some(h) = &self.handle {
                h.send(SerialCmd::Configure(self.settings.clone()));
            }
            self.applied = self.settings.clone();
            self.term.feed(format!("\x1b[32m[{}]\x1b[0m\r\n", self.settings.format()).as_bytes());
            out.connected = Some(self.settings.clone());
        }

        // Commande enregistrée choisie dans le menu ⚡ (envoyée comme une saisie).
        let mut snippet: Option<Vec<u8>> = None;
        // Ligne 2 : lignes de contrôle, saisie, outils.
        ui.horizontal(|ui| {
            ui.add_enabled_ui(open, |ui| {
                if super::style::toggle(ui, self.dtr, "DTR").on_hover_text("Data Terminal Ready").clicked() {
                    self.dtr = !self.dtr;
                    if let Some(h) = &self.handle {
                        h.send(SerialCmd::SetDtr(self.dtr));
                    }
                }
                if super::style::toggle(ui, self.rts, "RTS").on_hover_text("Request To Send").clicked() {
                    self.rts = !self.rts;
                    if let Some(h) = &self.handle {
                        h.send(SerialCmd::SetRts(self.rts));
                    }
                }
                if ui.button("Break").on_hover_text("Envoie un « break » (250 ms)").clicked()
                    && let Some(h) = &self.handle
                {
                    h.send(SerialCmd::Break);
                }
            });
            ui.separator();
            ui.label("Entrée :");
            egui::ComboBox::from_id_salt(("serial-enter", self.id)).selected_text(self.settings.enter.label()).width(70.0).show_ui(
                ui,
                |ui| {
                    for e in LineEnding::ALL {
                        ui.selectable_value(&mut self.settings.enter, e, e.label());
                    }
                },
            );
            ui.checkbox(&mut self.settings.local_echo, "Écho local")
                .on_hover_text("Affiche ce que vous tapez, pour les appareils qui ne le renvoient pas");
            if ui
                .checkbox(&mut self.settings.timestamps, "Horodatage")
                .on_hover_text("Affiche l'heure de réception au début de chaque ligne (le fichier enregistré n'est pas modifié)")
                .changed()
            {
                self.line_start = true;
            }
            if ui
                .checkbox(&mut self.settings.hex, "Hex")
                .on_hover_text("Affiche les données reçues en hexadécimal, 16 octets par ligne, et permet d'envoyer des octets")
                .changed()
            {
                // La ligne en cours s'arrête là.
                self.hex_line.clear();
                self.line_start = true;
                self.term.feed(b"\r\n");
            }
            ui.checkbox(&mut self.settings.reconnect, "Reconnexion")
                .on_hover_text("Appareil débranché : le port est rouvert automatiquement à son retour");
            ui.checkbox(&mut self.plot_visible, "📈 Traceur")
                .on_hover_text("Courbes des nombres reçus (une ligne par mesure : « 21.5 40 », « temp:21.5,hum:40 »…)");
            ui.separator();
            let log_label = if self.log.is_some() { "⏹ Arrêter le journal" } else { "⏺ Journal" };
            let tip = match &self.log {
                Some((p, _)) => format!("Données reçues écrites dans {}", p.display()),
                None => "Écrit les données reçues dans un fichier du dossier des journaux (Préférences)".into(),
            };
            if ui.button(log_label).on_hover_text(tip).clicked() {
                out.flash = Some(self.toggle_log(super::terminal::logs_dir(ui.ctx())));
            }
            if ui.button("📋 Tout copier").on_hover_text("Copie l'historique et l'écran").clicked() {
                ui.ctx().copy_text(self.term.all_text());
                out.flash = Some(("Contenu du terminal copié".into(), false));
            }
            if ui.button("🗑 Effacer").clicked() {
                self.term.clear();
            }
            match super::snippets::menu(ui, false, true, self.settings.enter.bytes()) {
                Some(super::snippets::Pick::Send(bytes)) if open => {
                    snippet = Some(bytes);
                    self.term.grab_focus();
                }
                Some(super::snippets::Pick::Send(_)) => out.flash = Some(("Port fermé : connectez-vous d'abord.".into(), true)),
                Some(super::snippets::Pick::Manage) => out.manage_snippets = true,
                None => {}
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (c, r) = self.term.size();
                ui.weak(format!("{c}×{r}")).on_hover_text(
                    "Ctrl+C copie la sélection (sinon envoie ^C) · Ctrl+Maj+C copie · Ctrl+V colle · \
                     Maj+Page préc./suiv. et molette : historique · Ctrl+plus/moins : taille du texte",
                );
            });
        });

        // Envoi d'octets en hexadécimal.
        if self.settings.hex {
            ui.horizontal(|ui| {
                ui.label("Envoyer (hex) :");
                let resp = ui.add_enabled(
                    open,
                    TextEdit::singleline(&mut self.hex_input).hint_text("ex. 01 A2 FF 0D").desired_width(320.0).code_editor(),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let parsed = parse_hex(&self.hex_input);
                if ui.add_enabled(open && matches!(parsed, Ok(ref b) if !b.is_empty()), egui::Button::new("Envoyer")).clicked() || enter {
                    match parsed {
                        Ok(bytes) if !bytes.is_empty() => {
                            self.send(&bytes);
                            resp.request_focus();
                        }
                        Ok(_) => {}
                        Err(e) => out.flash = Some((e, true)),
                    }
                }
                if let Err(e) = parse_hex(&self.hex_input) {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
            });
        }

        if let SerialState::Failed(e) = &self.state {
            ui.colored_label(ui.visuals().error_fg_color, e);
            if self.reconnect_wait.is_some() {
                ui.weak("En attente du retour de l'appareil : le port sera rouvert automatiquement.");
            }
        } else if self.state == SerialState::Closed && self.ports.is_empty() && self.settings.port.trim().is_empty() {
            ui.weak("Aucun port série détecté. Branchez l'appareil puis cliquez sur 🔄, ou saisissez un chemin dans « Autre ».");
        }
        ui.add_space(2.0);

        let keys = KeyOpts { enter: self.settings.enter.bytes(), ctrl_v_pastes: true };
        let mut typed = if self.plot_visible {
            let id = ui.id().with(("serial-plot", self.id));
            let [mut top, mut bottom] = super::split::split(ui, id, super::split::Axis::Vertical, &mut self.plot_split, [80.0, 120.0]);
            let typed = self.term.show(&mut top, keys);
            if let Some(f) = self.plot.show(&mut bottom) {
                out.flash = Some(f);
            }
            typed
        } else {
            self.term.show(ui, keys)
        };
        typed.extend(snippet.unwrap_or_default());
        if !typed.is_empty() {
            if self.settings.local_echo && open {
                let echo: Vec<u8> = String::from_utf8_lossy(&typed)
                    .replace(std::str::from_utf8(self.settings.enter.bytes()).unwrap_or("\r"), "\r\n")
                    .into_bytes();
                self.term.feed(&echo);
            }
            self.send(&typed);
        }
        out
    }
}

/// Réglages du format de la liaison (bits, parité, stop, contrôle de flux).
pub fn format_ui(ui: &mut Ui, s: &mut SerialSettings) {
    egui::Grid::new("serial-format").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| format_rows(ui, s));
}

/// Format de la liaison : une ligne de grille (libellé, choix) par réglage.
pub fn format_rows(ui: &mut Ui, s: &mut SerialSettings) {
    ui.label("Bits de données");
    ui.horizontal(|ui| {
        for b in [8u8, 7, 6, 5] {
            ui.radio_value(&mut s.data_bits, b, b.to_string());
        }
    });
    ui.end_row();
    ui.label("Parité");
    ui.horizontal(|ui| {
        ui.radio_value(&mut s.parity, ParityOpt::None, "Aucune");
        ui.radio_value(&mut s.parity, ParityOpt::Even, "Paire");
        ui.radio_value(&mut s.parity, ParityOpt::Odd, "Impaire");
    });
    ui.end_row();
    ui.label("Bits de stop");
    ui.horizontal(|ui| {
        ui.radio_value(&mut s.stop_bits, 1, "1");
        ui.radio_value(&mut s.stop_bits, 2, "2");
    });
    ui.end_row();
    ui.label("Contrôle de flux");
    ui.horizontal(|ui| {
        ui.radio_value(&mut s.flow, FlowOpt::None, "Aucun");
        ui.radio_value(&mut s.flow, FlowOpt::Hardware, "RTS/CTS");
        ui.radio_value(&mut s.flow, FlowOpt::Software, "XON/XOFF");
    });
    ui.end_row();
}

/// Ajoute l'heure `now` (en atténué) au début de chaque ligne de `data`.
/// `line_start` dit si `data` commence une ligne ; il est mis à jour pour la suite.
/// Affichage hexadécimal : 16 octets par ligne, puis leur texte (caractères
/// imprimables, `.` sinon). `line` garde les octets de la ligne en cours d'un
/// appel à l'autre ; `stamp` : heure au début de chaque ligne.
fn hex_lines(data: &[u8], line: &mut Vec<u8>, stamp: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in data {
        if line.is_empty()
            && let Some(now) = stamp
        {
            out.extend_from_slice(format!("\x1b[2m[{now}]\x1b[22m ").as_bytes());
        }
        out.extend_from_slice(format!("{b:02X} ").as_bytes());
        line.push(b);
        if line.len() == 16 {
            let text: String = line.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '.' }).collect();
            out.extend_from_slice(format!(" \x1b[2m|{text}|\x1b[22m\r\n").as_bytes());
            line.clear();
        }
    }
    out
}

/// Octets écrits en hexadécimal : « 01 a2 FF », « 0x01,0xA2 », « 01A2FF ».
fn parse_hex(text: &str) -> Result<Vec<u8>, String> {
    let mut digits = String::new();
    for token in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let t = token.trim_start_matches("0x").trim_start_matches("0X");
        if t.len() % 2 == 1 && token.len() <= 4 {
            // « 0xA » ou « A » : un octet sur un seul chiffre.
            digits.push('0');
        }
        digits.push_str(t);
    }
    if digits.len() % 2 == 1 {
        return Err("Hexadécimal : nombre de chiffres impair".into());
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).map_err(|_| format!("Hexadécimal invalide : « {} »", &digits[i..i + 2])))
        .collect()
}

fn stamp(data: &[u8], line_start: &mut bool, now: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 24);
    for &b in data {
        if *line_start && b != b'\n' && b != b'\r' {
            out.extend_from_slice(format!("\x1b[2m[{now}]\x1b[22m ").as_bytes());
            *line_start = false;
        }
        out.push(b);
        if b == b'\n' {
            *line_start = true;
        }
    }
    out
}

#[cfg(test)]
mod stamp_tests {
    use super::*;

    #[test]
    fn hex_display() {
        let mut line = Vec::new();
        // Ligne complète : octets puis texte ; le reste attend l'appel suivant.
        let data: Vec<u8> = (b'A'..=b'P').chain([0x00, 0xff]).collect();
        let out = String::from_utf8(hex_lines(&data, &mut line, None)).unwrap();
        assert!(out.starts_with("41 42 43 "), "{out}");
        assert!(out.contains("|ABCDEFGHIJKLMNOP|"), "{out}");
        assert!(out.ends_with("00 FF "), "{out}");
        assert_eq!(line, [0x00, 0xff]);
        let out = String::from_utf8(hex_lines(&[0x0d], &mut line, Some("12:00:00.000"))).unwrap();
        assert_eq!(out, "0D ", "pas d'heure au milieu d'une ligne");
        line.clear();
        let out = String::from_utf8(hex_lines(&[0x0a], &mut line, Some("12:00:00.000"))).unwrap();
        assert!(out.contains("[12:00:00.000]") && out.ends_with("0A "), "{out}");
    }

    #[test]
    fn hex_input() {
        assert_eq!(parse_hex("01 a2 FF").unwrap(), [0x01, 0xa2, 0xff]);
        assert_eq!(parse_hex("0x1,0xA2; 0d0a").unwrap(), [0x01, 0xa2, 0x0d, 0x0a]);
        assert_eq!(parse_hex("  ").unwrap(), Vec::<u8>::new());
        assert!(parse_hex("0G").is_err());
        assert!(parse_hex("123456789").is_err(), "chiffres impairs");
    }

    /// Une configuration dont l'appareil est débranché garde son port : elle
    /// n'ouvre jamais un autre appareil à sa place.
    #[test]
    fn absent_profile_port_is_kept_and_not_opened() {
        let port = "/dev/oxyterm-absent-port".to_string();
        let profile = SerialProfile {
            id: 4,
            name: "Carte".into(),
            group: String::new(),
            settings: SerialSettings { port: port.clone(), ..SerialSettings::default() },
        };
        let mut tab = SerialTab::from_profile(1, &profile, std::sync::Arc::new(|| {}));
        assert_eq!(tab.settings.port, port);
        assert_eq!(tab.title(), "🔌 Carte");
        assert!(tab.connect_if_present().is_err());
        assert_eq!(tab.state, SerialState::Closed);
        assert!(tab.handle.is_none());
    }

    #[test]
    fn each_line_gets_the_time() {
        let mut start = true;
        let out = stamp(b"ok\r\nboot", &mut start, "T");
        assert_eq!(out, b"\x1b[2m[T]\x1b[22m ok\r\n\x1b[2m[T]\x1b[22m boot");
        assert!(!start);
        // Suite de la même ligne : pas de nouvelle heure ; ligne vide : rien.
        let out = stamp(b" fini\n\n", &mut start, "U");
        assert_eq!(out, b" fini\n\n");
        assert!(start);
    }
}

// Pseudo-terminal Linux en guise de port série.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::ffi::CStr;
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};

    use super::*;

    fn pty() -> (File, String) {
        unsafe {
            let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(fd >= 0);
            assert_eq!(libc::grantpt(fd), 0);
            assert_eq!(libc::unlockpt(fd), 0);
            let mut buf = [0 as libc::c_char; 128];
            assert_eq!(libc::ptsname_r(fd, buf.as_mut_ptr(), buf.len()), 0);
            (File::from_raw_fd(fd), CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
        }
    }

    fn frame(ctx: &egui::Context, tab: &mut SerialTab, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            tab.show(ui);
        });
        tab.poll();
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// Lit ce que l'« appareil » a reçu, jusqu'à `len` octets (5 s au plus).
    fn device_read(master: &mut File, len: usize) -> Vec<u8> {
        use std::os::fd::AsRawFd;
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.len() < len && Instant::now() < deadline {
            let mut fds = [libc::pollfd { fd: master.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            let pr = unsafe { libc::poll(fds.as_mut_ptr(), 1, 100) };
            if pr > 0 {
                let mut buf = [0u8; 256];
                let n = master.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
        }
        got
    }

    #[test]
    fn typing_reaches_the_device() {
        let (mut master, slave) = pty();
        let mut tab = SerialTab::new(1, SerialSettings { port: slave.clone(), ..SerialSettings::default() }, Arc::new(|| {}));
        assert_eq!(tab.settings.port, slave, "le port demandé doit être gardé");
        tab.connect();
        let t0 = Instant::now();
        while !tab.is_open() {
            assert!(t0.elapsed() < Duration::from_secs(5), "port non ouvert");
            std::thread::sleep(Duration::from_millis(10));
            tab.poll();
        }
        let ctx = egui::Context::default();
        frame(&ctx, &mut tab, vec![]);
        // Clic dans le terminal (bas de la fenêtre) : il prend le focus.
        let p = Pos2::new(450.0, 450.0);
        let click = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        frame(&ctx, &mut tab, vec![Event::PointerMoved(p), click(true)]);
        frame(&ctx, &mut tab, vec![click(false)]);

        // Texte, Entrée (CR par défaut), flèche, Ctrl+C sans sélection.
        frame(&ctx, &mut tab, vec![Event::Text("help".into()), key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(device_read(&mut master, 5), b"help\r");
        frame(&ctx, &mut tab, vec![key(Key::ArrowUp, Modifiers::NONE), Event::Copy, key(Key::Tab, Modifiers::NONE)]);
        assert_eq!(device_read(&mut master, 5), b"\x1b[A\x03\t");

        // Entrée en CR+LF, collage multiligne.
        tab.settings.enter = LineEnding::CrLf;
        frame(&ctx, &mut tab, vec![Event::Paste("a\nb".into())]);
        assert_eq!(device_read(&mut master, 4), b"a\r\nb");

        // Réponse automatique à une demande de position du curseur.
        use std::io::Write;
        master.write_all(b"\x1b[6n").unwrap();
        let t0 = Instant::now();
        while tab.rx < 4 {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
            tab.poll();
        }
        let reply = device_read(&mut master, 6);
        assert!(reply.starts_with(b"\x1b[") && reply.ends_with(b"R"), "{reply:?}");
    }
}
