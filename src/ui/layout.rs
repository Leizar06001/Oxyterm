//! Disposition des fenêtres d'un onglet de fichiers : les deux explorateurs
//! et le terminal, placés librement (glisser leur poignée ☰ sur le bord
//! d'une autre fenêtre, ou au centre pour les échanger). Une disposition peut
//! être enregistrée comme disposition par défaut des nouveaux onglets.
//!
//! La disposition est un arbre : une feuille par fenêtre, des partages
//! (côte à côte ou l'un au-dessus de l'autre) avec leur proportion. Les
//! fenêtres masquées (terminal fermé, volet local masqué) sont seulement
//! sautées à l'affichage : l'arbre et ses proportions restent intacts.

use eframe::egui::{self, Align, CursorIcon, Id, Layout, Pos2, Rect, RichText, Sense, Ui, UiBuilder};
use serde::{Deserialize, Serialize};

use super::split::{self, Axis};

/// Fenêtre d'un onglet de fichiers.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Item {
    /// Premier explorateur (volet « gauche » d'origine).
    Left,
    /// Second explorateur.
    Right,
    Terminal,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Node {
    Leaf(Item),
    Split {
        /// L'un au-dessus de l'autre (sinon côte à côte).
        vertical: bool,
        /// Part de `a` (en haut ou à gauche).
        ratio: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

/// Où déposer une fenêtre par rapport à une autre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dock {
    Left,
    Right,
    Top,
    Bottom,
    /// Échanger les deux fenêtres.
    Center,
}

/// Fenêtre en cours de déplacement (glisser-déposer de sa poignée).
#[derive(Clone, Copy, Debug)]
pub struct LayoutDrag {
    pub tab: u64,
    pub item: Item,
}

fn split(vertical: bool, ratio: f32, a: Node, b: Node) -> Node {
    Node::Split { vertical, ratio, a: Box::new(a), b: Box::new(b) }
}

/// Disposition d'origine : les deux explorateurs côte à côte, le terminal à
/// droite (ou en bas).
pub fn builtin(terminal_bottom: bool) -> Node {
    split(terminal_bottom, 0.55, split(false, 0.5, Node::Leaf(Item::Left), Node::Leaf(Item::Right)), Node::Leaf(Item::Terminal))
}

impl Node {
    fn leaves(&self, out: &mut Vec<Item>) {
        match self {
            Node::Leaf(i) => out.push(*i),
            Node::Split { a, b, .. } => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }

    pub fn items(&self) -> Vec<Item> {
        let mut v = Vec::new();
        self.leaves(&mut v);
        v
    }

    /// Disposition valide : chaque explorateur une fois, le terminal au plus
    /// une fois (ajouté à droite s'il manque), proportions bornées. `None` si
    /// elle est inutilisable.
    pub fn normalized(mut self) -> Option<Node> {
        let items = self.items();
        let count = |i: Item| items.iter().filter(|x| **x == i).count();
        if count(Item::Left) != 1 || count(Item::Right) != 1 || count(Item::Terminal) > 1 {
            return None;
        }
        self.fix_ratios();
        if count(Item::Terminal) == 0 {
            self = split(false, 0.55, self, Node::Leaf(Item::Terminal));
        }
        Some(self)
    }

    fn fix_ratios(&mut self) {
        if let Node::Split { ratio, a, b, .. } = self {
            *ratio = if ratio.is_finite() { ratio.clamp(0.05, 0.95) } else { 0.5 };
            a.fix_ratios();
            b.fix_ratios();
        }
    }

    /// L'arbre sans cette fenêtre (son voisin prend la place du partage).
    pub fn without(&self, item: Item) -> Option<Node> {
        match self {
            Node::Leaf(i) if *i == item => None,
            Node::Leaf(_) => Some(self.clone()),
            Node::Split { vertical, ratio, a, b } => match (a.without(item), b.without(item)) {
                (Some(a), Some(b)) => Some(split(*vertical, *ratio, a, b)),
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            },
        }
    }

    /// Remplace la feuille `target` par `with`.
    fn replace(&mut self, target: Item, with: &Node) -> bool {
        match self {
            Node::Leaf(i) if *i == target => {
                *self = with.clone();
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => a.replace(target, with) || b.replace(target, with),
        }
    }

    fn swap(&mut self, x: Item, y: Item) {
        match self {
            Node::Leaf(i) if *i == x => *i = y,
            Node::Leaf(i) if *i == y => *i = x,
            Node::Leaf(_) => {}
            Node::Split { a, b, .. } => {
                a.swap(x, y);
                b.swap(x, y);
            }
        }
    }

    /// Déplace `item` contre `target` (ou l'échange avec, au centre).
    pub fn moved(&self, item: Item, target: Item, dock: Dock) -> Node {
        if item == target {
            return self.clone();
        }
        let mut out = self.clone();
        if dock == Dock::Center {
            out.swap(item, target);
            return out;
        }
        let Some(mut rest) = self.without(item) else { return out };
        let (vertical, first) = match dock {
            Dock::Left => (false, true),
            Dock::Right => (false, false),
            Dock::Top => (true, true),
            Dock::Bottom | Dock::Center => (true, false),
        };
        let (a, b) = if first { (Node::Leaf(item), Node::Leaf(target)) } else { (Node::Leaf(target), Node::Leaf(item)) };
        if rest.replace(target, &split(vertical, 0.5, a, b)) { rest } else { out }
    }

    /// Le terminal tout à droite (`bottom` faux) ou tout en bas, contre le reste.
    pub fn terminal_to_edge(&self, bottom: bool) -> Node {
        match self.without(Item::Terminal) {
            Some(rest) => split(bottom, 0.55, rest, Node::Leaf(Item::Terminal)),
            None => self.clone(),
        }
    }

    /// Le terminal est-il sous les autres fenêtres (plutôt qu'à côté) ?
    pub fn terminal_below(&self) -> bool {
        match self {
            Node::Leaf(_) => false,
            Node::Split { vertical, a, b, .. } => {
                if matches!(**b, Node::Leaf(Item::Terminal)) || matches!(**a, Node::Leaf(Item::Terminal)) {
                    *vertical
                } else {
                    a.terminal_below() || b.terminal_below()
                }
            }
        }
    }

    /// Les deux explorateurs côte à côte (ou l'un sur l'autre) : parts égales.
    pub fn equalize_explorers(&mut self) {
        if let Node::Split { ratio, a, b, .. } = self {
            let explorers = |n: &Node| matches!(n, Node::Leaf(Item::Left | Item::Right));
            if explorers(a) && explorers(b) {
                *ratio = 0.5;
            }
            a.equalize_explorers();
            b.equalize_explorers();
        }
    }

    /// Les explorateurs sont-ils voisins directs ? Renvoie la proportion du
    /// partage qui les contient, pour la garder avec leur contenu.
    pub fn explorers_ratio(&mut self) -> Option<&mut f32> {
        match self {
            Node::Leaf(_) => None,
            Node::Split { ratio, a, b, .. } => {
                let explorers = |n: &Node| matches!(n, Node::Leaf(Item::Left | Item::Right));
                if explorers(a) && explorers(b) {
                    Some(ratio)
                } else {
                    a.explorers_ratio().or_else(|| b.explorers_ratio())
                }
            }
        }
    }

    fn any_visible(&self, visible: &dyn Fn(Item) -> bool) -> bool {
        match self {
            Node::Leaf(i) => visible(*i),
            Node::Split { a, b, .. } => a.any_visible(visible) || b.any_visible(visible),
        }
    }
}

/// Place les fenêtres visibles dans `ui` : renvoie une `Ui` par fenêtre
/// (limitée à sa place) et la proportion des partages modifiée en direct.
pub fn place(ui: &mut Ui, node: &mut Node, id: Id, visible: &dyn Fn(Item) -> bool, out: &mut Vec<(Item, Ui)>) {
    match node {
        Node::Leaf(item) => {
            if visible(*item) {
                let rect = ui.available_rect_before_wrap();
                let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect).layout(Layout::top_down(Align::Min)));
                child.shrink_clip_rect(rect);
                ui.advance_cursor_after_rect(rect);
                out.push((*item, child));
            }
        }
        Node::Split { vertical, ratio, a, b } => match (a.any_visible(visible), b.any_visible(visible)) {
            (true, true) => {
                let (axis, min) = if *vertical { (Axis::Vertical, [110.0, 110.0]) } else { (Axis::Horizontal, [220.0, 220.0]) };
                let [mut ua, mut ub] = split::split(ui, id, axis, ratio, min);
                place(&mut ua, a, id.with("a"), visible, out);
                place(&mut ub, b, id.with("b"), visible, out);
            }
            (true, false) => place(ui, a, id.with("a"), visible, out),
            (false, true) => place(ui, b, id.with("b"), visible, out),
            (false, false) => {}
        },
    }
}

/// Poignée ☰ d'une fenêtre : la glisser déplace la fenêtre.
pub fn handle(ui: &mut Ui, drag: LayoutDrag) {
    let resp = ui
        .add(egui::Label::new(RichText::new("☰").size(16.0)).selectable(false).sense(Sense::drag()))
        .on_hover_cursor(CursorIcon::Grab)
        .on_hover_text(
            "Glisser pour déplacer cette fenêtre : sur le bord d'une autre pour s'y accoler, au centre pour les échanger \
             (Échap : annuler)",
        );
    if resp.drag_started() {
        egui::DragAndDrop::set_payload(ui.ctx(), drag);
    }
    if resp.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    }
}

/// Zone de dépôt selon la position du pointeur dans la fenêtre visée : près
/// d'un bord, contre ce bord ; au milieu, échange.
pub fn dock_at(rect: Rect, pos: Pos2) -> Dock {
    let fx = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
    let fy = ((pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
    let edges = [(fx, Dock::Left), (1.0 - fx, Dock::Right), (fy, Dock::Top), (1.0 - fy, Dock::Bottom)];
    let (d, dock) = edges.into_iter().fold((f32::INFINITY, Dock::Center), |best, e| if e.0 < best.0 { e } else { best });
    if d > 0.3 { Dock::Center } else { dock }
}

/// Partie de la fenêtre colorée pour montrer où la fenêtre déplacée ira.
pub fn dock_preview(rect: Rect, dock: Dock) -> Rect {
    let (w, h) = (rect.width() / 2.0, rect.height() / 2.0);
    match dock {
        Dock::Left => Rect::from_min_size(rect.min, egui::vec2(w, rect.height())),
        Dock::Right => Rect::from_min_size(rect.min + egui::vec2(w, 0.0), egui::vec2(w, rect.height())),
        Dock::Top => Rect::from_min_size(rect.min, egui::vec2(rect.width(), h)),
        Dock::Bottom => Rect::from_min_size(rect.min + egui::vec2(0.0, h), egui::vec2(rect.width(), h)),
        Dock::Center => rect.shrink(rect.width().min(rect.height()) * 0.2),
    }
}

/// Flèche de l'explorateur `from` vers l'autre, d'après leurs places.
pub fn arrow_between(from: Rect, to: Rect) -> &'static str {
    let d = to.center() - from.center();
    if d.x.abs() >= d.y.abs() {
        if d.x >= 0.0 { "➡" } else { "⬅" }
    } else if d.y >= 0.0 {
        "⬇"
    } else {
        "⬆"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Item::*;

    fn leaf(i: Item) -> Node {
        Node::Leaf(i)
    }

    #[test]
    fn moves_docks_swaps_and_collapses() {
        let base = builtin(false);
        assert_eq!(base.items(), [Left, Right, Terminal]);
        assert!(!base.terminal_below());
        assert!(base.terminal_to_edge(true).terminal_below());

        // Terminal sous l'explorateur de gauche.
        let t = base.moved(Terminal, Left, Dock::Bottom);
        assert_eq!(t, split(false, 0.5, split(true, 0.5, leaf(Left), leaf(Terminal)), leaf(Right)));
        // Explorateur de droite au-dessus de tout le reste ? Non : contre une fenêtre.
        let t2 = t.moved(Right, Terminal, Dock::Left);
        assert_eq!(t2, split(true, 0.5, leaf(Left), split(false, 0.5, leaf(Right), leaf(Terminal))));
        // Échange au centre.
        let t3 = base.moved(Left, Terminal, Dock::Center);
        assert_eq!(t3.items(), [Terminal, Right, Left]);
        // Sur soi-même : rien.
        assert_eq!(base.moved(Left, Left, Dock::Top), base);
        // Retirer une fenêtre : son voisin prend sa place.
        assert_eq!(base.without(Terminal), Some(split(false, 0.5, leaf(Left), leaf(Right))));
        assert_eq!(leaf(Left).without(Left), None);
        for dock in [Dock::Left, Dock::Right, Dock::Top, Dock::Bottom] {
            let m = base.moved(Right, Terminal, dock);
            assert_eq!(m.clone().normalized(), Some(m.clone()), "{dock:?} : disposition valide");
        }
    }

    #[test]
    fn normalize_and_equalize() {
        assert!(leaf(Left).normalized().is_none(), "il faut les deux explorateurs");
        let dup = split(false, 0.5, leaf(Left), split(false, 0.5, leaf(Left), leaf(Right)));
        assert!(dup.normalized().is_none());
        // Terminal absent : ajouté à droite ; proportion folle : bornée.
        let n = split(true, f32::NAN, leaf(Left), leaf(Right)).normalized().unwrap();
        assert_eq!(n, split(false, 0.55, split(true, 0.5, leaf(Left), leaf(Right)), leaf(Terminal)));
        let mut b = builtin(false);
        if let Some(r) = b.explorers_ratio() {
            *r = 0.2;
        }
        b.equalize_explorers();
        assert_eq!(b.explorers_ratio().copied(), Some(0.5));
    }

    #[test]
    fn toml_round_trip() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct S {
            layout: Option<Node>,
        }
        let s = S { layout: Some(builtin(false).moved(Terminal, Left, Dock::Bottom)) };
        let text = toml::to_string(&s).unwrap();
        let back: S = toml::from_str(&text).unwrap();
        assert_eq!(back, s, "{text}");
    }

    #[test]
    fn docking_zones_and_arrows() {
        let r = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 200.0));
        assert_eq!(dock_at(r, Pos2::new(10.0, 100.0)), Dock::Left);
        assert_eq!(dock_at(r, Pos2::new(395.0, 100.0)), Dock::Right);
        assert_eq!(dock_at(r, Pos2::new(200.0, 5.0)), Dock::Top);
        assert_eq!(dock_at(r, Pos2::new(200.0, 195.0)), Dock::Bottom);
        assert_eq!(dock_at(r, Pos2::new(200.0, 100.0)), Dock::Center);
        let right = r.translate(egui::vec2(500.0, 0.0));
        let below = r.translate(egui::vec2(0.0, 300.0));
        assert_eq!(arrow_between(r, right), "➡");
        assert_eq!(arrow_between(right, r), "⬅");
        assert_eq!(arrow_between(r, below), "⬇");
        assert_eq!(arrow_between(below, r), "⬆");
    }
}
