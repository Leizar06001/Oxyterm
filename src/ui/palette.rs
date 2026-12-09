//! Palette de commandes (Cmd/Ctrl+Maj+P) : taper quelques lettres pour
//! ouvrir un serveur, une configuration série, un onglet ou une action.

use eframe::egui::{self, Align2, Id, Key, RichText, TextEdit, Ui, vec2};

use super::home::Launch;
use super::tunnels::TunnelAction;
use super::{OxyApp, SideTab};

/// Ce que fait une entrée de la palette.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Launch(Launch),
    Tunnel(TunnelAction),
    Home,
    Tab(usize),
    Console(usize),
    Sidebar(SideTab),
    ToggleSidebar,
    Export,
    ImportConfig,
    /// Clé SSH (création seule, ou installation sur un serveur).
    Key(Option<u64>),
}

pub struct Entry {
    pub label: String,
    /// Précision affichée en atténué (adresse, port…), aussi cherchée.
    pub hint: String,
    pub command: Command,
}

#[derive(Default)]
pub struct Palette {
    pub query: String,
    selected: usize,
    focus: bool,
}

impl Palette {
    pub fn new() -> Self {
        Self { query: String::new(), selected: 0, focus: true }
    }
}

/// Minuscules sans accents, pour chercher « serie » dans « série ».
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

/// Entrées correspondant à la recherche, les meilleures d'abord : chaque mot
/// doit apparaître ; un mot au début d'un mot du libellé compte plus.
pub fn filter<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let words: Vec<String> = fold(query).split_whitespace().map(str::to_string).collect();
    let mut scored: Vec<(usize, usize, &Entry)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let label = fold(&e.label);
            let hay = format!("{label} {}", fold(&e.hint));
            let mut score = 0;
            for w in &words {
                let pos = hay.find(w.as_str())?;
                let word_start = pos == 0 || !hay[..pos].chars().last().is_some_and(char::is_alphanumeric);
                score += if pos < label.len() && word_start { 0 } else if word_start { 1 } else { 2 };
            }
            Some((score, i, e))
        })
        .collect();
    scored.sort_by_key(|(score, i, _)| (*score, *i));
    scored.into_iter().map(|(_, _, e)| e).collect()
}

impl OxyApp {
    /// Toutes les entrées possibles, dans l'ordre d'affichage sans recherche.
    fn palette_entries(&self) -> Vec<Entry> {
        let mut v = Vec::new();
        let mut push = |label: String, hint: String, command: Command| v.push(Entry { label, hint, command });
        for (i, t) in self.tabs.iter().enumerate() {
            push(format!("↪ Onglet : {}", t.title()), "aller à l'onglet".into(), Command::Tab(i));
        }
        for (i, c) in self.consoles.iter().enumerate() {
            push(format!("↪ Onglet : {}", c.title()), "aller à l'onglet".into(), Command::Console(i));
        }
        for s in &self.config.servers {
            let name = s.display_name();
            let hint = if s.group.is_empty() { s.target() } else { format!("{} · {}", s.target(), s.group) };
            let files = s.files != crate::config::FileProtocol::None;
            if files {
                push(format!("📁 {name} — fichiers"), hint.clone(), Command::Launch(Launch::Files(s.id)));
            }
            push(format!("🖥 {name} — terminal SSH"), hint.clone(), Command::Launch(Launch::Terminal(s.id)));
            if files {
                push(format!("⊞ {name} — fichiers + terminal"), hint.clone(), Command::Launch(Launch::FilesTerminal(s.id)));
            }
            push(format!("🔑 {name} — installer une clé SSH"), hint, Command::Key(Some(s.id)));
        }
        for p in &self.config.serial_profiles {
            push(format!("🔌 {} — port série", p.name), p.summary(), Command::Launch(Launch::Serial(p.id)));
        }
        for p in &self.ports {
            push(format!("🔌 Ouvrir {}", p.label), "port série détecté".into(), Command::Launch(Launch::SerialPort(p.path.clone())));
        }
        for t in &self.config.tunnels {
            let started = self.tunnels.manager.is_started(t.id);
            let server = self.config.server(t.server_id).map(|s| s.display_name()).unwrap_or_default();
            let (label, cmd) = if started {
                (format!("⏹ Arrêter le tunnel {}", t.name), TunnelAction::Stop(t.id))
            } else {
                (format!("▶ Démarrer le tunnel {}", t.name), TunnelAction::Start(t.id))
            };
            push(label, t.summary(&server), Command::Tunnel(cmd));
        }
        if crate::shell::LOCAL_AVAILABLE {
            push("💻 Terminal local".into(), "shell de cet ordinateur".into(), Command::Launch(Launch::Local));
        }
        for (label, hint, cmd) in [
            ("🏠 Accueil", "nouvelle session", Command::Home),
            ("🔀 Tunnels SSH", "page des tunnels", Command::Launch(Launch::Tunnels)),
            ("➕ Nouveau serveur SSH…", "ajouter", Command::Launch(Launch::NewServer)),
            ("➕ Nouvelle configuration série…", "ajouter", Command::Launch(Launch::NewSerial(None))),
            ("➕ Nouveau tunnel SSH…", "ajouter", Command::Launch(Launch::NewTunnel)),
            ("📥 Importer ~/.ssh/config", "serveurs", Command::Launch(Launch::Import)),
            ("💾 Exporter la configuration…", "autre ordinateur", Command::Export),
            ("📥 Importer une configuration…", "autre ordinateur", Command::ImportConfig),
            ("⚙ Préférences…", "réglages", Command::Launch(Launch::Preferences)),
            ("🔑 Créer une clé SSH…", "ed25519", Command::Key(None)),
            ("🖧 Liste des serveurs SSH", "liste de gauche", Command::Sidebar(SideTab::Ssh)),
            ("🔌 Liste des ports série", "liste de gauche", Command::Sidebar(SideTab::Serial)),
            ("🔀 Liste des tunnels", "liste de gauche", Command::Sidebar(SideTab::Tunnels)),
            ("« Replier / déplier la liste de gauche", "barre latérale", Command::ToggleSidebar),
        ] {
            push(label.into(), hint.into(), cmd);
        }
        v
    }

    pub(super) fn run_command(&mut self, cmd: Command) {
        match cmd {
            Command::Launch(l) => self.launch(l),
            Command::Tunnel(a) => self.handle_tunnel_action(a),
            Command::Home => self.show_home(),
            Command::Tab(i) if i < self.tabs.len() => self.show_session(i),
            Command::Console(i) if i < self.consoles.len() => self.show_console(i),
            Command::Tab(_) | Command::Console(_) => {}
            Command::Sidebar(tab) => self.open_sidebar(tab),
            Command::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Command::Export => {
                self.dialog =
                    Some(super::Dialog::Portable(Box::new(super::dialogs::PortableForm::export(&crate::config::home_dir(), &self.config_path))))
            }
            Command::Key(server) => self.key_dialog(server),
            Command::ImportConfig => {
                self.dialog =
                    Some(super::Dialog::Portable(Box::new(super::dialogs::PortableForm::import(&crate::config::home_dir(), &self.config_path))))
            }
        }
    }

    /// Affiche la palette si elle est ouverte ; exécute l'entrée choisie.
    pub(super) fn palette_window(&mut self, ctx: &egui::Context) {
        if self.palette.is_none() {
            return;
        }
        let entries = self.palette_entries();
        let Some(p) = self.palette.as_mut() else { return };
        let (down, up, enter, escape) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
            )
        });
        let shown = filter(&entries, &p.query);
        let max = shown.len().min(14);
        if down && max > 0 {
            p.selected = (p.selected + 1) % max;
        }
        if up && max > 0 {
            p.selected = (p.selected + max - 1) % max;
        }
        p.selected = p.selected.min(max.saturating_sub(1));
        let mut run = enter.then(|| shown.get(p.selected).map(|e| e.command.clone())).flatten();
        let mut close = escape || run.is_some();

        let screen = ctx.content_rect();
        let width = (screen.width() - 40.0).clamp(300.0, 620.0);
        egui::Area::new(Id::new("command-palette"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, vec2(0.0, 60.0))
            .show(ctx, |ui: &mut Ui| {
                egui::Frame::popup(ui.style()).inner_margin(8.0).show(ui, |ui| {
                    ui.set_width(width);
                    let resp = ui.add(
                        TextEdit::singleline(&mut p.query)
                            .hint_text("Serveur, port série, onglet, action…")
                            .desired_width(f32::INFINITY),
                    );
                    if std::mem::take(&mut p.focus) {
                        resp.request_focus();
                    }
                    if resp.changed() {
                        p.selected = 0;
                    }
                    ui.add_space(4.0);
                    if shown.is_empty() {
                        ui.weak("Aucun résultat");
                    }
                    for (i, e) in shown.iter().take(max).enumerate() {
                        let text = RichText::new(&e.label);
                        let r = ui
                            .horizontal(|ui| {
                                let r = ui.selectable_label(i == p.selected, text);
                                ui.label(RichText::new(&e.hint).small().weak());
                                r
                            })
                            .inner;
                        if r.clicked() {
                            run = Some(e.command.clone());
                            close = true;
                        }
                        if r.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            p.selected = i;
                        }
                    }
                    ui.add_space(2.0);
                    ui.label(RichText::new("⬆ ⬇ choisir · Entrée ouvrir · Échap fermer").small().weak());
                });
            });
        // Clic en dehors : fermeture.
        if ctx.input(|i| i.pointer.any_pressed())
            && let Some(pos) = ctx.input(|i| i.pointer.interact_pos())
            && let Some(rect) = ctx.memory(|m| m.area_rect(Id::new("command-palette")))
            && !rect.contains(pos)
        {
            close = true;
        }
        if close {
            self.palette = None;
        }
        if let Some(cmd) = run {
            self.run_command(cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(label: &str, hint: &str) -> Entry {
        Entry { label: label.into(), hint: hint.into(), command: Command::Home }
    }

    #[test]
    fn search_words_accents_and_order() {
        let entries = [
            e("📁 web-prod — fichiers", "deploy@10.0.0.1"),
            e("🖥 web-prod — terminal SSH", "deploy@10.0.0.1"),
            e("🔌 ESP32 — port série", "/dev/ttyUSB0"),
            e("➕ Nouvelle configuration série…", "ajouter"),
        ];
        let labels = |q: &str| filter(&entries, q).iter().map(|e| e.label.clone()).collect::<Vec<_>>();
        assert_eq!(labels("web term"), ["🖥 web-prod — terminal SSH"]);
        assert_eq!(labels("serie").len(), 2, "sans accent");
        assert_eq!(labels("usb0"), ["🔌 ESP32 — port série"], "cherche aussi l'indication");
        assert_eq!(labels("").len(), 4, "vide : tout, dans l'ordre");
        // Début de mot du libellé avant le milieu d'un mot.
        assert_eq!(labels("conf")[0], "➕ Nouvelle configuration série…");
        assert!(labels("zzz").is_empty());
    }
}
