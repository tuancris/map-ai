//! Two-pane file manager: this computer on the left, the server on the right.
//!
//! Listings and transfers run on the SSH runtime over two SFTP channels of the
//! existing connection (one for browsing, one for transfers) so a large copy
//! never makes the folder view wait. russh-sftp keeps 16 requests in flight
//! per file, which keeps high-latency links busy. Rows can be dragged between
//! panes, and files dropped from Finder/Explorer upload to the server folder.

use super::conn::{runtime, Session};
use crate::design::{self, Icon};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Margin, Rect, RichText, Sense, Stroke};
use russh_sftp::client::SftpSession;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};

const ROW: f32 = 30.0;
const CHUNK: usize = 256 * 1024;

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Local,
    Remote,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Side::Local => Side::Remote,
            Side::Remote => Side::Local,
        }
    }
}

struct Pane {
    side: Side,
    path: String,
    entries: Vec<Entry>,
    loading: bool,
    error: Option<String>,
    selected: BTreeSet<String>,
    anchor: Option<usize>,
    editing_path: Option<String>,
    /// Bumped on every listing request; stale replies are dropped.
    generation: u64,
}

impl Pane {
    fn new(side: Side, path: String) -> Self {
        Self {
            side,
            path,
            entries: Vec::new(),
            loading: false,
            error: None,
            selected: BTreeSet::new(),
            anchor: None,
            editing_path: None,
            generation: 0,
        }
    }

    fn join(&self, name: &str) -> String {
        join(self.side, &self.path, name)
    }

    fn parent(&self) -> Option<String> {
        parent(self.side, &self.path)
    }
}

pub fn join(side: Side, dir: &str, name: &str) -> String {
    match side {
        Side::Remote => {
            if dir.ends_with('/') {
                format!("{dir}{name}")
            } else {
                format!("{dir}/{name}")
            }
        }
        Side::Local => Path::new(dir).join(name).to_string_lossy().into_owned(),
    }
}

pub fn parent(side: Side, path: &str) -> Option<String> {
    match side {
        Side::Remote => {
            let trimmed = path.trim_end_matches('/');
            if trimmed.is_empty() {
                return None;
            }
            match trimmed.rsplit_once('/') {
                Some(("", _)) => Some("/".into()),
                Some((head, _)) => Some(head.to_owned()),
                None => None,
            }
        }
        Side::Local => Path::new(path)
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Upload,
    Download,
}

#[derive(Clone, PartialEq, Eq)]
enum JobState {
    Running,
    Done,
    Failed(String),
    Cancelled,
}

struct Job {
    id: u64,
    name: String,
    direction: Direction,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    state: JobState,
    started: f64,
}

enum Message {
    Opened(Result<(Arc<SftpSession>, Arc<SftpSession>, String), String>),
    Listed {
        side: Side,
        generation: u64,
        path: String,
        result: Result<Vec<Entry>, String>,
    },
    Finished {
        job: u64,
        result: Result<(), String>,
    },
    Changed {
        side: Side,
        result: Result<(), String>,
    },
}

/// Payload carried while dragging rows between panes.
#[derive(Clone)]
struct Drag {
    side: Side,
    dir: String,
    names: Vec<String>,
}

enum Dialog {
    Rename { side: Side, from: String, to: String },
    Folder { side: Side, name: String },
    Delete { side: Side, names: Vec<String> },
    Overwrite { plan: Plan, names: Vec<String> },
}

#[derive(Clone)]
struct Plan {
    direction: Direction,
    from_dir: String,
    to_dir: String,
    names: Vec<String>,
}

pub struct Browser {
    local: Pane,
    remote: Pane,
    browse: Option<Arc<SftpSession>>,
    transfer: Option<Arc<SftpSession>>,
    opening: bool,
    failed: Option<String>,
    jobs: Vec<Job>,
    next_job: u64,
    tx: mpsc::UnboundedSender<Message>,
    rx: mpsc::UnboundedReceiver<Message>,
    dialog: Option<Dialog>,
    notice: Option<String>,
    ratio: f32,
    ctx: egui::Context,
}

impl Browser {
    pub fn new(session: Arc<Session>, remote_dir: &str, ctx: &egui::Context) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let home = crate::platform::home()
            .map(|home| home.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into());
        let mut browser = Self {
            local: Pane::new(Side::Local, home),
            remote: Pane::new(Side::Remote, remote_dir.trim().to_owned()),
            browse: None,
            transfer: None,
            opening: true,
            failed: None,
            jobs: Vec::new(),
            next_job: 1,
            tx,
            rx,
            dialog: None,
            notice: None,
            ratio: 0.5,
            ctx: ctx.clone(),
        };
        browser.open(session);
        browser.list(Side::Local);
        browser
    }

    fn open(&mut self, session: Arc<Session>) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let start = self.remote.path.clone();
        self.opening = true;
        self.failed = None;
        runtime().spawn(async move {
            let result = async {
                let browse = open_channel(&session).await?;
                let transfer = open_channel(&session).await?;
                let start = if start.is_empty() { ".".to_owned() } else { start };
                let home = browse
                    .canonicalize(start.as_str())
                    .await
                    .or_else(|_| Ok::<_, russh_sftp::client::error::Error>(".".into()))
                    .map(|path| path.to_string())
                    .map_err(|e| e.to_string())?;
                Ok((Arc::new(browse), Arc::new(transfer), home))
            }
            .await;
            let _ = tx.send(Message::Opened(result));
            ctx.request_repaint();
        });
    }

    /// True while a transfer is running (closing the tab would cancel it).
    pub fn busy(&self) -> bool {
        self.jobs.iter().any(|job| job.state == JobState::Running)
    }

    fn pane(&mut self, side: Side) -> &mut Pane {
        match side {
            Side::Local => &mut self.local,
            Side::Remote => &mut self.remote,
        }
    }

    fn list(&mut self, side: Side) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let pane = self.pane(side);
        pane.generation += 1;
        pane.loading = true;
        pane.editing_path = None;
        let generation = pane.generation;
        let path = pane.path.clone();
        match side {
            Side::Local => {
                runtime().spawn_blocking(move || {
                    let result = list_local(&path);
                    let _ = tx.send(Message::Listed {
                        side,
                        generation,
                        path,
                        result,
                    });
                    ctx.request_repaint();
                });
            }
            Side::Remote => {
                let Some(sftp) = self.browse.clone() else {
                    return;
                };
                runtime().spawn(async move {
                    let result = list_remote(&sftp, &path).await;
                    let _ = tx.send(Message::Listed {
                        side,
                        generation,
                        path,
                        result,
                    });
                    ctx.request_repaint();
                });
            }
        }
    }

    fn navigate(&mut self, side: Side, path: String) {
        let pane = self.pane(side);
        pane.path = path;
        pane.selected.clear();
        pane.anchor = None;
        self.list(side);
    }

    fn poll(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Opened(Ok((browse, transfer, home))) => {
                    self.opening = false;
                    self.browse = Some(browse);
                    self.transfer = Some(transfer);
                    self.remote.path = home;
                    self.list(Side::Remote);
                }
                Message::Opened(Err(error)) => {
                    self.opening = false;
                    self.failed = Some(format!("Không mở được SFTP: {error}"));
                }
                Message::Listed {
                    side,
                    generation,
                    path,
                    result,
                } => {
                    let pane = self.pane(side);
                    if pane.generation != generation {
                        continue;
                    }
                    pane.loading = false;
                    match result {
                        Ok(mut entries) => {
                            entries.sort_by(|a, b| {
                                b.dir
                                    .cmp(&a.dir)
                                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                            });
                            pane.selected.retain(|name| entries.iter().any(|e| &e.name == name));
                            pane.entries = entries;
                            pane.path = path;
                            pane.error = None;
                        }
                        Err(error) => pane.error = Some(error),
                    }
                }
                Message::Finished { job, result } => {
                    let mut refresh = None;
                    if let Some(entry) = self.jobs.iter_mut().find(|entry| entry.id == job) {
                        entry.state = match result {
                            Ok(()) => JobState::Done,
                            Err(_) if entry.cancel.load(Ordering::Relaxed) => JobState::Cancelled,
                            Err(error) => JobState::Failed(error),
                        };
                        refresh = Some(match entry.direction {
                            Direction::Upload => Side::Remote,
                            Direction::Download => Side::Local,
                        });
                    }
                    if let Some(side) = refresh {
                        self.list(side);
                    }
                }
                Message::Changed { side, result } => {
                    if let Err(error) = result {
                        self.notice = Some(error);
                    }
                    self.list(side);
                }
            }
        }
    }

    fn start(&mut self, plan: Plan) {
        let Some(sftp) = self.transfer.clone() else {
            return;
        };
        let now = self.ctx.input(|i| i.time);
        for name in plan.names {
            let id = self.next_job;
            self.next_job += 1;
            let done = Arc::new(AtomicU64::new(0));
            let total = Arc::new(AtomicU64::new(0));
            let cancel = Arc::new(AtomicBool::new(false));
            self.jobs.push(Job {
                id,
                name: name.clone(),
                direction: plan.direction,
                done: done.clone(),
                total: total.clone(),
                cancel: cancel.clone(),
                state: JobState::Running,
                started: now,
            });
            let (from, to) = match plan.direction {
                Direction::Upload => (
                    join(Side::Local, &plan.from_dir, &name),
                    join(Side::Remote, &plan.to_dir, &name),
                ),
                Direction::Download => (
                    join(Side::Remote, &plan.from_dir, &name),
                    join(Side::Local, &plan.to_dir, &name),
                ),
            };
            let progress = Progress {
                done,
                total,
                cancel,
                ctx: self.ctx.clone(),
            };
            let tx = self.tx.clone();
            let ctx = self.ctx.clone();
            let sftp = sftp.clone();
            let direction = plan.direction;
            runtime().spawn(async move {
                let result = match direction {
                    Direction::Upload => upload(&sftp, PathBuf::from(from), to, &progress).await,
                    Direction::Download => download(&sftp, from, PathBuf::from(to), &progress).await,
                };
                let _ = tx.send(Message::Finished { job: id, result });
                ctx.request_repaint();
            });
        }
        // Keep the list short: forget finished jobs beyond the latest few.
        let finished = self
            .jobs
            .iter()
            .filter(|job| job.state != JobState::Running)
            .count();
        if finished > 30 {
            let mut drop = finished - 30;
            self.jobs.retain(|job| {
                if drop > 0 && job.state != JobState::Running {
                    drop -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }

    /// Plans a copy into the other pane, asking first when names collide.
    fn copy(&mut self, from: Side, from_dir: String, names: Vec<String>) {
        if names.is_empty() || self.transfer.is_none() {
            return;
        }
        let to = from.other();
        let target = match to {
            Side::Local => &self.local,
            Side::Remote => &self.remote,
        };
        let plan = Plan {
            direction: if from == Side::Local {
                Direction::Upload
            } else {
                Direction::Download
            },
            from_dir,
            to_dir: target.path.clone(),
            names,
        };
        let clashes: Vec<String> = plan
            .names
            .iter()
            .filter(|name| target.entries.iter().any(|entry| &entry.name == *name))
            .cloned()
            .collect();
        if clashes.is_empty() {
            self.start(plan);
        } else {
            self.dialog = Some(Dialog::Overwrite {
                plan,
                names: clashes,
            });
        }
    }

    fn upload_paths(&mut self, paths: Vec<PathBuf>) {
        // Files dropped from Finder/Explorer may come from several folders.
        let mut by_dir: Vec<(String, Vec<String>)> = Vec::new();
        for path in paths {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            let dir = dir.to_string_lossy().into_owned();
            let name = name.to_string_lossy().into_owned();
            match by_dir.iter_mut().find(|(d, _)| *d == dir) {
                Some((_, names)) => names.push(name),
                None => by_dir.push((dir, vec![name])),
            }
        }
        for (dir, names) in by_dir {
            self.copy(Side::Local, dir, names);
        }
    }

    fn change(&mut self, side: Side, operation: Operation) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        match side {
            Side::Local => {
                runtime().spawn_blocking(move || {
                    let result = operation.run_local();
                    let _ = tx.send(Message::Changed { side, result });
                    ctx.request_repaint();
                });
            }
            Side::Remote => {
                let Some(sftp) = self.browse.clone() else {
                    return;
                };
                runtime().spawn(async move {
                    let result = operation.run_remote(&sftp).await;
                    let _ = tx.send(Message::Changed { side, result });
                    ctx.request_repaint();
                });
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, title: &str) {
        self.poll();
        let palette = design::colors(ui.ctx());
        if let Some(error) = self.failed.clone() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(error).color(palette.accent));
            });
            return;
        }

        // Files dropped from the OS upload to the server folder.
        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|file| file.path.clone())
                .collect()
        });
        if !dropped.is_empty() && self.transfer.is_some() {
            self.upload_paths(dropped);
        }
        let hovering_files = ui.input(|i| !i.raw.hovered_files.is_empty());

        let transfers_height = if self.jobs.is_empty() {
            0.0
        } else {
            (self.jobs.len().min(4) as f32 * 40.0 + 44.0).min(220.0)
        };
        let full = ui.available_rect_before_wrap();
        let panes = Rect::from_min_max(full.min, pos2(full.max.x, full.max.y - transfers_height));
        let gap = 12.0;
        let split = (panes.width() - gap) * self.ratio;
        let left = Rect::from_min_max(panes.min, pos2(panes.left() + split, panes.bottom()));
        let right = Rect::from_min_max(pos2(left.right() + gap, panes.top()), panes.max);

        let mut actions = Vec::new();
        actions.extend(self.pane_ui(ui, left, Side::Local, "Máy này", false));
        actions.extend(self.pane_ui(ui, right, Side::Remote, title, hovering_files));

        // Splitter between the panes.
        let handle = Rect::from_center_size(
            pos2(left.right() + gap / 2.0, panes.center().y),
            vec2(gap, panes.height()),
        );
        let response = ui
            .interact(handle, ui.id().with("sftp-split"), Sense::drag())
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if response.dragged() {
            self.ratio = (self.ratio + response.drag_delta().x / panes.width()).clamp(0.22, 0.78);
        }
        if response.hovered() || response.dragged() {
            ui.painter().vline(
                handle.center().x,
                handle.y_range().shrink(8.0),
                Stroke::new(2.0_f32, palette.border_strong),
            );
        }

        if transfers_height > 0.0 {
            let area = Rect::from_min_max(pos2(full.left(), panes.bottom() + 10.0), full.max);
            self.transfers_ui(ui, area);
        }
        ui.advance_cursor_after_rect(full);

        for action in actions {
            self.apply(action);
        }
        self.dialogs(ui.ctx());
        if let Some(notice) = self.notice.clone() {
            egui::Area::new(ui.id().with("sftp-notice"))
                .order(egui::Order::Foreground)
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -24.0))
                .show(ui.ctx(), |ui| {
                    design::panel(ui.ctx())
                        .shadow(design::soft_shadow())
                        .inner_margin(Margin::same(4))
                        .show(ui, |ui| {
                            ui.set_max_width(420.0);
                            if design::feedback(ui, design::Feedback::Error, &notice, true) {
                                self.notice = None;
                            }
                        });
                });
        }
        if self.busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    fn pane_ui(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        side: Side,
        title: &str,
        file_hover: bool,
    ) -> Vec<Action> {
        let palette = design::colors(ui.ctx());
        let mut actions = Vec::new();
        let ready = side == Side::Local || self.browse.is_some();
        let drop_zone = ui.interact(rect, ui.id().with(("pane", side as u8)), Sense::hover());
        let dragging = egui::DragAndDrop::payload::<Drag>(ui.ctx())
            .is_some_and(|drag| drag.side != side);
        let highlight = (dragging && drop_zone.contains_pointer())
            || (file_hover && side == Side::Remote);
        ui.painter().rect(
            rect,
            12,
            palette.card,
            Stroke::new(
                1.0_f32,
                if highlight { palette.accent } else { palette.border },
            ),
            egui::StrokeKind::Inside,
        );
        if let Some(drag) = drop_zone.dnd_release_payload::<Drag>() {
            if drag.side != side {
                actions.push(Action::Copy {
                    from: drag.side,
                    dir: drag.dir.clone(),
                    names: drag.names.clone(),
                });
            }
        }

        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink(1.0))
                .layout(Layout::top_down(Align::Min)),
        );
        let ui = &mut child;
        ui.set_clip_rect(rect.shrink(1.0));
        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);

        // Header: title, path and actions.
        egui::Frame::new()
            .inner_margin(Margin {
                left: 12,
                right: 8,
                top: 10,
                bottom: 8,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(26.0);
                    let (icon, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    design::paint_icon(
                        ui.painter(),
                        icon,
                        if side == Side::Local { Icon::Display } else { Icon::Server },
                        palette.muted,
                    );
                    ui.label(design::medium(title, 13.5));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let pane = self.pane(side);
                        let loading = pane.loading;
                        if design::refresh_button(ui, "Làm mới", loading && ready).clicked() {
                            actions.push(Action::Refresh(side));
                        }
                        if design::icon_button(ui, Icon::FolderPlus, "Thư mục mới", ready).clicked() {
                            actions.push(Action::NewFolder(side));
                        }
                        let selected: Vec<String> = pane.selected.iter().cloned().collect();
                        let dir = pane.path.clone();
                        let (icon, tip) = match side {
                            Side::Local => (Icon::Upload, "Tải mục đã chọn lên máy chủ"),
                            Side::Remote => (Icon::Download, "Tải mục đã chọn về máy này"),
                        };
                        if design::icon_button(ui, icon, tip, !selected.is_empty() && self.transfer.is_some())
                            .clicked()
                        {
                            actions.push(Action::Copy {
                                from: side,
                                dir,
                                names: selected,
                            });
                        }
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let pane = self.pane(side);
                    let up = pane.parent();
                    if design::icon_button(ui, Icon::ArrowUp, "Thư mục cha", up.is_some() && ready)
                        .clicked()
                    {
                        if let Some(up) = up {
                            actions.push(Action::Navigate(side, up));
                        }
                    }
                    let width = ui.available_width();
                    let pane = self.pane(side);
                    match &mut pane.editing_path {
                        Some(text) => {
                            let edit = ui.add(
                                egui::TextEdit::singleline(text)
                                    .font(egui::FontId::monospace(12.5))
                                    .desired_width(width)
                                    .margin(vec2(8.0, 5.0)),
                            );
                            if edit.lost_focus() {
                                let submitted = ui.input(|i| i.key_pressed(egui::Key::Enter));
                                let target = text.trim().to_owned();
                                pane.editing_path = None;
                                if submitted && !target.is_empty() {
                                    actions.push(Action::Navigate(side, target));
                                }
                            } else if !edit.has_focus() {
                                edit.request_focus();
                            }
                        }
                        None => {
                            let path = pane.path.clone();
                            let (rect, response) =
                                ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
                            let fill = if response.hovered() { palette.hover } else { palette.side };
                            ui.painter().rect_filled(rect, 7, fill);
                            let mut job = egui::text::LayoutJob::simple_singleline(
                                path.clone(),
                                egui::FontId::monospace(12.5),
                                palette.muted,
                            );
                            job.wrap = egui::text::TextWrapping {
                                max_width: rect.width() - 16.0,
                                max_rows: 1,
                                break_anywhere: true,
                                overflow_character: Some('…'),
                            };
                            let galley = ui.fonts(|fonts| fonts.layout_job(job));
                            ui.painter().galley(
                                pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0),
                                galley,
                                palette.muted,
                            );
                            if response
                                .on_hover_cursor(egui::CursorIcon::Text)
                                .on_hover_text("Bấm để nhập đường dẫn")
                                .clicked()
                            {
                                pane.editing_path = Some(path);
                            }
                        }
                    }
                });
            });

        // Column headings.
        let header = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover()).0;
        let columns = Columns::new(header);
        let caption = |painter: &egui::Painter, x: f32, align: Align2, text: &str| {
            painter.text(
                pos2(x, header.center().y),
                align,
                text,
                design::medium_font(11.5),
                palette.faint,
            );
        };
        caption(ui.painter(), columns.name, Align2::LEFT_CENTER, "Tên");
        caption(ui.painter(), columns.size_right, Align2::RIGHT_CENTER, "Kích thước");
        if columns.show_date {
            caption(ui.painter(), columns.date_right, Align2::RIGHT_CENTER, "Sửa đổi");
        }
        ui.painter().hline(
            header.x_range(),
            header.bottom() - 0.5,
            Stroke::new(1.0_f32, palette.border),
        );

        let pane = match side {
            Side::Local => &mut self.local,
            Side::Remote => &mut self.remote,
        };
        if !ready || (pane.loading && pane.entries.is_empty()) {
            ui.add_space(28.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Spinner::new().size(16.0).color(palette.muted));
                ui.add_space(6.0);
                ui.label(design::note(if ready { "Đang đọc thư mục…" } else { "Đang mở SFTP…" }));
            });
            return actions;
        }
        if let Some(error) = &pane.error {
            ui.add_space(12.0);
            egui::Frame::new().inner_margin(Margin::symmetric(12, 0)).show(ui, |ui| {
                design::feedback(ui, design::Feedback::Error, error, false);
            });
            return actions;
        }
        if pane.entries.is_empty() {
            ui.add_space(36.0);
            ui.vertical_centered(|ui| {
                ui.label(design::note(if side == Side::Remote && file_hover {
                    "Thả tệp vào đây để tải lên"
                } else {
                    "Thư mục trống"
                }));
            });
            return actions;
        }

        let count = pane.entries.len();
        let modifiers = ui.input(|i| i.modifiers);
        egui::ScrollArea::vertical()
            .id_salt(("sftp-rows", side as u8))
            .auto_shrink([false, false])
            .show_rows(ui, ROW, count, |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for index in range {
                    let entry = pane.entries[index].clone();
                    let width = ui.available_width();
                    let (row, response) =
                        ui.allocate_exact_size(vec2(width, ROW), Sense::click_and_drag());
                    let selected = pane.selected.contains(&entry.name);
                    let fill = if selected {
                        palette.selected
                    } else if response.hovered() {
                        palette.hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    let row_rect = row.shrink2(vec2(6.0, 1.0));
                    ui.painter().rect_filled(row_rect, 7, fill);
                    let columns = Columns::new(row);
                    let icon = Rect::from_center_size(pos2(columns.name + 8.0, row.center().y), vec2(16.0, 16.0));
                    design::paint_icon(
                        ui.painter(),
                        icon,
                        if entry.dir { Icon::Folder } else { Icon::File },
                        if entry.dir { palette.accent } else { palette.muted },
                    );
                    let name_width = (columns.size_right - 90.0 - (columns.name + 24.0)).max(40.0);
                    let mut job = egui::text::LayoutJob::simple_singleline(
                        entry.name.clone(),
                        design::font(13.0),
                        palette.ink,
                    );
                    job.wrap = egui::text::TextWrapping::truncate_at_width(name_width);
                    let galley = ui.fonts(|fonts| fonts.layout_job(job));
                    ui.painter().galley(
                        pos2(columns.name + 24.0, row.center().y - galley.size().y / 2.0),
                        galley,
                        palette.ink,
                    );
                    if !entry.dir {
                        ui.painter().text(
                            pos2(columns.size_right, row.center().y),
                            Align2::RIGHT_CENTER,
                            human_size(entry.size),
                            design::font(12.0),
                            palette.faint,
                        );
                    }
                    if columns.show_date {
                        if let Some(time) = entry.modified {
                            ui.painter().text(
                                pos2(columns.date_right, row.center().y),
                                Align2::RIGHT_CENTER,
                                format_time(time),
                                design::font(12.0),
                                palette.faint,
                            );
                        }
                    }

                    if response.clicked() {
                        if modifiers.command {
                            if !pane.selected.remove(&entry.name) {
                                pane.selected.insert(entry.name.clone());
                            }
                            pane.anchor = Some(index);
                        } else if modifiers.shift && pane.anchor.is_some() {
                            let anchor = pane.anchor.unwrap_or(index);
                            let (a, b) = (anchor.min(index), anchor.max(index));
                            pane.selected = pane.entries[a..=b].iter().map(|e| e.name.clone()).collect();
                        } else {
                            pane.selected.clear();
                            pane.selected.insert(entry.name.clone());
                            pane.anchor = Some(index);
                        }
                    }
                    if response.double_clicked() {
                        if entry.dir {
                            actions.push(Action::Navigate(side, pane.join(&entry.name)));
                        } else {
                            actions.push(Action::Copy {
                                from: side,
                                dir: pane.path.clone(),
                                names: vec![entry.name.clone()],
                            });
                        }
                    }
                    if response.drag_started() {
                        if !pane.selected.contains(&entry.name) {
                            pane.selected.clear();
                            pane.selected.insert(entry.name.clone());
                        }
                        egui::DragAndDrop::set_payload(
                            ui.ctx(),
                            Drag {
                                side,
                                dir: pane.path.clone(),
                                names: pane.selected.iter().cloned().collect(),
                            },
                        );
                    }
                    response.context_menu(|ui| {
                        ui.set_min_width(190.0);
                        if !pane.selected.contains(&entry.name) {
                            pane.selected.clear();
                            pane.selected.insert(entry.name.clone());
                        }
                        let names: Vec<String> = pane.selected.iter().cloned().collect();
                        let label = match side {
                            Side::Local => "Tải lên máy chủ",
                            Side::Remote => "Tải về máy này",
                        };
                        if ui.add(design::quiet(label)).clicked() {
                            actions.push(Action::Copy {
                                from: side,
                                dir: pane.path.clone(),
                                names: names.clone(),
                            });
                            ui.close();
                        }
                        if entry.dir && ui.add(design::quiet("Mở thư mục")).clicked() {
                            actions.push(Action::Navigate(side, pane.join(&entry.name)));
                            ui.close();
                        }
                        if side == Side::Local && ui.add(design::quiet("Mở bằng ứng dụng mặc định")).clicked() {
                            let _ = crate::platform::open(pane.join(&entry.name));
                            ui.close();
                        }
                        if names.len() == 1 && ui.add(design::quiet("Đổi tên")).clicked() {
                            actions.push(Action::Rename(side, entry.name.clone()));
                            ui.close();
                        }
                        if ui.add(design::quiet("Sao chép đường dẫn")).clicked() {
                            ui.ctx().copy_text(pane.join(&entry.name));
                            ui.close();
                        }
                        ui.separator();
                        let text = if names.len() > 1 {
                            format!("Xoá {} mục", names.len())
                        } else {
                            "Xoá".to_owned()
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new(text).size(13.0).color(palette.accent))
                                    .frame_when_inactive(false)
                                    .min_size(vec2(0.0, 28.0)),
                            )
                            .clicked()
                        {
                            actions.push(Action::Delete(side, names));
                            ui.close();
                        }
                    });
                }
            });

        // Floating count next to the pointer while dragging rows.
        if let Some(drag) = egui::DragAndDrop::payload::<Drag>(ui.ctx()) {
            if drag.side == side {
                if let Some(pointer) = ui.ctx().pointer_latest_pos() {
                    let text = if drag.names.len() == 1 {
                        drag.names[0].clone()
                    } else {
                        format!("{} mục", drag.names.len())
                    };
                    egui::Area::new(egui::Id::new("sftp-drag"))
                        .order(egui::Order::Tooltip)
                        .fixed_pos(pointer + vec2(14.0, 10.0))
                        .interactable(false)
                        .show(ui.ctx(), |ui| {
                            egui::Frame::new()
                                .fill(palette.card)
                                .stroke(Stroke::new(1.0_f32, palette.border))
                                .corner_radius(8)
                                .shadow(design::soft_shadow())
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(text).size(12.5));
                                });
                        });
                }
            }
        }
        actions
    }

    fn transfers_ui(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let palette = design::colors(ui.ctx());
        ui.painter().rect(
            rect,
            12,
            palette.card,
            Stroke::new(1.0_f32, palette.border),
            egui::StrokeKind::Inside,
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(vec2(12.0, 8.0)))
                .layout(Layout::top_down(Align::Min)),
        );
        let ui = &mut child;
        let running = self.jobs.iter().filter(|job| job.state == JobState::Running).count();
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.label(design::medium(
                if running > 0 {
                    format!("Đang truyền {running} mục")
                } else {
                    "Truyền tệp".to_owned()
                },
                13.0,
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if running < self.jobs.len() && ui.add(design::quiet("Xoá mục đã xong")).clicked() {
                    clear = true;
                }
            });
        });
        ui.add_space(4.0);
        let now = ui.input(|i| i.time);
        let mut cancel = None;
        let mut dismiss = None;
        egui::ScrollArea::vertical()
            .id_salt("sftp-jobs")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for job in self.jobs.iter().rev() {
                    let done = job.done.load(Ordering::Relaxed);
                    let total = job.total.load(Ordering::Relaxed);
                    let width = ui.available_width();
                    let (row, response) = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover());
                    let icon = Rect::from_center_size(pos2(row.left() + 10.0, row.top() + 11.0), vec2(14.0, 14.0));
                    design::paint_icon(
                        ui.painter(),
                        icon,
                        if job.direction == Direction::Upload { Icon::Upload } else { Icon::Download },
                        palette.muted,
                    );
                    ui.painter().text(
                        pos2(row.left() + 26.0, row.top() + 11.0),
                        Align2::LEFT_CENTER,
                        &job.name,
                        design::font(12.5),
                        palette.ink,
                    );
                    let (status, color) = match &job.state {
                        JobState::Running => {
                            let elapsed = (now - job.started).max(0.1);
                            let speed = done as f64 / elapsed;
                            (
                                if total > 0 {
                                    format!("{} / {} · {}/s", human_size(done), human_size(total), human_size(speed as u64))
                                } else {
                                    format!("{} · {}/s", human_size(done), human_size(speed as u64))
                                },
                                palette.muted,
                            )
                        }
                        JobState::Done => (format!("Xong · {}", human_size(done.max(total))), palette.success),
                        JobState::Cancelled => ("Đã huỷ".to_owned(), palette.faint),
                        JobState::Failed(error) => (error.clone(), palette.accent),
                    };
                    let right = row.right() - 32.0;
                    ui.painter().text(
                        pos2(right, row.top() + 11.0),
                        Align2::RIGHT_CENTER,
                        status,
                        design::font(11.5),
                        color,
                    );
                    let bar = Rect::from_min_max(
                        pos2(row.left() + 26.0, row.bottom() - 9.0),
                        pos2(right, row.bottom() - 5.0),
                    );
                    ui.painter().rect_filled(bar, 2, palette.side);
                    let fraction = match job.state {
                        JobState::Done => 1.0,
                        _ if total > 0 => (done as f32 / total as f32).clamp(0.0, 1.0),
                        _ => 0.0,
                    };
                    if fraction > 0.0 {
                        let mut fill = bar;
                        fill.set_width(bar.width() * fraction);
                        ui.painter().rect_filled(
                            fill,
                            2,
                            match job.state {
                                JobState::Done => palette.success,
                                JobState::Failed(_) => palette.accent,
                                _ => palette.action,
                            },
                        );
                    }
                    let button = Rect::from_center_size(pos2(row.right() - 12.0, row.center().y), vec2(24.0, 24.0));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(button));
                    let running = job.state == JobState::Running;
                    if design::icon_button(&mut child, Icon::Close, if running { "Huỷ" } else { "Ẩn" }, true)
                        .clicked()
                    {
                        if running {
                            cancel = Some(job.id);
                        } else {
                            dismiss = Some(job.id);
                        }
                    }
                    let _ = response;
                }
            });
        if let Some(id) = cancel {
            if let Some(job) = self.jobs.iter().find(|job| job.id == id) {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
        if let Some(id) = dismiss {
            self.jobs.retain(|job| job.id != id);
        }
        if clear {
            self.jobs.retain(|job| job.state == JobState::Running);
        }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::Refresh(side) => self.list(side),
            Action::Navigate(side, path) => self.navigate(side, path),
            Action::Copy { from, dir, names } => self.copy(from, dir, names),
            Action::NewFolder(side) => {
                self.dialog = Some(Dialog::Folder {
                    side,
                    name: String::new(),
                })
            }
            Action::Rename(side, name) => {
                self.dialog = Some(Dialog::Rename {
                    side,
                    from: name.clone(),
                    to: name,
                })
            }
            Action::Delete(side, names) => self.dialog = Some(Dialog::Delete { side, names }),
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let palette = design::colors(ctx);
        let mut keep = true;
        let mut submit = false;
        let modal = egui::Modal::new(egui::Id::new("sftp-dialog"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(400.0);
                let (title, detail, button, danger) = match &dialog {
                    Dialog::Rename { side, .. } => (
                        "Đổi tên",
                        where_label(*side).to_owned(),
                        "Đổi tên",
                        false,
                    ),
                    Dialog::Folder { side, .. } => (
                        "Thư mục mới",
                        where_label(*side).to_owned(),
                        "Tạo",
                        false,
                    ),
                    Dialog::Delete { side, names } => (
                        "Xoá vĩnh viễn?",
                        format!(
                            "{} {} sẽ bị xoá {}. Không thể hoàn tác.",
                            names.len(),
                            if names.len() == 1 { "mục" } else { "mục" },
                            if *side == Side::Remote { "trên máy chủ" } else { "khỏi máy này" }
                        ),
                        "Xoá",
                        true,
                    ),
                    Dialog::Overwrite { names, .. } => (
                        "Ghi đè tệp đã có?",
                        format!(
                            "{} đã tồn tại ở thư mục đích và sẽ bị thay thế.",
                            if names.len() == 1 {
                                format!("“{}”", names[0])
                            } else {
                                format!("{} mục", names.len())
                            }
                        ),
                        "Ghi đè",
                        true,
                    ),
                };
                ui.label(design::headline(title, 18.0));
                ui.add_space(2.0);
                ui.label(design::note(detail));
                ui.add_space(14.0);
                if let Dialog::Rename { to: text, .. } | Dialog::Folder { name: text, .. } = &mut dialog {
                    let edit = ui.add(
                        egui::TextEdit::singleline(text)
                            .hint_text("Tên")
                            .desired_width(f32::INFINITY)
                            .margin(vec2(10.0, 8.0)),
                    );
                    if !edit.has_focus() && !edit.lost_focus() {
                        edit.request_focus();
                    }
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    ui.add_space(16.0);
                }
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut button = design::primary(ui.ctx(), button);
                        if danger {
                            button = button.fill(palette.action);
                        }
                        if ui.add(button).clicked() {
                            submit = true;
                        }
                        if ui.add(design::secondary("Huỷ")).clicked() {
                            keep = false;
                        }
                    });
                });
            });
        if modal.should_close() {
            keep = false;
        }
        if submit {
            match dialog {
                Dialog::Rename { side, from, to } => {
                    let to = to.trim().to_owned();
                    if !to.is_empty() && to != from && !to.contains('/') {
                        let pane = self.pane(side);
                        let operation = Operation::Rename {
                            from: pane.join(&from),
                            to: pane.join(&to),
                        };
                        self.change(side, operation);
                    }
                }
                Dialog::Folder { side, name } => {
                    let name = name.trim().to_owned();
                    if !name.is_empty() && !name.contains('/') {
                        let path = self.pane(side).join(&name);
                        self.change(side, Operation::Folder(path));
                    }
                }
                Dialog::Delete { side, names } => {
                    let pane = self.pane(side);
                    let paths = names.iter().map(|name| pane.join(name)).collect();
                    pane.selected.clear();
                    self.change(side, Operation::Delete(paths));
                }
                Dialog::Overwrite { plan, .. } => self.start(plan),
            }
            return;
        }
        if keep {
            self.dialog = Some(dialog);
        }
    }
}

fn where_label(side: Side) -> &'static str {
    match side {
        Side::Local => "Trên máy này",
        Side::Remote => "Trên máy chủ",
    }
}

enum Action {
    Refresh(Side),
    Navigate(Side, String),
    Copy { from: Side, dir: String, names: Vec<String> },
    NewFolder(Side),
    Rename(Side, String),
    Delete(Side, Vec<String>),
}

struct Columns {
    name: f32,
    size_right: f32,
    date_right: f32,
    show_date: bool,
}

impl Columns {
    fn new(row: Rect) -> Self {
        let show_date = row.width() > 420.0;
        let date_right = row.right() - 14.0;
        let size_right = if show_date { date_right - 120.0 } else { row.right() - 14.0 };
        Self {
            name: row.left() + 12.0,
            size_right,
            date_right,
            show_date,
        }
    }
}

enum Operation {
    Rename { from: String, to: String },
    Folder(String),
    Delete(Vec<String>),
}

impl Operation {
    fn run_local(self) -> Result<(), String> {
        match self {
            Operation::Rename { from, to } => std::fs::rename(&from, &to).map_err(|e| e.to_string()),
            Operation::Folder(path) => std::fs::create_dir(&path).map_err(|e| e.to_string()),
            Operation::Delete(paths) => {
                for path in paths {
                    let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
                    if meta.is_dir() {
                        std::fs::remove_dir_all(&path)
                    } else {
                        std::fs::remove_file(&path)
                    }
                    .map_err(|e| format!("Không xoá được {path}: {e}"))?;
                }
                Ok(())
            }
        }
    }

    async fn run_remote(self, sftp: &SftpSession) -> Result<(), String> {
        match self {
            Operation::Rename { from, to } => sftp.rename(from, to).await.map_err(|e| e.to_string()),
            Operation::Folder(path) => sftp.create_dir(path).await.map_err(|e| e.to_string()),
            Operation::Delete(paths) => {
                for path in paths {
                    remove_remote(sftp, path.clone())
                        .await
                        .map_err(|e| format!("Không xoá được {path}: {e}"))?;
                }
                Ok(())
            }
        }
    }
}

async fn remove_remote(sftp: &SftpSession, path: String) -> Result<(), String> {
    let meta = sftp.symlink_metadata(path.as_str()).await.map_err(|e| e.to_string())?;
    if meta.is_dir() && !meta.is_symlink() {
        // Depth-first without recursion in async (boxed futures avoided).
        let mut stack = vec![(path.clone(), false)];
        while let Some((dir, visited)) = stack.pop() {
            if visited {
                sftp.remove_dir(dir.as_str()).await.map_err(|e| e.to_string())?;
                continue;
            }
            stack.push((dir.clone(), true));
            for entry in sftp.read_dir(dir.as_str()).await.map_err(|e| e.to_string())? {
                let child = join(Side::Remote, &dir, &entry.file_name());
                let meta = entry.metadata();
                if meta.is_dir() && !meta.is_symlink() {
                    stack.push((child, false));
                } else {
                    sftp.remove_file(child.as_str()).await.map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    } else {
        sftp.remove_file(path.as_str()).await.map_err(|e| e.to_string())
    }
}

async fn open_channel(session: &Session) -> Result<SftpSession, String> {
    let channel = session
        .channel_open_session()
        .await
        .map_err(|e| super::conn::describe(&e))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| super::conn::describe(&e))?;
    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| e.to_string())?;
    sftp.set_timeout(30);
    Ok(sftp)
}

fn unix_seconds(time: std::io::Result<SystemTime>) -> Option<u64> {
    time.ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

fn list_local(path: &str) -> Result<Vec<Entry>, String> {
    let read = std::fs::read_dir(path).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let meta = std::fs::metadata(item.path()).or_else(|_| item.metadata());
        let (dir, size, modified) = match meta {
            Ok(meta) => (meta.is_dir(), meta.len(), unix_seconds(meta.modified())),
            Err(_) => (false, 0, None),
        };
        entries.push(Entry {
            name,
            dir,
            size,
            modified,
        });
    }
    Ok(entries)
}

async fn list_remote(sftp: &SftpSession, path: &str) -> Result<Vec<Entry>, String> {
    let read = sftp.read_dir(path).await.map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for item in read {
        let name = item.file_name();
        let meta = item.metadata();
        let link = meta.is_symlink();
        let dir = if link {
            // Follow links so folder symlinks open like folders.
            sftp.metadata(join(Side::Remote, path, &name).as_str())
                .await
                .map(|target| target.is_dir())
                .unwrap_or(false)
        } else {
            meta.is_dir()
        };
        entries.push(Entry {
            name,
            dir,
            size: meta.size.unwrap_or(0),
            modified: meta.mtime.map(u64::from),
        });
    }
    Ok(entries)
}

struct Progress {
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    ctx: egui::Context,
}

impl Progress {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Đã huỷ".into())
        } else {
            Ok(())
        }
    }

    fn advance(&self, bytes: usize) {
        self.done.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

async fn upload(sftp: &SftpSession, local: PathBuf, remote: String, progress: &Progress) -> Result<(), String> {
    let meta = tokio::fs::metadata(&local).await.map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        progress.total.fetch_add(meta.len(), Ordering::Relaxed);
        return upload_file(sftp, &local, &remote, progress).await;
    }
    // Walk the folder first so the progress bar knows the total size.
    let mut files = Vec::new();
    let mut dirs = vec![(local.clone(), remote.clone())];
    let mut index = 0;
    while index < dirs.len() {
        let (dir, target) = dirs[index].clone();
        index += 1;
        let mut read = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
        while let Some(item) = read.next_entry().await.map_err(|e| e.to_string())? {
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            let child = join(Side::Remote, &target, &name);
            let meta = tokio::fs::metadata(&path).await.map_err(|e| e.to_string())?;
            if meta.is_dir() {
                dirs.push((path, child));
            } else {
                progress.total.fetch_add(meta.len(), Ordering::Relaxed);
                files.push((path, child));
            }
        }
    }
    for (_, target) in &dirs {
        progress.check()?;
        if sftp.create_dir(target.as_str()).await.is_err()
            && !sftp
                .metadata(target.as_str())
                .await
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
        {
            return Err(format!("Không tạo được thư mục {target}"));
        }
    }
    for (path, target) in files {
        upload_file(sftp, &path, &target, progress).await?;
    }
    Ok(())
}

async fn upload_file(sftp: &SftpSession, local: &Path, remote: &str, progress: &Progress) -> Result<(), String> {
    progress.check()?;
    let mut source = tokio::fs::File::open(local).await.map_err(|e| e.to_string())?;
    let mut target = sftp.create(remote).await.map_err(|e| format!("{remote}: {e}"))?;
    let mut buffer = vec![0u8; CHUNK];
    loop {
        progress.check()?;
        let read = source.read(&mut buffer).await.map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read]).await.map_err(|e| e.to_string())?;
        progress.advance(read);
        progress.ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
    target.shutdown().await.map_err(|e| e.to_string())?;
    Ok(())
}

async fn download(sftp: &SftpSession, remote: String, local: PathBuf, progress: &Progress) -> Result<(), String> {
    let meta = sftp.metadata(remote.as_str()).await.map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        progress.total.fetch_add(meta.size.unwrap_or(0), Ordering::Relaxed);
        return download_file(sftp, &remote, &local, progress).await;
    }
    let mut files = Vec::new();
    let mut dirs = vec![(remote.clone(), local.clone())];
    let mut index = 0;
    while index < dirs.len() {
        let (dir, target) = dirs[index].clone();
        index += 1;
        progress.check()?;
        for item in sftp.read_dir(dir.as_str()).await.map_err(|e| e.to_string())? {
            let name = item.file_name();
            let child = join(Side::Remote, &dir, &name);
            let meta = item.metadata();
            if meta.is_dir() && !meta.is_symlink() {
                dirs.push((child, target.join(&name)));
            } else if !meta.is_symlink() {
                progress.total.fetch_add(meta.size.unwrap_or(0), Ordering::Relaxed);
                files.push((child, target.join(&name)));
            }
        }
    }
    for (_, target) in &dirs {
        tokio::fs::create_dir_all(target).await.map_err(|e| e.to_string())?;
    }
    for (path, target) in files {
        download_file(sftp, &path, &target, progress).await?;
    }
    Ok(())
}

async fn download_file(sftp: &SftpSession, remote: &str, local: &Path, progress: &Progress) -> Result<(), String> {
    progress.check()?;
    let mut source = sftp.open(remote).await.map_err(|e| format!("{remote}: {e}"))?;
    // Write next to the target and rename at the end: a cancelled or failed
    // download never leaves a truncated file under the real name.
    let partial = local.with_file_name(format!(
        ".{}.mapai-part",
        local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    let result = async {
        let mut target = tokio::fs::File::create(&partial).await.map_err(|e| e.to_string())?;
        let mut buffer = vec![0u8; CHUNK];
        loop {
            progress.check()?;
            let read = source.read(&mut buffer).await.map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            target.write_all(&buffer[..read]).await.map_err(|e| e.to_string())?;
            progress.advance(read);
            progress.ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
        target.flush().await.map_err(|e| e.to_string())?;
        drop(target);
        tokio::fs::rename(&partial, local).await.map_err(|e| e.to_string())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    result
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// `dd/mm/yyyy hh:mm` in local time is not available without a time zone
/// database; UTC offset of the machine is applied through libc on Unix.
fn format_time(seconds: u64) -> String {
    let offset = local_offset(seconds as i64);
    let total = seconds as i64 + offset;
    let days = total.div_euclid(86_400);
    let secs = total.rem_euclid(86_400);
    let (year, month, day) = civil(days);
    format!("{day:02}/{month:02}/{year} {:02}:{:02}", secs / 3600, (secs % 3600) / 60)
}

/// Days since 1970-01-01 → (year, month, day), proleptic Gregorian.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(unix)]
fn local_offset(seconds: i64) -> i64 {
    let time = seconds as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // Safety: localtime_r fills `tm` from a valid time value.
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        0
    } else {
        tm.tm_gmtoff as i64
    }
}

#[cfg(windows)]
fn local_offset(_seconds: i64) -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    // Safety: the call fills `info`; Bias is minutes west of UTC.
    let mode = unsafe { GetTimeZoneInformation(&mut info) };
    let daylight = if mode == 2 { info.DaylightBias } else { 0 };
    -((info.Bias + daylight) as i64) * 60
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end check against a real sshd. Run with:
    /// MAPAI_SSH_TEST_PORT=2222 MAPAI_SSH_TEST_KEY=… MAPAI_SSH_TEST_KEY_ENC=… \
    ///   cargo test live_ssh -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_ssh_terminal_sudo_prompt_and_sftp() {
        use super::super::{
            conn::{spawn_shell, Command, Event, Target},
            hosts::Auth,
            prompt::is_password_prompt,
            term::TermShared,
            vault::Secret,
        };
        use alacritty_terminal::grid::Dimensions;
        use std::time::{Duration, Instant};

        let port: u16 = std::env::var("MAPAI_SSH_TEST_PORT").unwrap().parse().unwrap();
        let user = std::env::var("USER").unwrap();
        let screen = |term: &super::super::term::SharedTerm| -> String {
            let grid = term.lock();
            let grid = grid.grid();
            let mut text = String::new();
            for line in 0..grid.screen_lines() as i32 {
                let row = &grid[alacritty_terminal::index::Line(line)];
                for col in 0..grid.columns() {
                    text.push(row[alacritty_terminal::index::Column(col)].c);
                }
                text.push('\n');
            }
            text
        };
        let wait = |what: &str, mut check: Box<dyn FnMut() -> bool>| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !check() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(30));
            }
        };

        for (key_var, passphrase, ask) in [
            ("MAPAI_SSH_TEST_KEY", "", false),
            ("MAPAI_SSH_TEST_KEY_ENC", "", true),
        ] {
            let mut secret = Secret::default();
            secret.key = std::fs::read_to_string(std::env::var(key_var).unwrap()).unwrap();
            secret.passphrase = passphrase.into();
            let target = Target {
                address: "127.0.0.1".into(),
                port,
                user: user.clone(),
                auth: Auth::Key,
                secret,
                known: Vec::new(),
                cols: 80,
                rows: 24,
            };
            let term = TermShared::new(80, 24);
            let (commands, mut events) = spawn_shell(target, term.clone(), egui::Context::default());
            let mut asked = false;
            let session = runtime().block_on(async {
                loop {
                    match tokio::time::timeout(Duration::from_secs(10), events.recv()).await {
                        Ok(Some(Event::HostKey(question))) => {
                            assert!(question.fingerprint.starts_with("SHA256:"));
                            let _ = question.reply.send(true);
                        }
                        Ok(Some(Event::Secret(question))) => {
                            asked = true;
                            let _ = question
                                .reply
                                .send(Some(zeroize::Zeroizing::new("secret-pass".to_owned())));
                        }
                        Ok(Some(Event::Ready(session))) => break session,
                        Ok(Some(Event::Failed(error))) => panic!("connect failed: {error}"),
                        Ok(Some(_)) => {}
                        other => panic!("no ready event: {}", other.is_err()),
                    }
                }
            });
            assert_eq!(asked, ask, "passphrase prompt for {key_var}");

            // A fake sudo prompt: the terminal must expose it at the cursor.
            commands
                .send(Command::Input(
                    b"printf '[sudo] password for tester: '; read -rs x; echo; echo got=$x\r".to_vec(),
                ))
                .unwrap();
            let t = term.clone();
            wait(
                "sudo prompt",
                Box::new(move || {
                    t.prompt_at_cursor()
                        .is_some_and(|prompt| is_password_prompt(&prompt.text))
                }),
            );
            commands.send(Command::Input(b"hunter2\r".to_vec())).unwrap();
            let t = term.clone();
            wait("echoed answer", Box::new(move || screen(&t).contains("got=hunter2")));
            assert!(!screen(&term).contains("tester: hunter2"), "password must not echo");

            // Resize reaches the server.
            commands
                .send(Command::Resize { cols: 100, rows: 30, width: 800, height: 600 })
                .unwrap();
            commands.send(Command::Input(b"stty size\r".to_vec())).unwrap();
            let t = term.clone();
            wait("stty size", Box::new(move || screen(&t).contains("30 100")));

            if !ask {
                // SFTP over the same connection: upload, list, download, delete.
                runtime().block_on(async {
                    let sftp = open_channel(&session).await.unwrap();
                    let dir = std::env::temp_dir().join(format!("mapai-sftp-{}", std::process::id()));
                    let _ = std::fs::remove_dir_all(&dir);
                    std::fs::create_dir_all(dir.join("folder/inner")).unwrap();
                    let payload: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
                    std::fs::write(dir.join("folder/big.bin"), &payload).unwrap();
                    std::fs::write(dir.join("folder/inner/note.txt"), "xin chào").unwrap();
                    let remote = format!("/tmp/mapai-remote-{}", std::process::id());
                    let progress = Progress {
                        done: Arc::new(AtomicU64::new(0)),
                        total: Arc::new(AtomicU64::new(0)),
                        cancel: Arc::new(AtomicBool::new(false)),
                        ctx: egui::Context::default(),
                    };
                    upload(&sftp, dir.join("folder"), remote.clone(), &progress).await.unwrap();
                    assert_eq!(progress.done.load(Ordering::Relaxed), payload.len() as u64 + 9);
                    let listed = list_remote(&sftp, &remote).await.unwrap();
                    assert!(listed.iter().any(|e| e.name == "inner" && e.dir));
                    assert!(listed.iter().any(|e| e.name == "big.bin" && e.size == payload.len() as u64));
                    let back = dir.join("back");
                    download(&sftp, remote.clone(), back.clone(), &progress).await.unwrap();
                    assert_eq!(std::fs::read(back.join("big.bin")).unwrap(), payload);
                    assert_eq!(std::fs::read_to_string(back.join("inner/note.txt")).unwrap(), "xin chào");
                    Operation::Rename {
                        from: join(Side::Remote, &remote, "big.bin"),
                        to: join(Side::Remote, &remote, "renamed.bin"),
                    }
                    .run_remote(&sftp)
                    .await
                    .unwrap();
                    Operation::Delete(vec![remote.clone()]).run_remote(&sftp).await.unwrap();
                    assert!(sftp.metadata(remote.as_str()).await.is_err());
                    let _ = std::fs::remove_dir_all(&dir);
                });
            }
            commands.send(Command::Close).unwrap();
            runtime().block_on(async {
                loop {
                    match tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
                        Ok(Some(Event::Closed)) | Ok(None) => break,
                        Ok(Some(_)) => {}
                        Err(_) => panic!("session did not close"),
                    }
                }
            });
        }
    }

    #[test]
    fn remote_paths_join_and_climb() {
        assert_eq!(join(Side::Remote, "/home/cris", "a"), "/home/cris/a");
        assert_eq!(join(Side::Remote, "/", "etc"), "/etc");
        assert_eq!(parent(Side::Remote, "/home/cris").as_deref(), Some("/home"));
        assert_eq!(parent(Side::Remote, "/home").as_deref(), Some("/"));
        assert_eq!(parent(Side::Remote, "/"), None);
    }

    #[test]
    fn sizes_and_dates_read_naturally() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(50 * 1024 * 1024), "50 MB");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19_723), (2024, 1, 1));
    }
}
