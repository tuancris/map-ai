//! Terminal emulation (alacritty_terminal) and its egui renderer.
//!
//! The grid is shared with the connection task, which parses incoming bytes
//! off the UI thread. Each frame the widget reads only the visible rows and
//! paints runs of same-styled ASCII as one galley; other characters are drawn
//! per cell so wide glyphs and fallback fonts never shift the columns. Box
//! drawing and block characters are painted as shapes so borders in `htop`,
//! `tmux` or `mc` join seamlessly.

use super::conn::Command;
use super::prompt::Prompt;
use alacritty_terminal::{
    event::{Event as TermEvent, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{cell::Flags, Config, TermMode},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
    Term,
};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke};
use std::{
    ops::DerefMut,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc::UnboundedSender;

/// Lines kept above the screen. 10 000 lines × 120 columns ≈ 3 MB per tab.
const SCROLLBACK: usize = 10_000;

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Default)]
struct Link {
    commands: Option<UnboundedSender<Command>>,
    title: Option<String>,
    clipboard: Option<String>,
    dark: bool,
    size: (u16, u16, u32, u32),
}

/// Receives terminal events (replies to queries, title, OSC 52 copy).
#[derive(Clone)]
pub struct Listener {
    link: Arc<Mutex<Link>>,
}

impl Listener {
    pub fn attach(term: &SharedTerm, commands: UnboundedSender<Command>) {
        term.link.lock().unwrap().commands = Some(commands);
    }

    fn write(&self, text: String) {
        if let Some(commands) = &self.link.lock().unwrap().commands {
            let _ = commands.send(Command::Input(text.into_bytes()));
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::PtyWrite(text) => self.write(text),
            TermEvent::Title(title) => self.link.lock().unwrap().title = Some(title),
            TermEvent::ResetTitle => self.link.lock().unwrap().title = None,
            TermEvent::ClipboardStore(_, text) => self.link.lock().unwrap().clipboard = Some(text),
            TermEvent::ColorRequest(index, format) => {
                let dark = self.link.lock().unwrap().dark;
                let color = Theme::new(dark).indexed(index);
                self.write(format(Rgb {
                    r: color.r(),
                    g: color.g(),
                    b: color.b(),
                }));
            }
            TermEvent::TextAreaSizeRequest(format) => {
                let (cols, rows, width, height) = self.link.lock().unwrap().size;
                self.write(format(alacritty_terminal::event::WindowSize {
                    num_cols: cols,
                    num_lines: rows,
                    cell_width: (width / cols.max(1) as u32) as u16,
                    cell_height: (height / rows.max(1) as u32) as u16,
                }));
            }
            _ => {}
        }
    }
}

pub struct TermShared {
    grid: FairMutex<Term<Listener>>,
    link: Arc<Mutex<Link>>,
}

pub type SharedTerm = Arc<TermShared>;

impl TermShared {
    pub fn new(cols: usize, rows: usize) -> SharedTerm {
        let link = Arc::new(Mutex::new(Link::default()));
        let config = Config {
            scrolling_history: SCROLLBACK,
            ..Config::default()
        };
        let term = Term::new(
            config,
            &Size { cols, rows },
            Listener { link: link.clone() },
        );
        Arc::new(Self {
            grid: FairMutex::new(term),
            link,
        })
    }

    pub fn lock(&self) -> impl DerefMut<Target = Term<Listener>> + '_ {
        self.grid.lock()
    }

    fn take_clipboard(&self) -> Option<String> {
        self.link.lock().unwrap().clipboard.take()
    }

    /// Where typing at a shell prompt starts: the cursor, as an absolute
    /// line (stable while output scrolls) and column. `None` in full-screen
    /// programs (vim, top) and when the cursor is not after a prompt.
    pub fn input_anchor(&self) -> Option<(i64, usize)> {
        if self.grid.lock().mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let prompt = self.prompt_at_cursor()?;
        if !prompt.text.ends_with(['$', '#', '%', '>', '❯', '➜']) {
            return None;
        }
        let term = self.grid.lock();
        let grid = term.grid();
        let cursor = grid.cursor.point;
        Some((cursor.line.0 as i64 + grid.history_size() as i64, cursor.column.0))
    }

    /// What was typed since `anchor`, as shown on screen: up to the cursor,
    /// or (`whole`) up to the end of the input when the cursor moved left.
    /// `None` when the text left the prompt row (a hard line break, the
    /// screen was cleared or a full-screen program started).
    pub fn input_since(&self, anchor: (i64, usize), whole: bool) -> Option<String> {
        let term = self.grid.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let grid = term.grid();
        let history = grid.history_size() as i64;
        let columns = grid.columns();
        let cursor = grid.cursor.point;
        let (start_line, start_col) = anchor;
        let cursor_line = cursor.line.0 as i64 + history;
        let start = Line((start_line - history) as i32);
        if start < grid.topmost_line() || start > grid.bottommost_line() || start_col >= columns {
            return None;
        }
        if cursor_line < start_line || (cursor_line == start_line && cursor.column.0 < start_col) {
            return None;
        }
        // Rows after the first must continue it (soft wrap), at most a few.
        let mut last = start;
        let mut rows = 1;
        loop {
            let continues = grid[last][Column(columns - 1)].flags.contains(Flags::WRAPLINE);
            let reached_cursor = last.0 as i64 + history >= cursor_line;
            if reached_cursor && (!whole || !continues) {
                break;
            }
            if !continues || last >= grid.bottommost_line() || rows >= 8 {
                if reached_cursor {
                    break;
                }
                return None;
            }
            last = last + 1;
            rows += 1;
        }
        let mut text = String::new();
        let mut line = start;
        loop {
            let row = &grid[line];
            let from = if line == start { start_col } else { 0 };
            let to = if !whole && line.0 as i64 + history == cursor_line { cursor.column.0.min(columns) } else { columns };
            for col in from..to {
                let cell = &row[Column(col)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                text.push(if cell.c == '\0' { ' ' } else { cell.c });
                if let Some(marks) = cell.zerowidth() {
                    text.extend(marks);
                }
            }
            if line == last {
                break;
            }
            line = line + 1;
        }
        if whole {
            Some(text.trim_end().to_owned())
        } else {
            Some(text)
        }
    }

    /// Text in front of the cursor (up to four soft-wrapped rows), when the
    /// rest of the cursor row is blank: the shape of a prompt waiting for input.
    pub fn prompt_at_cursor(&self) -> Option<Prompt> {
        let term = self.grid.lock();
        let grid = term.grid();
        let cursor = grid.cursor.point;
        let columns = grid.columns();
        let row = &grid[cursor.line];
        if (cursor.column.0..columns).any(|col| !matches!(row[Column(col)].c, ' ' | '\0')) {
            return None;
        }
        let mut text: String = (0..cursor.column.0.min(columns))
            .map(|col| row[Column(col)].c)
            .collect();
        let mut line = cursor.line;
        for _ in 0..4 {
            let previous: Line = line - 1;
            if previous < grid.topmost_line() {
                break;
            }
            let above = &grid[previous];
            if !above[Column(columns - 1)].flags.contains(Flags::WRAPLINE) {
                break;
            }
            let mut joined: String = (0..columns).map(|col| above[Column(col)].c).collect();
            joined.push_str(&text);
            text = joined;
            line = previous;
        }
        let text = text.replace('\0', " ");
        let text = text.trim_end().to_owned();
        if text.is_empty() {
            return None;
        }
        Some(Prompt {
            text,
            line: cursor.line.0 as i64 + grid.history_size() as i64,
        })
    }
}

/// Terminal colors for one appearance.
pub struct Theme {
    pub background: Color32,
    pub foreground: Color32,
    pub cursor: Color32,
    pub selection: Color32,
    ansi: [Color32; 16],
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                background: rgb(0x161718),
                foreground: rgb(0xDCDDDE),
                cursor: rgb(0xFF9E86),
                selection: Color32::from_rgba_unmultiplied(255, 158, 134, 56),
                ansi: [
                    rgb(0x2B2D30), rgb(0xF07178), rgb(0x9CD67A), rgb(0xE8C26E),
                    rgb(0x7AA7F5), rgb(0xC792EA), rgb(0x6FD1D6), rgb(0xCDD0D4),
                    rgb(0x6B6F76), rgb(0xFF8B92), rgb(0xB5E890), rgb(0xFFD787),
                    rgb(0x9DC0FF), rgb(0xDDACFF), rgb(0x8BE6EA), rgb(0xFFFFFF),
                ],
            }
        } else {
            Self {
                background: rgb(0xFCFCFC),
                foreground: rgb(0x2A2C30),
                cursor: rgb(0xAD412D),
                selection: Color32::from_rgba_unmultiplied(173, 65, 45, 44),
                ansi: [
                    rgb(0x2A2C30), rgb(0xC4372E), rgb(0x3C7D2A), rgb(0x9A6A00),
                    rgb(0x2F5FC4), rgb(0x8C3FB0), rgb(0x1C7F86), rgb(0xA9ADB3),
                    rgb(0x6E7178), rgb(0xE0453B), rgb(0x4C9636), rgb(0xB88300),
                    rgb(0x3D73E0), rgb(0xA64FCC), rgb(0x23969E), rgb(0x56595F),
                ],
            }
        }
    }

    /// xterm 256-color table plus the special entries (≥ 256).
    pub fn indexed(&self, index: usize) -> Color32 {
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let i = index - 16;
                let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
                Color32::from_rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
            }
            232..=255 => {
                let v = (8 + (index - 232) * 10) as u8;
                Color32::from_rgb(v, v, v)
            }
            256 | 267 => self.foreground,
            257 => self.background,
            258 => self.cursor,
            259..=266 => dim(self.ansi[index - 259], self.background),
            268 => dim(self.foreground, self.background),
            _ => self.foreground,
        }
    }
}

fn dim(color: Color32, background: Color32) -> Color32 {
    mix(color, background, 0.34)
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

fn resolve(
    color: Color,
    theme: &Theme,
    overrides: &alacritty_terminal::term::color::Colors,
    bold: bool,
) -> Color32 {
    let index = match color {
        Color::Spec(rgb) => return Color32::from_rgb(rgb.r, rgb.g, rgb.b),
        Color::Indexed(index) if bold && index < 8 => index as usize + 8,
        Color::Indexed(index) => index as usize,
        Color::Named(named) => {
            let index = named as usize;
            if bold && index < 8 {
                index + 8
            } else if bold && named == NamedColor::Foreground {
                NamedColor::BrightForeground as usize
            } else {
                index
            }
        }
    };
    match overrides[index] {
        Some(rgb) => Color32::from_rgb(rgb.r, rgb.g, rgb.b),
        None => theme.indexed(index),
    }
}

/// Output of one frame of the terminal widget.
pub struct Frame {
    pub response: egui::Response,
    /// Screen rectangle of the cursor cell (anchors the password popup).
    pub cursor: Rect,
}

pub struct TerminalView {
    pub shared: SharedTerm,
    commands: Option<UnboundedSender<Command>>,
    size: (usize, usize),
    pixels: (u32, u32),
    scroll: f32,
    preedit: String,
    selecting: bool,
    pub font_size: f32,
}

impl TerminalView {
    pub fn new(shared: SharedTerm) -> Self {
        let size = {
            let term = shared.lock();
            (term.columns(), term.screen_lines())
        };
        Self {
            shared,
            commands: None,
            size,
            pixels: (0, 0),
            scroll: 0.0,
            preedit: String::new(),
            selecting: false,
            font_size: 13.5,
        }
    }

    pub fn size(&self) -> (u16, u16) {
        (self.size.0 as u16, self.size.1 as u16)
    }

    pub fn connect(&mut self, commands: UnboundedSender<Command>) {
        self.commands = Some(commands);
    }

    pub fn disconnect(&mut self) {
        self.commands = None;
    }

    pub fn send(&self, bytes: Vec<u8>) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(Command::Input(bytes));
        }
    }

    fn font(&self) -> FontId {
        FontId::monospace(self.font_size)
    }

    /// Cell size for the current font: exact glyph advance, comfortable line height.
    fn metrics(&self, ui: &egui::Ui) -> (f32, f32, f32) {
        let font = self.font();
        ui.fonts(|fonts| {
            // Measure the step egui really uses inside a run (it rounds glyph
            // advances), so per-cell glyphs line up with runs of text.
            let sample = fonts.layout_no_wrap("M".repeat(64), font.clone(), Color32::WHITE);
            let width = sample.size().x / 64.0;
            let row = fonts.row_height(&font);
            let height = (row * 1.22).round();
            (width, height, row)
        })
    }

    pub fn show(&mut self, ui: &mut egui::Ui, id: egui::Id, theme: &Theme, dark: bool) -> Frame {
        let rect = ui.available_rect_before_wrap();
        let response = ui.interact(rect, id, Sense::click_and_drag());
        ui.advance_cursor_after_rect(rect);
        if response.clicked() || response.drag_started() || response.secondary_clicked() {
            response.request_focus();
        }
        let focused = response.has_focus();
        if focused {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
        }

        let (cell_w, cell_h, glyph_h) = self.metrics(ui);
        let pad = 10.0;
        let inner = rect.shrink2(vec2(pad + 2.0, pad - 2.0));
        let origin = pos2(inner.left().round(), inner.top().round());
        let cols = ((inner.width() / cell_w).floor() as usize).max(2);
        let rows = ((inner.height() / cell_h).floor() as usize).max(1);
        let pixels = (inner.width() as u32, inner.height() as u32);
        {
            let mut link = self.shared.link.lock().unwrap();
            link.dark = dark;
            link.size = (cols as u16, rows as u16, pixels.0, pixels.1);
        }
        if (cols, rows) != self.size {
            self.size = (cols, rows);
            self.pixels = pixels;
            self.shared.lock().resize(Size { cols, rows });
            if let Some(commands) = &self.commands {
                let _ = commands.send(Command::Resize {
                    cols: cols as u16,
                    rows: rows as u16,
                    width: pixels.0,
                    height: pixels.1,
                });
            }
        }

        if let Some(text) = self.shared.take_clipboard() {
            ui.ctx().copy_text(text);
        }

        let to_point = |pos: Pos2, offset: usize| -> (Point, Side) {
            let x = ((pos.x - origin.x) / cell_w).max(0.0);
            let y = ((pos.y - origin.y) / cell_h).max(0.0);
            let col = (x.floor() as usize).min(cols - 1);
            let row = (y.floor() as usize).min(rows - 1);
            let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
            (
                Point::new(Line(row as i32 - offset as i32), Column(col)),
                side,
            )
        };

        // Mouse: selection, scrolling and mouse reporting for full-screen apps.
        let mode = *self.shared.lock().mode();
        let reporting = mode.intersects(TermMode::MOUSE_MODE) && !ui.input(|i| i.modifiers.shift);
        if response.hovered() {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            if delta != 0.0 {
                self.scroll += delta;
                let lines = (self.scroll / cell_h).trunc() as i32;
                if lines != 0 {
                    self.scroll -= lines as f32 * cell_h;
                    if mode.contains(TermMode::ALT_SCREEN) || reporting {
                        let pointer = ui.input(|i| i.pointer.hover_pos()).unwrap_or(origin);
                        let (point, _) = to_point(pointer, 0);
                        let mut bytes = Vec::new();
                        for _ in 0..lines.unsigned_abs().min(12) {
                            if reporting && mode.contains(TermMode::SGR_MOUSE) {
                                let button = if lines > 0 { 64 } else { 65 };
                                bytes.extend(
                                    format!(
                                        "\x1b[<{button};{};{}M",
                                        point.column.0 + 1,
                                        point.line.0 + 1
                                    )
                                    .bytes(),
                                );
                            } else if mode.contains(TermMode::ALTERNATE_SCROLL) {
                                let app = mode.contains(TermMode::APP_CURSOR);
                                bytes.extend_from_slice(match (lines > 0, app) {
                                    (true, true) => b"\x1bOA",
                                    (true, false) => b"\x1b[A",
                                    (false, true) => b"\x1bOB",
                                    (false, false) => b"\x1b[B",
                                });
                            }
                        }
                        if !bytes.is_empty() {
                            self.send(bytes);
                        }
                    } else {
                        self.shared.lock().scroll_display(Scroll::Delta(lines));
                    }
                }
            }
        }

        let pointer = response.interact_pointer_pos();
        if reporting && mode.contains(TermMode::SGR_MOUSE) {
            let report = |button: u8, press: bool, pos: Pos2| {
                let (point, _) = to_point(pos, 0);
                format!(
                    "\x1b[<{button};{};{}{}",
                    point.column.0 + 1,
                    point.line.0 + 1,
                    if press { 'M' } else { 'm' }
                )
            };
            if let Some(pos) = pointer {
                if response.drag_started_by(egui::PointerButton::Primary)
                    || (response.clicked() && !response.dragged())
                {
                    self.send(report(0, true, pos).into_bytes());
                }
                if response.clicked() || response.drag_stopped() {
                    self.send(report(0, false, pos).into_bytes());
                }
                if response.dragged_by(egui::PointerButton::Primary)
                    && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
                {
                    self.send(report(32, true, pos).into_bytes());
                }
            }
        } else if let Some(pos) = pointer {
            let offset = self.shared.lock().grid().display_offset();
            let (point, side) = to_point(pos, offset);
            if response.triple_clicked() {
                let mut term = self.shared.lock();
                term.selection = Some(Selection::new(SelectionType::Lines, point, side));
            } else if response.double_clicked() {
                let mut term = self.shared.lock();
                term.selection = Some(Selection::new(SelectionType::Semantic, point, side));
            } else if response.drag_started_by(egui::PointerButton::Primary) {
                let start = ui
                    .input(|i| i.pointer.press_origin())
                    .map(|origin_pos| to_point(origin_pos, offset))
                    .unwrap_or((point, side));
                self.shared.lock().selection =
                    Some(Selection::new(SelectionType::Simple, start.0, start.1));
                self.selecting = true;
            } else if self.selecting && response.dragged_by(egui::PointerButton::Primary) {
                if let Some(selection) = self.shared.lock().selection.as_mut() {
                    selection.update(point, side);
                }
                // Drag past the edges to scroll the history.
                if pos.y < rect.top() + 4.0 {
                    self.shared.lock().scroll_display(Scroll::Delta(1));
                } else if pos.y > rect.bottom() - 4.0 {
                    self.shared.lock().scroll_display(Scroll::Delta(-1));
                }
            } else if response.clicked_by(egui::PointerButton::Primary) {
                self.shared.lock().selection = None;
            }
        }
        if response.drag_stopped() {
            self.selecting = false;
        }

        if focused {
            self.keyboard(ui, mode);
        }

        let has_selection = self
            .shared
            .lock()
            .selection
            .as_ref()
            .is_some_and(|selection| !selection.is_empty());
        let commands = self.commands.clone();
        let shared = self.shared.clone();
        response.context_menu(|ui| {
            ui.set_min_width(170.0);
            if ui
                .add_enabled(has_selection, egui::Button::new("Sao chép"))
                .clicked()
            {
                if let Some(text) = shared.lock().selection_to_string() {
                    ui.ctx().copy_text(text);
                }
                ui.close();
            }
            if ui.button("Dán").clicked() {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                ui.close();
            }
            if ui.button("Chọn tất cả").clicked() {
                let mut term = shared.lock();
                let top = term.grid().topmost_line();
                let bottom = term.grid().bottommost_line();
                let last = term.grid().last_column();
                let mut selection =
                    Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
                selection.update(Point::new(bottom, last), Side::Right);
                term.selection = Some(selection);
                ui.close();
            }
            ui.separator();
            if ui.button("Xoá màn hình").clicked() {
                if let Some(commands) = &commands {
                    // Ctrl+L asks the shell to redraw on a clean screen.
                    let _ = commands.send(Command::Input(vec![0x0c]));
                }
                ui.close();
            }
        });

        let cursor = self.paint(ui, rect, origin, (cell_w, cell_h, glyph_h), theme, focused);
        if focused {
            ui.ctx().output_mut(|output| {
                output.ime = Some(egui::output::IMEOutput {
                    rect,
                    cursor_rect: cursor,
                });
            });
        }
        Frame { response, cursor }
    }

    fn keyboard(&mut self, ui: &mut egui::Ui, mode: TermMode) {
        let events = ui.input(|input| input.events.clone());
        let mut out: Vec<u8> = Vec::new();
        let mut typed = false;
        for event in events {
            match event {
                egui::Event::Text(text) => {
                    if self.preedit.is_empty() {
                        out.extend_from_slice(text.as_bytes());
                        typed = true;
                    }
                }
                egui::Event::Ime(egui::ImeEvent::Preedit(text)) => self.preedit = text,
                egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                    self.preedit.clear();
                    out.extend_from_slice(text.as_bytes());
                    typed = true;
                }
                egui::Event::Ime(egui::ImeEvent::Disabled) => self.preedit.clear(),
                egui::Event::Copy => {
                    let text = self.shared.lock().selection_to_string();
                    match text {
                        Some(text) if !text.is_empty() => ui.ctx().copy_text(text),
                        // Ctrl+C on Windows arrives as Copy: with nothing selected it interrupts.
                        _ if cfg!(windows) => {
                            out.push(0x03);
                            typed = true;
                        }
                        _ => {}
                    }
                }
                egui::Event::Cut if cfg!(windows) => {
                    out.push(0x18);
                    typed = true;
                }
                egui::Event::Paste(text) => {
                    out.extend(paste_bytes(&text, mode.contains(TermMode::BRACKETED_PASTE)));
                    typed = true;
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if self.preedit.is_empty() => {
                    if let Some(bytes) = key_bytes(key, modifiers, mode) {
                        out.extend_from_slice(&bytes);
                        typed = true;
                    }
                }
                _ => {}
            }
        }
        if typed {
            let mut term = self.shared.lock();
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
        }
        if !out.is_empty() {
            self.send(out);
        }
    }

    fn paint(
        &self,
        ui: &egui::Ui,
        rect: Rect,
        origin: Pos2,
        (cell_w, cell_h, glyph_h): (f32, f32, f32),
        theme: &Theme,
        focused: bool,
    ) -> Rect {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme.background);
        let font = self.font();
        let term = self.shared.lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let overrides = content.colors;
        let selection = content.selection;
        let cursor = content.cursor;
        let text_y = (cell_h - glyph_h) / 2.0;
        let cell_rect = |row: i32, col: usize, width: usize| {
            Rect::from_min_size(
                pos2(origin.x + col as f32 * cell_w, origin.y + row as f32 * cell_h),
                vec2(cell_w * width as f32, cell_h),
            )
        };

        // A run of same-styled ASCII text in one row.
        struct Run {
            row: i32,
            col: usize,
            text: String,
            color: Color32,
        }
        let mut run: Option<Run> = None;
        let flush = |run: &mut Option<Run>| {
            if let Some(run) = run.take() {
                if !run.text.trim().is_empty() {
                    painter.text(
                        pos2(
                            origin.x + run.col as f32 * cell_w,
                            origin.y + run.row as f32 * cell_h + text_y,
                        ),
                        Align2::LEFT_TOP,
                        run.text,
                        font.clone(),
                        run.color,
                    );
                }
            }
        };

        let cursor_row = cursor.point.line.0 + offset;
        let cursor_col = cursor.point.column.0;
        let mut cursor_cell = cell_rect(cursor_row, cursor_col, 1);
        let mut cursor_glyph: Option<(String, Color32, bool)> = None;

        for indexed in content.display_iter {
            let cell = indexed.cell;
            let point = indexed.point;
            let row = point.line.0 + offset;
            let col = point.column.0;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            let bold = cell.flags.contains(Flags::BOLD);
            let mut fg = resolve(cell.fg, theme, overrides, bold);
            let mut bg = resolve(cell.bg, theme, overrides, false);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = dim(fg, bg);
            }
            let area = cell_rect(row, col, width);
            if bg != theme.background {
                // Round outward so neighbouring cells leave no hairline gap.
                painter.rect_filled(
                    Rect::from_min_max(area.min.floor(), area.max.ceil()),
                    0.0,
                    bg,
                );
            }
            if selection.is_some_and(|range| range.contains(point)) {
                painter.rect_filled(area, 0.0, theme.selection);
            }
            if row == cursor_row && col == cursor_col {
                cursor_cell = area;
                cursor_glyph = Some((cell.c.to_string(), bg, width == 2));
            }
            if cell.flags.contains(Flags::HIDDEN) {
                flush(&mut run);
                continue;
            }
            if cell.flags.intersects(Flags::ALL_UNDERLINES) {
                let y = (area.bottom() - 2.0).round() + 0.5;
                painter.hline(area.x_range(), y, Stroke::new(1.0_f32, fg));
            }
            if cell.flags.contains(Flags::STRIKEOUT) {
                let y = area.center().y.round() + 0.5;
                painter.hline(area.x_range(), y, Stroke::new(1.0_f32, fg));
            }
            let ascii = cell.c.is_ascii_graphic() || cell.c == ' ';
            let zerowidth = cell.zerowidth().is_some_and(|marks| !marks.is_empty());
            if ascii && !zerowidth && width == 1 {
                match &mut run {
                    Some(current)
                        if current.row == row
                            && current.color == fg
                            && current.col + current.text.len() == col =>
                    {
                        current.text.push(cell.c);
                    }
                    _ => {
                        flush(&mut run);
                        run = Some(Run {
                            row,
                            col,
                            text: cell.c.to_string(),
                            color: fg,
                        });
                    }
                }
                continue;
            }
            flush(&mut run);
            if cell.c == '\0' || cell.c == ' ' {
                continue;
            }
            if paint_block(&painter, area, cell.c, fg) {
                continue;
            }
            let mut glyph = cell.c.to_string();
            if let Some(marks) = cell.zerowidth() {
                glyph.extend(marks.iter());
            }
            painter.text(
                pos2(area.center().x, area.top() + text_y),
                Align2::CENTER_TOP,
                glyph,
                font.clone(),
                fg,
            );
        }
        flush(&mut run);

        // IME composition is drawn inline at the cursor, underlined.
        if !self.preedit.is_empty() && focused {
            let galley = painter.layout_no_wrap(self.preedit.clone(), font.clone(), theme.foreground);
            let at = pos2(cursor_cell.left(), cursor_cell.top() + text_y);
            let width = galley.size().x;
            painter.rect_filled(
                Rect::from_min_size(cursor_cell.min, vec2(width, cell_h)),
                0.0,
                theme.background,
            );
            painter.galley(at, galley, theme.foreground);
            painter.hline(
                cursor_cell.left()..=cursor_cell.left() + width,
                cursor_cell.bottom() - 1.5,
                Stroke::new(1.0_f32, theme.cursor),
            );
            return cursor_cell;
        }

        {
            let visible = cursor.shape != CursorShape::Hidden
                && cursor_row >= 0
                && (cursor_row as usize) < term.screen_lines();
            if visible {
                let color = theme.cursor;
                match (focused, cursor.shape) {
                    (true, CursorShape::Block) => {
                        painter.rect_filled(cursor_cell, 1.5, color);
                        if let Some((glyph, background, _)) = &cursor_glyph {
                            if !matches!(glyph.as_str(), " " | "\0") {
                                let text = if background == &theme.background {
                                    theme.background
                                } else {
                                    *background
                                };
                                painter.text(
                                    pos2(cursor_cell.center().x, cursor_cell.top() + text_y),
                                    Align2::CENTER_TOP,
                                    glyph,
                                    font.clone(),
                                    text,
                                );
                            }
                        }
                    }
                    (true, CursorShape::Beam) => {
                        painter.rect_filled(
                            Rect::from_min_size(cursor_cell.min, vec2(2.0, cell_h)),
                            0.0,
                            color,
                        );
                    }
                    (true, CursorShape::Underline) => {
                        painter.rect_filled(
                            Rect::from_min_max(
                                pos2(cursor_cell.left(), cursor_cell.bottom() - 2.0),
                                cursor_cell.max,
                            ),
                            0.0,
                            color,
                        );
                    }
                    _ => {
                        painter.rect_stroke(
                            cursor_cell.shrink(0.5),
                            1.5,
                            Stroke::new(1.0_f32, color),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
        }
        cursor_cell
    }
}

fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // Strip ESC so pasted text can never end bracketed mode early.
        let clean: String = normalized.chars().filter(|c| *c != '\x1b').collect();
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend_from_slice(clean.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        normalized.into_bytes()
    }
}

/// xterm modifier parameter (1 + shift + 2·alt + 4·ctrl).
fn modifier_code(modifiers: egui::Modifiers) -> u8 {
    1 + modifiers.shift as u8 + 2 * modifiers.alt as u8 + 4 * modifiers.ctrl as u8
}

/// Bytes for keys that do not produce text (and for Ctrl/Alt combinations).
pub fn key_bytes(key: egui::Key, modifiers: egui::Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    use egui::Key;
    let mac_command = cfg!(target_os = "macos") && modifiers.mac_cmd;
    let option = cfg!(target_os = "macos") && modifiers.alt && !modifiers.ctrl;
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let code = modifier_code(egui::Modifiers {
        alt: modifiers.alt && !cfg!(target_os = "macos"),
        ..modifiers
    });

    let cursor = |letter: u8| -> Vec<u8> {
        if code > 1 {
            format!("\x1b[1;{code}{}", letter as char).into_bytes()
        } else if app_cursor {
            vec![0x1b, b'O', letter]
        } else {
            vec![0x1b, b'[', letter]
        }
    };
    let tilde = |number: u8| -> Vec<u8> {
        if code > 1 {
            format!("\x1b[{number};{code}~").into_bytes()
        } else {
            format!("\x1b[{number}~").into_bytes()
        }
    };

    // macOS text-editing conventions, as in Terminal.app and iTerm2.
    if mac_command {
        return match key {
            Key::ArrowLeft => Some(vec![0x01]),
            Key::ArrowRight => Some(vec![0x05]),
            Key::Backspace => Some(vec![0x15]),
            Key::K => Some(vec![0x0c]),
            _ => None,
        };
    }
    if option {
        match key {
            Key::ArrowLeft => return Some(b"\x1bb".to_vec()),
            Key::ArrowRight => return Some(b"\x1bf".to_vec()),
            Key::Backspace => return Some(vec![0x17]),
            _ => {}
        }
    }

    let bytes = match key {
        Key::Enter => {
            if modifiers.alt && !cfg!(target_os = "macos") {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            }
        }
        Key::Backspace => {
            if modifiers.ctrl {
                vec![0x08]
            } else if modifiers.alt {
                vec![0x1b, 0x7f]
            } else {
                vec![0x7f]
            }
        }
        Key::Tab if modifiers.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => vec![0x1b],
        Key::ArrowUp => cursor(b'A'),
        Key::ArrowDown => cursor(b'B'),
        Key::ArrowRight => cursor(b'C'),
        Key::ArrowLeft => cursor(b'D'),
        Key::Home => cursor(b'H'),
        Key::End => cursor(b'F'),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::F1 if code == 1 => b"\x1bOP".to_vec(),
        Key::F2 if code == 1 => b"\x1bOQ".to_vec(),
        Key::F3 if code == 1 => b"\x1bOR".to_vec(),
        Key::F4 if code == 1 => b"\x1bOS".to_vec(),
        Key::F1 => format!("\x1b[1;{code}P").into_bytes(),
        Key::F2 => format!("\x1b[1;{code}Q").into_bytes(),
        Key::F3 => format!("\x1b[1;{code}R").into_bytes(),
        Key::F4 => format!("\x1b[1;{code}S").into_bytes(),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        _ if modifiers.ctrl && !modifiers.alt => return ctrl_byte(key).map(|byte| vec![byte]),
        // Alt+letter on Windows sends ESC + letter (Meta).
        _ if modifiers.alt && !cfg!(target_os = "macos") => {
            let name = key.symbol_or_name();
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => {
                    let c = if modifiers.shift { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() };
                    vec![0x1b, c as u8]
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(bytes)
}

fn ctrl_byte(key: egui::Key) -> Option<u8> {
    use egui::Key;
    let letter = match key {
        Key::A => b'a', Key::B => b'b', Key::C => b'c', Key::D => b'd', Key::E => b'e',
        Key::F => b'f', Key::G => b'g', Key::H => b'h', Key::I => b'i', Key::J => b'j',
        Key::K => b'k', Key::L => b'l', Key::M => b'm', Key::N => b'n', Key::O => b'o',
        Key::P => b'p', Key::Q => b'q', Key::R => b'r', Key::S => b's', Key::T => b't',
        Key::U => b'u', Key::V => b'v', Key::W => b'w', Key::X => b'x', Key::Y => b'y',
        Key::Z => b'z',
        Key::Space | Key::Num2 => return Some(0x00),
        Key::OpenBracket | Key::Num3 => return Some(0x1b),
        Key::Backslash | Key::Num4 => return Some(0x1c),
        Key::CloseBracket | Key::Num5 => return Some(0x1d),
        Key::Num6 => return Some(0x1e),
        Key::Slash | Key::Minus | Key::Num7 => return Some(0x1f),
        _ => return None,
    };
    Some(letter & 0x1f)
}

/// Draws box-drawing and block characters as shapes that fill the whole cell.
fn paint_block(painter: &egui::Painter, cell: Rect, c: char, color: Color32) -> bool {
    let (l, r, t, b) = (cell.left(), cell.right(), cell.top(), cell.bottom());
    let cx = (cell.center().x).floor() + 0.5;
    let cy = (cell.center().y).floor() + 0.5;
    let thin = Stroke::new(1.0_f32, color);
    let thick = Stroke::new(2.0_f32, color);
    // (left, right, up, down) arm weights: 0 none, 1 light, 2 heavy, 3 double.
    let arms: Option<(u8, u8, u8, u8)> = match c {
        '─' => Some((1, 1, 0, 0)),
        '━' => Some((2, 2, 0, 0)),
        '│' => Some((0, 0, 1, 1)),
        '┃' => Some((0, 0, 2, 2)),
        '┌' | '╭' => Some((0, 1, 0, 1)),
        '┐' | '╮' => Some((1, 0, 0, 1)),
        '└' | '╰' => Some((0, 1, 1, 0)),
        '┘' | '╯' => Some((1, 0, 1, 0)),
        '├' => Some((0, 1, 1, 1)),
        '┤' => Some((1, 0, 1, 1)),
        '┬' => Some((1, 1, 0, 1)),
        '┴' => Some((1, 1, 1, 0)),
        '┼' => Some((1, 1, 1, 1)),
        '┏' => Some((0, 2, 0, 2)),
        '┓' => Some((2, 0, 0, 2)),
        '┗' => Some((0, 2, 2, 0)),
        '┛' => Some((2, 0, 2, 0)),
        '┣' => Some((0, 2, 2, 2)),
        '┫' => Some((2, 0, 2, 2)),
        '┳' => Some((2, 2, 0, 2)),
        '┻' => Some((2, 2, 2, 0)),
        '╋' => Some((2, 2, 2, 2)),
        '═' => Some((3, 3, 0, 0)),
        '║' => Some((0, 0, 3, 3)),
        '╔' => Some((0, 3, 0, 3)),
        '╗' => Some((3, 0, 0, 3)),
        '╚' => Some((0, 3, 3, 0)),
        '╝' => Some((3, 0, 3, 0)),
        '╠' => Some((0, 3, 3, 3)),
        '╣' => Some((3, 0, 3, 3)),
        '╦' => Some((3, 3, 0, 3)),
        '╩' => Some((3, 3, 3, 0)),
        '╬' => Some((3, 3, 3, 3)),
        _ => None,
    };
    if let Some((left, right, up, down)) = arms {
        let stroke = |weight: u8| if weight == 2 { thick } else { thin };
        let horizontal = |from: f32, to: f32, weight: u8| {
            if weight == 3 {
                painter.hline(from..=to, cy - 1.5, thin);
                painter.hline(from..=to, cy + 1.5, thin);
            } else if weight > 0 {
                painter.hline(from..=to, cy, stroke(weight));
            }
        };
        let vertical = |from: f32, to: f32, weight: u8| {
            if weight == 3 {
                painter.vline(cx - 1.5, from..=to, thin);
                painter.vline(cx + 1.5, from..=to, thin);
            } else if weight > 0 {
                painter.vline(cx, from..=to, stroke(weight));
            }
        };
        // Arms meet at the centre; extend half a stroke so corners close.
        horizontal(l, cx + 0.5, left);
        horizontal(cx - 0.5, r, right);
        vertical(t, cy + 0.5, up);
        vertical(cy - 0.5, b, down);
        return true;
    }
    let fill = |rect: Rect, color: Color32| {
        painter.rect_filled(rect, 0.0, color);
    };
    let shade = |alpha: f32| color.gamma_multiply(alpha);
    match c {
        '█' => fill(cell, color),
        '▀' => fill(Rect::from_min_max(cell.min, pos2(r, cell.center().y)), color),
        '▄' => fill(Rect::from_min_max(pos2(l, cell.center().y), cell.max), color),
        '▌' => fill(Rect::from_min_max(cell.min, pos2(cell.center().x, b)), color),
        '▐' => fill(Rect::from_min_max(pos2(cell.center().x, t), cell.max), color),
        '░' => fill(cell, shade(0.25)),
        '▒' => fill(cell, shade(0.5)),
        '▓' => fill(cell, shade(0.75)),
        '▁'..='▇' => {
            let eighths = c as u32 - '▁' as u32 + 1;
            let height = cell.height() * eighths as f32 / 8.0;
            fill(Rect::from_min_max(pos2(l, b - height), cell.max), color);
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    fn feed(term: &SharedTerm, bytes: &[u8]) {
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        parser.advance(&mut *term.lock(), bytes);
    }

    #[test]
    fn finds_the_sudo_prompt_in_front_of_the_cursor() {
        let term = TermShared::new(40, 5);
        feed(&term, b"cris@box:~$ sudo git pull\r\n[sudo] password for cris: ");
        let prompt = term.prompt_at_cursor().unwrap();
        assert_eq!(prompt.text, "[sudo] password for cris:");
        assert!(super::super::prompt::is_password_prompt(&prompt.text));
    }

    #[test]
    fn joins_soft_wrapped_prompts() {
        let term = TermShared::new(12, 5);
        feed(&term, b"[sudo] password for cris: ");
        let prompt = term.prompt_at_cursor().unwrap();
        assert_eq!(prompt.text, "[sudo] password for cris:");
    }

    #[test]
    fn ignores_text_after_the_cursor() {
        let term = TermShared::new(40, 5);
        feed(&term, b"Password: hello\x1b[6D");
        assert!(term.prompt_at_cursor().is_none());
    }

    #[test]
    fn vietnamese_text_takes_one_cell_per_letter() {
        let term = TermShared::new(40, 3);
        feed(&term, "chào thế giới".as_bytes());
        let grid = term.lock();
        let row = &grid.grid()[Line(0)];
        let text: String = (0..13).map(|col| row[Column(col)].c).collect();
        assert_eq!(text, "chào thế giới");
    }

    #[test]
    fn maps_keys_like_xterm() {
        let none = egui::Modifiers::NONE;
        assert_eq!(key_bytes(egui::Key::ArrowUp, none, TermMode::empty()).unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(egui::Key::ArrowUp, none, TermMode::APP_CURSOR).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(egui::Key::Enter, none, TermMode::empty()).unwrap(), b"\r");
        assert_eq!(
            key_bytes(egui::Key::C, egui::Modifiers::CTRL, TermMode::empty()).unwrap(),
            vec![0x03]
        );
        assert_eq!(key_bytes(egui::Key::F5, none, TermMode::empty()).unwrap(), b"\x1b[15~");
        assert!(key_bytes(egui::Key::A, none, TermMode::empty()).is_none());
    }

    #[test]
    fn bracketed_paste_strips_escape() {
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~x[201~y\x1b[201~");
    }
}
