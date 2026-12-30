//! Profils de serveurs et réglages, persistés dans `~/.config/oxyterm/config.toml`.
//!
//! Aucun secret (mot de passe, phrase de passe) n'est jamais écrit dans ce fichier.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Méthode d'authentification d'un profil.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// Agent SSH, puis clés (celle du profil ou ~/.ssh/id_*), puis mot de passe.
    #[default]
    Auto,
    Agent,
    Key,
    Password,
}

impl AuthMethod {
    pub const ALL: [AuthMethod; 4] = [
        AuthMethod::Auto,
        AuthMethod::Agent,
        AuthMethod::Key,
        AuthMethod::Password,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AuthMethod::Auto => "Automatique (agent, clés, mot de passe)",
            AuthMethod::Agent => "Agent SSH uniquement",
            AuthMethod::Key => "Clé privée",
            AuthMethod::Password => "Mot de passe",
        }
    }
}

/// Que faire quand le fichier de destination existe déjà.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    Ask,
    Overwrite,
    Skip,
    /// Écrase si la taille diffère ou si la source est plus récente.
    OverwriteIfDifferent,
}

impl ConflictPolicy {
    pub const ALL: [ConflictPolicy; 4] = [
        ConflictPolicy::Ask,
        ConflictPolicy::Overwrite,
        ConflictPolicy::Skip,
        ConflictPolicy::OverwriteIfDifferent,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ConflictPolicy::Ask => "Demander",
            ConflictPolicy::Overwrite => "Toujours écraser",
            ConflictPolicy::Skip => "Toujours ignorer",
            ConflictPolicy::OverwriteIfDifferent => "Écraser si différent / plus récent",
        }
    }
}

/// Accès aux fichiers d'un serveur (comme le « type d'explorateur SSH » de
/// MobaXterm).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum FileProtocol {
    /// SFTP, et SCP si le serveur n'offre pas SFTP (le défaut).
    #[default]
    Auto,
    /// Sous-système SFTP de SSH seulement.
    Sftp,
    /// Protocole scp et commandes du shell : serveurs sans SFTP (routeurs,
    /// OpenWrt / dropbear, systèmes embarqués).
    Scp,
    /// Pas d'explorateur de fichiers : terminal seulement.
    None,
}

impl FileProtocol {
    pub const ALL: [FileProtocol; 4] = [FileProtocol::Auto, FileProtocol::Sftp, FileProtocol::Scp, FileProtocol::None];

    pub fn label(self) -> &'static str {
        match self {
            FileProtocol::Auto => "Auto : SFTP, sinon SCP (recommandé)",
            FileProtocol::Sftp => "SFTP",
            FileProtocol::Scp => "SCP (serveurs sans SFTP : routeurs, OpenWrt…)",
            FileProtocol::None => "Aucun (terminal seulement)",
        }
    }

    pub fn is_auto(&self) -> bool {
        *self == FileProtocol::Auto
    }
}

fn default_port() -> u16 {
    22
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ServerProfile {
    pub id: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Vide = utilisateur local courant.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default)]
    pub auth: AuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_path: Option<PathBuf>,
    /// Dossier distant à l'ouverture (vide = dossier personnel).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remote_dir: String,
    /// Dossier local à l'ouverture (vide = dossier personnel).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub local_dir: String,
    /// Dossiers favoris sur ce serveur.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookmarks: Vec<String>,
    /// Rebond (ProxyJump) : serveur enregistré par lequel passer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump: Option<u64>,
    /// Transférer l'agent SSH local au terminal (`ssh -A`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forward_agent: bool,
    /// Accès aux fichiers : auto (SFTP, sinon SCP), SFTP, SCP ou aucun.
    /// Absent des fiches écrites avant le mode auto, où il valait SFTP : elles
    /// passent en auto, qui revient au même quand le serveur offre SFTP.
    #[serde(default, skip_serializing_if = "FileProtocol::is_auto")]
    pub files: FileProtocol,
    /// Serveur de rebond résolu d'après `jump` (voir [`Config::resolve_jumps`]) :
    /// les connexions l'utilisent sans avoir besoin de la configuration.
    #[serde(skip)]
    pub jump_via: Option<Box<ServerProfile>>,
    /// Import de `~/.ssh/config` : nom du premier rebond (`ProxyJump`).
    #[serde(skip)]
    pub jump_alias: Option<String>,
}

impl ServerProfile {
    pub fn new(id: u64) -> Self {
        Self {
            id,
            name: String::new(),
            group: String::new(),
            host: String::new(),
            port: 22,
            username: String::new(),
            auth: AuthMethod::Auto,
            key_path: None,
            remote_dir: String::new(),
            local_dir: String::new(),
            bookmarks: Vec::new(),
            jump: None,
            forward_agent: false,
            files: FileProtocol::Auto,
            jump_via: None,
            jump_alias: None,
        }
    }

    pub fn effective_user(&self) -> String {
        if self.username.trim().is_empty() {
            local_username()
        } else {
            self.username.trim().to_string()
        }
    }

    /// `utilisateur@hôte` ou `utilisateur@hôte:port`.
    pub fn target(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.effective_user(), self.host)
        } else {
            format!("{}@{}:{}", self.effective_user(), self.host, self.port)
        }
    }

    pub fn display_name(&self) -> String {
        if self.name.trim().is_empty() {
            self.target()
        } else {
            self.name.clone()
        }
    }

    /// Analyse une saisie de connexion rapide : `[utilisateur@]hôte[:port]`.
    pub fn parse_quick(input: &str, id: u64) -> Option<Self> {
        let input = input.trim();
        if input.is_empty() {
            return None;
        }
        let (user, rest) = match input.rsplit_once('@') {
            Some((u, r)) => (u.to_string(), r),
            None => (String::new(), input),
        };
        let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
            // [ipv6]:port
            let (h, after) = inner.split_once(']')?;
            let port = match after.strip_prefix(':') {
                Some(p) => p.parse().ok()?,
                None => 22,
            };
            (h.to_string(), port)
        } else if rest.matches(':').count() == 1 {
            let (h, p) = rest.split_once(':')?;
            (h.to_string(), p.parse().ok()?)
        } else {
            (rest.to_string(), 22)
        };
        if host.is_empty() {
            return None;
        }
        let mut p = ServerProfile::new(id);
        p.host = host;
        p.port = port;
        p.username = user;
        Some(p)
    }
}

pub fn local_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "root".into())
}

pub fn home_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Remplace un `~` initial par le dossier personnel. Le reste du chemin
/// prend les séparateurs du système (sous Windows, `~/.ssh/id_rsa` et
/// `~\.ssh\id_rsa` donnent `C:\Users\…\.ssh\id_rsa`).
pub fn expand_tilde(p: &str) -> PathBuf {
    let seps: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    if p == "~" {
        return home_dir();
    }
    match p.strip_prefix('~').filter(|rest| rest.starts_with(seps)) {
        Some(rest) => rest.split(seps).filter(|c| !c.is_empty()).fold(home_dir(), |path, c| path.join(c)),
        None => PathBuf::from(p),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub show_hidden: bool,
    pub conflict_policy: ConflictPolicy,
    /// `None` = `~/.ssh/known_hosts`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_hosts: Option<PathBuf>,
    pub connect_timeout_secs: u64,
    /// Message de maintien envoyé au serveur toutes les N secondes sans
    /// trafic (0 : jamais).
    pub keepalive_secs: u64,
    /// Commande de l'éditeur pour les fichiers distants (vide : xdg-open).
    pub editor: String,
    /// Derniers réglages de port série utilisés.
    pub serial: crate::serial::SerialSettings,
    /// Place du terminal dans un onglet de fichiers.
    pub terminal_position: TermPosition,
    /// Recherche d'une nouvelle version sur GitHub au lancement.
    pub check_updates: bool,
    /// Version que l'utilisateur a choisi d'ignorer (plus signalée d'elle-même).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub skipped_version: String,
    /// Taille de la police des terminaux (points).
    pub terminal_font_size: f32,
    /// Couleurs des terminaux.
    pub terminal_theme: TermTheme,
    /// Rouvrir au lancement les onglets ouverts à la fermeture.
    pub restore_tabs: bool,
    /// Dossiers favoris sur cet ordinateur.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub local_bookmarks: Vec<String>,
    /// Liste de gauche fixée : elle ne se replie pas à l'ouverture d'un onglet.
    pub sidebar_pinned: bool,
    /// Liste de gauche repliée : affichée par-dessus le contenu au survol de
    /// son bandeau d'icônes.
    pub sidebar_hover: bool,
    /// Barre de surveillance (processeur, mémoire, disque) sous les terminaux SSH.
    pub remote_monitor: bool,
    /// Fichiers transférés en même temps (une connexion chacun).
    pub parallel_transfers: usize,
    /// Disposition des fenêtres des nouveaux onglets de fichiers (absente :
    /// explorateurs côte à côte, terminal selon `terminal_position`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_layout: Option<crate::ui::layout::Node>,
    /// Thème de l'interface.
    pub ui_theme: UiTheme,
    /// Taille de l'interface (1.0 = 100 %).
    pub ui_zoom: f32,
    /// Lignes d'historique des terminaux.
    pub scrollback: usize,
    /// Copier la sélection d'un terminal dès qu'elle est faite.
    pub copy_on_select: bool,
    /// Explorateur de fichiers proposé pour un nouveau serveur. La clé
    /// `default_files` d'avant le mode auto, toujours écrite et qui valait
    /// presque toujours « sftp », est ignorée : on repart sur auto.
    #[serde(rename = "new_server_files", skip_serializing_if = "FileProtocol::is_auto")]
    pub default_files: FileProtocol,
    /// Dossier des journaux (vide : `~/oxyterm-logs`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub logs_dir: String,
    /// Double-clic sur un serveur de la liste de gauche (écrit seulement
    /// s'il n'ouvre pas les fichiers).
    #[serde(skip_serializing_if = "ServerOpen::is_default")]
    pub server_double_click: ServerOpen,
    /// Hôtes ajoutés à `~/.ssh/config` repris d'eux-mêmes dans la liste.
    pub follow_ssh_config: bool,
    /// Hôtes de `~/.ssh/config` à la dernière lecture : seuls les nouveaux
    /// sont ajoutés (un serveur importé puis supprimé ne revient pas).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ssh_config_seen: Vec<String>,
}

/// Ce qu'ouvre un double-clic sur un serveur de la liste.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServerOpen {
    #[default]
    Files,
    Terminal,
    FilesTerminal,
}

impl ServerOpen {
    fn is_default(&self) -> bool {
        *self == ServerOpen::default()
    }

    pub const ALL: [ServerOpen; 3] = [ServerOpen::Files, ServerOpen::Terminal, ServerOpen::FilesTerminal];

    pub fn label(self) -> &'static str {
        match self {
            ServerOpen::Files => "Fichiers",
            ServerOpen::Terminal => "Terminal SSH",
            ServerOpen::FilesTerminal => "Fichiers + terminal",
        }
    }
}

/// Thème de l'interface.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UiTheme {
    /// Celui du système.
    #[default]
    System,
    Dark,
    Light,
}

impl UiTheme {
    pub const ALL: [UiTheme; 3] = [UiTheme::System, UiTheme::Dark, UiTheme::Light];

    pub fn label(self) -> &'static str {
        match self {
            UiTheme::System => "Celui du système",
            UiTheme::Dark => "Sombre",
            UiTheme::Light => "Clair",
        }
    }
}

/// Bornes de la taille de l'interface.
pub const UI_ZOOM_RANGE: std::ops::RangeInclusive<f32> = 0.7..=2.0;
/// Bornes de l'historique des terminaux.
pub const SCROLLBACK_RANGE: std::ops::RangeInclusive<usize> = 1_000..=200_000;

/// Jeu de couleurs des terminaux.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TermTheme {
    #[default]
    Dark,
    Light,
    Solarized,
    Gruvbox,
}

impl TermTheme {
    pub const ALL: [TermTheme; 4] = [TermTheme::Dark, TermTheme::Light, TermTheme::Solarized, TermTheme::Gruvbox];

    pub fn label(self) -> &'static str {
        match self {
            TermTheme::Dark => "Sombre",
            TermTheme::Light => "Clair",
            TermTheme::Solarized => "Solarized (sombre)",
            TermTheme::Gruvbox => "Gruvbox (sombre)",
        }
    }
}

/// Taille de police par défaut des terminaux, et bornes du zoom.
pub const TERMINAL_FONT_SIZE: f32 = 13.0;
pub const TERMINAL_FONT_RANGE: std::ops::RangeInclusive<f32> = 8.0..=32.0;

/// Place du terminal à côté des volets de fichiers.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TermPosition {
    #[default]
    Right,
    Bottom,
}

/// Intervalle maximal des messages de maintien (secondes).
pub const KEEPALIVE_MAX: u64 = 600;

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_hidden: false,
            conflict_policy: ConflictPolicy::Ask,
            known_hosts: None,
            connect_timeout_secs: 15,
            keepalive_secs: 30,
            editor: String::new(),
            serial: crate::serial::SerialSettings::default(),
            terminal_position: TermPosition::default(),
            check_updates: true,
            skipped_version: String::new(),
            terminal_font_size: TERMINAL_FONT_SIZE,
            terminal_theme: TermTheme::default(),
            restore_tabs: true,
            local_bookmarks: Vec::new(),
            sidebar_pinned: false,
            sidebar_hover: true,
            remote_monitor: true,
            parallel_transfers: crate::transfer::DEFAULT_LANES,
            default_layout: None,
            ui_theme: UiTheme::System,
            ui_zoom: 1.0,
            scrollback: 10_000,
            copy_on_select: false,
            default_files: FileProtocol::Auto,
            logs_dir: String::new(),
            server_double_click: ServerOpen::Files,
            follow_ssh_config: true,
            ssh_config_seen: Vec::new(),
        }
    }
}

impl Settings {
    /// Intervalle des messages de maintien, en secondes (0 : aucun).
    pub fn keepalive(&self) -> u32 {
        self.keepalive_secs.min(KEEPALIVE_MAX) as u32
    }

    /// Disposition des nouveaux onglets : celle enregistrée si elle est
    /// valable, sinon celle d'origine.
    pub fn layout(&self) -> crate::ui::layout::Node {
        self.default_layout
            .clone()
            .and_then(|l| l.normalized())
            .unwrap_or_else(|| crate::ui::layout::builtin(self.terminal_position == TermPosition::Bottom))
    }

    /// Dossier des journaux (sessions, ports série).
    pub fn logs_path(&self) -> PathBuf {
        if self.logs_dir.trim().is_empty() { home_dir().join("oxyterm-logs") } else { expand_tilde(self.logs_dir.trim()) }
    }

    pub fn known_hosts_path(&self) -> PathBuf {
        self.known_hosts
            .clone()
            .unwrap_or_else(|| home_dir().join(".ssh").join("known_hosts"))
    }
}

/// Configuration de port série enregistrée.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SerialProfile {
    pub id: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default)]
    pub settings: crate::serial::SerialSettings,
}

impl SerialProfile {
    /// Résumé pour les infobulles : `/dev/ttyUSB0 — 115200 8N1`.
    pub fn summary(&self) -> String {
        format!("{} — {}", self.settings.port, self.settings.format())
    }
}

/// Type d'une session récente.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecentKind {
    /// Fichiers d'un serveur (SFTP).
    Files,
    /// Fichiers d'un serveur avec le terminal à côté.
    FilesTerminal,
    /// Terminal SSH.
    Terminal,
    /// Terminal de cette machine.
    Local,
    /// Configuration série enregistrée.
    Serial,
}

/// Session ouverte récemment (proposée sur la page d'accueil).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    pub kind: RecentKind,
    /// Serveur ou configuration série, selon `kind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
}

/// Nombre de sessions récentes gardées.
pub const MAX_RECENT: usize = 8;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default, rename = "server")]
    pub servers: Vec<ServerProfile>,
    #[serde(default, rename = "tunnel")]
    pub tunnels: Vec<crate::tunnel::TunnelSpec>,
    #[serde(default, rename = "serial_profile")]
    pub serial_profiles: Vec<SerialProfile>,
    #[serde(default, rename = "recent")]
    pub recent: Vec<Recent>,
    /// Onglets ouverts à la dernière fermeture (rouverts au lancement).
    #[serde(default, rename = "open_tab", skip_serializing_if = "Vec::is_empty")]
    pub open_tabs: Vec<OpenTab>,
    /// Commandes enregistrées (menu ⚡ des terminaux).
    #[serde(default, rename = "snippet", skip_serializing_if = "Vec::is_empty")]
    pub snippets: Vec<Snippet>,
}

/// Commande enregistrée, envoyée d'un clic dans un terminal.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Snippet {
    pub name: String,
    /// Texte envoyé ; une ligne par commande.
    pub command: String,
    /// Valider chaque ligne (Entrée) ; sinon le texte est seulement tapé.
    #[serde(default = "yes")]
    pub run: bool,
}

fn yes() -> bool {
    true
}

impl Snippet {
    /// Octets à envoyer, `enter` après chaque ligne si `run`.
    pub fn bytes(&self, enter: &[u8]) -> Vec<u8> {
        let text = self.command.replace("\r\n", "\n");
        let lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
        let mut out = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            out.extend_from_slice(line.as_bytes());
            if self.run || i + 1 < lines.len() {
                out.extend_from_slice(enter);
            }
        }
        out
    }
}

/// Onglet ouvert à la fermeture du programme, rouvert au lancement suivant.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum OpenTab {
    /// Fichiers : serveur de chaque volet (absent : cet ordinateur), dossiers
    /// affichés, terminal à côté.
    Files {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        right: Option<u64>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        left_dir: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        right_dir: String,
        #[serde(default, skip_serializing_if = "is_false")]
        terminal: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        active: bool,
    },
    /// Terminal sur un serveur (absent : terminal local).
    Terminal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<u64>,
        #[serde(default, skip_serializing_if = "is_false")]
        active: bool,
        /// Terminaux dans l'onglet (« ⊞ Scinder »), sur la même machine.
        #[serde(default = "one", skip_serializing_if = "is_one")]
        panes: usize,
    },
    /// Port série : configuration enregistrée, sinon le port seul.
    Serial {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<u64>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        port: String,
        #[serde(default, skip_serializing_if = "is_false")]
        active: bool,
    },
}

impl OpenTab {
    pub fn is_active(&self) -> bool {
        match self {
            OpenTab::Files { active, .. } | OpenTab::Terminal { active, .. } | OpenTab::Serial { active, .. } => *active,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn one() -> usize {
    1
}

fn is_one(n: &usize) -> bool {
    *n == 1
}

impl Config {
    /// `$OXYTERM_CONFIG` si défini, sinon `~/.config/oxyterm/config.toml`.
    pub fn default_path() -> PathBuf {
        if let Some(p) = std::env::var_os("OXYTERM_CONFIG") {
            return PathBuf::from(p);
        }
        directories::ProjectDirs::from("", "", "oxyterm")
            .map(|d| d.config_dir().join("config.toml"))
            .unwrap_or_else(|| home_dir().join(".config/oxyterm/config.toml"))
    }

    /// Ancien emplacement (l'application s'appelait MobaTerm).
    fn legacy_path() -> PathBuf {
        directories::ProjectDirs::from("", "", "mobaterm")
            .map(|d| d.config_dir().join("config.toml"))
            .unwrap_or_else(|| home_dir().join(".config/mobaterm/config.toml"))
    }

    /// Au premier lancement sous le nouveau nom, reprend la configuration de
    /// l'ancien emplacement (copie : l'ancien fichier reste en place).
    /// Renvoie un message si une copie a eu lieu.
    pub fn migrate_legacy(path: &Path) -> Option<String> {
        if std::env::var_os("OXYTERM_CONFIG").is_some() || path.exists() {
            return None;
        }
        let old = Self::legacy_path();
        let config = Self::load(&old).ok().filter(|_| old.exists())?;
        config.save(path).ok()?;
        Some(format!("Configuration reprise de {}", old.display()))
    }

    /// Met de côté un fichier de configuration illisible (renommé en
    /// `config.toml.invalide-AAAAMMJJ-HHMMSS`), pour que les enregistrements
    /// suivants ne l'écrasent pas. Renvoie son nouveau chemin.
    pub fn set_aside(path: &Path) -> std::io::Result<PathBuf> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".invalide-{stamp}"));
        let aside = path.with_file_name(name);
        fs::rename(path, &aside)?;
        Ok(aside)
    }

    pub fn load(path: &Path) -> Result<Config> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let mut config: Config = toml::from_str(&text)
                    .with_context(|| format!("Fichier de configuration invalide : {}", path.display()))?;
                config.resolve_jumps();
                Ok(config)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("Lecture de {}", path.display())),
        }
    }

    /// Écriture atomique (fichier temporaire puis renommage), droits 0600.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("Création de {}", dir.display()))?;
        }
        let text = toml::to_string_pretty(self).context("Sérialisation de la configuration")?;
        let tmp = path.with_extension("toml.tmp");
        {
            let mut f = crate::sys::private_file()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)
                .with_context(|| format!("Écriture de {}", tmp.display()))?;
            f.write_all(text.as_bytes())?;
            f.sync_all().ok();
        }
        fs::rename(&tmp, path).with_context(|| format!("Écriture de {}", path.display()))?;
        Ok(())
    }

    pub fn next_id(&self) -> u64 {
        self.servers.iter().map(|s| s.id).max().unwrap_or(0) + 1
    }

    pub fn next_tunnel_id(&self) -> u64 {
        self.tunnels.iter().map(|t| t.id).max().unwrap_or(0) + 1
    }

    pub fn server(&self, id: u64) -> Option<&ServerProfile> {
        self.servers.iter().find(|s| s.id == id)
    }

    pub fn next_serial_id(&self) -> u64 {
        self.serial_profiles.iter().map(|p| p.id).max().unwrap_or(0) + 1
    }

    pub fn serial_profile(&self, id: u64) -> Option<&SerialProfile> {
        self.serial_profiles.iter().find(|p| p.id == id)
    }

    /// La session récente vise-t-elle encore quelque chose d'existant ?
    pub fn recent_valid(&self, r: &Recent) -> bool {
        match (r.kind, r.id) {
            (RecentKind::Local, _) => true,
            (RecentKind::Serial, Some(id)) => self.serial_profile(id).is_some(),
            (_, Some(id)) => self.server(id).is_some(),
            (_, None) => false,
        }
    }

    /// Place une session en tête des récentes (sans doublon). Les entrées
    /// qui ne visent plus rien sont retirées.
    pub fn push_recent(&mut self, r: Recent) {
        self.recent.retain(|o| *o != r);
        self.recent.insert(0, r);
        let recent = std::mem::take(&mut self.recent);
        self.recent = recent.into_iter().filter(|o| self.recent_valid(o)).take(MAX_RECENT).collect();
    }

    /// Ajoute les hôtes de `~/.ssh/config` absents de la liste. Renvoie le nombre ajouté.
    pub fn import_profiles(&mut self, imported: Vec<ServerProfile>) -> usize {
        let mut added = 0;
        let mut jumps: Vec<(u64, String)> = Vec::new();
        for mut p in imported {
            let exists = self.servers.iter().any(|s| {
                s.name == p.name || (s.host == p.host && s.port == p.port && s.username == p.username)
            });
            if !exists {
                p.id = self.next_id();
                if let Some(alias) = p.jump_alias.take() {
                    jumps.push((p.id, alias));
                }
                self.servers.push(p);
                added += 1;
            }
        }
        // ProxyJump : le rebond désigné par son nom, s'il est enregistré.
        for (id, alias) in jumps {
            let target = self.servers.iter().find(|s| s.name == alias && s.id != id).map(|s| s.id);
            if let Some(s) = self.servers.iter_mut().find(|s| s.id == id) {
                s.jump = target;
            }
        }
        self.resolve_jumps();
        added
    }

    /// Suivi de `~/.ssh/config` : ajoute les hôtes apparus depuis la lecture
    /// précédente, puis retient ceux du fichier. Renvoie les noms ajoutés, et
    /// si la configuration a changé (à enregistrer).
    pub fn follow_ssh_config(&mut self, found: Vec<ServerProfile>) -> (Vec<String>, bool) {
        let seen = &self.settings.ssh_config_seen;
        let new: Vec<ServerProfile> = found.iter().filter(|p| !seen.contains(&p.name)).cloned().collect();
        let seen_changed = self.remember_ssh_hosts(&found);
        let before: Vec<u64> = self.servers.iter().map(|s| s.id).collect();
        self.import_profiles(new);
        let added: Vec<String> =
            self.servers.iter().filter(|s| !before.contains(&s.id)).map(|s| s.name.clone()).collect();
        let changed = seen_changed || !added.is_empty();
        (added, changed)
    }

    /// Retient les hôtes lus dans `~/.ssh/config` (voir `follow_ssh_config`).
    /// Renvoie s'ils ont changé.
    pub fn remember_ssh_hosts(&mut self, found: &[ServerProfile]) -> bool {
        let mut names: Vec<String> = found.iter().map(|p| p.name.clone()).collect();
        names.sort();
        names.dedup();
        let changed = names != self.settings.ssh_config_seen;
        self.settings.ssh_config_seen = names;
        changed
    }

    /// Remplit `jump_via` de chaque serveur d'après `jump` (rebonds en chaîne,
    /// boucle ou serveur supprimé : chaîne coupée et rebond ignoré).
    pub fn resolve_jumps(&mut self) {
        fn chain(id: u64, servers: &[ServerProfile], seen: &mut Vec<u64>) -> Option<Box<ServerProfile>> {
            if seen.contains(&id) || seen.len() > 8 {
                return None;
            }
            seen.push(id);
            let mut p = servers.iter().find(|s| s.id == id)?.clone();
            p.jump_via = match p.jump {
                Some(next) => Some(chain(next, servers, seen)?),
                None => None,
            };
            Some(Box::new(p))
        }
        let snapshot = self.servers.clone();
        for s in &mut self.servers {
            s.jump_via = s.jump.and_then(|j| chain(j, &snapshot, &mut vec![s.id]));
        }
    }

    /// Serveurs utilisables comme rebond pour `id` (pas lui-même, ni un
    /// serveur qui passe déjà par lui).
    pub fn jump_candidates(&self, id: u64) -> Vec<&ServerProfile> {
        let passes_by = |s: &ServerProfile| {
            let mut via = s.jump_via.as_deref();
            while let Some(v) = via {
                if v.id == id {
                    return true;
                }
                via = v.jump_via.as_deref();
            }
            false
        };
        self.servers.iter().filter(|s| s.id != id && (id == 0 || !passes_by(s))).collect()
    }
}

/// Lecture (seule) de `~/.ssh/config` : un profil par alias `Host` sans joker.
///
/// Gère `HostName`, `User`, `Port`, `IdentityFile` et `ProxyJump` (vers un
/// autre alias du fichier ou un serveur déjà enregistré). Les blocs `Match`,
/// les jokers et `Include` sont ignorés.
pub fn parse_ssh_config(text: &str) -> Vec<ServerProfile> {
    // Marque d'ordre des octets (Bloc-notes « UTF-8 avec BOM ») : sans quoi
    // le premier `Host` du fichier n'est pas reconnu.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut profiles: Vec<ServerProfile> = Vec::new();
    // Indices des profils concernés par le bloc `Host` courant.
    let mut current: Vec<usize> = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.find(|c: char| c.is_whitespace() || c == '=') {
            Some(i) => {
                let (k, v) = line.split_at(i);
                (k.to_ascii_lowercase(), v.trim_start_matches(|c: char| c.is_whitespace() || c == '=').trim())
            }
            None => continue,
        };
        let value = value.trim_matches('"');
        match key.as_str() {
            "host" => {
                current.clear();
                for alias in value.split_whitespace() {
                    if alias.contains(['*', '?', '!']) {
                        continue;
                    }
                    let mut p = ServerProfile::new(0);
                    p.name = alias.to_string();
                    p.host = alias.to_string();
                    p.group = "~/.ssh/config".into();
                    profiles.push(p);
                    current.push(profiles.len() - 1);
                }
            }
            "match" => current.clear(),
            // Comme OpenSSH, la première valeur trouvée l'emporte.
            "hostname" => {
                for &i in &current {
                    if profiles[i].host == profiles[i].name {
                        profiles[i].host = value.to_string();
                    }
                }
            }
            "user" => {
                for &i in &current {
                    if profiles[i].username.is_empty() {
                        profiles[i].username = value.to_string();
                    }
                }
            }
            "port" => {
                if let Ok(port) = value.parse::<u16>() {
                    for &i in &current {
                        if profiles[i].port == 22 {
                            profiles[i].port = port;
                        }
                    }
                }
            }
            "identityfile" => {
                for &i in &current {
                    if profiles[i].key_path.is_none() {
                        profiles[i].key_path = Some(expand_tilde(value));
                    }
                }
            }
            // Premier rebond de la chaîne (`a,b` : a, qui passe lui-même par b).
            "proxyjump" => {
                let first = value.split(',').next().unwrap_or("").trim();
                for &i in &current {
                    if profiles[i].jump_alias.is_none() && !first.is_empty() && !first.eq_ignore_ascii_case("none") {
                        profiles[i].jump_alias = Some(first.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    profiles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_file_is_set_aside_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("oxyterm-aside-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let text = "[[server]]\nid = 1\nname = \"prod\"\nhost = \"h\"\nport = \"pas un nombre\"\n";
        fs::write(&path, text).unwrap();
        assert!(Config::load(&path).is_err());
        let aside = Config::set_aside(&path).unwrap();
        assert!(!path.exists(), "le chemin est libéré");
        assert_eq!(fs::read_to_string(&aside).unwrap(), text, "contenu gardé intact");
        assert!(aside.file_name().unwrap().to_string_lossy().starts_with("config.toml.invalide-"));
        // Un enregistrement ultérieur n'y touche pas.
        Config::default().save(&path).unwrap();
        assert_eq!(fs::read_to_string(&aside).unwrap(), text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_toml() {
        let mut c = Config::default();
        let mut p = ServerProfile::new(1);
        p.name = "prod".into();
        p.host = "example.org".into();
        p.port = 2222;
        p.auth = AuthMethod::Key;
        p.key_path = Some("/home/x/.ssh/id_ed25519".into());
        c.servers.push(p.clone());
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.servers, vec![p]);
    }

    #[test]
    fn preferences_roundtrip_and_defaults() {
        let old: Config = toml::from_str("[settings]\nshow_hidden = true\n").unwrap();
        let s = &old.settings;
        assert_eq!((s.ui_theme, s.ui_zoom, s.scrollback, s.copy_on_select), (UiTheme::System, 1.0, 10_000, false));
        assert_eq!(s.default_files, FileProtocol::Auto);
        let before: Config = toml::from_str("[settings]\ndefault_files = \"sftp\"\n").unwrap();
        assert_eq!(before.settings.default_files, FileProtocol::Auto, "ancienne clé ignorée");
        assert!(!toml::to_string(&before).unwrap().contains("files"));
        assert!(s.logs_path().ends_with("oxyterm-logs"));
        let mut c = Config::default();
        c.settings.ui_theme = UiTheme::Light;
        c.settings.ui_zoom = 1.25;
        c.settings.scrollback = 50_000;
        c.settings.copy_on_select = true;
        c.settings.default_files = FileProtocol::Scp;
        c.settings.logs_dir = "~/journaux".into();
        let mut p = ServerProfile::new(1);
        p.host = "routeur".into();
        p.files = FileProtocol::None;
        c.servers.push(p);
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.settings.ui_theme, UiTheme::Light);
        assert_eq!(back.settings.ui_zoom, 1.25);
        assert_eq!(back.settings.scrollback, 50_000);
        assert!(back.settings.copy_on_select);
        assert_eq!(back.settings.default_files, FileProtocol::Scp);
        assert_eq!(back.settings.logs_path(), home_dir().join("journaux"));
        assert_eq!(back.servers[0].files, FileProtocol::None);
        assert_eq!(back.settings.server_double_click, ServerOpen::Files);
        let mut t = Config::default();
        t.settings.server_double_click = ServerOpen::Terminal;
        let back: Config = toml::from_str(&toml::to_string(&t).unwrap()).unwrap();
        assert_eq!(back.settings.server_double_click, ServerOpen::Terminal);
        // Auto (le défaut) n'est pas écrit dans la fiche d'un serveur ; SFTP
        // l'est, et une fiche sans `files` (écrite avant le mode auto) passe
        // en auto.
        let mut q = ServerProfile::new(2);
        q.host = "h".into();
        assert_eq!(q.files, FileProtocol::Auto);
        assert!(!toml::to_string(&q).unwrap().contains("files"));
        q.files = FileProtocol::Sftp;
        let text = toml::to_string(&q).unwrap();
        assert!(text.contains("files = \"sftp\""), "{text}");
        assert_eq!(toml::from_str::<ServerProfile>(&text).unwrap().files, FileProtocol::Sftp);
        let old: ServerProfile = toml::from_str("id = 3\nname = \"\"\nhost = \"h\"\n").unwrap();
        assert_eq!(old.files, FileProtocol::Auto);
    }

    /// Configuration complète avec une disposition par défaut (enum imbriqué
    /// au milieu des réglages) : enregistrée, relue, réenregistrée.
    #[test]
    fn full_config_with_default_layout_saves() {
        use crate::ui::layout::{Dock, Item, builtin};
        let dir = std::env::temp_dir().join(format!("oxyterm-layoutcfg-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut c = Config::default();
        let mut p = ServerProfile::new(1);
        p.host = "h".into();
        c.servers.push(p);
        let layout = builtin(false).moved(Item::Terminal, Item::Left, Dock::Bottom);
        c.settings.default_layout = Some(layout.clone());
        c.settings.ui_theme = UiTheme::Dark;
        c.settings.ui_zoom = 1.5;
        c.settings.logs_dir = "~/j".into();
        c.save(&path).unwrap();
        let back = Config::load(&path).unwrap();
        assert_eq!(back.settings.default_layout, Some(layout.clone()));
        assert_eq!(back.settings.layout(), layout);
        assert_eq!((back.settings.ui_theme, back.settings.ui_zoom), (UiTheme::Dark, 1.5));
        assert_eq!(back.servers.len(), 1);
        back.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap().settings.default_layout, Some(layout));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serial_profiles_and_recent_roundtrip() {
        let mut c = Config::default();
        let mut p = ServerProfile::new(1);
        p.host = "h".into();
        c.servers.push(p);
        c.serial_profiles.push(SerialProfile {
            id: 3,
            name: "ESP32".into(),
            group: String::new(),
            settings: crate::serial::SerialSettings { port: "/dev/ttyUSB0".into(), baud: 921_600, ..Default::default() },
        });
        c.push_recent(Recent { kind: RecentKind::Serial, id: Some(3) });
        c.push_recent(Recent { kind: RecentKind::Files, id: Some(1) });
        c.push_recent(Recent { kind: RecentKind::Local, id: None });
        c.push_recent(Recent { kind: RecentKind::Files, id: Some(1) });
        // Plus de serveur 9 : l'entrée disparaît.
        c.push_recent(Recent { kind: RecentKind::Terminal, id: Some(9) });
        let kinds: Vec<RecentKind> = c.recent.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, [RecentKind::Files, RecentKind::Local, RecentKind::Serial]);

        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.serial_profiles, c.serial_profiles);
        assert_eq!(back.recent, c.recent);
        assert_eq!(back.next_serial_id(), 4);
        // Une ancienne configuration (sans ces sections) se charge toujours.
        let old: Config = toml::from_str("[settings]\nshow_hidden = true\n").unwrap();
        assert!(old.serial_profiles.is_empty() && old.recent.is_empty());
    }

    #[test]
    fn open_tabs_roundtrip() {
        let c = Config {
            open_tabs: vec![
            OpenTab::Files {
                left: None,
                right: Some(3),
                left_dir: "/home/moi".into(),
                right_dir: "/var/www".into(),
                terminal: true,
                active: true,
            },
            OpenTab::Terminal { server: None, active: false, panes: 3 },
            OpenTab::Serial { profile: Some(2), port: "/dev/ttyUSB0".into(), active: false },
            ],
            ..Config::default()
        };
        let text = toml::to_string(&c).unwrap();
        assert!(text.contains("[[open_tab]]") && text.contains("kind = \"files\""), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.open_tabs, c.open_tabs);
        assert!(back.open_tabs[0].is_active());
        // Ancien fichier sans la liste : aucun onglet, réglage par défaut.
        let old: Config = toml::from_str("[settings]\nshow_hidden = true\n").unwrap();
        assert!(old.open_tabs.is_empty() && old.settings.restore_tabs);
    }

    #[test]
    fn jump_chains() {
        let mut c = Config::default();
        for (id, jump) in [(1, None), (2, Some(1)), (3, Some(2)), (4, Some(5)), (5, Some(4)), (6, Some(99))] {
            let mut p = ServerProfile::new(id);
            p.name = format!("s{id}");
            p.jump = jump;
            c.servers.push(p);
        }
        c.resolve_jumps();
        let via = |id: u64| -> Vec<u64> {
            let mut out = Vec::new();
            let mut v = c.server(id).unwrap().jump_via.as_deref();
            while let Some(p) = v {
                out.push(p.id);
                v = p.jump_via.as_deref();
            }
            out
        };
        assert_eq!(via(1), Vec::<u64>::new());
        assert_eq!(via(3), [2, 1], "chaîne : 3 par 2, lui-même par 1");
        assert!(via(4).is_empty() && via(5).is_empty(), "boucle : rebond ignoré");
        assert!(via(6).is_empty(), "rebond supprimé");
        // 1 ne peut pas passer par 2 ni 3 (qui passent par lui).
        let ids: Vec<u64> = c.jump_candidates(1).iter().map(|s| s.id).collect();
        assert_eq!(ids, [4, 5, 6]);
        // Le rebond résolu n'est pas écrit dans le fichier.
        let text = toml::to_string(&c).unwrap();
        assert!(text.contains("jump = 1") && !text.contains("jump_via"), "{text}");
    }

    #[test]
    fn ssh_config_proxy_jump() {
        let text = "Host bastion\n  HostName b.example.org\nHost interne\n  HostName 10.0.0.5\n  ProxyJump bastion,autre\n";
        let mut c = Config::default();
        c.import_profiles(parse_ssh_config(text));
        let bastion = c.servers.iter().find(|s| s.name == "bastion").unwrap().id;
        let interne = c.servers.iter().find(|s| s.name == "interne").unwrap();
        assert_eq!(interne.jump, Some(bastion));
        assert_eq!(interne.jump_via.as_ref().map(|p| p.host.as_str()), Some("b.example.org"));
    }

    #[test]
    fn snippet_bytes() {
        let s = |command: &str, run: bool| Snippet { name: "x".into(), command: command.into(), run };
        assert_eq!(s("ls -la", true).bytes(b"\r"), b"ls -la\r");
        assert_eq!(s("ls -la", false).bytes(b"\r"), b"ls -la");
        assert_eq!(s("cd /tmp\nls\n", true).bytes(b"\r\n"), b"cd /tmp\r\nls\r\n");
        // Sans exécution : les lignes précédentes sont validées, pas la dernière.
        assert_eq!(s("cd /tmp\r\nls", false).bytes(b"\r"), b"cd /tmp\rls");
        let back: Config = toml::from_str("[[snippet]]\nname = \"a\"\ncommand = \"b\"\n").unwrap();
        assert!(back.snippets[0].run, "exécution par défaut");
    }

    #[test]
    fn tilde_expansion() {
        let home = home_dir();
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/.ssh/id_ed25519"), home.join(".ssh").join("id_ed25519"));
        assert_eq!(expand_tilde("/etc/ssh/key"), PathBuf::from("/etc/ssh/key"));
        assert_eq!(expand_tilde("~autre/x"), PathBuf::from("~autre/x"), "~utilisateur : laissé tel quel");
        if cfg!(windows) {
            assert_eq!(expand_tilde("~\\.ssh\\id_rsa"), home.join(".ssh").join("id_rsa"));
        }
    }

    #[test]
    fn quick_connect_parsing() {
        let p = ServerProfile::parse_quick("bob@host.lan:2200", 1).unwrap();
        assert_eq!((p.username.as_str(), p.host.as_str(), p.port), ("bob", "host.lan", 2200));
        let p = ServerProfile::parse_quick("10.0.0.1", 1).unwrap();
        assert_eq!((p.host.as_str(), p.port), ("10.0.0.1", 22));
        let p = ServerProfile::parse_quick("root@[::1]:22", 1).unwrap();
        assert_eq!(p.host, "::1");
        assert!(ServerProfile::parse_quick("bob@", 1).is_none());
    }

    #[test]
    fn ssh_config_import() {
        let text = "Host *\n  User global\n\nHost web web2\n  HostName 192.168.1.10\n  User deploy\n  Port 2022\n  IdentityFile ~/.ssh/id_web\n\nHost db\n  HostName=db.internal\nMatch host foo\n  User nope\n";
        let p = parse_ssh_config(text);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].name, "web");
        assert_eq!(p[0].host, "192.168.1.10");
        assert_eq!(p[0].username, "deploy");
        assert_eq!(p[0].port, 2022);
        assert!(p[0].key_path.as_ref().unwrap().ends_with(".ssh/id_web"));
        assert_eq!(p[1].name, "web2");
        assert_eq!(p[2].host, "db.internal");
        assert_eq!(p[2].username, "");
    }

    #[test]
    fn ssh_config_bom() {
        let p = parse_ssh_config("\u{feff}Host web\r\n  HostName 10.0.0.1\r\n");
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].name, "web");
        assert_eq!(p[0].host, "10.0.0.1");
    }

    #[test]
    fn ssh_config_follow() {
        let mut c = Config::default();
        // Première lecture : tout ce qui manque est ajouté.
        let (added, changed) = c.follow_ssh_config(parse_ssh_config("Host a\nHost b\n"));
        assert_eq!(added, ["a", "b"]);
        assert!(changed);
        // Fichier relu sans changement : rien à faire.
        assert_eq!(c.follow_ssh_config(parse_ssh_config("Host a\nHost b\n")), (vec![], false));
        // Serveur supprimé dans Oxyterm : il ne revient pas.
        c.servers.retain(|s| s.name != "b");
        let (added, changed) = c.follow_ssh_config(parse_ssh_config("Host a\nHost b\nHost c\n  HostName 10.0.0.3\n"));
        assert_eq!(added, ["c"]);
        assert!(changed);
        assert_eq!(c.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(c.servers[1].host, "10.0.0.3");
        // Hôte retiré du fichier puis remis : de nouveau ajouté.
        c.follow_ssh_config(parse_ssh_config("Host a\nHost c\n"));
        let (added, _) = c.follow_ssh_config(parse_ssh_config("Host a\nHost b\nHost c\n"));
        assert_eq!(added, ["b"]);
    }
}
