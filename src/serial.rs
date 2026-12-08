//! Ports série : liste des ports, réglages, et un thread par port ouvert
//! qui lit les données reçues et exécute les commandes (envoi, lignes
//! DTR/RTS, break).

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serialport::{DataBits, FlowControl, Parity, SerialPortType, StopBits};

use crate::session::Notify;

pub const BAUD_RATES: [u32; 14] =
    [300, 1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600, 1_000_000, 2_000_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ParityOpt {
    #[default]
    None,
    Odd,
    Even,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FlowOpt {
    #[default]
    None,
    /// XON/XOFF.
    Software,
    /// RTS/CTS.
    Hardware,
}

/// Ce qu'envoie la touche Entrée.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LineEnding {
    #[default]
    Cr,
    Lf,
    CrLf,
}

impl LineEnding {
    pub const ALL: [LineEnding; 3] = [LineEnding::Cr, LineEnding::Lf, LineEnding::CrLf];

    pub fn bytes(self) -> &'static [u8] {
        match self {
            LineEnding::Cr => b"\r",
            LineEnding::Lf => b"\n",
            LineEnding::CrLf => b"\r\n",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Cr => "CR",
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CR+LF",
        }
    }
}

/// Réglages d'une liaison série (les derniers utilisés sont mémorisés).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SerialSettings {
    pub port: String,
    pub baud: u32,
    /// 5 à 8.
    pub data_bits: u8,
    pub parity: ParityOpt,
    /// 1 ou 2.
    pub stop_bits: u8,
    pub flow: FlowOpt,
    pub enter: LineEnding,
    /// Afficher ce qui est tapé (pour les appareils qui ne le renvoient pas).
    pub local_echo: bool,
    /// Afficher l'heure de réception au début de chaque ligne.
    pub timestamps: bool,
    /// Afficher les données reçues en hexadécimal (16 octets par ligne).
    pub hex: bool,
    /// Rouvrir le port quand l'appareil, débranché, revient.
    pub reconnect: bool,
}

impl Default for SerialSettings {
    fn default() -> Self {
        Self {
            port: String::new(),
            baud: 115_200,
            data_bits: 8,
            parity: ParityOpt::None,
            stop_bits: 1,
            flow: FlowOpt::None,
            enter: LineEnding::Cr,
            local_echo: false,
            timestamps: false,
            hex: false,
            reconnect: true,
        }
    }
}

impl SerialSettings {
    /// Résumé du format, par exemple `115200 8N1`.
    pub fn format(&self) -> String {
        let p = match self.parity {
            ParityOpt::None => 'N',
            ParityOpt::Odd => 'O',
            ParityOpt::Even => 'E',
        };
        format!("{} {}{p}{}", self.baud, self.data_bits, self.stop_bits)
    }
}

/// Port proposé dans la liste.
#[derive(Clone, Debug, PartialEq)]
pub struct PortInfo {
    pub path: String,
    /// Description : produit et fabricant USB, type de port…
    pub label: String,
}

/// Ports série présents. Les ports « ttyS » sans matériel derrière (le noyau
/// en déclare souvent 32) sont écartés.
pub fn list_ports() -> Vec<PortInfo> {
    let mut ports: Vec<(u8, PortInfo)> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !is_ghost_uart(&p.port_name))
        .map(|p| {
            let name = Path::new(&p.port_name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (rank, label) = match &p.port_type {
                SerialPortType::UsbPort(u) => {
                    let what = match (&u.product, &u.manufacturer) {
                        (Some(prod), Some(manu)) if !prod.contains(manu.as_str()) => format!("{prod} ({manu})"),
                        (Some(prod), _) => prod.clone(),
                        (None, Some(manu)) => manu.clone(),
                        (None, None) => format!("USB {:04x}:{:04x}", u.vid, u.pid),
                    };
                    (0, format!("{name} — {what}"))
                }
                SerialPortType::BluetoothPort => (1, format!("{name} — Bluetooth")),
                SerialPortType::PciPort => (2, format!("{name} — carte PCI")),
                SerialPortType::Unknown => (3, format!("{name} — port série")),
            };
            (rank, PortInfo { path: p.port_name, label })
        })
        .collect();
    ports.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_key(&a.1.path).cmp(&natural_key(&b.1.path))));
    ports.dedup_by(|a, b| a.1.path == b.1.path);
    ports.into_iter().map(|(_, p)| p).collect()
}

/// Le port est-il présent ? Listé, ou chemin existant (pseudo-terminal,
/// lien créé par udev…).
pub fn port_present(port: &str, ports: &[PortInfo]) -> bool {
    let port = port.trim();
    !port.is_empty() && (ports.iter().any(|p| p.path == port) || Path::new(port).exists())
}

/// `ttyS*` dont le type d'UART est inconnu (0) : pas de matériel.
fn is_ghost_uart(path: &str) -> bool {
    let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) else { return false };
    if !name.starts_with("ttyS") {
        return false;
    }
    std::fs::read_to_string(format!("/sys/class/tty/{name}/type")).is_ok_and(|t| t.trim() == "0")
}

/// Tri « naturel » : ttyUSB2 avant ttyUSB10.
fn natural_key(s: &str) -> (String, u64) {
    let digits = s.chars().rev().take_while(|c| c.is_ascii_digit()).count();
    let (head, tail) = s.split_at(s.len() - digits);
    (head.to_string(), tail.parse().unwrap_or(0))
}

pub enum SerialCmd {
    Write(Vec<u8>),
    SetDtr(bool),
    SetRts(bool),
    /// Envoie un « break » (ligne à 0 pendant 250 ms).
    Break,
    /// Nouvelle vitesse et nouveau format, sans fermer le port (le rouvrir
    /// basculerait DTR, ce qui redémarre beaucoup de cartes).
    Configure(SerialSettings),
    Close,
}

pub enum SerialEvent {
    Opened,
    Data(Vec<u8>),
    /// Problème sans gravité (ligne de contrôle non prise en charge…).
    Warning(String),
    /// Fin de la liaison : erreur, ou `None` si fermée normalement.
    Closed(Option<String>),
}

pub struct SerialHandle {
    pub cmd: Sender<SerialCmd>,
    pub events: Receiver<SerialEvent>,
}

impl SerialHandle {
    pub fn send(&self, cmd: SerialCmd) -> bool {
        self.cmd.send(cmd).is_ok()
    }
}

impl Drop for SerialHandle {
    fn drop(&mut self) {
        let _ = self.cmd.send(SerialCmd::Close);
    }
}

/// Ouvre le port dans un thread dédié.
pub fn open(settings: SerialSettings, notify: Notify) -> SerialHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let name = format!("serie-{}", settings.port);
    let spawned = thread::Builder::new().name(name).spawn(move || {
        let send = |ev: SerialEvent| {
            let _ = ev_tx.send(ev);
            notify();
        };
        let result = run(&settings, &cmd_rx, &send);
        send(SerialEvent::Closed(result.err()));
    });
    if let Err(e) = spawned {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(SerialEvent::Closed(Some(format!("création du thread impossible : {e}"))));
        return SerialHandle { cmd: cmd_tx, events: rx };
    }
    SerialHandle { cmd: cmd_tx, events: ev_rx }
}

fn open_error(port: &str, e: &serialport::Error) -> String {
    match e.kind() {
        serialport::ErrorKind::NoDevice => format!("{port} : port introuvable ou déjà utilisé ({e})"),
        serialport::ErrorKind::Io(io::ErrorKind::PermissionDenied) => format!(
            "{port} : accès refusé. Ajoutez votre compte au groupe « dialout » \
             (sudo usermod -aG dialout $USER), puis rouvrez votre session."
        ),
        serialport::ErrorKind::Io(io::ErrorKind::NotFound) => format!("{port} : port introuvable"),
        _ => format!("{port} : ouverture impossible ({e})"),
    }
}

fn line_format(s: &SerialSettings) -> (DataBits, Parity, StopBits, FlowControl) {
    let data_bits = match s.data_bits {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        _ => DataBits::Eight,
    };
    let parity = match s.parity {
        ParityOpt::None => Parity::None,
        ParityOpt::Odd => Parity::Odd,
        ParityOpt::Even => Parity::Even,
    };
    let stop_bits = if s.stop_bits == 2 { StopBits::Two } else { StopBits::One };
    let flow = match s.flow {
        FlowOpt::None => FlowControl::None,
        FlowOpt::Software => FlowControl::Software,
        FlowOpt::Hardware => FlowControl::Hardware,
    };
    (data_bits, parity, stop_bits, flow)
}

fn run(s: &SerialSettings, cmds: &Receiver<SerialCmd>, send: &dyn Fn(SerialEvent)) -> Result<(), String> {
    let port_name = s.port.trim();
    if port_name.is_empty() {
        return Err("Aucun port choisi.".into());
    }
    let (data_bits, parity, stop_bits, flow) = line_format(s);
    let mut port = serialport::new(port_name, s.baud)
        .data_bits(data_bits)
        .parity(parity)
        .stop_bits(stop_bits)
        .flow_control(flow)
        .timeout(Duration::from_millis(30))
        .open()
        .map_err(|e| open_error(port_name, &e))?;
    send(SerialEvent::Opened);

    let mut buf = vec![0u8; 8192];
    loop {
        loop {
            match cmds.try_recv() {
                Ok(SerialCmd::Write(data)) => {
                    // Le délai de 30 ms s'applique à chaque attente : un envoi
                    // bloqué (contrôle de flux) finit par être signalé.
                    // Pas de tcdrain : sur un UART sans réponse il bloquerait
                    // le thread (et la fermeture du port) indéfiniment.
                    if let Err(e) = port.write_all(&data) {
                        if e.kind() == io::ErrorKind::TimedOut {
                            send(SerialEvent::Warning("envoi bloqué : l'appareil n'accepte pas les données (contrôle de flux ?)".into()));
                        } else {
                            return Err(format!("écriture impossible : {e}"));
                        }
                    }
                }
                Ok(SerialCmd::SetDtr(on)) => {
                    if let Err(e) = port.write_data_terminal_ready(on) {
                        send(SerialEvent::Warning(format!("DTR non modifiable sur ce port ({e})")));
                    }
                }
                Ok(SerialCmd::SetRts(on)) => {
                    if let Err(e) = port.write_request_to_send(on) {
                        send(SerialEvent::Warning(format!("RTS non modifiable sur ce port ({e})")));
                    }
                }
                Ok(SerialCmd::Break) => {
                    let r = port.set_break().and_then(|_| {
                        thread::sleep(Duration::from_millis(250));
                        port.clear_break()
                    });
                    if let Err(e) = r {
                        send(SerialEvent::Warning(format!("break impossible sur ce port ({e})")));
                    }
                }
                Ok(SerialCmd::Configure(n)) => {
                    let (data_bits, parity, stop_bits, flow) = line_format(&n);
                    let r = port
                        .set_baud_rate(n.baud)
                        .and_then(|_| port.set_data_bits(data_bits))
                        .and_then(|_| port.set_parity(parity))
                        .and_then(|_| port.set_stop_bits(stop_bits))
                        .and_then(|_| port.set_flow_control(flow));
                    if let Err(e) = r {
                        send(SerialEvent::Warning(format!("réglage refusé par le port ({e})")));
                    }
                }
                Ok(SerialCmd::Close) | Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => break,
            }
        }
        match port.read(&mut buf) {
            Ok(0) => return Err("le port a été fermé (appareil débranché ?)".into()),
            Ok(n) => send(SerialEvent::Data(buf[..n].to_vec())),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(e) => return Err(format!("lecture impossible : {e} (appareil débranché ?)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_and_format() {
        let mut v = vec!["/dev/ttyUSB10", "/dev/ttyUSB2", "/dev/ttyACM0"];
        v.sort_by_key(|s| natural_key(s));
        assert_eq!(v, ["/dev/ttyACM0", "/dev/ttyUSB2", "/dev/ttyUSB10"]);
        let s = SerialSettings { parity: ParityOpt::Even, stop_bits: 2, data_bits: 7, ..SerialSettings::default() };
        assert_eq!(s.format(), "115200 7E2");
    }
}
