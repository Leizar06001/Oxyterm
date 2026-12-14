//! Traceur du port série : les nombres de chaque ligne reçue deviennent des
//! courbes, comme le traceur de l'IDE Arduino.
//!
//! Formats reconnus, ligne par ligne : `12 3.5 -7` (espaces, tabulations,
//! virgules ou points-virgules), `temp:21.5,hum:40`, `temp=21.5 hum=40`,
//! `Température : 21.5 °C`. Un nombre sans nom prend celui de sa position
//! (« #1 », « #2 »…).

use std::collections::VecDeque;
use std::time::Instant;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};

/// Points gardés par courbe.
const MAX_POINTS: usize = 20_000;
/// Courbes au plus (au-delà, les nouveaux noms sont ignorés).
const MAX_SERIES: usize = 12;
/// Longueur maximale d'une ligne (au-delà : pas une ligne de mesures).
const MAX_LINE: usize = 4096;

const COLORS: [Color32; 8] = [
    Color32::from_rgb(86, 156, 214),
    Color32::from_rgb(230, 126, 34),
    Color32::from_rgb(106, 190, 48),
    Color32::from_rgb(214, 80, 90),
    Color32::from_rgb(170, 120, 220),
    Color32::from_rgb(40, 190, 190),
    Color32::from_rgb(220, 190, 40),
    Color32::from_rgb(200, 120, 160),
];

/// Durées affichables (secondes ; 0 : tout).
const WINDOWS: [(f64, &str); 5] = [(10.0, "10 s"), (30.0, "30 s"), (60.0, "1 min"), (300.0, "5 min"), (0.0, "Tout")];

pub struct Series {
    pub name: String,
    /// (secondes depuis la première mesure, valeur)
    pub points: VecDeque<(f64, f64)>,
    pub visible: bool,
}

pub struct Plotter {
    line: Vec<u8>,
    pub series: Vec<Series>,
    start: Option<Instant>,
    /// Figé : les mesures continuent d'arriver mais l'affichage ne bouge plus.
    paused_at: Option<f64>,
    window: f64,
}

impl Default for Plotter {
    fn default() -> Self {
        Self { line: Vec::new(), series: Vec::new(), start: None, paused_at: None, window: 30.0 }
    }
}

/// Nombre écrit à la française ou à l'anglaise (`21.5`, `-3`, `1e3`).
fn number(s: &str) -> Option<f64> {
    let s = s.trim_matches(|c: char| !(c.is_ascii_digit() || c == '-' || c == '+' || c == '.'));
    if s.is_empty() || !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Valeurs d'une ligne : (nom, valeur).
pub fn parse_line(line: &str) -> Vec<(String, f64)> {
    let line = line.replace('=', ":");
    let mut out = Vec::new();
    let mut pending: Option<String> = None;
    let mut index = 0;
    for token in line.split([',', ';', '\t', ' ']).filter(|t| !t.is_empty()) {
        if let Some((name, value)) = token.split_once(':') {
            let name = name.trim();
            match number(value) {
                Some(v) if !name.is_empty() => {
                    out.push((name.to_string(), v));
                    pending = None;
                }
                // « Température: » puis la valeur au mot suivant.
                _ if value.trim().is_empty() && !name.is_empty() => pending = Some(name.to_string()),
                _ => {}
            }
            continue;
        }
        match number(token) {
            Some(v) => {
                index += 1;
                let name = pending.take().unwrap_or_else(|| format!("#{index}"));
                out.push((name, v));
            }
            // Un mot seul peut nommer le nombre qui suit (« Température : 21 »).
            None if token != ":" && token.chars().any(char::is_alphabetic) && out.is_empty() => {
                pending = Some(match pending.take() {
                    Some(p) => format!("{p} {token}"),
                    None => token.to_string(),
                });
            }
            None => {}
        }
    }
    out
}

impl Plotter {
    /// Octets reçus : chaque ligne terminée ajoute ses valeurs.
    pub fn feed(&mut self, data: &[u8]) {
        for &b in data {
            if b == b'\n' || b == b'\r' {
                if !self.line.is_empty() {
                    let line = String::from_utf8_lossy(&self.line).into_owned();
                    self.line.clear();
                    self.add(&line);
                }
            } else if self.line.len() < MAX_LINE {
                self.line.push(b);
            }
        }
    }

    fn now(&mut self) -> f64 {
        self.start.get_or_insert_with(Instant::now).elapsed().as_secs_f64()
    }

    fn add(&mut self, line: &str) {
        let values = parse_line(line);
        if values.is_empty() {
            return;
        }
        let t = self.now();
        self.add_at(t, values);
    }

    fn add_at(&mut self, t: f64, values: Vec<(String, f64)>) {
        for (name, v) in values {
            let idx = match self.series.iter().position(|s| s.name == name) {
                Some(i) => i,
                None if self.series.len() < MAX_SERIES => {
                    self.series.push(Series { name, points: VecDeque::new(), visible: true });
                    self.series.len() - 1
                }
                None => continue,
            };
            let s = &mut self.series[idx];
            s.points.push_back((t, v));
            if s.points.len() > MAX_POINTS {
                s.points.pop_front();
            }
        }
    }

    pub fn clear(&mut self) {
        self.series.clear();
        self.start = None;
        self.paused_at = None;
    }

    /// Mesures en CSV (une colonne par courbe, une ligne par instant).
    pub fn csv(&self) -> String {
        let mut times: Vec<f64> = self.series.iter().flat_map(|s| s.points.iter().map(|p| p.0)).collect();
        times.sort_by(f64::total_cmp);
        times.dedup();
        let mut out = String::from("temps_s");
        for s in &self.series {
            out.push(';');
            out.push_str(&s.name.replace(';', ","));
        }
        out.push('\n');
        let mut idx = vec![0usize; self.series.len()];
        for t in times {
            out.push_str(&format!("{t:.3}"));
            for (i, s) in self.series.iter().enumerate() {
                out.push(';');
                if let Some(&(pt, v)) = s.points.get(idx[i])
                    && pt == t
                {
                    out.push_str(&v.to_string());
                    idx[i] += 1;
                }
            }
            out.push('\n');
        }
        out
    }

    /// Barre d'outils et graphique, dans toute la place de `ui`.
    pub fn show(&mut self, ui: &mut Ui) -> Option<(String, bool)> {
        let mut flash = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("📈 Traceur").strong());
            let paused = self.paused_at.is_some();
            if super::style::toggle(ui, paused, "⏸ Figer").on_hover_text("Fige l'affichage (les mesures continuent d'être enregistrées)").clicked() {
                let now = self.now();
                self.paused_at = if paused { None } else { Some(now) };
            }
            egui::ComboBox::from_id_salt(ui.id().with("plot-window"))
                .selected_text(WINDOWS.iter().find(|w| w.0 == self.window).map(|w| w.1).unwrap_or("30 s"))
                .width(70.0)
                .show_ui(ui, |ui| {
                    for (w, label) in WINDOWS {
                        ui.selectable_value(&mut self.window, w, label);
                    }
                })
                .response
                .on_hover_text("Durée affichée");
            if ui.button("📋 CSV").on_hover_text("Copie les mesures (CSV, séparateur « ; »)").clicked() {
                ui.ctx().copy_text(self.csv());
                flash = Some(("Mesures copiées (CSV)".into(), false));
            }
            if ui.button("🗑").on_hover_text("Efface les courbes").clicked() {
                self.clear();
            }
            for (i, s) in self.series.iter_mut().enumerate() {
                let color = COLORS[i % COLORS.len()];
                let last = s.points.back().map(|p| format_value(p.1)).unwrap_or_default();
                let text = RichText::new(format!("■ {} {last}", s.name)).color(if s.visible { color } else { Color32::GRAY });
                if ui.selectable_label(false, text).on_hover_text("Afficher / masquer cette courbe").clicked() {
                    s.visible = !s.visible;
                }
            }
        });
        let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        self.paint(ui, rect);
        flash
    }

    fn paint(&mut self, ui: &Ui, rect: Rect) {
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals();
        painter.rect_filled(rect, 4.0, visuals.extreme_bg_color);
        let font = FontId::monospace(11.0);
        let weak = visuals.weak_text_color();
        if self.series.is_empty() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "En attente de nombres : une ligne par mesure, par ex. « 21.5 40 » ou « temp:21.5,hum:40 »",
                FontId::proportional(13.0),
                weak,
            );
            return;
        }
        let end = match self.paused_at {
            Some(t) => t,
            None => self.start.map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0),
        };
        let first = self.series.iter().filter_map(|s| s.points.front().map(|p| p.0)).fold(f64::INFINITY, f64::min);
        let start = if self.window > 0.0 { end - self.window } else { first.min(end) };
        let span = (end - start).max(1e-3);

        // Valeurs extrêmes des points visibles.
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for s in self.series.iter().filter(|s| s.visible) {
            for &(t, v) in s.points.iter().filter(|p| p.0 >= start && p.0 <= end) {
                let _ = t;
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if !lo.is_finite() {
            (lo, hi) = (0.0, 1.0);
        }
        if (hi - lo).abs() < 1e-9 {
            (lo, hi) = (lo - 1.0, hi + 1.0);
        }
        let margin = (hi - lo) * 0.08;
        let (lo, hi) = (lo - margin, hi + margin);

        let plot = Rect::from_min_max(rect.min + vec2(64.0, 8.0), rect.max - vec2(8.0, 22.0));
        let to_screen = |t: f64, v: f64| -> Pos2 {
            pos2(
                plot.left() + ((t - start) / span) as f32 * plot.width(),
                plot.bottom() - ((v - lo) / (hi - lo)) as f32 * plot.height(),
            )
        };
        // Quadrillage et graduations.
        let grid = Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color.gamma_multiply(0.6));
        for i in 0..=4 {
            let v = lo + (hi - lo) * i as f64 / 4.0;
            let y = to_screen(start, v).y;
            painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], grid);
            painter.text(pos2(plot.left() - 6.0, y), Align2::RIGHT_CENTER, format_value(v), font.clone(), weak);
        }
        for i in 0..=4 {
            let t = start + span * i as f64 / 4.0;
            let x = to_screen(t, lo).x;
            painter.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], grid);
            let label = if self.window > 0.0 { format!("{:+.0} s", t - end) } else { format!("{t:.0} s") };
            painter.text(pos2(x, plot.bottom() + 4.0), Align2::CENTER_TOP, label, font.clone(), weak);
        }
        // Courbes.
        let clip = painter.with_clip_rect(plot.expand(1.0));
        for (i, s) in self.series.iter().enumerate().filter(|(_, s)| s.visible) {
            let color = COLORS[i % COLORS.len()];
            // Un point juste avant la fenêtre, pour que la courbe parte du bord.
            let from = s.points.partition_point(|p| p.0 < start).saturating_sub(1);
            let pts: Vec<Pos2> =
                s.points.range(from..).take_while(|p| p.0 <= end).map(|&(t, v)| to_screen(t, v)).collect();
            if pts.len() == 1 {
                clip.circle_filled(pts[0], 2.5, color);
            } else if pts.len() > 1 {
                clip.add(egui::Shape::line(pts, Stroke::new(1.5, color)));
            }
        }
        if self.paused_at.is_some() {
            painter.text(plot.right_top() + vec2(-4.0, 4.0), Align2::RIGHT_TOP, "⏸ figé", FontId::proportional(12.0), weak);
        }
    }
}

/// Valeur lisible : peu de décimales, notation scientifique pour l'extrême.
fn format_value(v: f64) -> String {
    let a = v.abs();
    if a != 0.0 && !(1e-3..1e7).contains(&a) {
        format!("{v:.2e}")
    } else if a >= 100.0 || v.fract() == 0.0 {
        format!("{v:.0}")
    } else if a >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.3}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(line: &str) -> Vec<(String, f64)> {
        parse_line(line)
    }

    #[test]
    fn line_formats() {
        let v = |pairs: &[(&str, f64)]| pairs.iter().map(|(n, x)| (n.to_string(), *x)).collect::<Vec<_>>();
        assert_eq!(names("12 3.5 -7"), v(&[("#1", 12.0), ("#2", 3.5), ("#3", -7.0)]));
        assert_eq!(names("1,2;3\t4"), v(&[("#1", 1.0), ("#2", 2.0), ("#3", 3.0), ("#4", 4.0)]));
        assert_eq!(names("temp:21.5,hum:40"), v(&[("temp", 21.5), ("hum", 40.0)]));
        assert_eq!(names("temp=21.5 hum=40"), v(&[("temp", 21.5), ("hum", 40.0)]));
        assert_eq!(names("Temperature: 21.5 C"), v(&[("Temperature", 21.5)]));
        assert_eq!(names("Température : 21.5 °C"), v(&[("Température", 21.5)]));
        assert!(names("boot: ok, wifi connecté").is_empty());
        assert!(names("").is_empty());
        assert_eq!(names("x:1e3"), v(&[("x", 1000.0)]));
        assert!(names("nan inf").is_empty());
    }

    #[test]
    fn feed_splits_lines_and_bounds_memory() {
        let mut p = Plotter::default();
        p.feed(b"a:1,b:2\r\na:");
        assert_eq!(p.series.len(), 2);
        p.feed(b"3\n");
        assert_eq!(p.series[0].points.len(), 2);
        assert_eq!(p.series[0].points[1].1, 3.0);
        for i in 0..(MAX_POINTS + 10) {
            p.add_at(i as f64, vec![("a".into(), i as f64)]);
        }
        assert_eq!(p.series[0].points.len(), MAX_POINTS);
        for i in 0..20 {
            p.add_at(0.0, vec![(format!("s{i}"), 1.0)]);
        }
        assert_eq!(p.series.len(), MAX_SERIES);
    }

    /// Affichage sans écran : courbes, figé, fenêtre « tout ».
    #[test]
    fn draws_without_panicking() {
        let mut p = Plotter::default();
        for i in 0..500 {
            let t = i as f64 * 0.05;
            p.add_at(t, vec![("temp".into(), 20.0 + t.sin()), ("hum".into(), 40.0 + (t * 0.3).cos() * 5.0)]);
        }
        p.add_at(25.0, vec![("seul".into(), 1.0)]);
        let ctx = egui::Context::default();
        for (window, paused) in [(30.0, false), (0.0, true), (10.0, false)] {
            p.window = window;
            p.paused_at = paused.then_some(10.0);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 400.0))),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                p.show(ui);
            });
        }
        // Rien reçu : message d'attente.
        let mut empty = Plotter::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            empty.show(ui);
        });
    }

    #[test]
    fn csv_export() {
        let mut p = Plotter::default();
        p.add_at(0.0, vec![("a".into(), 1.0), ("b".into(), 2.0)]);
        p.add_at(0.5, vec![("a".into(), 1.5)]);
        assert_eq!(p.csv(), "temps_s;a;b\n0.000;1;2\n0.500;1.5;\n");
    }
}
