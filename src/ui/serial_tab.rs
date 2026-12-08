//! Onglet « port série » : réglages, terminal, lignes de contrôle et
//! enregistrement de ce qui est reçu.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use chrono::Local;
use eframe::egui::{self, Align, Color32, Layout, RichText, TextEdit, Ui};

use crate::config::home_dir;
use crate::serial::{self, BAUD_RATES, FlowOpt, LineEnding, ParityOpt, PortInfo, SerialCmd, SerialEvent, SerialHandle, SerialSettings};
use crate::session::Notify;

use super::status_dot;
use super::terminal::{KeyOpts, Terminal};

#[derive(Clone, PartialEq)]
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
}

/// Ce que l'application doit faire après l'affichage de l'onglet.
#[derive(Default)]
pub struct SerialOutput {
    pub flash: Option<(String, bool)>,
    /// Connexion lancée avec ces réglages (à mémoriser).
    pub connected: Option<SerialSettings>,
}

impl SerialTab {
    pub fn new(id: u64, mut settings: SerialSettings, notify: Notify) -> Self {
        let ports = serial::list_ports();
        // Le port mémorisé est gardé tant qu'il existe (il peut ne pas être
        // listé : pseudo-terminal, chemin saisi à la main).
        let missing = settings.port.trim().is_empty() || !std::path::Path::new(settings.port.trim()).exists();
        if missing && let Some(first) = ports.first() {
            settings.port = first.path.clone();
        }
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
        }
    }

    fn port_name(&self) -> String {
        let p = self.settings.port.trim();
        p.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("port série").to_string()
    }

    pub fn title(&self) -> String {
        format!("🔌 {}", self.port_name())
    }

    pub fn tooltip(&self) -> String {
        let state = match &self.state {
            SerialState::Closed => "fermé".to_string(),
            SerialState::Opening => "ouverture…".to_string(),
            SerialState::Open => "ouvert".to_string(),
            SerialState::Failed(e) => format!("erreur : {e}"),
        };
        format!("{} — {} — {state}", self.settings.port, self.settings.format())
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
        self.handle = Some(serial::open(self.settings.clone(), self.notify.clone()));
        self.applied = self.settings.clone();
        self.state = SerialState::Opening;
    }

    pub fn disconnect(&mut self) {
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

    /// Lit les événements du port. Renvoie les messages pour la barre d'état.
    pub fn poll(&mut self) -> Vec<(String, bool)> {
        let mut flashes = Vec::new();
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
                    self.term.feed(&d);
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

    fn toggle_log(&mut self) -> (String, bool) {
        if let Some((path, mut w)) = self.log.take() {
            let _ = w.flush();
            return (format!("Enregistrement terminé : {}", path.display()), false);
        }
        let dir = home_dir().join("oxyterm-logs");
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
                ui.label(RichText::new("Bits de données").strong());
                ui.horizontal(|ui| {
                    for b in [8u8, 7, 6, 5] {
                        ui.radio_value(&mut s.data_bits, b, b.to_string());
                    }
                });
                ui.label(RichText::new("Parité").strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.parity, ParityOpt::None, "Aucune");
                    ui.radio_value(&mut s.parity, ParityOpt::Even, "Paire");
                    ui.radio_value(&mut s.parity, ParityOpt::Odd, "Impaire");
                });
                ui.label(RichText::new("Bits de stop").strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.stop_bits, 1, "1");
                    ui.radio_value(&mut s.stop_bits, 2, "2");
                });
                ui.label(RichText::new("Contrôle de flux").strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.flow, FlowOpt::None, "Aucun");
                    ui.radio_value(&mut s.flow, FlowOpt::Hardware, "RTS/CTS");
                    ui.radio_value(&mut s.flow, FlowOpt::Software, "XON/XOFF");
                });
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

        // Ligne 2 : lignes de contrôle, saisie, outils.
        ui.horizontal(|ui| {
            ui.add_enabled_ui(open, |ui| {
                if ui.selectable_label(self.dtr, "DTR").on_hover_text("Data Terminal Ready").clicked() {
                    self.dtr = !self.dtr;
                    if let Some(h) = &self.handle {
                        h.send(SerialCmd::SetDtr(self.dtr));
                    }
                }
                if ui.selectable_label(self.rts, "RTS").on_hover_text("Request To Send").clicked() {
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
            ui.separator();
            let log_label = if self.log.is_some() { "⏹ Arrêter l'enregistrement" } else { "⏺ Enregistrer" };
            let tip = match &self.log {
                Some((p, _)) => format!("En cours : {}", p.display()),
                None => "Enregistre les données reçues dans ~/oxyterm-logs".into(),
            };
            if ui.button(log_label).on_hover_text(tip).clicked() {
                out.flash = Some(self.toggle_log());
            }
            if ui.button("📋 Tout copier").on_hover_text("Copie l'historique et l'écran").clicked() {
                ui.ctx().copy_text(self.term.all_text());
                out.flash = Some(("Contenu du terminal copié".into(), false));
            }
            if ui.button("🗑 Effacer").clicked() {
                self.term.clear();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (c, r) = self.term.size();
                ui.weak(format!("{c}×{r}")).on_hover_text(
                    "Ctrl+C copie la sélection (sinon envoie ^C) · Ctrl+Maj+C copie · Ctrl+V colle · \
                     Maj+Page préc./suiv. et molette : historique · Ctrl+plus/moins : taille du texte",
                );
            });
        });

        if let SerialState::Failed(e) = &self.state {
            ui.colored_label(ui.visuals().error_fg_color, e);
        } else if self.state == SerialState::Closed && self.ports.is_empty() && self.settings.port.trim().is_empty() {
            ui.weak("Aucun port série détecté. Branchez l'appareil puis cliquez sur 🔄, ou saisissez un chemin dans « Autre ».");
        }
        ui.add_space(2.0);

        let typed = self.term.show(ui, KeyOpts { enter: self.settings.enter.bytes(), ctrl_v_pastes: true });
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
