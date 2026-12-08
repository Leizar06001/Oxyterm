//! Partage d'une zone en deux parties redimensionnables.
//!
//! La taille est une proportion (et non une largeur fixe) : quand la zone
//! change (terminal ouvert, fenêtre redimensionnée), les deux parties gardent
//! leurs proportions. Chaque partie est limitée à son rectangle : un contenu
//! trop large est coupé au lieu d'agrandir la partie.

use eframe::egui::{Align, CursorIcon, Id, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};

/// Disposition des deux parties.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    /// Côte à côte (poignée verticale).
    Horizontal,
    /// L'une au-dessus de l'autre (poignée horizontale).
    Vertical,
}

/// Épaisseur de la poignée entre les deux parties.
pub const GAP: f32 = 8.0;

/// Longueur de la première partie, bornée par les minimums. Si la place
/// manque pour les deux minimums, la zone est partagée par moitié.
fn first_len(total: f32, ratio: f32, min: [f32; 2]) -> f32 {
    let total = total.max(0.0);
    if min[0] + min[1] > total {
        return total / 2.0;
    }
    let ratio = if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.5 };
    (total * ratio).clamp(min[0], total - min[1])
}

/// Partage la place restante de `ui` en deux parties séparées par une
/// poignée : la glisser change `ratio` (part de la première partie), un
/// double-clic remet les deux parties à égalité. Renvoie une `Ui` par partie,
/// où dessiner le contenu : son `max_rect` (lu avant de dessiner) est le
/// rectangle de la partie, et ce qui en dépasse est coupé.
pub fn split(ui: &mut Ui, id: Id, axis: Axis, ratio: &mut f32, min: [f32; 2]) -> [Ui; 2] {
    let full = ui.available_rect_before_wrap();
    let (start, extent) = match axis {
        Axis::Horizontal => (full.left(), full.width()),
        Axis::Vertical => (full.top(), full.height()),
    };
    let total = (extent - GAP).max(0.0);
    let handle_at = |len: f32| match axis {
        Axis::Horizontal => Rect::from_min_size(pos2(start + len, full.top()), vec2(GAP, full.height())),
        Axis::Vertical => Rect::from_min_size(pos2(full.left(), start + len), vec2(full.width(), GAP)),
    };

    let mut len = first_len(total, *ratio, min);
    let resp = ui.interact(handle_at(len), id.with("split-handle"), Sense::click_and_drag());
    if resp.double_clicked() {
        *ratio = 0.5;
        len = first_len(total, *ratio, min);
    } else if resp.dragged()
        && let Some(p) = resp.interact_pointer_pos()
        && total > 0.0
    {
        let at = match axis {
            Axis::Horizontal => p.x,
            Axis::Vertical => p.y,
        } - start
            - GAP / 2.0;
        len = first_len(total, at / total, min);
        *ratio = len / total;
    }
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(match axis {
            Axis::Horizontal => CursorIcon::ResizeHorizontal,
            Axis::Vertical => CursorIcon::ResizeVertical,
        });
    }
    let handle = handle_at(len);
    let resp = resp.on_hover_text("Glisser pour redimensionner · double-clic : parts égales");

    let (a, b) = match axis {
        Axis::Horizontal => (
            Rect::from_min_max(full.min, pos2(handle.left(), full.bottom())),
            Rect::from_min_max(pos2(handle.right(), full.top()), full.max),
        ),
        Axis::Vertical => (
            Rect::from_min_max(full.min, pos2(full.right(), handle.top())),
            Rect::from_min_max(pos2(full.left(), handle.bottom()), full.max),
        ),
    };

    // Trait au milieu de la poignée, accentué au survol.
    let visuals = ui.visuals();
    let stroke = if resp.hovered() || resp.dragged() {
        Stroke::new(2.0, visuals.selection.bg_fill)
    } else {
        visuals.widgets.noninteractive.bg_stroke
    };
    let c = handle.center();
    let line = match axis {
        Axis::Horizontal => [pos2(c.x, handle.top() + 2.0), pos2(c.x, handle.bottom() - 2.0)],
        Axis::Vertical => [pos2(handle.left() + 2.0, c.y), pos2(handle.right() - 2.0, c.y)],
    };
    ui.painter().line_segment(line, stroke);

    let mut part = |i: usize, rect: Rect| {
        let mut child =
            ui.new_child(UiBuilder::new().id_salt(id.with(i)).max_rect(rect).layout(Layout::top_down(Align::Min)));
        child.shrink_clip_rect(rect);
        child
    };
    let parts = [part(0, a), part(1, b)];
    // Exactement la zone : un contenu trop grand ne déborde pas sur la suite.
    ui.advance_cursor_after_rect(full);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, Event, Modifiers, PointerButton, Pos2, RawInput};

    fn frame(ctx: &egui::Context, ratio: &mut f32, events: Vec<Event>) -> [Rect; 2] {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 400.0))),
            events,
            ..Default::default()
        };
        let mut rects = [Rect::NOTHING; 2];
        let _ = ctx.run_ui(input, |ui| {
            let [mut a, mut b] = split(ui, Id::new("test-split"), Axis::Horizontal, ratio, [100.0, 100.0]);
            // `max_rect` s'étend avec le contenu : lu avant de dessiner.
            rects = [a.max_rect(), b.max_rect()];
            // Contenu bien plus large que la partie : il ne doit pas l'agrandir.
            a.add(egui::Label::new("x".repeat(400)).extend());
            a.allocate_space(vec2(600.0, 20.0));
            b.label("droite");
            assert!(b.min_rect().left() >= rects[1].left() - 0.5, "la droite se décale : {:?} {:?}", b.min_rect(), rects[1]);
            // Rien n'a débordé chez le parent.
            assert!(ui.min_rect().right() <= 800.0 + 0.5, "{:?}", ui.min_rect());
        });
        rects
    }

    #[test]
    fn wide_content_does_not_grow_the_part() {
        let ctx = egui::Context::default();
        let mut ratio = 0.3;
        let [a, b] = frame(&ctx, &mut ratio, vec![]);
        let [a, b] = if a.width() > 0.0 { [a, b] } else { frame(&ctx, &mut ratio, vec![]) };
        let total = 800.0 - GAP;
        assert!((a.width() - total * 0.3).abs() < 1.5, "gauche : {}", a.width());
        assert!((b.width() - total * 0.7).abs() < 1.5, "droite : {}", b.width());
        assert_eq!(ratio, 0.3);
    }

    #[test]
    fn drag_and_double_click() {
        let ctx = egui::Context::default();
        let mut ratio = 0.5;
        let [a, _] = frame(&ctx, &mut ratio, vec![]);
        let grip = pos2(a.right() + GAP / 2.0, 200.0);
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        frame(&ctx, &mut ratio, vec![Event::PointerMoved(grip), button(grip, true)]);
        let to = pos2(200.0, 200.0);
        frame(&ctx, &mut ratio, vec![Event::PointerMoved(pos2(300.0, 200.0))]);
        frame(&ctx, &mut ratio, vec![Event::PointerMoved(to)]);
        frame(&ctx, &mut ratio, vec![button(to, false)]);
        let [a, _] = frame(&ctx, &mut ratio, vec![]);
        assert!((a.width() - (200.0 - GAP / 2.0)).abs() < 2.0, "après glisser : {} (ratio {ratio})", a.width());
        // Pas en dessous du minimum.
        let grip = pos2(a.right() + GAP / 2.0, 200.0);
        frame(&ctx, &mut ratio, vec![Event::PointerMoved(grip), button(grip, true)]);
        frame(&ctx, &mut ratio, vec![Event::PointerMoved(pos2(150.0, 200.0))]);
        frame(&ctx, &mut ratio, vec![Event::PointerMoved(pos2(10.0, 200.0))]);
        frame(&ctx, &mut ratio, vec![button(pos2(10.0, 200.0), false)]);
        let [a, _] = frame(&ctx, &mut ratio, vec![]);
        assert!((a.width() - 100.0).abs() < 1.0, "minimum : {}", a.width());
        // Double-clic : parts égales.
        let grip = pos2(a.right() + GAP / 2.0, 200.0);
        for _ in 0..2 {
            frame(&ctx, &mut ratio, vec![Event::PointerMoved(grip), button(grip, true)]);
            frame(&ctx, &mut ratio, vec![button(grip, false)]);
        }
        frame(&ctx, &mut ratio, vec![]);
        assert_eq!(ratio, 0.5);
    }

    #[test]
    fn not_enough_room_shares_equally() {
        assert_eq!(first_len(150.0, 0.9, [100.0, 100.0]), 75.0);
        assert_eq!(first_len(400.0, 0.9, [100.0, 100.0]), 300.0);
        assert_eq!(first_len(400.0, f32::NAN, [100.0, 100.0]), 200.0);
    }
}
