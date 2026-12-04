//! The UI-thread half of the remote: applies phone commands to the app and
//! pushes changes back. Lives next to `MapAi` so it can reuse the same queue,
//! dispatch and save logic as the desktop composer.

use super::{
    protocol::{self, ChatSummary, ChatView, Command, Outgoing},
    server::{ClientId, Inbound},
    Remote,
};
use crate::{provider::Update, run::Event, store, MapAi};
use base64::Engine;
use eframe::egui;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Turns sent when the phone opens a chat or the chat changes.
const RECENT_TURNS: usize = 30;
const MAX_IMAGES: usize = 6;
const NOT_FOUND: &str = "Không tìm thấy cuộc trò chuyện này trên máy tính.";
const NO_TOOLS: &str = "Công cụ SSH/CSDL trên máy tính chưa sẵn sàng. Hãy mở lại Map AI.";
/// Commands the phone screens may run at once.
const MAX_JOBS: usize = 6;
const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const JOB_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// Earlier commands sent when the phone opens a server.
const HISTORY_SENT: usize = 400;

impl MapAi {
    /// Applies what the phones asked for. Called at the start of each frame.
    pub(crate) fn remote_commands(&mut self, ctx: &egui::Context) {
        let hub = &self.remote.hub;
        self.remote.pending_jobs.retain(|&(client, job), (created, _)| {
            if !hub.contains(client) {
                return false;
            }
            if created.elapsed() >= APPROVAL_TIMEOUT {
                let message = "Hết thời gian xác nhận.";
                hub.send(client, Outgoing::JobError { job, message }.to_json());
                return false;
            }
            true
        });
        while let Ok(inbound) = self.remote.inbound.try_recv() {
            match inbound {
                Inbound::Joined(client) => {
                    let hello = Outgoing::Hello {
                        version: protocol::VERSION,
                        computer: &self.remote.computer,
                    };
                    self.remote.hub.send(client, hello.to_json());
                    // The end-of-frame sync sends the list (and questions) to everyone.
                    self.remote.list_sent = 0;
                    self.remote.questions_sent = None;
                }
                Inbound::Invalid(client, error) => {
                    let message = format!("Map AI không hiểu yêu cầu. {error}");
                    self.remote.hub.send(client, Outgoing::Error { message: &message }.to_json());
                }
                Inbound::Command(client, command) => {
                    let job = match &command {
                        Command::SshRun { job, .. } | Command::DbRun { job, .. } |
                        Command::ApproveJob { job, .. } => Some(*job),
                        _ => None,
                    };
                    if let Err(message) = self.remote_command(ctx, client, command, false) {
                        let reply = match job {
                            Some(job) => Outgoing::JobError { job, message: &message },
                            None => Outgoing::Error { message: &message },
                        };
                        self.remote.hub.send(client, reply.to_json());
                    }
                }
            }
        }
    }

    /// Pushes the chat list and open chats to phones when they changed.
    /// Called at the end of each frame, after the desktop applied its input.
    pub(crate) fn remote_sync(&mut self) {
        if self.remote.hub.len() == 0 {
            self.remote.sent.clear();
            self.remote.list_sent = 0;
            self.remote.questions_sent = None;
            return;
        }
        if let Some(tools) = &self.tools {
            let revision = tools.revision();
            if self.remote.questions_sent != Some(revision) {
                self.remote.questions_sent = Some(revision);
                let questions = tools.questions();
                let titles: Vec<String> = questions
                    .iter()
                    .map(|q| self.find_chat(q.chat).map(|chat| chat.title.clone()).unwrap_or_default())
                    .collect();
                let views = questions
                    .iter()
                    .zip(&titles)
                    .map(|(q, title)| protocol::QuestionView {
                        id: q.id,
                        chat: q.chat,
                        chat_title: title,
                        kind: match q.kind {
                            crate::tools::Kind::Ssh => "ssh",
                            crate::tools::Kind::Db => "db",
                        },
                        target: &q.target,
                        command: &q.command,
                        read_only: q.read_only,
                    })
                    .collect();
                self.remote.hub.broadcast(&Outgoing::Questions { questions: views }.to_json());
            }
        }
        // Open chats first: when the list says a run ended, the phone already
        // has the finished turn (its notification previews the answer).
        for id in self.remote.hub.viewers() {
            let Some(chat) = self.state.chats.iter().find(|chat| chat.id == id) else {
                continue;
            };
            let fingerprint = self.fingerprint(chat);
            if self.remote.sent.insert(id, fingerprint) != Some(fingerprint) {
                self.remote.hub.to_viewers(id, || self.chat_view(id, RECENT_TURNS).unwrap_or_default());
            }
        }
        let mut list = DefaultHasher::new();
        for chat in &self.state.chats {
            self.fingerprint(chat).hash(&mut list);
        }
        self.notice.hash(&mut list);
        let list = list.finish();
        if list != self.remote.list_sent {
            self.remote.list_sent = list;
            self.remote.hub.broadcast(&self.chat_list());
        }
    }

    fn remote_command(
        &mut self,
        ctx: &egui::Context,
        client: ClientId,
        command: Command,
        approved: bool,
    ) -> Result<(), String> {
        if !self.remote.hub.contains(client) {
            return Ok(());
        }
        if !approved && matches!(command, Command::SshRun { .. } | Command::DbRun { .. }) {
            return self.stage_phone_job(client, command);
        }
        match command {
            Command::Open { chat, turns } => {
                let view = self.chat_view(chat, turns.unwrap_or(RECENT_TURNS).max(1)).ok_or(NOT_FOUND)?;
                let fingerprint = self.find_chat(chat).map(|chat| self.fingerprint(chat)).ok_or(NOT_FOUND)?;
                self.remote.sent.insert(chat, fingerprint);
                self.remote.hub.set_open(client, Some(chat));
                self.remote.hub.send(client, view);
            }
            Command::Close => self.remote.hub.set_open(client, None),
            Command::Send { chat, text, images } => self.remote_send(ctx, chat, text.trim(), &images)?,
            Command::Image { chat, turn, index } => {
                let path = self
                    .find_chat(chat)
                    .and_then(|found| found.turns.get(turn))
                    .and_then(|found| found.images.get(index))
                    .cloned();
                let hub = std::sync::Arc::clone(&self.remote.hub);
                // Reading and encoding a photo must not stall the desktop frame.
                std::thread::spawn(move || {
                    let data = path.and_then(|path| phone_copy(&path).ok());
                    let data = data.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));
                    let reply = Outgoing::Image { chat, turn, index, data: data.as_deref() };
                    hub.send(client, reply.to_json());
                });
            }
            Command::Answer { id, decision } => {
                let decision = crate::tools::Decision::parse(&decision).ok_or("Lựa chọn không hợp lệ.")?;
                let tools = self.tools.as_ref().ok_or("Công cụ SSH/CSDL cho agent chưa sẵn sàng.")?;
                tools.answer(id, decision);
            }
            Command::SshHosts => {
                let tools = self.tools.as_ref().ok_or(NO_TOOLS)?;
                let hosts = tools
                    .runner()
                    .hosts()
                    .into_iter()
                    .map(|host| protocol::HostView {
                        id: host.id,
                        title: host.title().to_owned(),
                        target: host.target(),
                        group: host.group.trim().to_owned(),
                    })
                    .collect();
                self.remote.hub.send(client, Outgoing::SshHosts { hosts }.to_json());
            }
            Command::SshHistory { host } => {
                let commands = crate::ssh::history::History::open(&self.root).recent(host, HISTORY_SENT);
                self.remote.hub.send(client, Outgoing::SshHistory { host, commands }.to_json());
            }
            Command::SshRun { job, host, command, cwd } => {
                let command = command.trim().to_owned();
                if command.is_empty() {
                    return Ok(());
                }
                let tools = std::sync::Arc::clone(self.tools.as_ref().ok_or(NO_TOOLS)?);
                let cancel = self.remote.start_job(client, job)?;
                crate::ssh::history::History::open(&self.root).record(host, &command);
                let (hub, jobs) = (std::sync::Arc::clone(&self.remote.hub), std::sync::Arc::clone(&self.remote.jobs));
                std::thread::spawn(move || {
                    let reply = match tools.runner().phone_shell(host, &command, &cwd, JOB_TIMEOUT, &cancel) {
                        Ok(done) => Outgoing::SshResult {
                            job,
                            host,
                            output: done.output,
                            status: done.status,
                            cwd: done.cwd,
                            cut: done.cut,
                            stopped: done.stopped,
                            error: None,
                        },
                        Err(error) => Outgoing::SshResult {
                            job,
                            host,
                            output: String::new(),
                            status: None,
                            cwd: None,
                            cut: false,
                            stopped: None,
                            error: Some(error),
                        },
                    };
                    jobs.lock().unwrap_or_else(|p| p.into_inner()).remove(&(client, job));
                    hub.send(client, reply.to_json());
                });
            }
            Command::DbConnections => {
                let tools = self.tools.as_ref().ok_or(NO_TOOLS)?;
                let connections = tools
                    .runner()
                    .connections()
                    .into_iter()
                    .map(|c| protocol::ConnectionView {
                        id: c.id,
                        title: c.title(),
                        subtitle: c.subtitle(),
                        engine: c.engine.label(),
                        database: if c.family() == crate::db::driver::Family::Sqlite {
                            String::new()
                        } else {
                            c.initial_database()
                        },
                        read_only: c.read_only,
                    })
                    .collect();
                self.remote.hub.send(client, Outgoing::DbConnections { connections }.to_json());
            }
            Command::DbRun { job, connection, database, sql } => {
                if sql.trim().is_empty() {
                    return Ok(());
                }
                let tools = std::sync::Arc::clone(self.tools.as_ref().ok_or(NO_TOOLS)?);
                let cancel = self.remote.start_job(client, job)?;
                let (hub, jobs) = (std::sync::Arc::clone(&self.remote.hub), std::sync::Arc::clone(&self.remote.jobs));
                std::thread::spawn(move || {
                    let reply = match tools.runner().phone_query(connection, &database, &sql, JOB_TIMEOUT, &cancel) {
                        Ok(outcome) => Outgoing::DbResult { job, result: Some(protocol::QueryView::new(outcome)), error: None },
                        Err(error) => Outgoing::DbResult { job, result: None, error: Some(error) },
                    };
                    jobs.lock().unwrap_or_else(|p| p.into_inner()).remove(&(client, job));
                    hub.send(client, reply.to_json());
                });
            }
            Command::ApproveJob { job, allow } => {
                let (created, command) = self.remote.pending_jobs.remove(&(client, job))
                    .ok_or("Lệnh này không còn chờ xác nhận.")?;
                if !allow {
                    return Err("Bạn đã từ chối lệnh.".into());
                }
                if created.elapsed() >= APPROVAL_TIMEOUT {
                    return Err("Hết thời gian xác nhận.".into());
                }
                self.remote_command(ctx, client, command, true)?;
            }
            Command::Cancel { job } => {
                if let Some(running) = self.remote.jobs.lock().unwrap_or_else(|p| p.into_inner()).get(&(client, job)) {
                    running.cancel();
                }
            }
            Command::Stop { chat } => {
                if let Some(run) = self.runners.get(&chat) {
                    run.cancel();
                }
            }
            Command::Unqueue { chat, index } => {
                let queue = self.state.pending.get_mut(&chat).filter(|queue| index < queue.len());
                let queue = queue.ok_or("Tin nhắn này đã được gửi hoặc đã bị bỏ.")?;
                queue.remove(index);
                if queue.is_empty() {
                    self.state.pending.remove(&chat);
                }
                if index == 0 {
                    self.blocked_queue.remove(&chat);
                }
                self.save();
            }
            Command::NewChat { like } => {
                let source = like.or(self.state.active).and_then(|id| self.find_chat(id));
                let (provider, profile, directory) = source.map_or_else(
                    || (crate::Provider::Codex, String::new(), None),
                    |chat| (chat.provider, chat.profile.clone(), chat.directory.clone()),
                );
                // Leave the desktop on the chat it was showing.
                let desktop = self.state.active;
                self.new_chat(provider, profile, directory);
                let created = self.state.active.expect("new chat becomes active");
                if let Some(desktop) = desktop.filter(|&id| self.find_chat(id).is_some()) {
                    self.state.active = Some(desktop);
                    self.save();
                }
                self.remote.hub.send(client, Outgoing::Created { chat: created }.to_json());
            }
        }
        Ok(())
    }

    fn stage_phone_job(&mut self, client: ClientId, command: Command) -> Result<(), String> {
        let runner = self.tools.as_ref().ok_or(NO_TOOLS)?.runner();
        let (job, kind, target, statement) = match &command {
            Command::SshRun { job, host, command, cwd } => {
                let host = runner.hosts().into_iter().find(|saved| saved.id == *host)
                    .ok_or("Không tìm thấy máy chủ.")?;
                let target = format!("{} · {}", host.title(), host.target());
                let target = if cwd.is_empty() { target } else { format!("{target} · {cwd}") };
                (*job, "ssh", target, command.as_str())
            }
            Command::DbRun { job, connection, database, sql } => {
                let connection = runner.connections().into_iter().find(|saved| saved.id == *connection)
                    .ok_or("Không tìm thấy kết nối CSDL.")?;
                let database = if database.trim().is_empty() { connection.initial_database() } else { database.trim().to_owned() };
                (*job, "db", format!("{} · {database}", connection.title()), sql.as_str())
            }
            _ => unreachable!(),
        };
        if statement.len() > 64 * 1024 {
            return Err("Câu lệnh vượt giới hạn 64 KB.".into());
        }
        if statement.trim().is_empty() {
            return Err("Hãy nhập câu lệnh.".into());
        }
        if self.remote.pending_jobs.len() >= MAX_JOBS
            || self.remote.pending_jobs.contains_key(&(client, job))
            || self.remote.jobs.lock().unwrap_or_else(|p| p.into_inner()).contains_key(&(client, job))
        {
            return Err("Có lệnh đang chờ. Hãy đợi rồi thử lại.".into());
        }
        let reply = Outgoing::JobQuestion { job, kind, target, command: statement }.to_json();
        self.remote.pending_jobs.insert((client, job), (std::time::Instant::now(), command));
        self.remote.hub.send(client, reply);
        Ok(())
    }

    fn remote_send(&mut self, ctx: &egui::Context, chat: u64, text: &str, images: &[String]) -> Result<(), String> {
        if self.find_chat(chat).is_none() {
            return Err(NOT_FOUND.into());
        }
        if self.deleting.as_ref().is_some_and(|(id, _)| *id == chat) {
            return Err("Cuộc trò chuyện này đang được xóa.".into());
        }
        if text.is_empty() && images.is_empty() {
            return Ok(());
        }
        if images.len() > MAX_IMAGES {
            return Err(format!("Mỗi tin nhắn gửi tối đa {MAX_IMAGES} ảnh."));
        }
        if self.queue_full(chat) {
            return Err(crate::QUEUE_FULL.into());
        }
        let images = images
            .iter()
            .map(|data| {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|_| "Ảnh gửi lên bị lỗi.".to_owned())?;
                crate::pasted_image::save(&self.root, chat, bytes)
                    .map(|captured| captured.path)
                    .map_err(|e| format!("Không lưu được ảnh. {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let prompt = if text.is_empty() { crate::ATTACHMENTS_PROMPT } else { text };
        // A new message from the phone is also a retry for a blocked queue.
        self.blocked_queue.remove(&chat);
        self.enqueue(
            ctx,
            chat,
            store::PendingMessage { prompt: prompt.to_owned(), attachments: Vec::new(), images, from_phone: true },
        );
        if self.blocked_queue.contains(&chat) {
            // The desktop opened its account panel or set a notice; tell the phone why.
            return Err(self.notice.clone().unwrap_or_else(|| {
                "Tin đã vào hàng đợi nhưng agent chưa chạy được: chưa cài hoặc chưa đăng nhập trên máy tính.".into()
            }));
        }
        Ok(())
    }

    fn find_chat(&self, id: u64) -> Option<&store::Chat> {
        self.state.chats.iter().find(|chat| chat.id == id)
    }

    /// Changes here mean the phone must refresh the chat or its list row.
    /// Streaming text is excluded: it travels as separate deltas.
    fn fingerprint(&self, chat: &store::Chat) -> u64 {
        let mut hash = DefaultHasher::new();
        (chat.id, &chat.title, chat.pinned, chat.provider.label(), &chat.directory).hash(&mut hash);
        (self.runners.contains_key(&chat.id), self.blocked_queue.contains(&chat.id)).hash(&mut hash);
        for message in self.state.pending.get(&chat.id).into_iter().flatten() {
            message.prompt.hash(&mut hash);
        }
        chat.turns.len().hash(&mut hash);
        if let Some(turn) = chat.turns.last() {
            (&turn.status, turn.changes.len()).hash(&mut hash);
        }
        hash.finish()
    }

    fn chat_list(&self) -> String {
        let chats = self
            .state
            .chats
            .iter()
            .map(|chat| ChatSummary {
                id: chat.id,
                title: &chat.title,
                agent: chat.provider.label(),
                folder: protocol::folder(chat),
                pinned: chat.pinned,
                running: self.runners.contains_key(&chat.id),
                blocked: self.blocked_queue.contains(&chat.id),
                queued: self.state.pending.get(&chat.id).map_or(0, |queue| queue.len()),
                turns: chat.turns.len(),
            })
            .collect();
        Outgoing::Chats { chats, notice: self.notice.as_deref() }.to_json()
    }

    fn chat_view(&self, id: u64, count: usize) -> Option<String> {
        let chat = self.find_chat(id)?;
        let first = chat.turns.len().saturating_sub(count);
        let view = ChatView {
            id,
            title: &chat.title,
            agent: chat.provider.label(),
            folder: protocol::folder(chat),
            running: self.runners.contains_key(&id),
            blocked: self.blocked_queue.contains(&id),
            queued: self
                .state
                .pending
                .get(&id)
                .into_iter()
                .flatten()
                .map(|message| message.prompt.as_str())
                .collect(),
            first,
            turns: chat.turns[first..].iter().map(protocol::turn_view).collect(),
        };
        Some(Outgoing::Chat { chat: view }.to_json())
    }
}

/// Bytes of a turn picture fit for 4G: pictures Map AI saved itself are
/// already small JPEGs; anything else is shrunk to a 2048 px JPEG.
fn phone_copy(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    const SMALL: u64 = 1_500_000;
    let is_jpeg = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"));
    if is_jpeg && std::fs::metadata(path)?.len() <= SMALL {
        return std::fs::read(path);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(limits);
    let mut picture = reader.decode().map_err(std::io::Error::other)?;
    if picture.width() > 2048 || picture.height() > 2048 {
        picture = picture.resize(2048, 2048, image::imageops::FilterType::Triangle);
    }
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
        .encode_image(&picture.into_rgb8())
        .map_err(std::io::Error::other)?;
    Ok(bytes)
}

impl Remote {
    /// Registers a phone command so `cancel` can stop it.
    fn start_job(&self, client: ClientId, job: u64) -> Result<tokio_util::sync::CancellationToken, String> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        if jobs.contains_key(&(client, job)) {
            return Err("Lệnh này đang chạy.".into());
        }
        if jobs.len() >= MAX_JOBS {
            return Err(format!("Đang chạy {MAX_JOBS} lệnh từ điện thoại. Đợi bớt rồi thử lại."));
        }
        let token = tokio_util::sync::CancellationToken::new();
        jobs.insert((client, job), token.clone());
        Ok(token)
    }

    /// Streams one agent event of turn `turn` to the phones watching `chat`.
    pub(crate) fn forward(&self, chat: u64, turn: usize, event: &Event) {
        let message = match event {
            Event::Update(Update::Delta(text)) => Outgoing::Delta { chat, turn, text },
            Event::Update(Update::Final(text)) => Outgoing::Answer { chat, turn, text },
            Event::Update(Update::Tool(text)) => Outgoing::Tool { chat, turn, text },
            Event::Update(Update::Error(text)) => Outgoing::Status { chat, turn, text: Some(text) },
            Event::Files(files) => Outgoing::Files { chat, turn, files: protocol::files(files) },
            // Session ids stay on the desktop; Done is covered by the
            // fingerprint, which sends the finished turn as a whole.
            Event::Update(Update::Session(_) | Update::Tokens(_)) | Event::Done(_) => return,
        };
        self.hub.to_viewers(chat, || message.to_json());
    }
}
