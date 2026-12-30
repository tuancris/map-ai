//! SSH workspace: saved hosts, terminal tabs and SFTP in one screen.
//!
//! Nothing here runs until the SSH screen is opened: hosts load from a small
//! JSON file, the vault key is read on the first connection and the network
//! runtime starts with the first session.

pub mod conn;
pub mod history;
pub mod hosts;
pub mod prompt;
pub mod sftp;
pub mod term;
pub mod vault;

use crate::design::{self, Feedback, Icon};
use conn::{Command, Event, HostKeyQuestion, SecretKind, SecretQuestion, Session, Target};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, Frame, Layout, Margin, Rect, RichText, Sense, Stroke,
    TextEdit,
};
use history::History;
use hosts::{Auth, Host, Hosts};
use std::{
    path::PathBuf,
    sync::{mpsc as std_mpsc, Arc},
    time::{SystemTime, UNIX_EPOCH},
};
use term::{TermShared, TerminalView, Theme};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use vault::{Secret, Vault};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, PartialEq)]
enum State {
    Connecting(&'static str),
    Ready,
    Failed(String),
    Closed,
}

pub struct SecretPrompt {
    pub question: SecretQuestion,
    pub input: String,
    pub save: bool,
    pub reveal: bool,
}

impl SecretPrompt {
    pub fn new(question: SecretQuestion) -> Self {
        let save = question.kind != SecretKind::Other;
        Self {
            question,
            input: String::new(),
            save,
            reveal: false,
        }
    }
}

impl Drop for SecretPrompt {
    fn drop(&mut self) {
        self.input.zeroize();
    }
}

struct Tab {
    id: u64,
    host: u64,
    view: TerminalView,
    commands: Option<UnboundedSender<Command>>,
    events: Option<UnboundedReceiver<Event>>,
    state: State,
    session: Option<Arc<Session>>,
    ever_ready: bool,
    files: bool,
    sftp: Option<sftp::Browser>,
    host_key: Option<HostKeyQuestion>,
    secret: Option<SecretPrompt>,
    last_prompt: Option<prompt::Prompt>,
    suggest: bool,
    focus: bool,
    /// Where the command being typed starts (see `TermShared::input_anchor`).
    typing: Option<(i64, usize)>,
    /// Esc hid the command suggestions for this exact input.
    hidden_for: Option<String>,
    /// Suggestion list painted last frame, so a click on it still counts
    /// after the terminal lost focus to the press.
    suggestions_rect: Option<Rect>,
    /// What the suggestion list showed last frame (typed text, choices), so
    /// arrow keys can move through it before the terminal sees them.
    shown: Option<(String, Vec<String>)>,
    /// Row picked with the arrow keys.
    picked: Option<usize>,
}

impl Tab {
    fn live(&self) -> bool {
        matches!(self.state, State::Ready | State::Connecting(_))
    }

    fn close(&mut self) {
        if let Some(commands) = self.commands.take() {
            let _ = commands.send(Command::Close);
        }
        self.view.disconnect();
        if let Some(question) = self.host_key.take() {
            let _ = question.reply.send(false);
        }
        // Dropping a pending question answers it with "cancelled".
        self.secret = None;
        self.session = None;
    }
}

struct Editor {
    host: Host,
    port: String,
    password: String,
    key: String,
    passphrase: String,
    clear_password: bool,
    has_password: bool,
    has_key: bool,
    reveal: bool,
    paste_key: bool,
    error: Option<String>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.password.zeroize();
        self.key.zeroize();
        self.passphrase.zeroize();
    }
}

enum Act {
    Open(u64),
    NewSession(u64),
    OpenFiles(u64),
    Edit(u64),
    Duplicate(u64),
    Remove(u64),
    New,
    Activate(Option<u64>),
    CloseTab(u64),
    Reconnect(u64),
    CopyCommand(u64),
}

pub struct Workspace {
    hosts: Hosts,
    history: Arc<History>,
    vault: Vault,
    tabs: Vec<Tab>,
    active: Option<u64>,
    next_tab: u64,
    search: String,
    editor: Option<Editor>,
    remove: Option<u64>,
    notice: Option<(Feedback, String)>,
    picking_key: Option<std_mpsc::Receiver<std::io::Result<Option<PathBuf>>>>,
    #[cfg(debug_assertions)]
    debug_input: Option<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Stable accent for a host avatar.
fn hue(seed: &str) -> Color32 {
    const HUES: [Color32; 8] = [
        Color32::from_rgb(214, 104, 83),
        Color32::from_rgb(66, 133, 244),
        Color32::from_rgb(16, 143, 112),
        Color32::from_rgb(140, 98, 214),
        Color32::from_rgb(222, 151, 46),
        Color32::from_rgb(35, 150, 158),
        Color32::from_rgb(201, 82, 135),
        Color32::from_rgb(98, 120, 150),
    ];
    let hash = seed
        .bytes()
        .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    HUES[hash as usize % HUES.len()]
}

fn avatar(ui: &egui::Ui, rect: Rect, host: &Host) {
    let color = hue(&host.address.to_lowercase());
    ui.painter()
        .rect_filled(rect, rect.width() * 0.26, color.gamma_multiply(0.16));
    design::paint_icon(ui.painter(), rect.shrink(rect.width() * 0.24), Icon::Server, color);
}

fn truncate(ui: &egui::Ui, text: &str, font: egui::FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    ui.fonts(|fonts| fonts.layout_job(job))
}

impl Workspace {
    pub fn new(root: &std::path::Path) -> Self {
        Self {
            hosts: Hosts::load(root),
            history: History::open(root),
            vault: Vault::open(root),
            tabs: Vec::new(),
            active: None,
            next_tab: 1,
            search: String::new(),
            editor: None,
            remove: None,
            notice: None,
            picking_key: None,
            #[cfg(debug_assertions)]
            debug_input: std::env::var("MAPAI_START_INPUT").ok(),
        }
    }

    /// Dev builds only (screenshots): `new`, `edit:<id>`, `open:<id>`, `files:<id>`.
    #[cfg(debug_assertions)]
    pub fn debug_start(&mut self, spec: &str, ctx: &egui::Context) {
        let (verb, id) = spec.split_once(':').unwrap_or((spec, "0"));
        let id = id.parse().unwrap_or(0);
        match verb {
            "new" => self.apply(Act::New, ctx),
            "edit" => self.apply(Act::Edit(id), ctx),
            "open" => self.apply(Act::Open(id), ctx),
            "files" => self.apply(Act::OpenFiles(id), ctx),
            _ => {}
        }
    }

    /// Sessions that are connected or connecting (shown as a badge in the rail).
    pub fn live_sessions(&self) -> usize {
        self.tabs.iter().filter(|tab| tab.live()).count()
    }

    pub fn shutdown(&mut self) {
        for tab in &mut self.tabs {
            tab.close();
        }
    }

    fn tab(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn save_hosts(&mut self) {
        if let Err(error) = self.hosts.save() {
            self.notice = Some((Feedback::Error, error));
        }
    }

    fn secret(&mut self, host: u64) -> Result<Secret, String> {
        if !self.vault.has(host) {
            return Ok(Secret::default());
        }
        self.vault.get(host).map(Option::unwrap_or_default)
    }

    fn start(&mut self, tab_id: u64, ctx: &egui::Context) {
        let Some(host_id) = self.tab(tab_id).map(|tab| tab.host) else {
            return;
        };
        let Some(host) = self.hosts.get(host_id).cloned() else {
            return;
        };
        let secret = match self.secret(host_id) {
            Ok(secret) => secret,
            Err(error) => {
                if let Some(tab) = self.tab(tab_id) {
                    tab.state = State::Failed(error);
                }
                return;
            }
        };
        let known = self.hosts.known.clone();
        let Some(tab) = self.tab(tab_id) else {
            return;
        };
        let (cols, rows) = tab.view.size();
        let target = Target {
            address: host.address.clone(),
            port: host.port,
            user: host.user.clone(),
            auth: host.auth,
            secret,
            known,
            cols,
            rows,
        };
        let (commands, events) = conn::spawn_shell(target, tab.view.shared.clone(), ctx.clone());
        tab.view.connect(commands.clone());
        tab.commands = Some(commands);
        tab.events = Some(events);
        tab.state = State::Connecting("Đang kết nối…");
        tab.session = None;
        tab.sftp = None;
        tab.last_prompt = None;
        tab.suggest = false;
        tab.typing = None;
        tab.hidden_for = None;
    }

    fn open(&mut self, host_id: u64, fresh: bool, files: bool, ctx: &egui::Context) {
        if !fresh {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.host == host_id) {
                tab.files = files || tab.files;
                tab.focus = true;
                let id = tab.id;
                let reconnect = !tab.live();
                self.active = Some(id);
                if reconnect {
                    self.start(id, ctx);
                }
                return;
            }
        }
        let id = self.next_tab;
        self.next_tab += 1;
        self.tabs.push(Tab {
            id,
            host: host_id,
            view: TerminalView::new(TermShared::new(120, 32)),
            commands: None,
            events: None,
            state: State::Connecting("Đang kết nối…"),
            session: None,
            ever_ready: false,
            files,
            sftp: None,
            host_key: None,
            secret: None,
            last_prompt: None,
            suggest: false,
            typing: None,
            hidden_for: None,
            suggestions_rect: None,
            shown: None,
            picked: None,
            focus: true,
        });
        self.active = Some(id);
        self.start(id, ctx);
    }

    fn close_tab(&mut self, id: u64) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            self.tabs[index].close();
            self.tabs.remove(index);
            if self.active == Some(id) {
                self.active = self
                    .tabs
                    .get(index.min(self.tabs.len().saturating_sub(1)))
                    .map(|tab| tab.id);
            }
        }
    }

    /// Drains connection events of every tab.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut trusted = Vec::new();
        let mut used = Vec::new();
        for tab in &mut self.tabs {
            let Some(events) = tab.events.as_mut() else {
                continue;
            };
            let mut ended = false;
            while let Ok(event) = events.try_recv() {
                match event {
                    Event::Status(text) => tab.state = State::Connecting(text),
                    Event::HostKey(question) => tab.host_key = Some(question),
                    Event::Secret(question) => {
                        let save = question.kind != SecretKind::Other;
                        tab.secret = Some(SecretPrompt {
                            question,
                            input: String::new(),
                            save,
                            reveal: false,
                        });
                    }
                    Event::Trust(known) => trusted.push(known),
                    Event::Ready(session) => {
                        #[cfg(debug_assertions)]
                        if let Some(input) = self.debug_input.take() {
                            tab.view.send(input.replace("\\r", "\r").into_bytes());
                        }
                        tab.session = Some(session);
                        tab.state = State::Ready;
                        tab.ever_ready = true;
                        tab.focus = true;
                        used.push(tab.host);
                    }
                    Event::Failed(message) => tab.state = State::Failed(message),
                    Event::Closed => ended = true,
                }
            }
            if ended {
                tab.events = None;
                tab.commands = None;
                tab.view.disconnect();
                tab.session = None;
                tab.suggest = false;
                tab.host_key = None;
                tab.secret = None;
                if !matches!(tab.state, State::Failed(_)) {
                    tab.state = State::Closed;
                }
            }
        }
        let changed = !trusted.is_empty() || !used.is_empty();
        for known in trusted {
            self.hosts.trust(known);
        }
        for id in used {
            if let Some(host) = self.hosts.get_mut(id) {
                host.last_used = now();
            }
        }
        if changed {
            self.save_hosts();
        }
        if let Some(receiver) = &self.picking_key {
            if let Ok(result) = receiver.try_recv() {
                self.picking_key = None;
                self.load_key(result);
            }
        }
        let _ = ctx;
    }

    fn load_key(&mut self, result: std::io::Result<Option<PathBuf>>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match result {
            Ok(Some(path)) => match std::fs::metadata(&path) {
                Ok(meta) if meta.len() > 64 * 1024 => {
                    editor.error = Some("Tệp quá lớn để là khoá SSH.".into());
                }
                Ok(_) => match std::fs::read_to_string(&path) {
                    Ok(mut text) => {
                        match check_key(&text) {
                            Ok(()) => {
                                editor.key.zeroize();
                                editor.key = std::mem::take(&mut text);
                                editor.host.key_name = path
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                editor.error = None;
                            }
                            Err(error) => editor.error = Some(error),
                        }
                        text.zeroize();
                    }
                    Err(error) => editor.error = Some(format!("Không đọc được tệp: {error}")),
                },
                Err(error) => editor.error = Some(format!("Không đọc được tệp: {error}")),
            },
            Ok(None) => {}
            Err(error) => editor.error = Some(error.to_string()),
        }
    }

    fn apply(&mut self, act: Act, ctx: &egui::Context) {
        match act {
            Act::Open(id) => self.open(id, false, false, ctx),
            Act::NewSession(id) => self.open(id, true, false, ctx),
            Act::OpenFiles(id) => self.open(id, false, true, ctx),
            Act::Edit(id) => self.edit(id),
            Act::Duplicate(id) => {
                if let Some(host) = self.hosts.get(id).cloned() {
                    let mut copy = host;
                    copy.id = 0;
                    copy.label = format!("{} (bản sao)", copy.title());
                    copy.saved_password = false;
                    copy.key_name.clear();
                    copy.last_used = 0;
                    self.open_editor(copy, false, false);
                }
            }
            Act::Remove(id) => self.remove = Some(id),
            Act::New => self.open_editor(Host::default(), false, false),
            Act::Activate(id) => {
                self.active = id;
                if let Some(id) = id {
                    if let Some(tab) = self.tab(id) {
                        tab.focus = true;
                    }
                }
            }
            Act::CloseTab(id) => self.close_tab(id),
            Act::Reconnect(id) => self.start(id, ctx),
            Act::CopyCommand(id) => {
                if let Some(host) = self.hosts.get(id) {
                    let mut command = String::from("ssh ");
                    if host.port != 22 {
                        command.push_str(&format!("-p {} ", host.port));
                    }
                    if !host.user.is_empty() {
                        command.push_str(&host.user);
                        command.push('@');
                    }
                    command.push_str(&host.address);
                    ctx.copy_text(command);
                    self.notice = Some((Feedback::Success, "Đã sao chép lệnh ssh.".into()));
                }
            }
        }
    }

    fn edit(&mut self, id: u64) {
        if let Some(host) = self.hosts.get(id).cloned() {
            let has_key = self.vault.has(id) && host.auth == Auth::Key && !host.key_name.is_empty();
            let has_password = host.saved_password;
            self.open_editor(host, has_password, has_key);
        }
    }

    fn open_editor(&mut self, host: Host, has_password: bool, has_key: bool) {
        self.editor = Some(Editor {
            port: host.port.to_string(),
            host,
            password: String::new(),
            key: String::new(),
            passphrase: String::new(),
            clear_password: false,
            has_password,
            has_key,
            reveal: false,
            paste_key: false,
            error: None,
        });
    }

    // ───────────────────────────── Sidebar ─────────────────────────────

    pub fn sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let palette = design::colors(ctx);
        let mut acts = Vec::new();
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let (icon, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
            ui.painter().rect_filled(icon, 6, palette.accent_soft);
            design::paint_icon(ui.painter(), icon.shrink(4.0), Icon::Terminal, palette.accent);
            ui.add_space(2.0);
            ui.label(design::headline("SSH", 17.0));
        });
        ui.add_space(19.0);
        if design::primary_row(ui, Icon::Plus, "Máy chủ mới").clicked() {
            acts.push(Act::New);
        }
        egui::ScrollArea::vertical()
            .id_salt("ssh-sidebar")
            .auto_shrink([false, false])
            .max_height((ui.available_height() - 50.0).max(40.0))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if !self.tabs.is_empty() {
                    ui.add_space(17.0);
                    ui.horizontal(|ui| {
                        ui.add_space(10.0);
                        ui.label(design::caption("Phiên đang mở"));
                    });
                    ui.add_space(4.0);
                    for tab in &self.tabs {
                        let title = self
                            .hosts
                            .get(tab.host)
                            .map(|host| host.title().to_owned())
                            .unwrap_or_else(|| "Máy chủ đã xoá".into());
                        ui.push_id(("tab", tab.id), |ui| {
                            let response = design::list_row(
                                ui,
                                &title,
                                self.active == Some(tab.id),
                                Some(state_color(&tab.state, palette)),
                                None,
                                33.0,
                            );
                            if response.clicked() {
                                acts.push(Act::Activate(Some(tab.id)));
                            }
                            response.context_menu(|ui| {
                                ui.set_min_width(180.0);
                                if !tab.live() && ui.add(design::quiet("Kết nối lại")).clicked() {
                                    acts.push(Act::Reconnect(tab.id));
                                    ui.close();
                                }
                                if ui.add(design::quiet("Đóng phiên")).clicked() {
                                    acts.push(Act::CloseTab(tab.id));
                                    ui.close();
                                }
                            });
                        });
                    }
                }
                if !self.hosts.hosts.is_empty() {
                    ui.add_space(17.0);
                    ui.horizontal(|ui| {
                        ui.add_space(10.0);
                        ui.label(design::caption("Máy chủ"));
                    });
                    ui.add_space(4.0);
                    let mut hosts: Vec<&Host> = self.hosts.hosts.iter().collect();
                    hosts.sort_by(|a, b| b.last_used.cmp(&a.last_used).then(a.title().cmp(b.title())));
                    for host in hosts {
                        ui.push_id(("host", host.id), |ui| {
                            let response = design::list_row(
                                ui,
                                host.title(),
                                false,
                                Some(hue(&host.address.to_lowercase()).gamma_multiply(0.7)),
                                None,
                                33.0,
                            )
                            .on_hover_text(host.target());
                            if response.clicked() {
                                acts.push(Act::Open(host.id));
                            }
                            host_menu(&response, host.id, &mut acts);
                        });
                    }
                }
            });
        for act in acts {
            self.apply(act, ctx);
        }
    }

    // ───────────────────────────── Main area ─────────────────────────────

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.poll(ctx);
        let palette = design::colors(ctx);
        let mut acts = Vec::new();

        egui::TopBottomPanel::top("ssh-tabs")
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin::symmetric(12, 8)))
            .show_separator_line(true)
            .show_inside(ui, |ui| self.tab_strip(ui, &mut acts));

        let active = self.active.and_then(|id| self.tabs.iter().position(|tab| tab.id == id));
        match active {
            None => {
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(palette.canvas))
                    .show_inside(ui, |ui| self.home(ui, &mut acts));
            }
            Some(index) => self.session(ui, ctx, index, &mut acts),
        }
        for act in acts {
            self.apply(act, ctx);
        }

        self.host_key_dialog(ctx);
        self.secret_dialog(ctx);
        self.editor_dialog(ctx);
        self.remove_dialog(ctx);
        if let Some((kind, text)) = self.notice.clone() {
            egui::Area::new(egui::Id::new("ssh-notice"))
                .order(egui::Order::Foreground)
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -22.0))
                .show(ctx, |ui| {
                    design::panel(ctx)
                        .shadow(design::soft_shadow())
                        .inner_margin(Margin::same(4))
                        .show(ui, |ui| {
                            ui.set_max_width(440.0);
                            if design::feedback(ui, kind, &text, true) {
                                self.notice = None;
                            }
                        });
                });
        }
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            // Home tab.
            let home = self.active.is_none();
            let (rect, response) = ui.allocate_exact_size(vec2(112.0, 30.0), Sense::click());
            paint_tab(ui, rect, home, response.hovered());
            design::paint_icon(
                ui.painter(),
                Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(15.0, 15.0)),
                Icon::Grid,
                if home { palette.accent } else { palette.muted },
            );
            ui.painter().text(
                pos2(rect.left() + 32.0, rect.center().y),
                Align2::LEFT_CENTER,
                "Máy chủ",
                if home { design::medium_font(13.0) } else { design::font(13.0) },
                if home { palette.ink } else { palette.muted },
            );
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                acts.push(Act::Activate(None));
            }
            if !self.tabs.is_empty() {
                let (sep, _) = ui.allocate_exact_size(vec2(9.0, 30.0), Sense::hover());
                ui.painter().vline(sep.center().x, sep.y_range().shrink(7.0), Stroke::new(1.0_f32, palette.border));
            }
            egui::ScrollArea::horizontal()
                .id_salt("ssh-tab-scroll")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for tab in &self.tabs {
                            let title = self
                                .hosts
                                .get(tab.host)
                                .map(|host| host.title().to_owned())
                                .unwrap_or_else(|| "Máy chủ đã xoá".into());
                            let active = self.active == Some(tab.id);
                            let text_width = ui.fonts(|f| {
                                f.layout_no_wrap(title.clone(), design::font(13.0), palette.ink).size().x
                            });
                            let width = (text_width + 62.0).clamp(120.0, 230.0);
                            let (rect, response) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
                            let close_rect = Rect::from_center_size(
                                pos2(rect.right() - 15.0, rect.center().y),
                                vec2(20.0, 20.0),
                            );
                            let close = ui.interact(close_rect, ui.id().with(("close", tab.id)), Sense::click());
                            paint_tab(ui, rect, active, response.hovered() || close.hovered());
                            let dot = state_color(&tab.state, palette);
                            let pulse = matches!(tab.state, State::Connecting(_));
                            let alpha = if pulse {
                                ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
                                0.45 + 0.55 * ((ui.input(|i| i.time) * 4.0).sin() * 0.5 + 0.5) as f32
                            } else {
                                1.0
                            };
                            ui.painter().circle_filled(
                                pos2(rect.left() + 15.0, rect.center().y),
                                3.5,
                                dot.gamma_multiply(alpha),
                            );
                            let galley = truncate(
                                ui,
                                &title,
                                if active { design::medium_font(13.0) } else { design::font(13.0) },
                                if active { palette.ink } else { palette.muted },
                                width - 58.0,
                            );
                            ui.painter().galley(
                                pos2(rect.left() + 27.0, rect.center().y - galley.size().y / 2.0),
                                galley,
                                palette.ink,
                            );
                            if active || response.hovered() || close.hovered() {
                                if close.hovered() {
                                    ui.painter().rect_filled(close_rect, 5, palette.hover);
                                }
                                design::paint_icon(
                                    ui.painter(),
                                    close_rect.shrink(5.0),
                                    Icon::Close,
                                    if close.hovered() { palette.ink } else { palette.faint },
                                );
                            }
                            if close.clicked() || response.middle_clicked() {
                                acts.push(Act::CloseTab(tab.id));
                            } else if response.clicked() {
                                acts.push(Act::Activate(Some(tab.id)));
                            }
                            response.on_hover_text(
                                self.hosts.get(tab.host).map(|h| h.target()).unwrap_or_default(),
                            );
                        }
                    });
                });
        });
    }

    fn home(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        if self.hosts.hosts.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.28).max(40.0));
                let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                ui.painter().rect_filled(rect, 18, palette.accent_soft);
                design::paint_icon(ui.painter(), rect.shrink(16.0), Icon::Server, palette.accent);
                ui.add_space(16.0);
                ui.label(design::headline("Chưa có máy chủ nào", 20.0));
                ui.add_space(18.0);
                if ui.add(design::primary(ui.ctx(), "Thêm máy chủ")).clicked() {
                    acts.push(Act::New);
                }
            });
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("ssh-home")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin {
                        left: 28,
                        right: 28,
                        top: 24,
                        bottom: 28,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.label(design::headline("Máy chủ", 24.0));
                                ui.label(design::note(format!("{} máy chủ", self.hosts.hosts.len())));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.add(design::primary(ui.ctx(), "Máy chủ mới")).clicked() {
                                    acts.push(Act::New);
                                }
                                search_box(ui, &mut self.search, 240.0);
                            });
                        });
                        ui.add_space(22.0);

                        let query = self.search.clone();
                        let mut groups: Vec<Option<String>> =
                            self.hosts.groups().into_iter().map(Some).collect();
                        groups.push(None);
                        let grouped = groups.len() > 1;
                        let mut shown = 0;
                        for group in groups {
                            let mut members: Vec<&Host> = self
                                .hosts
                                .hosts
                                .iter()
                                .filter(|host| {
                                    let name = host.group.trim();
                                    match &group {
                                        Some(group) => name.eq_ignore_ascii_case(group),
                                        None => name.is_empty(),
                                    }
                                })
                                .filter(|host| host.matches(&query))
                                .collect();
                            if members.is_empty() {
                                continue;
                            }
                            members.sort_by_key(|host| host.title().to_lowercase());
                            shown += members.len();
                            if grouped {
                                ui.horizontal(|ui| {
                                    ui.label(design::caption(
                                        group.as_deref().unwrap_or("Chưa phân nhóm").to_uppercase(),
                                    ));
                                    ui.label(design::caption(members.len().to_string()));
                                });
                                ui.add_space(8.0);
                            }
                            self.grid(ui, &members, acts);
                            ui.add_space(24.0);
                        }
                        if shown == 0 {
                            ui.add_space(30.0);
                            ui.vertical_centered(|ui| {
                                ui.label(design::note(format!("Không có máy chủ nào khớp “{query}”.")));
                            });
                        }
                    });
            });
    }

    fn grid(&self, ui: &mut egui::Ui, members: &[&Host], acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        let gap = 12.0;
        let width = ui.available_width();
        let columns = ((width + gap) / (250.0 + gap)).floor().max(1.0) as usize;
        let card_w = ((width - gap * (columns - 1) as f32) / columns as f32).floor();
        let card_h = 74.0;
        for row in members.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for host in row {
                    let (rect, response) = ui.allocate_exact_size(vec2(card_w, card_h), Sense::click());
                    // Always registered, drawn only while the card is in use. The
                    // button takes the hover from the card below it, so creating it
                    // only on card hover would make it flicker and miss clicks.
                    let button = Rect::from_center_size(pos2(rect.right() - 24.0, rect.center().y), vec2(28.0, 28.0));
                    let edit = ui.interact(button, ui.id().with(("ssh-host-edit", host.id)), Sense::click());
                    edit.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Sửa máy chủ"));
                    let edit_active = edit.hovered() || edit.has_focus();
                    let hovered = response.hovered() || edit_active || response.context_menu_opened();
                    let t = ui.ctx().animate_bool_with_time(response.id.with("hover"), hovered, 0.12);
                    if t > 0.0 {
                        let shadow = design::soft_shadow();
                        ui.painter().add(shadow.as_shape(rect, 12));
                    }
                    ui.painter().rect(
                        rect,
                        12,
                        palette.card,
                        Stroke::new(1.0_f32, if hovered { palette.border_strong } else { palette.border }),
                        egui::StrokeKind::Inside,
                    );
                    let icon = Rect::from_min_size(pos2(rect.left() + 14.0, rect.center().y - 21.0), vec2(42.0, 42.0));
                    avatar(ui, icon, host);
                    let text_left = icon.right() + 12.0;
                    let text_width = rect.right() - text_left - if hovered { 44.0 } else { 16.0 };
                    let title = truncate(ui, host.title(), design::medium_font(14.0), palette.ink, text_width);
                    ui.painter().galley(pos2(text_left, rect.center().y - 18.0), title, palette.ink);
                    let auth = match host.auth {
                        Auth::Password => "mật khẩu",
                        Auth::Key => "khoá SSH",
                        Auth::Agent => "ssh-agent",
                    };
                    let subtitle = truncate(
                        ui,
                        &format!("{} · {auth}", host.target()),
                        design::font(12.5),
                        palette.faint,
                        text_width,
                    );
                    ui.painter().galley(pos2(text_left, rect.center().y + 3.0), subtitle, palette.faint);
                    if let Some(tab) = self.tabs.iter().find(|tab| tab.host == host.id && tab.live()) {
                        ui.painter().circle_filled(
                            pos2(icon.right() - 3.0, icon.bottom() - 3.0),
                            5.5,
                            palette.card,
                        );
                        ui.painter().circle_filled(
                            pos2(icon.right() - 3.0, icon.bottom() - 3.0),
                            3.8,
                            state_color(&tab.state, palette),
                        );
                    }
                    if hovered {
                        if edit_active {
                            ui.painter().rect_filled(button, design::RADIUS, palette.hover);
                        }
                        design::paint_icon(ui.painter(), button.shrink(6.0), Icon::Edit, if edit_active { palette.ink } else { palette.muted });
                    }
                    let edit = edit.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Sửa máy chủ");
                    if edit.clicked() {
                        acts.push(Act::Edit(host.id));
                    } else if response.clicked() {
                        acts.push(Act::Open(host.id));
                    }
                    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                    host_menu(&response, host.id, acts);
                }
            });
            ui.add_space(gap);
        }
    }

    fn session(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, index: usize, acts: &mut Vec<Act>) {
        let palette = design::colors(ctx);
        let dark = ctx.theme() == egui::Theme::Dark;
        let theme = Theme::new(dark);
        let host = self.hosts.get(self.tabs[index].host).cloned().unwrap_or_default();

        // Toolbar: host, mode switch and connection actions.
        egui::TopBottomPanel::top("ssh-session-bar")
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin::symmetric(16, 8)))
            .show_separator_line(true)
            .show_inside(ui, |ui| {
                let tab = &mut self.tabs[index];
                ui.horizontal(|ui| {
                    ui.set_min_height(design::CONTROL);
                    let (icon, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                    avatar(ui, icon, &host);
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(design::medium(host.title(), 13.5));
                        let (status, color) = match &tab.state {
                            State::Ready => (format!("{} · đã kết nối", host.target()), palette.success),
                            State::Connecting(text) => (format!("{} · {text}", host.target()), palette.muted),
                            State::Failed(_) => (format!("{} · lỗi kết nối", host.target()), palette.accent),
                            State::Closed => (format!("{} · đã ngắt", host.target()), palette.faint),
                        };
                        ui.label(RichText::new(status).size(11.5).color(color));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if tab.live() {
                            if design::icon_button(ui, Icon::Close, "Ngắt kết nối", true).clicked() {
                                tab.close();
                                tab.state = State::Closed;
                            }
                        } else if design::refresh_button(ui, "Kết nối lại", false).clicked() {
                            acts.push(Act::Reconnect(tab.id));
                        }
                        if design::icon_button(ui, Icon::Edit, "Sửa máy chủ", true).clicked() {
                            acts.push(Act::Edit(host.id));
                        }
                        ui.add_space(8.0);
                        // Right-to-left row: listed last-first so Terminal reads first.
                        let options = [(true, "Tệp · SFTP"), (false, "Terminal")];
                        if let Some(files) = design::segmented(ui, &options, tab.files, true) {
                            tab.files = files;
                            tab.focus = !files;
                        }
                    });
                });
            });

        let tab = &mut self.tabs[index];
        let fill = if tab.files { palette.canvas } else { theme.background };
        egui::CentralPanel::default()
            .frame(Frame::new().fill(fill))
            .show_inside(ui, |ui| {
                if !tab.ever_ready || (matches!(tab.state, State::Failed(_)) && !tab.files) {
                    status_card(ui, tab, &host, acts);
                    return;
                }
                if tab.files {
                    Frame::new().inner_margin(Margin::same(14)).show(ui, |ui| {
                        match (&mut tab.sftp, &tab.session) {
                            (Some(browser), _) => browser.show(ui, &host.target()),
                            (None, Some(session)) => {
                                tab.sftp = Some(sftp::Browser::new(session.clone(), &host.remote_dir, ctx));
                            }
                            (None, None) => {
                                ui.vertical_centered(|ui| {
                                    ui.add_space(60.0);
                                    ui.label(design::note("Kết nối lại để duyệt tệp trên máy chủ."));
                                    ui.add_space(10.0);
                                    if ui.add(design::primary(ctx, "Kết nối lại")).clicked() {
                                        acts.push(Act::Reconnect(tab.id));
                                    }
                                });
                            }
                        }
                    });
                    return;
                }
                terminal(ui, ctx, tab, &host, &theme, dark, &mut self.vault, &self.history, acts);
            });
    }

    // ───────────────────────────── Dialogs ─────────────────────────────

    fn host_key_dialog(&mut self, ctx: &egui::Context) {
        let Some(index) = self.tabs.iter().position(|tab| tab.host_key.is_some()) else {
            return;
        };
        let answer = host_key_modal(ctx, self.tabs[index].host_key.as_ref().expect("question"));
        if let Some(trust) = answer {
            if let Some(question) = self.tabs[index].host_key.take() {
                let _ = question.reply.send(trust);
            }
        }
    }

    fn secret_dialog(&mut self, ctx: &egui::Context) {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.secret.is_some() && tab.host_key.is_none())
        else {
            return;
        };
        let host_id = self.tabs[index].host;
        let action = secret_modal(ctx, self.tabs[index].secret.as_mut().expect("prompt"));
        match action {
            Some(SecretAction::Submit) => {
                let prompt = self.tabs[index].secret.take().expect("prompt");
                let answer = Zeroizing::new(prompt.input.clone());
                if prompt.save && prompt.question.kind != SecretKind::Other {
                    self.remember_secret(host_id, prompt.question.kind, &prompt.input);
                }
                answer_secret(prompt, Some(answer));
            }
            Some(SecretAction::Cancel) => {
                if let Some(prompt) = self.tabs[index].secret.take() {
                    answer_secret(prompt, None);
                }
            }
            None => {}
        }
    }

    /// Saves a password / passphrase typed at a login prompt into the vault.
    pub fn remember_secret(&mut self, host_id: u64, kind: SecretKind, value: &str) {
        match self.secret(host_id) {
            Ok(mut secret) => {
                match kind {
                    SecretKind::Password => {
                        secret.password.zeroize();
                        secret.password = value.to_owned();
                    }
                    _ => {
                        secret.passphrase.zeroize();
                        secret.passphrase = value.to_owned();
                    }
                }
                match self.vault.set(host_id, &secret) {
                    Ok(()) => {
                        if kind == SecretKind::Password {
                            if let Some(host) = self.hosts.get_mut(host_id) {
                                host.saved_password = true;
                            }
                            self.save_hosts();
                        }
                    }
                    Err(error) => self.notice = Some((Feedback::Error, error)),
                }
            }
            Err(error) => self.notice = Some((Feedback::Error, error)),
        }
    }

    /// Saved SSH hosts for pickers elsewhere (database tunnels): (id, title, user@host).
    pub fn host_choices(&self) -> Vec<(u64, String, String)> {
        let mut hosts: Vec<(u64, String, String)> = self
            .hosts
            .hosts
            .iter()
            .map(|host| (host.id, host.title().to_owned(), host.target()))
            .collect();
        hosts.sort_by_key(|(_, title, _)| title.to_lowercase());
        hosts
    }

    /// Everything a tunnel needs to log in to a saved host.
    pub fn tunnel_target(&mut self, host_id: u64) -> Result<Target, String> {
        let host = self
            .hosts
            .get(host_id)
            .cloned()
            .ok_or_else(|| "Máy chủ SSH của kết nối này đã bị xoá.".to_owned())?;
        let secret = self.secret(host_id)?;
        Ok(Target {
            address: host.address,
            port: host.port,
            user: host.user,
            auth: host.auth,
            secret,
            known: self.hosts.known.clone(),
            cols: 80,
            rows: 24,
        })
    }

    pub fn trust_key(&mut self, known: hosts::KnownHost) {
        self.hosts.trust(known);
        self.save_hosts();
    }

    fn remove_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.remove else {
            return;
        };
        let palette = design::colors(ctx);
        let title = self.hosts.get(id).map(|h| h.title().to_owned()).unwrap_or_default();
        let mut confirm = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::new("ssh-remove"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(design::headline("Xoá máy chủ?", 18.0));
                ui.add_space(4.0);
                ui.label(design::note(format!(
                    "“{title}” cùng mật khẩu và khoá đã lưu sẽ bị xoá khỏi Map AI. Không thể hoàn tác."
                )));
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(design::primary(ctx, "Xoá").fill(palette.action)).clicked() {
                            confirm = true;
                        }
                        if ui.add(design::secondary("Huỷ")).clicked() {
                            cancel = true;
                        }
                    });
                });
            });
        if confirm {
            let tabs: Vec<u64> = self.tabs.iter().filter(|t| t.host == id).map(|t| t.id).collect();
            for tab in tabs {
                self.close_tab(tab);
            }
            if let Err(error) = self.vault.remove(id) {
                self.notice = Some((Feedback::Error, error));
            }
            self.hosts.remove(id);
            self.history.forget(id);
            self.save_hosts();
            self.remove = None;
        } else if cancel || modal.should_close() {
            self.remove = None;
        }
    }

    fn editor_dialog(&mut self, ctx: &egui::Context) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let palette = design::colors(ctx);
        let groups = self.hosts.groups();
        let mut save = false;
        let mut connect = false;
        let mut cancel = false;
        let mut pick = false;
        let modal = egui::Modal::new(egui::Id::new("ssh-editor"))
            .frame(design::dialog(ctx).inner_margin(Margin::same(0)))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(540.0);
                Frame::new().inner_margin(Margin { left: 24, right: 24, top: 22, bottom: 6 }).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (icon, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                        if editor.host.address.trim().is_empty() {
                            ui.painter().rect_filled(icon, 10, palette.accent_soft);
                            design::paint_icon(ui.painter(), icon.shrink(9.0), Icon::Server, palette.accent);
                        } else {
                            avatar(ui, icon, &editor.host);
                        }
                        ui.add_space(4.0);
                        ui.label(design::headline(
                            if editor.host.id == 0 { "Máy chủ mới" } else { "Sửa máy chủ" },
                            18.0,
                        ));
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                            if design::icon_button(ui, Icon::Close, "Đóng", true).clicked() {
                                cancel = true;
                            }
                        });
                    });
                });
                design::divider(ui);
                egui::ScrollArea::vertical()
                    .max_height((ctx.screen_rect().height() - 220.0).max(240.0))
                    .show(ui, |ui| {
                        Frame::new().inner_margin(Margin::symmetric(24, 18)).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            let full = ui.available_width();
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                let half = (full - 12.0) / 2.0;
                                field(ui, "Tên hiển thị", half, |ui, width| {
                                    ui.add(input(&mut editor.host.label, "Ví dụ: Production API", width));
                                });
                                field(ui, "Nhóm", half, |ui, width| {
                                    ui.add(input(&mut editor.host.group, "Ví dụ: Công ty", width));
                                });
                            });
                            if !groups.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                    let left = (full - 12.0) / 2.0 + 12.0;
                                    ui.add_space(left);
                                    for group in groups.iter().take(6) {
                                        let active = editor.host.group.trim().eq_ignore_ascii_case(group);
                                        let chip = egui::Button::new(
                                            RichText::new(group).size(12.0).color(if active { palette.accent } else { palette.muted }),
                                        )
                                        .fill(if active { palette.accent_soft } else { palette.side })
                                        .stroke(Stroke::NONE)
                                        .corner_radius(7)
                                        .min_size(vec2(0.0, 22.0));
                                        if ui.add(chip).clicked() {
                                            editor.host.group = group.clone();
                                        }
                                    }
                                });
                            }
                            ui.add_space(6.0);
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                let port_w = 92.0;
                                field(ui, "Địa chỉ", full - port_w - 12.0, |ui, width| {
                                    ui.add(input(&mut editor.host.address, "IP hoặc tên miền, ví dụ 10.0.0.12", width));
                                });
                                field(ui, "Cổng", port_w, |ui, width| {
                                    ui.add(input(&mut editor.port, "22", width));
                                });
                            });
                            ui.add_space(6.0);
                            field(ui, "Tên đăng nhập", full, |ui, width| {
                                ui.add(input(&mut editor.host.user, "Ví dụ: root hoặc ubuntu", width));
                            });
                            ui.add_space(10.0);
                            ui.label(design::caption("Xác thực"));
                            let options = [
                                (Auth::Password, "Mật khẩu"),
                                (Auth::Key, "Khoá SSH"),
                                (Auth::Agent, "ssh-agent"),
                            ];
                            if let Some(auth) = design::segmented(ui, &options, editor.host.auth, true) {
                                editor.host.auth = auth;
                            }
                            ui.add_space(6.0);
                            match editor.host.auth {
                                Auth::Key => {
                                    // One aligned row: key icon, name, pick button.
                                    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                                    ui.painter().rect_filled(row, 10, palette.side);
                                    let chosen = !editor.key.is_empty() || editor.has_key;
                                    design::paint_icon(
                                        ui.painter(),
                                        Rect::from_center_size(pos2(row.left() + 22.0, row.center().y), vec2(16.0, 16.0)),
                                        Icon::Key,
                                        if chosen { palette.accent } else { palette.faint },
                                    );
                                    let label = if chosen { "Đổi khoá…" } else { "Chọn tệp khoá…" };
                                    let button_w = ui.fonts(|f| f.layout_no_wrap(label.into(), design::font(13.5), palette.ink).size().x) + 28.0;
                                    let name = if !chosen {
                                        "Chưa chọn khoá"
                                    } else if editor.host.key_name.is_empty() {
                                        "Khoá đã dán"
                                    } else {
                                        editor.host.key_name.as_str()
                                    };
                                    let galley = truncate(
                                        ui,
                                        name,
                                        if chosen { design::medium_font(13.0) } else { design::font(13.0) },
                                        if chosen { palette.ink } else { palette.muted },
                                        row.width() - 44.0 - button_w - 20.0,
                                    );
                                    ui.painter().galley(
                                        pos2(row.left() + 40.0, row.center().y - galley.size().y / 2.0),
                                        galley,
                                        palette.ink,
                                    );
                                    let button = Rect::from_min_max(
                                        pos2(row.right() - 8.0 - button_w, row.center().y - design::CONTROL / 2.0),
                                        pos2(row.right() - 8.0, row.center().y + design::CONTROL / 2.0),
                                    );
                                    if ui
                                        .put(button, design::secondary(label).wrap_mode(egui::TextWrapMode::Extend))
                                        .clicked()
                                    {
                                        pick = true;
                                    }
                                    ui.add_space(2.0);
                                    let toggle = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(if editor.paste_key { "Ẩn ô dán khoá" } else { "Hoặc dán nội dung khoá" })
                                                    .size(12.5)
                                                    .color(palette.accent),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                                    if toggle.clicked() {
                                        editor.paste_key = !editor.paste_key;
                                    }
                                    if editor.paste_key {
                                        let before = editor.key.len();
                                        ui.add(
                                            TextEdit::multiline(&mut editor.key)
                                                .hint_text("-----BEGIN OPENSSH PRIVATE KEY-----")
                                                .font(egui::FontId::monospace(11.5))
                                                .desired_rows(4)
                                                .desired_width(f32::INFINITY),
                                        );
                                        if editor.key.len() != before {
                                            editor.host.key_name.clear();
                                        }
                                    }
                                    ui.add_space(4.0);
                                    field(ui, "Passphrase của khoá (nếu có)", full, |ui, width| {
                                        let hint = if editor.has_key { "Để trống nếu giữ nguyên" } else { "Không bắt buộc" };
                                        ui.add(input(&mut editor.passphrase, hint, width).password(true));
                                    });
                                }
                                Auth::Agent => {}
                                Auth::Password => {}
                            }
                            ui.add_space(4.0);
                            let label = if editor.host.auth == Auth::Password {
                                "Mật khẩu"
                            } else {
                                "Mật khẩu (dùng cho sudo, không bắt buộc)"
                            };
                            field(ui, label, full, |ui, width| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let hint = if editor.has_password && !editor.clear_password {
                                        "Đã lưu · để trống nếu giữ nguyên"
                                    } else {
                                        "Mật khẩu đăng nhập"
                                    };
                                    ui.add(input(&mut editor.password, hint, width - 32.0).password(!editor.reveal));
                                    if design::icon_button(ui, Icon::Eye, if editor.reveal { "Ẩn" } else { "Hiện" }, true).clicked() {
                                        editor.reveal = !editor.reveal;
                                    }
                                });
                            });
                            if editor.has_password && editor.password.is_empty() {
                                let text = if editor.clear_password { "Giữ mật khẩu đã lưu" } else { "Xoá mật khẩu đã lưu" };
                                if ui.add(design::quiet(text)).clicked() {
                                    editor.clear_password = !editor.clear_password;
                                }
                            }
                            ui.add_space(8.0);
                            field(ui, "Thư mục mở đầu trong SFTP (không bắt buộc)", full, |ui, width| {
                                ui.add(input(&mut editor.host.remote_dir, "Mặc định: thư mục home", width));
                            });
                            if let Some(error) = editor.error.clone() {
                                ui.add_space(8.0);
                                if design::feedback(ui, Feedback::Error, &error, true) {
                                    editor.error = None;
                                }
                            }
                        });
                    });
                design::divider(ui);
                Frame::new().inner_margin(Margin::symmetric(24, 14)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(design::primary(ctx, "Lưu và kết nối")).clicked() {
                                save = true;
                                connect = true;
                            }
                            if ui.add(design::secondary("Lưu")).clicked() {
                                save = true;
                            }
                            if ui.add(design::quiet("Huỷ")).clicked() {
                                cancel = true;
                            }
                        });
                    });
                });
            });
        if modal.should_close() && !save {
            cancel = true;
        }
        if pick && self.picking_key.is_none() {
            let (send, receive) = std_mpsc::channel();
            self.picking_key = Some(receive);
            let ctx = ctx.clone();
            crate::run::choose_path(crate::run::Picker::SshKey, move |result| {
                let _ = send.send(result);
                ctx.request_repaint();
            });
        }
        if cancel {
            self.editor = None;
            return;
        }
        if save {
            match self.save_editor() {
                Ok(id) => {
                    self.editor = None;
                    if connect {
                        self.open(id, false, false, ctx);
                    }
                }
                Err(error) => {
                    if let Some(editor) = self.editor.as_mut() {
                        editor.error = Some(error);
                    }
                }
            }
        }
    }

    fn save_editor(&mut self) -> Result<u64, String> {
        let editor = self.editor.as_mut().ok_or("")?;
        editor.host.address = editor.host.address.trim().to_owned();
        editor.host.user = editor.host.user.trim().to_owned();
        editor.host.label = editor.host.label.trim().to_owned();
        editor.host.group = editor.host.group.trim().to_owned();
        // `user@host` typed into the address field is split for convenience.
        if editor.host.user.is_empty() {
            if let Some((user, address)) = editor.host.address.clone().split_once('@') {
                editor.host.user = user.to_owned();
                editor.host.address = address.to_owned();
            }
        }
        if editor.host.address.is_empty() {
            return Err("Nhập địa chỉ máy chủ.".into());
        }
        if editor.host.address.contains(char::is_whitespace) {
            return Err("Địa chỉ máy chủ không được chứa khoảng trắng.".into());
        }
        let port: u16 = editor
            .port
            .trim()
            .parse()
            .ok()
            .filter(|port| *port > 0)
            .ok_or("Cổng phải là số từ 1 đến 65535.")?;
        editor.host.port = port;
        if editor.host.user.is_empty() {
            return Err("Nhập tên đăng nhập.".into());
        }
        if editor.host.auth == Auth::Key {
            if editor.key.trim().is_empty() && !editor.has_key {
                return Err("Chọn tệp khoá SSH hoặc dán nội dung khoá.".into());
            }
            if !editor.key.trim().is_empty() {
                check_key(&editor.key)?;
            }
        }
        let id = editor.host.id;
        let mut secret = if id != 0 && self.vault.has(id) {
            self.vault.get(id)?.unwrap_or_default()
        } else {
            Secret::default()
        };
        let editor = self.editor.as_mut().ok_or("")?;
        if !editor.password.is_empty() {
            secret.password.zeroize();
            secret.password = editor.password.clone();
        } else if editor.clear_password {
            secret.password.zeroize();
            secret.password.clear();
        }
        if !editor.key.trim().is_empty() {
            secret.key.zeroize();
            secret.key = editor.key.trim().to_owned() + "\n";
            secret.passphrase.zeroize();
            secret.passphrase = editor.passphrase.clone();
        } else if !editor.passphrase.is_empty() {
            secret.passphrase.zeroize();
            secret.passphrase = editor.passphrase.clone();
        }
        let mut host = editor.host.clone();
        host.saved_password = !secret.password.is_empty();
        let id = self.hosts.upsert(host);
        self.vault.set(id, &secret)?;
        self.hosts.save()?;
        Ok(id)
    }
}

/// Asks the user to trust a server key. `Some(true)` = trust, `Some(false)` = cancel.
pub fn host_key_modal(ctx: &egui::Context, question: &HostKeyQuestion) -> Option<bool> {
    let palette = design::colors(ctx);
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new("ssh-host-key"))
        .frame(design::dialog(ctx))
        .backdrop_color(design::backdrop())
        .show(ctx, |ui| {
            ui.set_width(460.0);
            let (title, body) = if question.changed {
                (
                    "Khoá của máy chủ đã thay đổi",
                    format!(
                        "{} đang dùng khoá khác với khoá bạn tin cậy trước đây. Có thể máy chủ vừa cài lại — hoặc kết nối đang bị chặn giữa đường. Chỉ tiếp tục khi bạn chắc chắn.",
                        question.address
                    ),
                )
            } else {
                (
                    "Kết nối lần đầu",
                    format!(
                        "Map AI chưa từng kết nối tới {}. So khớp dấu vân tay dưới đây với máy chủ trước khi tin cậy.",
                        question.address
                    ),
                )
            };
            ui.horizontal(|ui| {
                let (icon, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                ui.painter().rect_filled(icon, 10, palette.accent_soft);
                design::paint_icon(ui.painter(), icon.shrink(9.0), Icon::Key, palette.accent);
                ui.add_space(4.0);
                ui.label(design::headline(title, 18.0));
            });
            ui.add_space(10.0);
            ui.label(RichText::new(body).size(13.0).color(if question.changed {
                palette.accent
            } else {
                palette.muted
            }));
            ui.add_space(12.0);
            Frame::new()
                .fill(palette.code_bg)
                .corner_radius(10)
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(design::caption(format!(
                        "{} · cổng {}",
                        question.algorithm, question.port
                    )));
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&question.fingerprint)
                                .font(egui::FontId::monospace(12.5))
                                .color(palette.ink),
                        )
                        .wrap(),
                    );
                });
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if question.changed { "Vẫn tin cậy" } else { "Tin cậy và kết nối" };
                    if ui.add(design::primary(ctx, label)).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(design::secondary("Huỷ")).clicked() {
                        answer = Some(false);
                    }
                });
            });
        });
    if modal.should_close() && answer.is_none() {
        answer = Some(false);
    }
    answer
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SecretAction {
    Submit,
    Cancel,
}

/// Password / passphrase / one-time-code prompt raised during an SSH login.
pub fn secret_modal(ctx: &egui::Context, prompt: &mut SecretPrompt) -> Option<SecretAction> {
    let palette = design::colors(ctx);
    let mut submit = false;
    let mut cancel = false;
    let kind = prompt.question.kind;
    let modal = egui::Modal::new(egui::Id::new("ssh-secret"))
        .frame(design::dialog(ctx))
        .backdrop_color(design::backdrop())
        .show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(design::headline(
                match kind {
                    SecretKind::Password => "Nhập mật khẩu",
                    SecretKind::Passphrase => "Mở khoá SSH",
                    SecretKind::Other => "Xác thực bổ sung",
                },
                18.0,
            ));
            ui.add_space(2.0);
            ui.label(design::note(prompt.question.prompt.clone()));
            ui.add_space(14.0);
            let hidden = !prompt.question.echo && !prompt.reveal;
            ui.horizontal(|ui| {
                let edit = ui.add(
                    TextEdit::singleline(&mut prompt.input)
                        .password(hidden)
                        .desired_width(ui.available_width() - 36.0)
                        .margin(vec2(10.0, 8.0)),
                );
                if !edit.has_focus() && !edit.lost_focus() {
                    edit.request_focus();
                }
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                if !prompt.question.echo
                    && design::icon_button(ui, Icon::Eye, if prompt.reveal { "Ẩn" } else { "Hiện" }, true)
                        .clicked()
                {
                    prompt.reveal = !prompt.reveal;
                }
            });
            if kind != SecretKind::Other {
                ui.add_space(8.0);
                design::checkbox(ui, &mut prompt.save, "Lưu vào vault (mã hoá) để lần sau không phải nhập");
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(design::primary(ctx, "Tiếp tục")).clicked() {
                        submit = true;
                    }
                    if ui.add(design::secondary("Huỷ")).clicked() {
                        cancel = true;
                    }
                });
            });
            let _ = palette;
        });
    if modal.should_close() {
        cancel = true;
    }
    if submit {
        Some(SecretAction::Submit)
    } else if cancel {
        Some(SecretAction::Cancel)
    } else {
        None
    }
}

/// Sends the answer back to the connection task. The prompt wipes its input
/// on drop, so the reply sender is swapped out instead of moved.
pub fn answer_secret(mut prompt: SecretPrompt, answer: Option<Zeroizing<String>>) {
    let (placeholder, _) = tokio::sync::oneshot::channel();
    let reply = std::mem::replace(&mut prompt.question.reply, placeholder);
    let _ = reply.send(answer);
}

/// Validates pasted or picked key text without keeping the parsed key.
fn check_key(text: &str) -> Result<(), String> {
    if text.contains("PUBLIC KEY") || text.trim_start().starts_with("ssh-") {
        return Err("Đây là khoá công khai (.pub). Hãy chọn tệp khoá riêng tư, ví dụ id_ed25519.".into());
    }
    match russh::keys::decode_secret_key(text, None) {
        Ok(_) | Err(russh::keys::Error::KeyIsEncrypted) => Ok(()),
        Err(_) => Err("Không đọc được khoá riêng tư này (hỗ trợ OpenSSH, PEM và PuTTY).".into()),
    }
}

fn state_color(state: &State, palette: &design::Palette) -> Color32 {
    match state {
        State::Ready => palette.success,
        State::Connecting(_) => palette.warning,
        State::Failed(_) => palette.accent,
        State::Closed => palette.border_strong,
    }
}

fn paint_tab(ui: &egui::Ui, rect: Rect, active: bool, hovered: bool) {
    let palette = design::colors(ui.ctx());
    if active {
        ui.painter().rect(
            rect,
            8,
            palette.card,
            Stroke::new(1.0_f32, palette.border),
            egui::StrokeKind::Inside,
        );
    } else if hovered {
        ui.painter().rect_filled(rect, 8, palette.hover);
    }
}

fn host_menu(response: &egui::Response, id: u64, acts: &mut Vec<Act>) {
    response.context_menu(|ui| {
        ui.set_min_width(200.0);
        let palette = design::colors(ui.ctx());
        for (label, act) in [
            ("Kết nối", Act::Open(id)),
            ("Mở thêm một phiên", Act::NewSession(id)),
            ("Mở trình quản lý tệp", Act::OpenFiles(id)),
        ] {
            if ui.add(design::quiet(label)).clicked() {
                acts.push(act);
                ui.close();
            }
        }
        ui.separator();
        for (label, act) in [
            ("Sửa", Act::Edit(id)),
            ("Nhân bản", Act::Duplicate(id)),
            ("Sao chép lệnh ssh", Act::CopyCommand(id)),
        ] {
            if ui.add(design::quiet(label)).clicked() {
                acts.push(act);
                ui.close();
            }
        }
        ui.separator();
        if ui
            .add(
                egui::Button::new(RichText::new("Xoá máy chủ").size(13.0).color(palette.accent))
                    .frame_when_inactive(false)
                    .min_size(vec2(0.0, 28.0)),
            )
            .clicked()
        {
            acts.push(Act::Remove(id));
            ui.close();
        }
    });
}

fn search_box(ui: &mut egui::Ui, text: &mut String, width: f32) {
    let palette = design::colors(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(width, design::CONTROL), Sense::hover());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let edit = child.add(
        TextEdit::singleline(text)
            .hint_text("Tìm máy chủ…")
            .desired_width(width)
            .margin(Margin { left: 32, right: 10, top: 8, bottom: 8 }),
    );
    design::paint_icon(
        ui.painter(),
        Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), vec2(14.0, 14.0)),
        Icon::Search,
        if edit.has_focus() { palette.ink } else { palette.faint },
    );
}

fn input<'a>(text: &'a mut String, hint: &str, width: f32) -> TextEdit<'a> {
    TextEdit::singleline(text)
        .hint_text(hint)
        .desired_width(width)
        .margin(vec2(10.0, 8.0))
}

fn field(ui: &mut egui::Ui, label: &str, width: f32, add: impl FnOnce(&mut egui::Ui, f32)) {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(design::caption(label));
        add(ui, width);
    });
}

fn status_card(ui: &mut egui::Ui, tab: &mut Tab, host: &Host, acts: &mut Vec<Act>) {
    let palette = design::colors(ui.ctx());
    let area = ui.max_rect();
    let card = Rect::from_center_size(area.center() - vec2(0.0, 30.0), vec2(380.0_f32.min(area.width() - 32.0), 210.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(card).layout(Layout::top_down(Align::Center)));
    design::panel(ui.ctx())
        .corner_radius(16)
        .shadow(design::soft_shadow())
        .inner_margin(Margin::symmetric(24, 22))
        .show(&mut child, |ui| {
            ui.set_width(card.width() - 48.0);
            ui.vertical_centered(|ui| {
                let (icon, _) = ui.allocate_exact_size(vec2(46.0, 46.0), Sense::hover());
                avatar(ui, icon, host);
                ui.add_space(10.0);
                ui.label(design::headline(host.title(), 17.0));
                ui.label(design::note(host.target()));
                ui.add_space(14.0);
                match &tab.state {
                    State::Connecting(text) => {
                        ui.horizontal(|ui| {
                            let text_w = ui.fonts(|f| f.layout_no_wrap(text.to_string(), design::font(13.0), palette.muted).size().x);
                            ui.add_space(((ui.available_width() - text_w - 22.0) / 2.0).max(0.0));
                            ui.add(egui::Spinner::new().size(14.0).color(palette.accent));
                            ui.label(RichText::new(*text).size(13.0).color(palette.muted));
                        });
                        ui.add_space(14.0);
                        if ui.add(design::secondary("Huỷ")).clicked() {
                            acts.push(Act::CloseTab(tab.id));
                        }
                    }
                    State::Failed(error) => {
                        ui.label(RichText::new(error).size(13.0).color(palette.accent));
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            let width = 96.0 + 120.0 + 8.0;
                            ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
                            if ui.add(design::secondary("Sửa máy chủ").min_size(vec2(120.0, design::CONTROL))).clicked() {
                                acts.push(Act::Edit(host.id));
                            }
                            if ui.add(design::primary(ui.ctx(), "Thử lại").min_size(vec2(96.0, design::CONTROL))).clicked() {
                                acts.push(Act::Reconnect(tab.id));
                            }
                        });
                    }
                    State::Closed => {
                        ui.label(design::note("Phiên đã đóng."));
                        ui.add_space(14.0);
                        if ui.add(design::primary(ui.ctx(), "Kết nối lại")).clicked() {
                            acts.push(Act::Reconnect(tab.id));
                        }
                    }
                    State::Ready => {}
                }
            });
        });
}

#[allow(clippy::too_many_arguments)]
fn terminal(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    tab: &mut Tab,
    host: &Host,
    theme: &Theme,
    dark: bool,
    vault: &mut Vault,
    history: &History,
    acts: &mut Vec<Act>,
) {
    let palette = design::colors(ctx);
    let id = egui::Id::new(("ssh-terminal", tab.id));
    if tab.focus {
        ctx.memory_mut(|memory| memory.request_focus(id));
        tab.focus = false;
    }
    let focused = ctx.memory(|memory| memory.has_focus(id));

    // Saved-password suggestion: Enter fills it in, Esc or typing dismisses.
    if tab.suggest && focused {
        let mut accept = false;
        let mut dismiss = false;
        ui.input_mut(|input| {
            input.events.retain(|event| match event {
                egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. } if modifiers.is_none() => {
                    accept = true;
                    false
                }
                egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } => {
                    dismiss = true;
                    false
                }
                egui::Event::Key { pressed: true, .. } | egui::Event::Text(_) | egui::Event::Paste(_) => {
                    dismiss = true;
                    true
                }
                _ => true,
            });
        });
        if accept {
            fill_password(tab, host, vault);
        } else if dismiss {
            tab.suggest = false;
        }
    }

    // Enter on a closed session reconnects (the terminal says so).
    if matches!(tab.state, State::Closed) && focused {
        let enter = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        if enter {
            acts.push(Act::Reconnect(tab.id));
        }
    }

    if matches!(tab.state, State::Ready) && focused {
        suggestion_keys(ui, tab);
    }

    if matches!(tab.state, State::Ready) {
        if focused {
            let events = ui.input(|input| input.events.clone());
            track_typing(tab, host.id, history, &events);
        }
    } else {
        tab.typing = None;
    }

    let frame = tab.view.show(ui, id, theme, dark);

    // Edge-triggered prompt detection: each new prompt opens the popup once.
    if matches!(tab.state, State::Ready) {
        let prompt = tab
            .view
            .shared
            .prompt_at_cursor()
            .filter(|prompt| prompt::is_password_prompt(&prompt.text))
            // Key passphrases and web credentials (`Password for 'https://…'`)
            // are not the server password.
            .filter(|prompt| {
                let text = prompt.text.to_lowercase();
                !text.contains("passphrase") && !text.contains("pass phrase") && !text.contains("://")
            })
            .filter(|prompt| match prompt::named_target(&prompt.text) {
                Some(target) => {
                    let (user, address) = target.split_once('@').unwrap_or(("", target));
                    address.eq_ignore_ascii_case(&host.address) && (user.is_empty() || user == host.user)
                }
                None => true,
            });
        match prompt {
            Some(prompt) if tab.last_prompt.as_ref() != Some(&prompt) => {
                tab.last_prompt = Some(prompt);
                tab.suggest = host.saved_password;
            }
            Some(_) => {}
            None => {
                tab.last_prompt = None;
                tab.suggest = false;
            }
        }
    }

    if tab.suggest && matches!(tab.state, State::Ready) {
        let area = frame.response.rect;
        let width = 300.0;
        let mut at = pos2(frame.cursor.left() - 8.0, frame.cursor.bottom() + 6.0);
        at.x = at.x.clamp(area.left() + 8.0, (area.right() - width - 8.0).max(area.left() + 8.0));
        if at.y + 70.0 > area.bottom() {
            at.y = frame.cursor.top() - 76.0;
        }
        egui::Area::new(egui::Id::new(("ssh-suggest", tab.id)))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ctx, |ui| {
                let response = Frame::new()
                    .fill(palette.card)
                    .stroke(Stroke::new(1.0_f32, palette.border))
                    .corner_radius(12)
                    .shadow(design::shadow())
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(width - 24.0);
                        ui.horizontal(|ui| {
                            let (icon, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                            ui.painter().rect_filled(icon, 9, palette.accent_soft);
                            design::paint_icon(ui.painter(), icon.shrink(8.0), Icon::Key, palette.accent);
                            ui.add_space(2.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(design::medium("Điền mật khẩu đã lưu", 13.5));
                                ui.label(RichText::new(format!("{}@{}", host.user, host.address)).size(11.5).color(palette.faint));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let (key, _) = ui.allocate_exact_size(vec2(58.0, 24.0), Sense::hover());
                                ui.painter().rect(key, 6, palette.side, Stroke::new(1.0_f32, palette.border_strong), egui::StrokeKind::Inside);
                                ui.painter().text(
                                    pos2(key.left() + 8.0, key.center().y),
                                    Align2::LEFT_CENTER,
                                    "Enter",
                                    design::medium_font(11.5),
                                    palette.muted,
                                );
                                // Return arrow, painted (the UI font has no ↵ glyph).
                                let x = key.right() - 9.0;
                                let y = key.center().y;
                                let pen = Stroke::new(1.3_f32, palette.muted);
                                ui.painter().line(vec![pos2(x, y - 4.0), pos2(x, y + 1.5), pos2(x - 7.0, y + 1.5)], pen);
                                ui.painter().line(vec![pos2(x - 4.5, y - 1.0), pos2(x - 7.0, y + 1.5), pos2(x - 4.5, y + 4.0)], pen);
                            });
                        });
                        ui.add_space(6.0);
                        ui.label(RichText::new("Esc để bỏ qua · gõ tiếp để tự nhập").size(11.0).color(palette.faint));
                    })
                    .response
                    .interact(Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if response.clicked() {
                    fill_password(tab, host, vault);
                    tab.focus = true;
                }
            });
    }

    command_suggestions(ui, ctx, tab, host.id, history, focused, &frame);

    // Disconnected banner over a terminal that keeps its history.
    if matches!(tab.state, State::Closed) {
        let area = frame.response.rect;
        let banner = Rect::from_min_size(pos2(area.center().x - 170.0, area.top() + 12.0), vec2(340.0, 40.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(banner));
        Frame::new()
            .fill(palette.card)
            .stroke(Stroke::new(1.0_f32, palette.border))
            .corner_radius(10)
            .shadow(design::soft_shadow())
            .inner_margin(Margin::symmetric(12, 4))
            .show(&mut child, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(32.0);
                    ui.painter().circle_filled(pos2(ui.cursor().left() + 4.0, ui.cursor().center().y + 0.0), 3.5, palette.border_strong);
                    ui.add_space(12.0);
                    ui.label(RichText::new("Phiên đã ngắt kết nối").size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(design::primary(ctx, "Kết nối lại").min_size(vec2(0.0, 28.0))).clicked() {
                            acts.push(Act::Reconnect(tab.id));
                        }
                    });
                });
            });
    }
}

/// Follows the command typed at the shell prompt: where it starts, and the
/// whole line (as shown on screen) when Enter runs it. Passwords are never
/// recorded: the shell does not echo them, so the screen shows nothing.
fn track_typing(tab: &mut Tab, host: u64, history: &History, events: &[egui::Event]) {
    let start = |tab: &mut Tab| {
        if tab.typing.is_none() {
            tab.typing = tab.view.shared.input_anchor();
        }
    };
    for event in events {
        match event {
            egui::Event::Text(_) | egui::Event::Ime(egui::ImeEvent::Commit(_)) => start(tab),
            // Pasted lines run on their own; only a one-line paste is typing.
            egui::Event::Paste(text) if text.contains(['\n', '\r']) => tab.typing = None,
            egui::Event::Paste(_) => start(tab),
            egui::Event::Copy => {
                // Ctrl+C with nothing selected interrupts (see TerminalView::keyboard).
                if tab.view.shared.lock().selection.is_none() {
                    tab.typing = None;
                }
            }
            egui::Event::Key { key, pressed: true, modifiers, .. } => match key {
                egui::Key::Enter if !modifiers.ctrl && !modifiers.alt && !modifiers.command => {
                    if let Some(anchor) = tab.typing.take() {
                        if let Some(command) = tab.view.shared.input_since(anchor, true) {
                            history.record(host, &command);
                        }
                    }
                    tab.hidden_for = None;
                }
                egui::Key::C | egui::Key::D | egui::Key::L if modifiers.ctrl => tab.typing = None,
                // Shell history and completion also produce the command being typed.
                egui::Key::ArrowUp | egui::Key::ArrowDown | egui::Key::Tab => start(tab),
                _ => {}
            },
            _ => {}
        }
    }
}

/// Arrow keys move through the suggestion list shown last frame; Enter or
/// Tab fills in the picked command. Keys are taken from the terminal only
/// while the list is up (and Enter/Tab only once a row is picked), so the
/// shell's own history and completion work as usual otherwise.
fn suggestion_keys(ui: &mut egui::Ui, tab: &mut Tab) {
    let Some((typed, choices)) = tab.shown.clone() else {
        tab.picked = None;
        return;
    };
    let current = tab.typing.and_then(|anchor| tab.view.shared.input_since(anchor, false));
    if choices.is_empty() || current.as_deref() != Some(typed.as_str()) {
        return;
    }
    let count = choices.len();
    let mut picked = tab.picked.filter(|&at| at < count);
    let mut accept = None;
    ui.input_mut(|input| {
        input.events.retain(|event| match event {
            egui::Event::Key { key, pressed, modifiers, .. } if modifiers.is_none() => match key {
                egui::Key::ArrowDown => {
                    if *pressed {
                        picked = Some(picked.map_or(0, |at| (at + 1) % count));
                    }
                    false
                }
                egui::Key::ArrowUp => {
                    if *pressed {
                        picked = Some(picked.map_or(count - 1, |at| (at + count - 1) % count));
                    }
                    false
                }
                egui::Key::Enter | egui::Key::Tab if picked.is_some() && accept.is_none() => {
                    if *pressed {
                        accept = picked;
                    }
                    false
                }
                _ => true,
            },
            _ => true,
        });
    });
    tab.picked = picked;
    if let Some(at) = accept {
        fill_suggestion(tab, &typed, &choices[at]);
    }
}

/// Types the rest of `choice` and hides the list until the input changes.
fn fill_suggestion(tab: &mut Tab, typed: &str, choice: &str) {
    tab.view.send(history::completion(typed, choice));
    tab.hidden_for = Some(choice.to_string());
    tab.picked = None;
    tab.shown = None;
    tab.focus = true;
}

/// Commands from the history matching what is typed, under the cursor.
/// A click types the rest of the command; Enter then runs it as usual.
fn command_suggestions(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    tab: &mut Tab,
    host: u64,
    history: &History,
    focused: bool,
    frame: &term::Frame,
) {
    let previous = tab.shown.take().map(|(typed, _)| typed);
    let over_list = tab
        .suggestions_rect
        .take()
        .is_some_and(|rect| ctx.input(|input| input.pointer.interact_pos().is_some_and(|pos| rect.contains(pos))));
    if !matches!(tab.state, State::Ready) || tab.suggest || !(focused || over_list) {
        return;
    }
    let Some(typed) = tab.typing.and_then(|anchor| tab.view.shared.input_since(anchor, false)) else {
        return;
    };
    let at_end = tab.typing.and_then(|anchor| tab.view.shared.input_since(anchor, true))
        .is_some_and(|whole| whole == typed.trim_end());
    if !at_end || typed.trim().is_empty() || tab.hidden_for.as_deref() == Some(typed.as_str()) {
        return;
    }
    if focused && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        tab.hidden_for = Some(typed);
        return;
    }
    let choices = history.suggest(host, &typed, 6);
    if choices.is_empty() {
        tab.picked = None;
        return;
    }
    if previous.as_deref() != Some(typed.as_str()) {
        tab.picked = None;
    }
    let picked = tab.picked.filter(|&at| at < choices.len());
    let palette = design::colors(ctx);
    let area = frame.response.rect;
    let width = (area.width() - 16.0).clamp(160.0, 560.0);
    let row = 26.0;
    let height = choices.len() as f32 * row + 30.0;
    let mut at = pos2(frame.cursor.left() - 8.0, frame.cursor.bottom() + 4.0);
    at.x = at.x.clamp(area.left() + 8.0, (area.right() - width - 8.0).max(area.left() + 8.0));
    if at.y + height > area.bottom() {
        at.y = (frame.cursor.top() - height - 4.0).max(area.top() + 4.0);
    }
    let mut chosen = None;
    let shown = egui::Area::new(egui::Id::new(("ssh-history", tab.id)))
        .order(egui::Order::Foreground)
        .fixed_pos(at)
        .show(ctx, |ui| {
            Frame::new()
                .fill(palette.card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(10)
                .shadow(design::shadow())
                .inner_margin(Margin::symmetric(6, 6))
                .show(ui, |ui| {
                    ui.set_width(width - 12.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let font = egui::FontId::monospace(12.5);
                    for (at, choice) in choices.iter().enumerate() {
                        let (rect, response) = ui.allocate_exact_size(vec2(width - 12.0, row), Sense::click());
                        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        if picked == Some(at) {
                            ui.painter().rect_filled(rect, 6, palette.accent_soft);
                        } else if response.hovered() {
                            ui.painter().rect_filled(rect, 6, palette.hover);
                        }
                        let galley = matched(ui, choice, &typed, font.clone(), rect.width() - 16.0, &palette);
                        let top = rect.center().y - galley.size().y / 2.0;
                        ui.painter().galley(pos2(rect.left() + 8.0, top), galley, palette.ink);
                        if response.clicked() {
                            chosen = Some(choice.clone());
                        }
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Lịch sử lệnh · phím lên/xuống để chọn, Enter hoặc bấm để điền · Esc để ẩn")
                                .size(11.0)
                                .color(palette.faint),
                        );
                    });
                });
        });
    tab.suggestions_rect = Some(shown.response.rect);
    if let Some(choice) = chosen {
        fill_suggestion(tab, &typed, &choice);
        ctx.request_repaint();
    } else {
        tab.shown = Some((typed, choices));
    }
}

/// `choice` in monospace with the typed part in the accent color.
fn matched(
    ui: &egui::Ui,
    choice: &str,
    typed: &str,
    font: egui::FontId,
    width: f32,
    palette: &design::Palette,
) -> Arc<egui::Galley> {
    let plain = egui::TextFormat::simple(font.clone(), palette.ink);
    let strong = egui::TextFormat::simple(font, palette.accent);
    let found = if choice.starts_with(typed) {
        Some((0, typed.len()))
    } else {
        // Case-insensitive search over chars, mapped back to byte offsets.
        let chars: Vec<(usize, char)> = choice.char_indices().collect();
        let needle: Vec<char> = typed.chars().collect();
        let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
        (0..chars.len().saturating_sub(needle.len()) + 1)
            .find(|&start| {
                !needle.is_empty()
                    && start + needle.len() <= chars.len()
                    && needle.iter().enumerate().all(|(i, &n)| fold(chars[start + i].1) == fold(n))
            })
            .map(|start| {
                let end = chars.get(start + needle.len()).map_or(choice.len(), |(at, _)| *at);
                (chars[start].0, end)
            })
    };
    let mut job = egui::text::LayoutJob::default();
    match found {
        Some((from, to)) => {
            job.append(&choice[..from], 0.0, plain.clone());
            job.append(&choice[from..to], 0.0, strong);
            job.append(&choice[to..], 0.0, plain);
        }
        None => job.append(choice, 0.0, plain),
    }
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    ui.fonts(|fonts| fonts.layout_job(job))
}

fn fill_password(tab: &mut Tab, host: &Host, vault: &mut Vault) {
    tab.suggest = false;
    match vault.get(host.id) {
        Ok(Some(secret)) if !secret.password.is_empty() => {
            let mut bytes = Vec::with_capacity(secret.password.len() + 1);
            bytes.extend_from_slice(secret.password.as_bytes());
            bytes.push(b'\r');
            tab.view.send(bytes);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2};

    const SCREEN: egui::Vec2 = vec2(1080.0, 740.0);

    struct Screen {
        ctx: egui::Context,
        ssh: Workspace,
        root: std::path::PathBuf,
        time: f64,
    }

    impl Screen {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("mapai-ssh-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let ctx = egui::Context::default();
            design::configure(&ctx);
            let mut ssh = Workspace::new(&root);
            ssh.hosts.hosts = (1..=5)
                .map(|id| Host {
                    id,
                    label: format!("HRM DB {id}"),
                    user: "shidev".into(),
                    address: "10.252.0.8".into(),
                    ..Default::default()
                })
                .collect();
            let mut screen = Self { ctx, ssh, root, time: 0.0 };
            for _ in 0..3 {
                screen.frame(vec![]);
            }
            screen
        }

        fn frame(&mut self, events: Vec<Event>) -> (egui::FullOutput, Vec<Act>) {
            self.time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SCREEN)),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut acts = Vec::new();
            let output = self.ctx.clone().run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| self.ssh.home(ui, &mut acts));
            });
            (output, acts)
        }

        /// Cards as drawn: every bordered 74 pt high rectangle.
        fn cards(&mut self) -> Vec<Rect> {
            let (output, _) = self.frame(vec![]);
            let mut cards: Vec<Rect> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r) if (r.rect.height() - 74.0).abs() < 0.1 && r.stroke.width > 0.0 => Some(r.rect),
                    _ => None,
                })
                .collect();
            cards.sort_by(|a, b| (a.top(), a.left()).partial_cmp(&(b.top(), b.left())).unwrap());
            assert_eq!(cards.len(), 5);
            cards
        }

        fn click(&mut self, at: Pos2) -> Vec<Act> {
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let mut acts = Vec::new();
            for events in [vec![Event::PointerMoved(at)], vec![], vec![button(true)], vec![], vec![button(false)], vec![]] {
                acts.extend(self.frame(events).1);
            }
            acts
        }
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn pencil(card: Rect) -> Rect {
        Rect::from_center_size(pos2(card.right() - 24.0, card.center().y), vec2(28.0, 28.0))
    }

    /// Something (the icon) is painted entirely inside the button.
    fn pencil_shown(output: &egui::FullOutput, card: Rect) -> bool {
        let area = pencil(card).expand(0.5);
        output.shapes.iter().any(|shape| {
            let bounds = shape.shape.visual_bounding_rect();
            bounds.is_positive() && area.contains_rect(bounds)
        })
    }

    #[test]
    fn edit_button_stays_put_under_the_pointer() {
        let mut screen = Screen::new("hover");
        let cards = screen.cards();
        for card in cards {
            // Resting on the button, long enough for the tooltip to open too.
            let at = pencil(card).center();
            screen.frame(vec![Event::PointerMoved(at)]);
            screen.frame(vec![]);
            for frame in 0..120 {
                let (output, _) = screen.frame(vec![]);
                assert!(pencil_shown(&output, card), "button vanished in frame {frame}");
                assert_eq!(output.platform_output.cursor_icon, egui::CursorIcon::PointingHand);
            }
            // Moving across the whole card, on and off the button.
            let mut x = card.left() + 2.0;
            screen.frame(vec![Event::PointerMoved(pos2(x, at.y))]);
            while x < card.right() - 1.0 {
                x += 1.0;
                let (output, _) = screen.frame(vec![Event::PointerMoved(pos2(x, at.y))]);
                assert!(pencil_shown(&output, card), "button vanished at x = {x}");
            }
        }
        // Gone once the pointer leaves.
        let card = screen.cards()[0];
        screen.frame(vec![Event::PointerMoved(pos2(5.0, 700.0))]);
        screen.frame(vec![]);
        assert!(!pencil_shown(&screen.frame(vec![]).0, card));
    }

    #[test]
    fn edit_button_edits_and_the_rest_of_the_card_connects() {
        let mut screen = Screen::new("click");
        for (index, card) in screen.cards().into_iter().enumerate() {
            let id = index as u64 + 1;
            let button = pencil(card);
            for at in [button.center(), button.min + vec2(2.0, 2.0), button.max - vec2(2.0, 2.0)] {
                let acts = screen.click(at);
                assert!(matches!(acts[..], [Act::Edit(host)] if host == id), "{} acts at {at:?}", acts.len());
                screen.time += 1.0;
            }
            let acts = screen.click(card.center());
            assert!(matches!(acts[..], [Act::Open(host)] if host == id));
            screen.time += 1.0;
        }
    }
}
