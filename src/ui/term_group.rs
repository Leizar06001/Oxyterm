//! Onglet de terminaux : un terminal, ou jusqu'à quatre côte à côte
//! (« ⊞ Scinder »), sur la même machine et avec les mêmes identifiants.
//!
//! Disposition : deux colonnes ; avec trois terminaux, la colonne de droite
//! en a deux l'un au-dessus de l'autre ; avec quatre, chaque colonne en a
//! deux. Les poignées se glissent (double-clic : parts égales).

use eframe::egui::{self, Stroke, Ui};

use crate::config::{ServerProfile, TermPosition};

use super::split::{self, Axis};
use super::term_tab::{EmbedAction, EmbedOpts, TermTab};

/// Terminaux au plus dans un onglet.
pub const MAX_TERMS: usize = 4;

pub struct TermGroup {
    pub terms: Vec<TermTab>,
    /// Terminal actif (clavier, titre de l'onglet).
    pub focused: usize,
    /// Part de la colonne de gauche, puis part du haut dans chaque colonne.
    cols: f32,
    rows: [f32; 2],
}

/// Ce que l'application doit faire après l'affichage.
#[derive(Default)]
pub struct GroupOutput {
    pub flash: Option<(String, bool)>,
    pub open_files: Option<ServerProfile>,
    pub manage_snippets: bool,
    /// Saisie à recopier dans les terminaux en envoi simultané : (source, octets).
    pub broadcast: Vec<(u64, Vec<u8>)>,
}

/// Indices des terminaux de chaque colonne, selon leur nombre.
fn columns(n: usize) -> (Vec<usize>, Vec<usize>) {
    match n {
        0 | 1 => (vec![0], vec![]),
        2 => (vec![0], vec![1]),
        3 => (vec![0], vec![1, 2]),
        _ => (vec![0, 2], vec![1, 3]),
    }
}

impl TermGroup {
    pub fn new(t: TermTab) -> Self {
        Self { terms: vec![t], focused: 0, cols: 0.5, rows: [0.5, 0.5] }
    }

    pub fn current(&self) -> &TermTab {
        &self.terms[self.focused.min(self.terms.len() - 1)]
    }

    pub fn current_mut(&mut self) -> &mut TermTab {
        let i = self.focused.min(self.terms.len() - 1);
        &mut self.terms[i]
    }

    pub fn title(&self) -> String {
        let mut t = self.current().title();
        if self.terms.len() > 1 {
            t.push_str(&format!(" ⊞{}", self.terms.len()));
        }
        // Une question attend dans l'un des terminaux (mot de passe…).
        if self.terms.iter().any(|t| !t.prompts.is_empty()) {
            t.push_str(" ❗");
        }
        t
    }

    pub fn tooltip(&self) -> String {
        self.terms.iter().map(|t| t.tooltip()).collect::<Vec<_>>().join("\n")
    }

    pub fn poll(&mut self) -> Vec<(String, bool)> {
        self.terms.iter_mut().flat_map(|t| t.poll()).collect()
    }

    pub fn focus(&mut self) {
        self.current_mut().focus();
    }

    /// Ajoute un terminal à côté de `from` (même machine, mêmes identifiants).
    pub fn split(&mut self, from: usize, id: u64) -> bool {
        if self.terms.len() >= MAX_TERMS || from >= self.terms.len() {
            return false;
        }
        let t = self.terms[from].sibling(id);
        self.terms.push(t);
        self.focused = self.terms.len() - 1;
        // Nouvelle disposition : parts égales.
        self.cols = 0.5;
        self.rows = [0.5, 0.5];
        self.focus();
        true
    }

    /// Ferme un terminal (jamais le dernier : l'onglet se ferme par sa croix).
    pub fn close(&mut self, i: usize) {
        if self.terms.len() > 1 && i < self.terms.len() {
            self.terms.remove(i);
            if self.focused >= i && self.focused > 0 {
                self.focused -= 1;
            }
            self.focused = self.focused.min(self.terms.len() - 1);
            self.focus();
        }
    }

    pub fn show(&mut self, ui: &mut Ui, next_id: &mut u64) -> GroupOutput {
        let mut out = GroupOutput::default();
        let mut close = None;
        let mut split_from = None;
        let n = self.terms.len();
        if n == 1 {
            let o = self.terms[0].show(ui, None);
            if o.split {
                split_from = Some(0);
            }
            self.collect(0, o, &mut out, &mut close);
        } else {
            let id = ui.id().with(("term-group", self.terms[0].id));
            let (left, right) = columns(n);
            let [mut lu, mut ru] = split::split(ui, id.with("cols"), Axis::Horizontal, &mut self.cols, [220.0, 220.0]);
            for (c, (col_ui, idx)) in [(&mut lu, &left), (&mut ru, &right)].into_iter().enumerate() {
                match idx.as_slice() {
                    [one] => self.pane(col_ui, *one, &mut out, &mut close, &mut split_from),
                    [top, bottom] => {
                        let [mut tu, mut bu] =
                            split::split(col_ui, id.with(("rows", c)), Axis::Vertical, &mut self.rows[c], [90.0, 90.0]);
                        self.pane(&mut tu, *top, &mut out, &mut close, &mut split_from);
                        self.pane(&mut bu, *bottom, &mut out, &mut close, &mut split_from);
                    }
                    _ => {}
                }
            }
        }
        if let Some(i) = split_from {
            let id = *next_id;
            if self.split(i, id) {
                *next_id += 1;
            } else {
                out.flash = Some((format!("{MAX_TERMS} terminaux au plus par onglet"), true));
            }
        }
        if let Some(i) = close {
            self.close(i);
        }
        out
    }

    /// Un terminal de la grille, avec un cadre s'il est actif.
    fn pane(
        &mut self,
        ui: &mut Ui,
        i: usize,
        out: &mut GroupOutput,
        close: &mut Option<usize>,
        split_from: &mut Option<usize>,
    ) {
        let rect = ui.max_rect();
        let clicked_here =
            ui.input(|inp| inp.pointer.any_pressed() && inp.pointer.interact_pos().is_some_and(|p| rect.contains(p)));
        if clicked_here {
            self.focused = i;
        }
        let opts = EmbedOpts {
            targets: &[],
            current: None,
            cd_dir: None,
            position: TermPosition::Right,
            split: Some(self.terms.len() < MAX_TERMS),
            handle: None,
        };
        let o = self.terms[i].show(ui, Some(opts));
        if o.split {
            *split_from = Some(i);
        }
        self.collect(i, o, out, close);
        if i == self.focused {
            let color = ui.visuals().selection.bg_fill;
            ui.painter().with_clip_rect(rect).rect_stroke(
                rect.shrink(1.0),
                3.0,
                Stroke::new(1.5, color),
                egui::StrokeKind::Inside,
            );
        }
    }

    fn collect(&mut self, i: usize, o: super::term_tab::TermOutput, out: &mut GroupOutput, close: &mut Option<usize>) {
        if o.flash.is_some() {
            out.flash = o.flash;
        }
        if o.open_files.is_some() {
            out.open_files = o.open_files;
        }
        out.manage_snippets |= o.manage_snippets;
        if !o.broadcast.is_empty() {
            out.broadcast.push((self.terms[i].id, o.broadcast));
        }
        for a in o.embed {
            if let EmbedAction::Close = a {
                *close = Some(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn split_close_and_broadcast() {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use eframe::egui::{Event, Pos2, RawInput, Rect, vec2};

        use crate::config::Settings;
        use crate::shell::LocalShell;
        use crate::ui::term_tab::TermTarget;

        // /bin/sh, jamais le shell de l'utilisateur.
        let sh = LocalShell {
            program: "/bin/sh".into(),
            args: vec!["-i".into()],
            env: vec![("PS1".into(), "$ ".into()), ("HISTFILE".into(), "/dev/null".into()), ("ENV".into(), String::new())],
        };
        let mut g = TermGroup::new(TermTab::new(1, TermTarget::Program(sh), &Settings::default(), Arc::new(|| {})));
        let ctx = egui::Context::default();
        let mut next_id = 10;
        let mut frame = |g: &mut TermGroup, events: Vec<Event>| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))), events, ..Default::default() };
            let mut out = GroupOutput::default();
            let _ = ctx.run_ui(input, |ui| out = g.show(ui, &mut next_id));
            g.poll();
            out
        };
        frame(&mut g, vec![]);
        for id in 2..=4 {
            assert!(g.split(g.focused, id));
        }
        assert!(!g.split(0, 5), "quatre au plus");
        assert_eq!(g.terms.len(), MAX_TERMS);
        assert_eq!(g.focused, 3, "le nouveau terminal est actif");
        // Chacun a son shell.
        let t0 = Instant::now();
        while !g.terms.iter().all(|t| t.term.all_text().contains('$')) {
            assert!(t0.elapsed() < Duration::from_secs(10), "invites attendues");
            std::thread::sleep(Duration::from_millis(10));
            frame(&mut g, vec![]);
        }
        assert!(g.title().ends_with(" ⊞4"));
        // Envoi simultané : la saisie du terminal actif est signalée pour les autres.
        g.terms[3].broadcast = true;
        let out = frame(&mut g, vec![Event::Text("x".into())]);
        assert_eq!(out.broadcast, vec![(g.terms[3].id, b"x".to_vec())]);
        // Fermeture : le focus reste valide ; jamais le dernier.
        g.close(3);
        g.close(0);
        assert_eq!(g.terms.len(), 2);
        assert!(g.focused < 2);
        g.close(0);
        g.close(0);
        assert_eq!(g.terms.len(), 1);
    }

    #[test]
    fn layout_columns() {
        assert_eq!(columns(1), (vec![0], vec![]));
        assert_eq!(columns(2), (vec![0], vec![1]));
        assert_eq!(columns(3), (vec![0], vec![1, 2]));
        assert_eq!(columns(4), (vec![0, 2], vec![1, 3]));
    }
}
