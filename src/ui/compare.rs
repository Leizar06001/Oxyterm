//! Fenêtre « Comparer les dossiers » d'un onglet de fichiers : différences
//! entre les dossiers des deux volets, à copier d'un côté vers l'autre par la
//! file de transferts habituelle (rien n'est supprimé).

use std::collections::BTreeMap;
use std::path::PathBuf;

use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};
use egui_extras::{Column, TableBuilder};

use crate::compare::{CompareEvent, CompareJob, Diff, Item, Status};
use crate::fsentry::{format_size, format_time};
use crate::rpath;

use super::pane::Side;
use super::tab::SessionTab;

struct Row {
    diff: Diff,
    /// Sens de copie choisi : vers la droite (`Some(true)`), la gauche, ou rien.
    to_right: Option<bool>,
    /// Copie déjà demandée.
    queued: bool,
}

impl Row {
    fn new(diff: Diff) -> Self {
        Self { to_right: diff.status.suggested_to_right(), diff, queued: false }
    }

    /// Sens possibles : depuis le côté où le fichier existe ; aucun pour un
    /// fichier d'un côté et un dossier de l'autre.
    fn choices(&self) -> Vec<Option<bool>> {
        let mut v = vec![None];
        if self.diff.status != Status::TypeMismatch {
            if self.diff.left.is_some() {
                v.push(Some(true));
            }
            if self.diff.right.is_some() {
                v.push(Some(false));
            }
        }
        v
    }
}

pub struct CompareView {
    /// Dossiers comparés et nom de leur machine, à gauche et à droite.
    roots: [PathBuf; 2],
    labels: [String; 2],
    /// Extrémités (volets) comparées : si elles changent, la copie est refusée.
    ends: [u64; 2],
    job: Option<CompareJob>,
    seen: usize,
    result: Option<Result<Vec<Row>, String>>,
    show_same: bool,
}

/// Ce que la fenêtre demande.
pub enum CompareAction {
    Close,
    Rerun,
    /// Copier ces chemins relatifs : vers la droite, vers la gauche.
    Sync { to_right: Vec<PathBuf>, to_left: Vec<PathBuf> },
}

impl CompareView {
    pub fn start(tab: &SessionTab, notify: crate::session::Notify) -> Result<Self, String> {
        let [l, r] = [Side::Left, Side::Right].map(|s| tab.pane(s));
        if !l.is_ready() || !r.is_ready() {
            return Err("Les deux volets doivent être connectés.".into());
        }
        let roots = [l.view.path.clone(), r.view.path.clone()];
        if roots.iter().any(|p| p.as_os_str().is_empty()) {
            return Err("Ouvrez d'abord un dossier dans chaque volet.".into());
        }
        if l.end.same_place(&r.end) && roots[0] == roots[1] {
            return Err("Les deux volets affichent le même dossier.".into());
        }
        let job = CompareJob::spawn((l.end.clone(), roots[0].clone()), (r.end.clone(), roots[1].clone()), notify);
        Ok(Self {
            labels: [l.end.label.clone(), r.end.label.clone()],
            ends: [l.end.id, r.end.id],
            roots,
            job: Some(job),
            seen: 0,
            result: None,
            show_same: false,
        })
    }

    pub fn roots(&self) -> &[PathBuf; 2] {
        &self.roots
    }

    /// Les volets sont-ils toujours ceux qui ont été comparés (même machine,
    /// même côté) ?
    pub fn still_matches(&self, tab: &SessionTab) -> bool {
        [Side::Left, Side::Right].map(|s| tab.pane(s).end.id) == self.ends
    }

    pub fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let events: Vec<CompareEvent> = job.events.try_iter().collect();
        for ev in events {
            match ev {
                CompareEvent::Progress(n) => self.seen = n,
                CompareEvent::Done(r) => {
                    self.result = Some(r.map(|diffs| diffs.into_iter().map(Row::new).collect()));
                    self.job = None;
                }
            }
        }
    }

    /// Marque comme copiés (après mise en file).
    pub fn mark_queued(&mut self, rels: &[PathBuf]) {
        if let Some(Ok(rows)) = &mut self.result {
            for r in rows.iter_mut().filter(|r| rels.contains(&r.diff.rel)) {
                r.queued = true;
                r.to_right = None;
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, id: egui::Id) -> Option<CompareAction> {
        self.poll();
        let mut action = None;
        let mut open = true;
        egui::Window::new("Comparer les dossiers")
            .id(id)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([820.0, 480.0])
            .show(ctx, |ui| action = self.contents(ui));
        if !open {
            action = Some(CompareAction::Close);
        }
        action
    }

    fn contents(&mut self, ui: &mut Ui) -> Option<CompareAction> {
        let mut action = None;
        for (i, side) in ["Gauche", "Droite"].into_iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{side} :")).strong());
                ui.label(&self.labels[i]);
                ui.monospace(self.roots[i].display().to_string());
            });
        }
        ui.separator();
        let rows = match &mut self.result {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Comparaison… {} élément(s) examiné(s)", self.seen));
                    if ui.button("Annuler").clicked() {
                        action = Some(CompareAction::Close);
                    }
                });
                return action;
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                if ui.button("🔄 Recommencer").clicked() {
                    action = Some(CompareAction::Rerun);
                }
                return action;
            }
            Some(Ok(rows)) => rows,
        };

        // Résumé et filtres.
        let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
        for r in rows.iter().filter(|r| r.diff.status != Status::Same) {
            *counts.entry(r.diff.status.label()).or_default() += 1;
        }
        let same = rows.iter().filter(|r| r.diff.status == Status::Same).count();
        ui.horizontal(|ui| {
            if counts.is_empty() {
                ui.colored_label(Color32::from_rgb(90, 180, 90), "Aucune différence");
            } else {
                let parts: Vec<String> = counts.iter().map(|(k, n)| format!("{n} {k}")).collect();
                ui.label(parts.join(" · "));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("🔄 Recomparer").clicked() {
                    action = Some(CompareAction::Rerun);
                }
                ui.checkbox(&mut self.show_same, format!("Afficher les identiques ({same})"));
            });
        });
        let show_same = self.show_same;
        let visible: Vec<usize> =
            (0..rows.len()).filter(|&i| show_same || rows[i].diff.status != Status::Same).collect();

        // Actions.
        let planned = |rows: &[Row], right: bool| -> Vec<PathBuf> {
            rows.iter().filter(|r| !r.queued && r.to_right == Some(right)).map(|r| r.diff.rel.clone()).collect()
        };
        let (n_right, n_left) = (planned(rows, true).len(), planned(rows, false).len());
        ui.horizontal(|ui| {
            if ui
                .button("Suggestion")
                .on_hover_text("Absent ou plus ancien d'un côté : copié depuis l'autre ; le reste n'est pas touché")
                .clicked()
            {
                for r in rows.iter_mut().filter(|r| !r.queued) {
                    r.to_right = r.diff.status.suggested_to_right();
                }
            }
            if ui.button("Rien").clicked() {
                rows.iter_mut().for_each(|r| r.to_right = None);
            }
            ui.weak("Cliquez sur la flèche d'une ligne pour changer son sens (➡, ⬅ ou rien).");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let tip = "Copie par la file de transferts (la règle « si le fichier existe » s'applique). Rien n'est supprimé.";
                if ui
                    .add_enabled(n_right + n_left > 0, egui::Button::new(format!("Synchroniser : {n_right} ➡ · ⬅ {n_left}")))
                    .on_hover_text(tip)
                    .clicked()
                {
                    action = Some(CompareAction::Sync { to_right: planned(rows, true), to_left: planned(rows, false) });
                }
            });
        });
        ui.separator();

        let row_h = ui.spacing().interact_size.y;
        let describe = |item: Option<Item>| match item {
            None => "—".to_string(),
            Some(i) if i.is_dir => format!("dossier · {}", format_time(i.mtime)),
            Some(i) => format!("{} · {}", format_size(i.size), format_time(i.mtime)),
        };
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(30.0))
            .column(Column::initial(160.0).at_least(90.0))
            .column(Column::remainder().at_least(160.0).clip(true))
            .column(Column::initial(170.0).at_least(80.0).clip(true))
            .column(Column::initial(170.0).at_least(80.0).clip(true))
            .header(row_h, |mut h| {
                for t in ["Sens", "État", "Chemin", "Gauche", "Droite"] {
                    h.col(|ui| {
                        ui.strong(t);
                    });
                }
            })
            .body(|body| {
                body.rows(row_h, visible.len(), |mut row| {
                    let r = &mut rows[visible[row.index()]];
                    let st = r.diff.status;
                    row.col(|ui| {
                        let label = match r.to_right {
                            Some(true) => "➡",
                            Some(false) => "⬅",
                            None => "·",
                        };
                        let choices = r.choices();
                        let resp = ui
                            .add_enabled(!r.queued && choices.len() > 1, egui::Button::new(label).small())
                            .on_hover_text("Sens de la copie : vers la droite, vers la gauche, ou rien");
                        if resp.clicked() {
                            let i = choices.iter().position(|c| *c == r.to_right).unwrap_or(0);
                            r.to_right = choices[(i + 1) % choices.len()];
                        }
                    });
                    row.col(|ui| {
                        let (icon, color) = match st {
                            Status::OnlyLeft | Status::LeftNewer => ("➡", Color32::from_rgb(86, 156, 214)),
                            Status::OnlyRight | Status::RightNewer => ("⬅", Color32::from_rgb(230, 126, 34)),
                            Status::Differs | Status::TypeMismatch => ("⚠", ui.visuals().warn_fg_color),
                            Status::Same => ("=", ui.visuals().weak_text_color()),
                        };
                        let text = if r.queued { format!("{icon} copie demandée") } else { format!("{icon} {}", st.label()) };
                        ui.colored_label(color, text);
                    });
                    row.col(|ui| {
                        let dir = r.diff.left.or(r.diff.right).is_some_and(|i| i.is_dir);
                        let icon = if dir { "📁" } else { "📄" };
                        ui.add(egui::Label::new(format!("{icon} {}", r.diff.rel.display())).truncate());
                    });
                    row.col(|ui| {
                        ui.label(describe(r.diff.left));
                    });
                    row.col(|ui| {
                        ui.label(describe(r.diff.right));
                    });
                });
            });
        action
    }
}

/// Met en file la copie de `rels` (relatifs aux dossiers comparés) depuis
/// `from`, regroupés par dossier de destination. Renvoie le nombre mis en
/// file, ou l'erreur.
pub fn enqueue(tab: &mut SessionTab, roots: &[PathBuf; 2], from: Side, rels: &[PathBuf]) -> Result<usize, String> {
    let (src_root, dst_root) = (&roots[from.idx()], &roots[from.other().idx()]);
    let remote = |side: Side| !tab.pane(side).is_local();
    let (src_remote, dst_remote) = (remote(from), remote(from.other()));
    let mut groups: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for rel in rels {
        let parent = rel.parent().map(PathBuf::from).unwrap_or_default();
        groups
            .entry(rpath::join_on(dst_remote, dst_root, &parent))
            .or_default()
            .push(rpath::join_on(src_remote, src_root, rel));
    }
    let mut n = 0;
    for (dst, sources) in groups {
        let count = sources.len();
        if let Some(e) = tab.transfer(from, sources, Some(dst)) {
            return Err(e);
        }
        n += count;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, RawInput, Rect, vec2};

    fn view(diffs: Vec<Diff>) -> CompareView {
        CompareView {
            roots: [PathBuf::from("/home/moi/projet"), PathBuf::from("/var/www/projet")],
            labels: ["Local".into(), "web-prod".into()],
            ends: [0, 0],
            job: None,
            seen: 0,
            result: Some(Ok(diffs.into_iter().map(Row::new).collect())),
            show_same: false,
        }
    }

    fn file(size: u64, mtime: i64) -> Option<Item> {
        Some(Item { is_dir: false, size, mtime: Some(mtime) })
    }

    /// Affichage sans écran (filtre des identiques, lignes déjà copiées) et
    /// sélection proposée par défaut.
    #[test]
    fn window_draws_and_suggests_copies() {
        let diffs = vec![
            Diff { rel: "a.txt".into(), left: file(3, 20), right: file(2, 10), status: Status::LeftNewer },
            Diff { rel: "b.txt".into(), left: None, right: file(1, 10), status: Status::OnlyRight },
            Diff { rel: "sous/c.txt".into(), left: file(1, 10), right: None, status: Status::OnlyLeft },
            Diff { rel: "d.txt".into(), left: file(1, 10), right: file(1, 10), status: Status::Same },
            Diff { rel: "e".into(), left: file(1, 10), right: Some(Item { is_dir: true, size: 0, mtime: None }), status: Status::TypeMismatch },
        ];
        let mut v = view(diffs);
        let ctx = egui::Context::default();
        let id = egui::Id::new("test-compare");
        let frame = |v: &mut CompareView| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
            let mut action = None;
            let _ = ctx.run_ui(input, |ui| action = v.show(ui.ctx(), id));
            action
        };
        assert!(frame(&mut v).is_none());
        v.show_same = true;
        assert!(frame(&mut v).is_none());
        let planned = |v: &CompareView, right: bool| -> Vec<PathBuf> {
            match &v.result {
                Some(Ok(rows)) => {
                    rows.iter().filter(|r| !r.queued && r.to_right == Some(right)).map(|r| r.diff.rel.clone()).collect()
                }
                _ => unreachable!(),
            }
        };
        // Proposé : le plus récent et l'absent vers l'autre côté ; jamais le
        // conflit fichier / dossier ; chaque ligne dans un seul sens.
        assert_eq!(planned(&v, true), [PathBuf::from("a.txt"), PathBuf::from("sous/c.txt")]);
        assert_eq!(planned(&v, false), [PathBuf::from("b.txt")]);
        let rows = match &v.result {
            Some(Ok(rows)) => rows,
            _ => unreachable!(),
        };
        assert_eq!(rows[1].choices(), [None, Some(false)], "absent à gauche : seulement vers la gauche");
        assert_eq!(rows[4].choices(), [None], "fichier / dossier : rien");
        v.mark_queued(&[PathBuf::from("a.txt")]);
        assert_eq!(planned(&v, true), [PathBuf::from("sous/c.txt")]);
        assert!(frame(&mut v).is_none());
    }
}
