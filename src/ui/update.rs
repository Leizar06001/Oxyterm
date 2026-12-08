//! Mises à jour dans l'interface : vérification au lancement (puis chaque
//! jour), bouton dans la barre de menus, fenêtre de téléchargement et
//! redémarrage sur la nouvelle version.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Ui};

use crate::session::Notify;
use crate::update::{self, Relaunch, Release};

/// Demande de l'utilisateur dans la fenêtre des mises à jour.
pub enum UpdateAction {
    /// Quitter et lancer la nouvelle version.
    Restart(Relaunch),
    /// Ne plus signaler cette version d'elle-même.
    Skip(String),
}

/// Intervalle entre deux vérifications automatiques.
const RECHECK: Duration = Duration::from_secs(24 * 3600);

enum Msg {
    Checked { result: Result<Option<Box<Release>>, String>, manual: bool },
    Progress(u64, u64),
    Installed(Result<Relaunch, String>),
}

enum State {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading { release: Release, done: u64, total: u64 },
    Ready { release: Release, relaunch: Relaunch },
    /// `release` : la version à réessayer d'installer.
    Failed { error: String, release: Option<Release> },
}

pub struct Updater {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    notify: Notify,
    state: State,
    /// Fenêtre affichée.
    open: bool,
    last_check: Option<Instant>,
}

impl Updater {
    pub fn new(notify: Notify) -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx, notify, state: State::Idle, open: false, last_check: None }
    }

    /// Vérifie en arrière-plan. `manual` : demandé par l'utilisateur, la
    /// fenêtre s'ouvre et affiche le résultat (y compris « à jour »).
    pub fn check(&mut self, manual: bool) {
        if manual {
            self.open = true;
        }
        if matches!(self.state, State::Checking | State::Available(_) | State::Downloading { .. } | State::Ready { .. }) {
            return;
        }
        self.state = State::Checking;
        self.last_check = Some(Instant::now());
        let (tx, notify) = (self.tx.clone(), self.notify.clone());
        let spawned = std::thread::Builder::new().name("update-check".into()).spawn(move || {
            let result = update::check().map(|r| r.map(Box::new)).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Checked { result, manual });
            notify();
        });
        if let Err(e) = spawned {
            self.state = State::Failed { error: e.to_string(), release: None };
        }
    }

    fn install(&mut self, release: Release) {
        let (tx, notify) = (self.tx.clone(), self.notify.clone());
        let r = release.clone();
        let spawned = std::thread::Builder::new().name("update-install".into()).spawn(move || {
            let mut last = Instant::now();
            let mut progress = |done: u64, total: u64| {
                if last.elapsed() > Duration::from_millis(100) || done == total {
                    last = Instant::now();
                    let _ = tx.send(Msg::Progress(done, total));
                    notify();
                }
            };
            let result = update::install(&r, &mut progress).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Installed(result));
            notify();
        });
        self.state = match spawned {
            Ok(_) => State::Downloading { release, done: 0, total: 0 },
            Err(e) => State::Failed { error: e.to_string(), release: Some(release) },
        };
    }

    /// Résultats des tâches de fond, et vérification quotidienne si `auto`.
    /// `skipped` : version ignorée, signalée seulement à une recherche
    /// demandée. Renvoie un message pour la barre d'état.
    pub fn poll(&mut self, auto: bool, skipped: &str) -> Option<(String, bool)> {
        let mut flash = None;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Checked { result, manual } => {
                    self.state = match result {
                        Ok(Some(r)) if !manual && r.version == skipped => State::Idle,
                        Ok(Some(r)) => {
                            flash = Some((format!("Oxyterm {} est disponible (menu ⬆ en haut)", r.version), false));
                            State::Available(*r)
                        }
                        Ok(None) if manual => State::UpToDate,
                        Err(error) if manual => State::Failed { error, release: None },
                        // Vérification automatique sans résultat : rien à signaler.
                        _ => State::Idle,
                    }
                }
                Msg::Progress(d, t) => {
                    if let State::Downloading { done, total, .. } = &mut self.state {
                        (*done, *total) = (d, t);
                    }
                }
                Msg::Installed(result) => {
                    let State::Downloading { release, .. } = std::mem::replace(&mut self.state, State::Idle) else {
                        continue;
                    };
                    self.open = true;
                    self.state = match result {
                        Ok(relaunch) => {
                            flash = Some((format!("Oxyterm {} installé : redémarrez pour l'utiliser", release.version), false));
                            State::Ready { release, relaunch }
                        }
                        Err(error) => State::Failed { error, release: Some(release) },
                    };
                }
            }
        }
        let due = self.last_check.is_none_or(|t| t.elapsed() > RECHECK);
        if auto && due && matches!(self.state, State::Idle | State::UpToDate | State::Failed { release: None, .. }) {
            self.check(false);
        }
        flash
    }

    /// Bouton de la barre de menus, quand une version est disponible.
    pub fn menu_button(&mut self, ui: &mut Ui) {
        let label = match &self.state {
            State::Available(r) => format!("⬆ Oxyterm {}", r.version),
            State::Downloading { done, total, .. } if *total > 0 => format!("⬆ {} %", done * 100 / total),
            State::Downloading { .. } => "⬆ Téléchargement…".into(),
            State::Ready { .. } => "⬆ Redémarrer".into(),
            _ => return,
        };
        let color = Color32::from_rgb(90, 180, 90);
        if ui.button(RichText::new(label).color(color)).on_hover_text("Mise à jour d'Oxyterm").clicked() {
            self.open = true;
        }
    }

    /// Fenêtre des mises à jour. Renvoie ce que l'utilisateur demande
    /// (redémarrer, ignorer une version).
    pub fn window(&mut self, ctx: &egui::Context) -> Option<UpdateAction> {
        if !self.open {
            return None;
        }
        let mut open = true;
        let mut close = false;
        let mut action = None;
        let mut install = None;
        let mut retry_check = false;
        egui::Window::new("Mise à jour d'Oxyterm")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(420.0);
                match &self.state {
                    State::Idle => close = true,
                    State::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Recherche d'une nouvelle version…");
                        });
                    }
                    State::UpToDate => {
                        ui.label(format!("Oxyterm {} est la dernière version.", update::CURRENT));
                        ui.add_space(8.0);
                        close = ui.button("Fermer").clicked();
                    }
                    State::Available(r) => {
                        ui.label(
                            RichText::new(format!("Oxyterm {} est disponible", r.version)).strong().size(16.0),
                        );
                        ui.label(format!("Version actuelle : {}", update::CURRENT));
                        notes(ui, r);
                        ui.add_space(8.0);
                        if !r.installable() {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                "Cette version n'a pas de fichier pour cette plateforme : téléchargez-la depuis sa page.",
                            );
                        }
                        ui.horizontal(|ui| {
                            if r.installable() && ui.button("Télécharger et installer").clicked() {
                                install = Some(r.clone());
                            }
                            ui.hyperlink_to("Page de la version", &r.page);
                            close = ui.button("Plus tard").clicked();
                            if ui
                                .button("Ignorer cette version")
                                .on_hover_text("Ne plus la signaler au lancement (Aide > Rechercher la montre encore)")
                                .clicked()
                            {
                                action = Some(UpdateAction::Skip(r.version.clone()));
                                close = true;
                            }
                        });
                    }
                    State::Downloading { release, done, total } => {
                        ui.label(format!("Téléchargement d'Oxyterm {}…", release.version));
                        let frac = if *total > 0 { *done as f32 / *total as f32 } else { 0.0 };
                        let text = format!("{:.1} / {:.1} Mo", *done as f64 / 1e6, *total as f64 / 1e6);
                        ui.add(egui::ProgressBar::new(frac).text(text));
                        ui.label(
                            RichText::new("Vous pouvez fermer cette fenêtre : le téléchargement continue.").small().weak(),
                        );
                    }
                    State::Ready { release, relaunch } => {
                        ui.label(RichText::new(format!("Oxyterm {} est installé", release.version)).strong().size(16.0));
                        ui.label("Redémarrez pour l'utiliser. Les sessions, terminaux et tunnels ouverts seront fermés.");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Redémarrer maintenant").clicked() {
                                action = Some(UpdateAction::Restart(relaunch.clone()));
                            }
                            close = ui.button("Plus tard").clicked();
                        });
                    }
                    State::Failed { error, release } => {
                        ui.colored_label(ui.visuals().error_fg_color, format!("⚠ Mise à jour impossible : {error}"));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Réessayer").clicked() {
                                match release {
                                    Some(r) => install = Some(r.clone()),
                                    None => retry_check = true,
                                }
                            }
                            if let Some(r) = release {
                                ui.hyperlink_to("Page de la version", &r.page);
                            }
                            close = ui.button("Fermer").clicked();
                        });
                    }
                }
            });
        if let Some(r) = install {
            self.install(r);
        }
        if retry_check {
            self.state = State::Idle;
            self.check(true);
        }
        if !open || close {
            self.open = false;
            // Un résultat déjà lu ne revient pas à la prochaine ouverture.
            let skipped = matches!(action, Some(UpdateAction::Skip(_)));
            if skipped || matches!(self.state, State::UpToDate | State::Failed { release: None, .. }) {
                self.state = State::Idle;
            }
        }
        action
    }
}

/// Notes de la version (texte brut du Markdown de GitHub).
fn notes(ui: &mut Ui, r: &Release) {
    if r.notes.is_empty() {
        return;
    }
    ui.add_space(6.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(&r.notes);
        });
    });
}
