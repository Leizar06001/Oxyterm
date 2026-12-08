//! Commandes enregistrées : menu ⚡ des terminaux (SSH, local, série). La
//! liste est déposée par l'application dans la mémoire d'egui, comme les
//! réglages des terminaux.

use std::sync::Arc;

use eframe::egui::{self, Id, RichText, Ui};

use crate::config::Snippet;

fn id() -> Id {
    Id::new("oxyterm-snippets")
}

/// Dépose la liste des commandes (au lancement et après modification).
pub fn set(ctx: &egui::Context, snippets: &[Snippet]) {
    ctx.data_mut(|d| d.insert_temp(id(), Arc::new(snippets.to_vec())));
}

fn get(ctx: &egui::Context) -> Arc<Vec<Snippet>> {
    ctx.data(|d| d.get_temp(id())).unwrap_or_default()
}

/// Choix fait dans le menu.
pub enum Pick {
    /// Octets à envoyer au terminal.
    Send(Vec<u8>),
    /// Ouvrir la gestion des commandes.
    Manage,
}

/// Menu ⚡ ; `enter` : octets de la touche Entrée de ce terminal.
pub fn menu(ui: &mut Ui, compact: bool, enabled: bool, enter: &[u8]) -> Option<Pick> {
    let list = get(ui.ctx());
    let mut pick = None;
    let label = if compact { "⚡" } else { "⚡ Commandes" };
    ui.add_enabled_ui(enabled, |ui| {
        ui.menu_button(label, |ui| {
            ui.set_min_width(240.0);
            for s in list.iter() {
                let preview = s.command.lines().next().unwrap_or("").to_string();
                let text = if s.run { format!("▶ {}", s.name) } else { format!("✏ {}", s.name) };
                let tip = if s.run { format!("Envoie et exécute :\n{}", s.command) } else { format!("Tape sans valider :\n{}", s.command) };
                if ui.button(text).on_hover_text(tip).clicked() {
                    pick = Some(Pick::Send(s.bytes(enter)));
                    ui.close();
                }
                if s.name.is_empty() {
                    ui.weak(preview);
                }
            }
            if list.is_empty() {
                ui.label(RichText::new("Aucune commande enregistrée").weak());
            }
            ui.separator();
            if ui.button("⚙ Gérer les commandes…").clicked() {
                pick = Some(Pick::Manage);
                ui.close();
            }
        })
        .response
        .on_hover_text("Commandes enregistrées, envoyées d'un clic");
    });
    pick
}
