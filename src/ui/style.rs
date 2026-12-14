//! Apparence commune : boutons (bascule, action principale, suppression),
//! grilles des formulaires et bas des dialogues.

use eframe::egui::{self, Button, Color32, Response, RichText, Ui, WidgetText};

/// Largeur minimale de la colonne des libellés d'un formulaire : les champs
/// de tous les dialogues et sections commencent au même endroit.
pub const LABEL_W: f32 = 170.0;
/// Largeur des champs d'un formulaire (texte, listes déroulantes).
pub const FIELD_W: f32 = 320.0;

/// Bascule : un bouton comme les autres, en surbrillance quand il est actif.
pub fn toggle(ui: &mut Ui, on: bool, text: impl Into<WidgetText>) -> Response {
    ui.add(Button::new(text.into()).selected(on))
}

/// Action principale d'un dialogue (Enregistrer, Créer…) : couleur d'accent.
pub fn primary(ui: &mut Ui, enabled: bool, text: &str) -> Response {
    let v = ui.visuals();
    let (fill, color) = (v.selection.bg_fill, v.selection.stroke.color);
    ui.add_enabled(enabled, Button::new(RichText::new(text).color(color)).fill(fill))
}

/// Action destructrice (Supprimer, Quitter) : fond rouge, texte blanc.
pub fn danger(ui: &mut Ui, text: &str) -> Response {
    let fill = if ui.visuals().dark_mode { Color32::from_rgb(165, 45, 45) } else { Color32::from_rgb(200, 55, 55) };
    ui.add(Button::new(RichText::new(text).color(Color32::WHITE)).fill(fill))
}

/// Grille d'un formulaire : libellés à gauche, champs alignés à droite.
pub fn form_grid(id: impl egui::AsIdSalt) -> egui::Grid {
    egui::Grid::new(id).num_columns(2).spacing([12.0, 8.0]).min_col_width(LABEL_W)
}

/// Texte d'aide d'un dialogue : atténué, à la taille du texte courant.
pub fn hint(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.label(RichText::new(text).weak())
}

/// Bas d'un dialogue : un trait puis la rangée de boutons.
pub fn dialog_buttons<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.add_space(4.0);
    ui.separator();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.spacing_mut().button_padding = egui::vec2(10.0, 3.0);
        add(ui)
    })
    .inner
}

/// Libellé d'une ligne de formulaire haute (choix les uns sous les autres) :
/// en haut de sa cellule, à hauteur du premier choix.
pub fn top_label(ui: &mut Ui, text: &str) {
    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.add_space(2.0);
        ui.label(text);
    });
}
