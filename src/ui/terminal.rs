//! Terminal VT100/xterm affiché dans egui. L'émulation (séquences
//! d'échappement, grille, historique, sélection) est celle
//! d'`alacritty_terminal` ; ce module dessine la grille et traduit le clavier
//! en octets à envoyer.

use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side as CellSide};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Processor, Rgb};
use eframe::egui::{
    self, Color32, CursorIcon, Event, EventFilter, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, Ui, Vec2,
    text::{LayoutJob, TextFormat},
};

const DEFAULT_FG: Color32 = Color32::from_rgb(0xd4, 0xd4, 0xd4);
const DEFAULT_BG: Color32 = Color32::from_rgb(0x1a, 0x1b, 0x1e);
const CURSOR: Color32 = Color32::from_rgb(0xc8, 0xc8, 0xc8);
const PAD: f32 = 4.0;

/// Les 16 couleurs de base (normales puis vives).
const BASE16: [Color32; 16] = [
    Color32::from_rgb(0x00, 0x00, 0x00),
    Color32::from_rgb(0xcd, 0x31, 0x31),
    Color32::from_rgb(0x0d, 0xbc, 0x79),
    Color32::from_rgb(0xe5, 0xe5, 0x10),
    Color32::from_rgb(0x24, 0x72, 0xc8),
    Color32::from_rgb(0xbc, 0x3f, 0xbc),
    Color32::from_rgb(0x11, 0xa8, 0xcd),
    Color32::from_rgb(0xe5, 0xe5, 0xe5),
    Color32::from_rgb(0x66, 0x66, 0x66),
    Color32::from_rgb(0xf1, 0x4c, 0x4c),
    Color32::from_rgb(0x23, 0xd1, 0x8b),
    Color32::from_rgb(0xf5, 0xf5, 0x43),
    Color32::from_rgb(0x3b, 0x8e, 0xea),
    Color32::from_rgb(0xd6, 0x70, 0xd6),
    Color32::from_rgb(0x29, 0xb8, 0xdb),
    Color32::from_rgb(0xff, 0xff, 0xff),
];

/// Ce que le terminal signale en traitant les données reçues.
#[derive(Default)]
struct Signals {
    /// Réponses à renvoyer à l'appareil (position du curseur…).
    replies: Vec<u8>,
    /// Titre de fenêtre demandé par le programme (séquence OSC 0/2).
    title: Option<String>,
}

#[derive(Clone, Default)]
struct Replies(Arc<Mutex<Signals>>);

impl Replies {
    fn lock(&self) -> std::sync::MutexGuard<'_, Signals> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl EventListener for Replies {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::PtyWrite(s) => self.lock().replies.extend_from_slice(s.as_bytes()),
            TermEvent::Title(t) => self.lock().title = Some(t.chars().filter(|c| !c.is_control()).take(120).collect()),
            TermEvent::ResetTitle => self.lock().title = None,
            _ => {}
        }
    }
}

/// Comportement du clavier.
#[derive(Clone, Copy)]
pub struct KeyOpts<'a> {
    /// Octets envoyés par la touche Entrée.
    pub enter: &'a [u8],
    /// Ctrl+V colle (sinon il envoie ^V, comme dans un terminal Linux ;
    /// Ctrl+Maj+V et Maj+Inser collent toujours).
    pub ctrl_v_pastes: bool,
}

pub struct Terminal {
    term: Term<Replies>,
    parser: Processor,
    replies: Replies,
    cols: usize,
    rows: usize,
    font_size: f32,
    /// Défilement à la molette pas encore appliqué (fraction de ligne).
    scroll_acc: f32,
    /// Prendre le focus au prochain affichage.
    focus_next: bool,
    /// Collage demandé (menu, Maj+Inser) : le contenu arrive plus tard.
    paste_requested: bool,
}

impl Terminal {
    pub fn new() -> Self {
        let replies = Replies::default();
        let (cols, rows) = (80, 24);
        let config = TermConfig { scrolling_history: 10_000, ..TermConfig::default() };
        Self {
            term: Term::new(config, &TermSize::new(cols, rows), replies.clone()),
            parser: Processor::new(),
            replies,
            cols,
            rows,
            font_size: 13.0,
            scroll_acc: 0.0,
            focus_next: false,
            paste_requested: false,
        }
    }

    /// Octets reçus de l'appareil.
    pub fn feed(&mut self, data: &[u8]) {
        self.parser.advance(&mut self.term, data);
    }

    /// Réponses produites par le terminal, à envoyer à l'appareil.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies.lock().replies)
    }

    /// Titre choisi par le programme en cours, s'il y en a un.
    pub fn title(&self) -> Option<String> {
        self.replies.lock().title.clone().filter(|t| !t.trim().is_empty())
    }

    /// Un programme plein écran (`vim`, `less`…) est-il affiché ?
    pub fn alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Donne le focus clavier au terminal au prochain affichage.
    pub fn grab_focus(&mut self) {
        self.focus_next = true;
    }

    /// Efface l'écran et l'historique.
    pub fn clear(&mut self) {
        self.term.selection = None;
        self.feed(b"\x1b[H\x1b[2J\x1b[3J");
    }

    /// Texte de l'écran visible.
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.term.bounds_to_string(Point::new(alacritty_terminal::index::Line(0), Column(0)), end)
    }

    /// Texte de l'historique et de l'écran.
    pub fn all_text(&self) -> String {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.term.bounds_to_string(start, end)
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    pub fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    pub fn zoom(&mut self, delta: f32) {
        self.font_size = (self.font_size + delta).clamp(8.0, 32.0);
    }

    /// Dessine le terminal sur tout l'espace disponible et traite clavier et
    /// souris. Renvoie les octets tapés ; les réponses du terminal se lisent
    /// avec [`Terminal::take_replies`].
    pub fn show(&mut self, ui: &mut Ui, keys: KeyOpts) -> Vec<u8> {
        let font = FontId::monospace(self.font_size);
        let (cw, rh) = ui.ctx().fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let id = resp.id;
        if resp.clicked() || resp.drag_started() || std::mem::take(&mut self.focus_next) {
            resp.request_focus();
        }
        // Un clic ailleurs rend le clavier au reste de la fenêtre (sinon une
        // touche destinée à la liste des fichiers partirait vers le shell).
        let clicked_outside =
            ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p)));
        if clicked_outside && resp.has_focus() {
            resp.surrender_focus();
        }
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
            )
        });
        let focused = resp.has_focus();
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }

        // Taille de la grille d'après la place disponible.
        let cols = (((rect.width() - 2.0 * PAD) / cw).floor() as usize).max(20);
        let rows = (((rect.height() - 2.0 * PAD) / rh).floor() as usize).max(4);
        if (cols, rows) != (self.cols, self.rows) {
            self.cols = cols;
            self.rows = rows;
            self.term.resize(TermSize::new(cols, rows));
        }
        let origin = rect.min + Vec2::splat(PAD);

        let mut out = self.mouse(ui, &resp, origin, cw, rh);
        if focused || self.paste_requested {
            out.extend(self.keyboard(ui, keys, focused));
        }
        self.context_menu(&resp);
        if !out.is_empty() {
            self.term.selection = None;
            self.term.scroll_display(Scroll::Bottom);
        }
        self.paint(ui, rect, origin, &font, cw, rh, focused);
        out
    }

    fn cell_at(&self, pos: Pos2, origin: Pos2, cw: f32, rh: f32) -> (Point, CellSide) {
        let x = ((pos.x - origin.x) / cw).max(0.0);
        let y = ((pos.y - origin.y) / rh).max(0.0);
        let col = (x as usize).min(self.cols - 1);
        let line = (y as usize).min(self.rows - 1);
        let side = if x.fract() < 0.5 { CellSide::Left } else { CellSide::Right };
        let offset = self.term.grid().display_offset();
        (alacritty_terminal::term::viewport_to_point(offset, Point::new(line, Column(col))), side)
    }

    /// Souris : molette et sélection. Renvoie les octets à envoyer (molette
    /// dans un programme plein écran comme `less` : flèches).
    fn mouse(&mut self, ui: &Ui, resp: &egui::Response, origin: Pos2, cw: f32, rh: f32) -> Vec<u8> {
        let mut out = Vec::new();
        if resp.hovered() {
            let (dy, mods) = ui.input(|i| (i.smooth_scroll_delta.y, i.modifiers));
            if dy != 0.0 && !mods.ctrl {
                self.scroll_acc += dy / rh;
                let lines = self.scroll_acc.trunc() as i32;
                if lines != 0 {
                    self.scroll_acc -= lines as f32;
                    let mode = *self.term.mode();
                    if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) && !mods.shift {
                        let app = mode.contains(TermMode::APP_CURSOR);
                        let key = if lines > 0 { Key::ArrowUp } else { Key::ArrowDown };
                        let seq = key_bytes(key, Modifiers::NONE, app, b"\r").unwrap_or_default();
                        for _ in 0..lines.unsigned_abs().min(20) {
                            out.extend_from_slice(&seq);
                        }
                    } else {
                        self.term.scroll_display(Scroll::Delta(lines));
                    }
                }
            }
        }
        let Some(pos) = resp.interact_pointer_pos() else { return out };
        let (point, side) = self.cell_at(pos, origin, cw, rh);
        if resp.double_clicked() {
            self.term.selection = Some(Selection::new(SelectionType::Semantic, point, side));
        } else if resp.drag_started() {
            self.term.selection = Some(Selection::new(SelectionType::Simple, point, side));
        } else if resp.dragged() {
            if let Some(sel) = self.term.selection.as_mut() {
                sel.update(point, side);
            }
        } else if resp.clicked() {
            self.term.selection = None;
        }
        out
    }

    fn context_menu(&mut self, resp: &egui::Response) {
        resp.context_menu(|ui| {
            let selection = self.selection_text();
            if ui.add_enabled(selection.is_some(), egui::Button::new("📋 Copier")).clicked() {
                if let Some(text) = selection {
                    ui.ctx().copy_text(text);
                }
                ui.close();
            }
            if ui.button("📥 Coller").clicked() {
                self.request_paste(ui.ctx());
                ui.close();
            }
        });
    }

    fn request_paste(&mut self, ctx: &egui::Context) {
        self.paste_requested = true;
        self.focus_next = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }

    fn paste(&self, text: &str, enter: &[u8], out: &mut Vec<u8>) {
        let text = text.replace("\r\n", "\n");
        let bracketed = self.term.mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            out.extend_from_slice(b"\x1b[200~");
        }
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                out.extend_from_slice(enter);
            }
            // Pas d'échappement dans un collage : il ne doit pas pouvoir
            // terminer le mode « collage » ni envoyer de commandes.
            out.extend(part.bytes().filter(|&b| b != 0x1b));
        }
        if bracketed {
            out.extend_from_slice(b"\x1b[201~");
        }
    }

    /// Clavier → octets. Ctrl+C copie s'il y a une sélection (sinon envoie
    /// ^C) ; Ctrl+Maj+C copie toujours ; Ctrl+Maj+V et Maj+Inser collent,
    /// Ctrl+V aussi selon `keys`. Sans le focus, seul un collage demandé
    /// est traité.
    fn keyboard(&mut self, ui: &Ui, keys: KeyOpts, focused: bool) -> Vec<u8> {
        let app_cursor = self.term.mode().contains(TermMode::APP_CURSOR);
        let (events, mods) = ui.input(|i| (i.events.clone(), i.modifiers));
        let mut out = Vec::new();
        // Alt+lettre : la lettre est précédée d'Échap (Meta), sauf si la
        // touche donne un autre caractère (AltGr, Option sur macOS).
        let mut alt_letter: Option<char> = None;
        for ev in events {
            if !focused && !matches!(ev, Event::Paste(_)) {
                continue;
            }
            match ev {
                Event::Text(t) => {
                    if let Some(letter) = alt_letter.take() {
                        let mut chars = t.chars();
                        if chars.next().is_some_and(|c| c.eq_ignore_ascii_case(&letter)) && chars.next().is_none() {
                            out.push(0x1b);
                        }
                    }
                    out.extend_from_slice(t.as_bytes());
                }
                Event::Copy => match self.selection_text() {
                    Some(text) => ui.ctx().copy_text(text),
                    None if !mods.shift => out.push(0x03),
                    None => {}
                },
                Event::Cut => out.push(0x18),
                Event::Paste(text) => {
                    let requested = std::mem::take(&mut self.paste_requested);
                    if !requested && !keys.ctrl_v_pastes && mods.ctrl && !mods.shift {
                        out.push(0x16);
                    } else if requested || focused {
                        self.paste(&text, keys.enter, &mut out);
                    }
                }
                Event::Key { key, pressed: true, modifiers, .. } => {
                    alt_letter = None;
                    if modifiers.shift && matches!(key, Key::PageUp | Key::PageDown) {
                        let page = if key == Key::PageUp { Scroll::PageUp } else { Scroll::PageDown };
                        self.term.scroll_display(page);
                        continue;
                    }
                    if modifiers.shift && !modifiers.ctrl && !modifiers.alt && key == Key::Insert {
                        self.request_paste(ui.ctx());
                        continue;
                    }
                    if modifiers.ctrl && !modifiers.shift && matches!(key, Key::Plus | Key::Equals | Key::Minus) {
                        self.zoom(if key == Key::Minus { -1.0 } else { 1.0 });
                        continue;
                    }
                    if modifiers.alt && !modifiers.ctrl {
                        let name = key.name();
                        if name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric()) {
                            alt_letter = name.chars().next();
                        }
                    }
                    if let Some(bytes) = key_bytes(key, modifiers, app_cursor, keys.enter) {
                        out.extend_from_slice(&bytes);
                    }
                }
                _ => {}
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(&self, ui: &Ui, rect: Rect, origin: Pos2, font: &FontId, cw: f32, rh: f32, focused: bool) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, DEFAULT_BG);
        let content = self.term.renderable_content();
        let offset = content.display_offset;
        let colors = content.colors;
        let cursor = content.cursor.point;
        let show_cursor = content.mode.contains(TermMode::SHOW_CURSOR) && offset == 0;
        let selection = content.selection;

        // Une ligne à la fois : suites de cellules de même style.
        let mut runs: Vec<(usize, usize, String, Color32, Color32, Flags)> = Vec::new(); // (ligne, col, texte, fg, bg, flags)
        for cell in content.display_iter {
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let Ok(line) = usize::try_from(cell.point.line.0 + offset as i32) else { continue };
            let col = cell.point.column.0;
            let mut fg = resolve(cell.fg, colors, flags, true);
            let mut bg = resolve(cell.bg, colors, flags, false);
            let selected = selection.is_some_and(|s| s.contains(cell.point));
            let is_cursor = show_cursor && focused && cell.point == cursor;
            if flags.contains(Flags::INVERSE) ^ selected ^ is_cursor {
                std::mem::swap(&mut fg, &mut bg);
                if is_cursor && !selected {
                    bg = CURSOR;
                }
            }
            if flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            let mut text = String::new();
            text.push(if cell.c == '\0' || cell.c == '\t' { ' ' } else { cell.c });
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra.iter());
            }
            let style_flags = flags & (Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
            // Les caractères non ASCII sont placés un par un, à leur colonne
            // (leur glyphe peut venir d'une police plus large).
            let ascii = cell.c.is_ascii();
            match runs.last_mut() {
                Some((l, c, t, f, b, s))
                    if *l == line
                        && ascii
                        && t.is_ascii()
                        && *f == fg
                        && *b == bg
                        && *s == style_flags
                        && *c + t.chars().count() == col =>
                {
                    t.push_str(&text);
                }
                _ => runs.push((line, col, text, fg, bg, style_flags)),
            }
        }

        for (line, col, text, fg, bg, flags) in runs {
            let pos = origin + Vec2::new(col as f32 * cw, line as f32 * rh);
            let width = text.chars().count().max(1) as f32 * cw;
            if bg != DEFAULT_BG {
                painter.rect_filled(Rect::from_min_size(pos, Vec2::new(width, rh)), 0.0, bg);
            }
            if text.trim().is_empty() {
                continue;
            }
            let mut job = LayoutJob::default();
            job.append(
                &text,
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color: fg,
                    italics: flags.contains(Flags::ITALIC),
                    underline: if flags.intersects(Flags::ALL_UNDERLINES) { Stroke::new(1.0, fg) } else { Stroke::NONE },
                    strikethrough: if flags.contains(Flags::STRIKEOUT) { Stroke::new(1.0, fg) } else { Stroke::NONE },
                    ..Default::default()
                },
            );
            painter.galley(pos, painter.layout_job(job), fg);
        }

        if show_cursor && !focused {
            let line = cursor.line.0 as f32;
            let pos = origin + Vec2::new(cursor.column.0 as f32 * cw, line * rh);
            painter.rect_stroke(
                Rect::from_min_size(pos, Vec2::new(cw, rh)),
                0.0,
                Stroke::new(1.0, CURSOR),
                egui::StrokeKind::Inside,
            );
        }
        if offset > 0 {
            let text = format!("historique : {offset} ligne(s) plus haut");
            let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), Color32::BLACK);
            let r = Rect::from_min_size(
                Pos2::new(rect.max.x - galley.size().x - 14.0, rect.min.y + 4.0),
                galley.size() + Vec2::new(8.0, 4.0),
            );
            painter.rect_filled(r, 3.0, Color32::from_rgb(230, 170, 40));
            painter.galley(r.min + Vec2::new(4.0, 2.0), galley, Color32::BLACK);
        }
    }
}

/// Couleur d'une cellule. Le gras éclaircit les 8 couleurs de base.
fn resolve(color: AnsiColor, colors: &alacritty_terminal::term::color::Colors, flags: Flags, fg: bool) -> Color32 {
    let rgb = |r: Rgb| Color32::from_rgb(r.r, r.g, r.b);
    let indexed = |i: usize| -> Color32 {
        if let Some(c) = colors[i] {
            return rgb(c);
        }
        match i {
            0..16 => BASE16[i],
            16..232 => {
                let i = i - 16;
                let v = |n: usize| if n == 0 { 0 } else { (55 + n * 40) as u8 };
                Color32::from_rgb(v(i / 36), v((i / 6) % 6), v(i % 6))
            }
            232..256 => {
                let g = (8 + (i - 232) * 10) as u8;
                Color32::from_gray(g)
            }
            _ => DEFAULT_FG,
        }
    };
    let c = match color {
        AnsiColor::Spec(r) => rgb(r),
        AnsiColor::Indexed(i) => {
            let i = i as usize;
            if fg && i < 8 && flags.contains(Flags::BOLD) { indexed(i + 8) } else { indexed(i) }
        }
        AnsiColor::Named(n) => {
            let i = n as usize;
            match n {
                NamedColor::Foreground | NamedColor::BrightForeground => colors[i].map(rgb).unwrap_or(DEFAULT_FG),
                NamedColor::Background => colors[i].map(rgb).unwrap_or(DEFAULT_BG),
                NamedColor::Cursor => colors[i].map(rgb).unwrap_or(CURSOR),
                NamedColor::DimForeground => dim(colors[i].map(rgb).unwrap_or(DEFAULT_FG)),
                _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
                    dim(indexed(i - NamedColor::DimBlack as usize))
                }
                _ if fg && i < 8 && flags.contains(Flags::BOLD) => indexed(i + 8),
                _ => indexed(i),
            }
        }
    };
    if fg && flags.contains(Flags::DIM) { dim(c) } else { c }
}

fn dim(c: Color32) -> Color32 {
    let f = |v: u8| (v as f32 * 0.66) as u8;
    Color32::from_rgb(f(c.r()), f(c.g()), f(c.b()))
}

/// Séquence envoyée pour une touche spéciale ou une combinaison Ctrl. Avec
/// Maj, Alt ou Ctrl, les flèches et touches d'édition suivent l'encodage
/// d'xterm (Ctrl+← : `ESC [1;5D`).
fn key_bytes(key: Key, m: Modifiers, app_cursor: bool, enter: &[u8]) -> Option<Vec<u8>> {
    let modp = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    // Flèches, Début, Fin, F1 à F4 : SS3 ou CSI selon le mode, CSI 1;m avec modificateurs.
    let letter = |c: char, ss3: bool| -> Vec<u8> {
        if modp > 1 {
            format!("\x1b[1;{modp}{c}").into_bytes()
        } else if ss3 {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modp > 1 { format!("\x1b[{n};{modp}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    let b = match key {
        Key::Enter if m.alt => [b"\x1b", enter].concat(),
        Key::Enter => enter.to_vec(),
        Key::Backspace if m.ctrl => vec![0x08],
        Key::Backspace if m.alt => vec![0x1b, 0x7f],
        Key::Backspace => vec![0x7f],
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => vec![b'\t'],
        Key::Escape => vec![0x1b],
        Key::ArrowUp => letter('A', app_cursor),
        Key::ArrowDown => letter('B', app_cursor),
        Key::ArrowRight => letter('C', app_cursor),
        Key::ArrowLeft => letter('D', app_cursor),
        Key::Home => letter('H', app_cursor),
        Key::End => letter('F', app_cursor),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => letter('P', true),
        Key::F2 => letter('Q', true),
        Key::F3 => letter('R', true),
        Key::F4 => letter('S', true),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        // Ctrl+Alt reste ignoré : sous Windows, AltGr se présente ainsi.
        _ if m.ctrl && !m.alt => {
            let name = key.name();
            let c = name.chars().next()?;
            if name.len() == 1 && c.is_ascii_alphabetic() {
                vec![c.to_ascii_uppercase() as u8 & 0x1f]
            } else {
                match key {
                    Key::Space => vec![0],
                    Key::OpenBracket => vec![0x1b],
                    Key::Backslash => vec![0x1c],
                    Key::CloseBracket => vec![0x1d],
                    _ => return None,
                }
            }
        }
        _ => return None,
    };
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_line_handling() {
        let mut t = Terminal::new();
        t.feed(b"hello\r\nwor\x08\x08ORLD\r\n\x1b[31mrouge\x1b[0m");
        let screen = t.screen_text();
        let lines: Vec<&str> = screen.lines().collect();
        assert_eq!(lines[0].trim_end(), "hello");
        assert_eq!(lines[1].trim_end(), "wORLD");
        assert_eq!(lines[2].trim_end(), "rouge");
        t.clear();
        assert!(t.all_text().trim().is_empty());
    }

    #[test]
    fn answers_cursor_position_report() {
        let mut t = Terminal::new();
        t.feed(b"abc\r\nde\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[2;3R");
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn keys() {
        let none = Modifiers::NONE;
        assert_eq!(key_bytes(Key::Enter, none, false, b"\r\n").unwrap(), b"\r\n");
        assert_eq!(key_bytes(Key::ArrowUp, none, false, b"\r").unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(Key::ArrowUp, none, true, b"\r").unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(Key::C, Modifiers::CTRL, false, b"\r").unwrap(), [3]);
        assert_eq!(key_bytes(Key::D, Modifiers::CTRL, false, b"\r").unwrap(), [4]);
        assert!(key_bytes(Key::A, none, false, b"\r").is_none(), "lettres : par Event::Text");
        assert_eq!(key_bytes(Key::ArrowLeft, Modifiers::CTRL, true, b"\r").unwrap(), b"\x1b[1;5D");
        assert_eq!(key_bytes(Key::ArrowUp, Modifiers::SHIFT, false, b"\r").unwrap(), b"\x1b[1;2A");
        assert_eq!(key_bytes(Key::Delete, Modifiers::ALT, false, b"\r").unwrap(), b"\x1b[3;3~");
        assert_eq!(key_bytes(Key::F5, Modifiers::NONE, false, b"\r").unwrap(), b"\x1b[15~");
        assert_eq!(key_bytes(Key::Backspace, Modifiers::ALT, false, b"\r").unwrap(), b"\x1b\x7f");
        assert!(key_bytes(Key::E, Modifiers::CTRL | Modifiers::ALT, false, b"\r").is_none(), "AltGr sous Windows");
    }

    /// Une image avec ces événements ; renvoie les octets produits.
    fn typed(ctx: &egui::Context, t: &mut Terminal, keys: KeyOpts, mods: Modifiers, events: Vec<Event>) -> Vec<u8> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0))),
            modifiers: mods,
            events,
            ..Default::default()
        };
        let mut out = Vec::new();
        let _ = ctx.run_ui(input, |ui| out = t.show(ui, keys));
        out
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn keyboard_and_paste() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        t.grab_focus();
        let shell = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        let serial = KeyOpts { enter: b"\r\n", ctrl_v_pastes: true };
        let none = Modifiers::NONE;
        assert!(typed(&ctx, &mut t, shell, none, vec![]).is_empty());

        // Ctrl+V : ^V dans un shell, collage pour le port série ; Ctrl+Maj+V colle.
        let paste = || vec![Event::Paste("ls\n\x1b[201~x".into())];
        assert_eq!(typed(&ctx, &mut t, shell, Modifiers::CTRL, paste()), [0x16]);
        assert_eq!(typed(&ctx, &mut t, shell, Modifiers::CTRL | Modifiers::SHIFT, paste()), b"ls\r[201~x");
        assert_eq!(typed(&ctx, &mut t, serial, Modifiers::CTRL, paste()), b"ls\r\n[201~x");
        // Mode « collage » : encadré, sans échappement venu du texte collé.
        t.feed(b"\x1b[?2004h");
        assert_eq!(typed(&ctx, &mut t, shell, Modifiers::CTRL | Modifiers::SHIFT, paste()), b"\x1b[200~ls\r[201~x\x1b[201~");
        t.feed(b"\x1b[?2004l");

        // Maj+Inser : demande le presse-papiers, collé quand il arrive.
        assert!(typed(&ctx, &mut t, shell, Modifiers::SHIFT, vec![key(Key::Insert, Modifiers::SHIFT)]).is_empty());
        assert_eq!(typed(&ctx, &mut t, shell, none, vec![Event::Paste("y".into())]), b"y");

        // Alt+lettre : précédée d'Échap ; AltGr (autre caractère) : non.
        let alt = Modifiers::ALT;
        assert_eq!(typed(&ctx, &mut t, shell, alt, vec![key(Key::B, alt), Event::Text("b".into())]), b"\x1bb");
        assert_eq!(typed(&ctx, &mut t, shell, alt, vec![key(Key::E, alt), Event::Text("€".into())]), "€".as_bytes());
        assert_eq!(typed(&ctx, &mut t, shell, none, vec![Event::Text("b".into())]), b"b");
        assert_eq!(
            typed(&ctx, &mut t, shell, Modifiers::CTRL, vec![key(Key::ArrowLeft, Modifiers::CTRL)]),
            b"\x1b[1;5D"
        );

        // Molette dans un programme plein écran : flèches.
        t.feed(b"\x1b[?1049h");
        let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: Vec2::new(0.0, 3.0), phase: egui::TouchPhase::Move, modifiers: none };
        let mut got = Vec::new();
        for _ in 0..30 {
            let ev = if got.is_empty() { vec![Event::PointerMoved(Pos2::new(300.0, 200.0)), wheel.clone()] } else { vec![] };
            got.extend(typed(&ctx, &mut t, shell, none, ev));
        }
        assert!(!got.is_empty() && got.chunks(3).all(|c| c == b"\x1b[A"), "{got:?}");
    }

    #[test]
    fn click_outside_releases_keyboard() {
        let ctx = egui::Context::default();
        let mut t = Terminal::new();
        t.grab_focus();
        let keys = KeyOpts { enter: b"\r", ctrl_v_pastes: false };
        let run = |t: &mut Terminal, events: Vec<Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0))),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            // Le terminal n'occupe que la moitié droite de la fenêtre.
            let _ = ctx.run_ui(input, |ui| {
                ui.horizontal(|ui| {
                    ui.allocate_space(Vec2::new(400.0, 500.0));
                    out = t.show(ui, keys);
                });
            });
            out
        };
        assert!(run(&mut t, vec![]).is_empty());
        assert_eq!(run(&mut t, vec![Event::Text("a".into())]), b"a");
        let p = Pos2::new(100.0, 100.0);
        let click = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(&mut t, vec![Event::PointerMoved(p), click(true)]);
        run(&mut t, vec![click(false)]);
        assert!(run(&mut t, vec![Event::Text("b".into())]).is_empty(), "clavier rendu après un clic ailleurs");
        assert!(!ctx.egui_wants_keyboard_input());
    }

    #[test]
    fn window_title() {
        let mut t = Terminal::new();
        assert_eq!(t.title(), None);
        t.feed(b"\x1b]0;user@host: ~\x07");
        assert_eq!(t.title().as_deref(), Some("user@host: ~"));
        t.feed(b"\x1b]2;\x1b\\");
        assert_eq!(t.title(), None);
    }
}
