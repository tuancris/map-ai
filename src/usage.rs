use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Default)]
pub struct Report {
    pub windows: Vec<Window>,
    pub credits: Option<String>,
}

#[derive(Clone)]
pub struct Window {
    pub group: String,
    pub label: String,
    pub left: Option<f64>,
    pub reset: Option<u64>,
    pub disabled: bool,
    pub account_session: bool,
}

impl Report {
    pub fn has_data(&self) -> bool {
        !self.windows.is_empty() || self.credits.is_some()
    }
}

pub fn codex(data: &Value) -> Report {
    let mut report = Report::default();
    let buckets = data["rateLimitsByLimitId"].as_object();
    if let Some(buckets) = buckets.filter(|buckets| !buckets.is_empty()) {
        for (id, bucket) in buckets {
            add_codex_bucket(&mut report, id, bucket);
        }
    } else if data["rateLimits"].is_object() {
        add_codex_bucket(&mut report, "codex", &data["rateLimits"]);
    }
    report
}

fn add_codex_bucket(report: &mut Report, id: &str, bucket: &Value) {
    let base = id == "codex" || bucket["limitId"] == "codex";
    let group = if base {
        ""
    } else {
        bucket["limitName"]
            .as_str()
            .or_else(|| bucket["normalModelSlug"].as_str())
            .unwrap_or(id)
    };
    for key in ["primary", "secondary"] {
        let row = &bucket[key];
        if !row.is_object() {
            continue;
        }
        let label = match row["windowDurationMins"].as_u64() {
            Some(300) => "Giới hạn 5 giờ".into(),
            Some(10080) => "Giới hạn hàng tuần".into(),
            Some(1440) => "Giới hạn hàng ngày".into(),
            Some(43200 | 44640) => "Giới hạn hàng tháng".into(),
            Some(minutes) if minutes % 1440 == 0 => format!("Giới hạn {} ngày", minutes / 1440),
            Some(minutes) if minutes % 60 == 0 => format!("Giới hạn {} giờ", minutes / 60),
            Some(minutes) => format!("Giới hạn {minutes} phút"),
            None if key == "primary" => "Giới hạn chính".into(),
            None => "Giới hạn bổ sung".into(),
        };
        report.windows.push(Window {
            group: group.into(),
            label,
            disabled: false,
            left: used_to_left(row["usedPercent"].as_f64()),
            reset: row["resetsAt"].as_u64().filter(|&timestamp| timestamp != 0),
            account_session: base && row["windowDurationMins"] == 300,
        });
    }
    let credits = &bucket["credits"];
    if base || report.credits.is_none() {
        if credits["unlimited"] == true {
            report.credits = Some("Không giới hạn".into());
        } else if let Some(balance) = credits["balance"].as_str() {
            report.credits = Some(balance.to_owned());
        } else if credits["hasCredits"] == false && report.credits.is_none() {
            report.credits = Some("0".into());
        }
    }
}

pub fn claude(output: &[u8]) -> Report {
    for line in output.split(|&byte| byte == b'\n') {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(rows) = message["usage_report"]["rate_limits"]["limits"].as_array() else {
            continue;
        };
        let windows = rows
            .iter()
            .filter_map(|row| {
                let kind = row["kind"].as_str()?;
                let group = row["group"].as_str().unwrap_or_default();
                let timeframe = match group {
                    "session" => "Giới hạn 5 giờ",
                    "weekly" => "Giới hạn hàng tuần",
                    _ => kind,
                };
                let scope = row["scope"]["model"]["display_name"]
                    .as_str()
                    .or_else(|| row["scope"]["surface"]["display_name"].as_str());
                let label = match (kind, scope) {
                    (_, Some(scope)) => format!("{timeframe} · {scope}"),
                    ("session" | "weekly_all", _) => timeframe.into(),
                    (_, _) if timeframe == kind => kind.into(),
                    (_, _) => format!("{timeframe} · {kind}"),
                };
                Some(Window {
                    group: String::new(),
                    label,
                    disabled: false,
                    left: used_to_left(row["percent"].as_f64()),
                    reset: row["resets_at"].as_str().and_then(parse_timestamp),
                    account_session: kind == "session" && scope.is_none(),
                })
            })
            .collect();
        return Report {
            windows,
            credits: None,
        };
    }
    Report::default()
}

pub fn antigravity(output: &[u8]) -> Report {
    let mut windows: Vec<Window> = String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let group = fields.next()?;
            let kind = fields.next()?;
            let label = match kind.trim() {
                "Five Hour Limit Remaining" => "Giới hạn 5 giờ",
                "Weekly Limit Remaining" => "Giới hạn hàng tuần",
                _ => return None,
            };
            let remaining = fields.next()?.trim();
            let disabled = remaining.eq_ignore_ascii_case("disabled");
            let left = remaining
                .strip_suffix('%')
                .and_then(|number| number.trim().parse::<f64>().ok())
                .filter(|number| (0.0..=100.0).contains(number));
            if left.is_none() && !disabled {
                return None;
            }
            let group = match group.trim() {
                "Gemini Models" => "Model Gemini",
                "Claude and GPT models" => "Model Claude và GPT",
                other => other,
            };
            Some(Window {
                group: group.into(),
                label: label.into(),
                left,
                disabled,
                account_session: false,
                reset: fields
                    .next()
                    .and_then(|value| parse_timestamp(value.trim())),
            })
        })
        .collect();
    windows.sort_by(|a, b| a.group.cmp(&b.group).reverse().then(a.label.cmp(&b.label)));
    Report {
        windows,
        credits: None,
    }
}

fn used_to_left(used: Option<f64>) -> Option<f64> {
    used.filter(|percent| percent.is_finite())
        .map(|percent| 100.0 - percent.clamp(0.0, 100.0))
}

pub fn cli_tokens(provider: Provider, event: &Value, fresh: bool) -> Option<u64> {
    let usage = &event["usage"];
    let number = |key: &str| usage[key].as_u64().unwrap_or_default();
    match provider {
        Provider::Claude if event["type"] == "result" => {
            // A resumed Claude session can restore historical modelUsage totals.
            if let Some(models) = event["modelUsage"].as_object().filter(|models| fresh && !models.is_empty()) {
                let total = models.values().flat_map(|model| {
                    ["inputTokens", "outputTokens", "cacheReadInputTokens", "cacheCreationInputTokens"]
                        .map(|field| model[field].as_u64().unwrap_or_default())
                }).fold(0_u64, u64::saturating_add);
                if total > 0 {
                    return Some(total);
                }
            }
            usage.is_object().then(|| {
                number("input_tokens")
                    .saturating_add(number("output_tokens"))
                    .saturating_add(number("cache_read_input_tokens"))
                    .saturating_add(number("cache_creation_input_tokens"))
            })
        }
        Provider::Codex if fresh && event["type"] == "turn.completed" && usage.is_object() => {
            Some(number("input_tokens").saturating_add(number("output_tokens")))
        }
        _ => None,
    }
}

pub struct CodexTokens {
    previous: Option<u64>,
    resumed: bool,
}

impl CodexTokens {
    pub fn new(resumed: bool) -> Self {
        Self { previous: None, resumed }
    }

    pub fn observe(&mut self, usage: &Value) -> Option<u64> {
        let count = |value: &Value| -> Option<u64> {
            Some(value["inputTokens"].as_u64()?.saturating_add(value["outputTokens"].as_u64()?))
        };
        let total = count(&usage["total"])?;
        let delta = match self.previous {
            Some(previous) => total.checked_sub(previous)?,
            None if self.resumed => count(&usage["last"])?.min(total),
            None => total,
        };
        self.previous = Some(total);
        (delta > 0).then_some(delta)
    }
}

// Providers return RFC 3339 timestamps with either Z or an explicit offset.
fn parse_timestamp(value: &str) -> Option<u64> {
    let (date, rest) = value.split_once('T')?;
    let mut date = date.split('-').map(|part| part.parse::<i32>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    if !(1970..=2200).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || date.next().is_some()
    {
        return None;
    }
    let zone_start = rest.find(['Z', '+', '-'])?;
    let clock = rest.get(..zone_start)?.split('.').next()?;
    let mut clock = clock.split(':').map(|part| part.parse::<i32>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    if !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
        || clock.next().is_some()
    {
        return None;
    }
    let zone = rest.get(zone_start..)?;
    let offset = if zone == "Z" {
        0
    } else {
        let (hours, minutes) = zone.get(1..)?.split_once(':')?;
        let (hours, minutes) = (hours.parse::<i64>().ok()?, minutes.parse::<i64>().ok()?);
        if !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) {
            return None;
        }
        (hours * 3600 + minutes * 60) * if zone.starts_with('-') { -1 } else { 1 }
    };
    // Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
    let (y, m) = (year as i64 - i64::from(month <= 2), month as i64);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let seconds = days * 86_400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64;
    u64::try_from(seconds as i64 - offset).ok()
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn reset_label(reset: Option<u64>, now: u64) -> String {
    let Some(reset) = reset else {
        return "Chưa có giờ đặt lại".into();
    };
    if reset <= now {
        return "Đã tới giờ đặt lại".into();
    }
    let seconds = reset - now;
    if seconds < 60 {
        return "Đặt lại trong chưa tới 1 phút".into();
    }
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let duration = match (hours / 24, hours % 24, minutes) {
        (0, 0, m) => format!("{m} phút"),
        (0, h, m) => format!("{h} giờ {m} phút"),
        (d, h, _) => format!("{d} ngày {h} giờ"),
    };
    format!("Đặt lại sau {duration}")
}

use crate::{design, provider::Provider, run};
use eframe::egui::{self, Align, Frame, Layout, Margin, RichText};
use std::{
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Panel {
    open: bool,
    key: Option<(Provider, String)>,
    report: Option<Report>,
    pending: Option<mpsc::Receiver<Result<Report, String>>>,
    error: Option<String>,
    updated: Option<Instant>,
    pub observation: Option<crate::usage_devices::Quota>,
    /// Last report per account, shown instantly while a fresh one loads.
    cache: std::collections::HashMap<(Provider, String), (Report, Instant)>,
}

impl Panel {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn forget(&mut self, provider: Provider, profile: &str) {
        if self
            .key
            .as_ref()
            .is_some_and(|(p, alias)| *p == provider && alias == profile)
        {
            self.key = None;
            self.report = None;
            self.pending = None;
            self.error = None;
            self.updated = None;
        }
    }

    pub fn refresh_soon(&mut self, provider: Provider, profile: &str) {
        if self
            .key
            .as_ref()
            .is_some_and(|(p, alias)| *p == provider && alias == profile)
        {
            self.updated = None;
        }
    }

    fn refresh(&mut self, ctx: &egui::Context, root: &Path, provider: Provider, profile: &str) {
        if self.pending.is_some() {
            return;
        }
        let (send, receive) = mpsc::channel();
        self.pending = Some(receive);
        self.error = None;
        let root = root.to_owned();
        let profile = profile.to_owned();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(
                run::read_usage(&root, provider, &profile).map_err(|error| error.to_string()),
            );
            ctx.request_repaint();
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        root: &Path,
        provider: Provider,
        profile: &str,
        account: &str,
        available: bool,
    ) {
        let key = (provider, profile.to_owned());
        let changed = self.key.as_ref() != Some(&key);
        if changed {
            self.pending = None;
            self.error = None;
            match self.cache.remove(&key) {
                Some((report, at)) => {
                    self.report = Some(report);
                    self.updated = Some(at);
                }
                None => {
                    self.report = None;
                    self.updated = None;
                }
            }
            self.key = Some(key);
        }
        if !available {
            self.pending = None;
            self.report = None;
            self.updated = None;
        }
        if let Some(pending) = &self.pending {
            let result = match pending.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Không nhận được số liệu.".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.pending = None;
                self.updated = Some(Instant::now());
                match result {
                    Ok(report) => {
                        self.observation = crate::usage_devices::Quota::from_report(&report);
                        if let Some(key) = &self.key {
                            let copy = report.clone();
                            self.cache.insert(key.clone(), (copy, Instant::now()));
                        }
                        self.report = Some(report)
                    }
                    Err(error) => {
                        self.error = Some(error);
                        self.report = None;
                    }
                }
            }
        }
        let refreshable = available && provider != Provider::Grok;
        // Prefetch in the background so opening the panel shows numbers at once.
        let stale = self
            .updated
            .is_none_or(|time| time.elapsed() >= Duration::from_secs(60));
        if refreshable && stale && self.pending.is_none() && self.error.is_none() {
            self.refresh(ui.ctx(), root, provider, profile);
        }
        if !self.open {
            return;
        }
        let width = (ui.ctx().screen_rect().width() - 64.0).clamp(440.0, 580.0);
        let height = (ui.ctx().screen_rect().height() - 175.0).max(155.0);
        let mut refresh = false;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::new("usage-table"))
            .frame(design::dialog(ui.ctx()))
            .backdrop_color(design::backdrop())
            .show(ui.ctx(), |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.horizontal(|ui| {
                    ui.label(design::headline("Hạn mức sử dụng", 20.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        close = design::icon_button(ui, design::Icon::Close, "Đóng", true).clicked();
                        if refreshable {
                            refresh |=
                                design::refresh_button(ui, "Làm mới", self.pending.is_some())
                                    .clicked();
                        }
                    });
                });
                ui.add(
                    egui::Label::new(design::note(format!("{} · {account}", provider.label())))
                        .truncate(),
                );
                design::divider(ui);
                if !available {
                    ui.label(design::note("Đăng nhập tài khoản để xem hạn mức."));
                } else if provider == Provider::Grok {
                    ui.label(design::note(
                    "Grok (Cursor) hiển thị số dư và ngày đặt lại trong bảng điều khiển theo gói của bạn.",
                ));
                    for (label, url) in [
                        (
                            "Mở trang mức sử dụng Grok (Cursor)",
                            "https://cursor.com/dashboard",
                        ),
                        ("Mở mức sử dụng gói X", "https://grok.com/dashboard"),
                    ] {
                        if ui.add(design::secondary(label)).clicked() {
                            let _ = crate::platform::open(url);
                        }
                    }
                } else {
                    let due = self
                        .updated
                        .is_none_or(|time| time.elapsed() >= Duration::from_secs(120));
                    refresh |= due && self.pending.is_none();
                    ui.ctx().request_repaint_after(Duration::from_secs(20));
                    if let Some(report) = self.report.as_ref().filter(|report| report.has_data()) {
                        let time = now();
                        let estimated_height = 10.0
                            + 72.0 * report.windows.len() as f32
                            + 26.0
                                * report
                                    .windows
                                    .iter()
                                    .map(|window| window.group.as_str())
                                    .filter(|group| !group.is_empty())
                                    .collect::<std::collections::HashSet<_>>()
                                    .len() as f32;
                        if estimated_height > height {
                            egui::ScrollArea::vertical()
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .id_salt("usage-windows")
                                .max_height(height)
                                .min_scrolled_height(height)
                                .auto_shrink([false, false])
                                .show(ui, |ui| usage_table(ui, report, width, time));
                        } else {
                            usage_table(ui, report, width, time);
                        }
                        if let Some(balance) = &report.credits {
                            let label = if balance == "Không giới hạn" {
                                balance.to_owned()
                            } else {
                                format!("{balance} credit")
                            };
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.add_space(14.0);
                                ui.label(design::note("Credit"));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add_space(14.0);
                                    ui.label(design::medium(label, 13.5));
                                });
                            });
                        }
                        if self.pending.is_some() {
                            ui.label(design::note("Đang cập nhật…"));
                        }
                    } else if self.pending.is_some()
                        || (self.report.is_none() && self.error.is_none())
                    {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(design::note("Đang tải hạn mức…"));
                        });
                    } else if let Some(error) = &self.error {
                        ui.label(design::note("Chưa tải được hạn mức."))
                            .on_hover_text(error);
                    } else {
                        ui.label(design::note("Gói này chưa trả về số liệu hạn mức."));
                    }
                }
            });
        if close || modal.should_close() {
            self.open = false;
        }
        if self.open && refresh {
            self.refresh(ui.ctx(), root, provider, profile);
        }
    }
}

fn usage_table(ui: &mut egui::Ui, report: &Report, width: f32, time: u64) {
    let mut previous = "";
    ui.spacing_mut().item_spacing.y = 6.0;
    for window in &report.windows {
        if !window.group.is_empty() && previous != window.group {
            ui.add_space(4.0);
            ui.label(design::caption(window.group.to_uppercase()));
        }
        previous = &window.group;
        usage_row(ui, window, time, width);
    }
}

fn usage_row(ui: &mut egui::Ui, window: &Window, now: u64, width: f32) {
    let color = match window.left {
        _ if window.disabled => design::colors(ui.ctx()).faint,
        Some(left) if left <= 10.0 => design::colors(ui.ctx()).accent,
        Some(left) if left <= 25.0 => design::colors(ui.ctx()).warning,
        _ => design::colors(ui.ctx()).success,
    };
    let amount = if window.disabled {
        "Chưa mở".into()
    } else {
        window.left.map_or_else(
            || "—".to_owned(),
            |left| {
                if left.fract() == 0.0 {
                    format!("{left:.0}%")
                } else {
                    format!("{left:.1}%")
                }
            },
        )
    };
    let reset = if window.disabled {
        String::new()
    } else {
        reset_label(window.reset, now)
    };
    Frame::new()
        .fill(design::colors(ui.ctx()).side)
        .corner_radius(10)
        .inner_margin(Margin::symmetric(14, 11))
        .show(ui, |ui| {
            ui.set_width(width - 28.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add(egui::Label::new(design::medium(&window.label, 13.5)).truncate());
                    if !reset.is_empty() {
                        ui.label(design::note(reset));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.vertical(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                            ui.label(
                                RichText::new(amount)
                                    .font(design::bold_font(15.0))
                                    .color(color),
                            );
                            ui.label(design::note("còn"));
                        });
                        let (bar, _) =
                            ui.allocate_exact_size(egui::vec2(150.0, 6.0), egui::Sense::hover());
                        ui.painter().rect_filled(bar, 3, design::colors(ui.ctx()).border);
                        if let Some(left) = window.left.filter(|_| !window.disabled) {
                            let mut filled = bar;
                            filled.set_width((bar.width() * (left as f32 / 100.0)).clamp(0.0, bar.width()));
                            if filled.width() > 0.5 {
                                ui.painter().rect_filled(filled, 3, color);
                            }
                        }
                    });
                });
            });
        });
}

#[cfg(test)]
mod timestamp_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_rfc3339_without_libc() {
        assert_eq!(parse_timestamp("2026-11-29T07:56:57Z"), Some(1795939017));
        assert_eq!(parse_timestamp("2024-02-29T23:00:00+07:00"), Some(1709222400));
    }

    #[test]
    fn reads_agent_tokens_without_counting_cached_codex_input_twice() {
        let mut event = json!({"type": "result", "usage": {
            "input_tokens": 8, "output_tokens": 2, "cache_read_input_tokens": 30,
            "cache_creation_input_tokens": 10
        }});
        assert_eq!(cli_tokens(Provider::Claude, &event, true), Some(50));
        event["modelUsage"] = json!({
            "main": {"inputTokens": 10, "outputTokens": 5, "cacheReadInputTokens": 30, "cacheCreationInputTokens": 10},
            "child": {"inputTokens": 5, "outputTokens": 2, "thinkingTokens": 2}
        });
        assert_eq!(cli_tokens(Provider::Claude, &event, true), Some(62));
        assert_eq!(cli_tokens(Provider::Claude, &event, false), Some(50));
        assert_eq!(cli_tokens(Provider::Claude, &json!({"type": "assistant", "usage": {}}), true), None);

        let mut codex = CodexTokens::new(false);
        let first = json!({"total": {"inputTokens": 20, "cachedInputTokens": 15, "outputTokens": 5}});
        let next = json!({"total": {"inputTokens": 30, "cachedInputTokens": 18, "outputTokens": 10}});
        assert_eq!(codex.observe(&first), Some(25));
        assert_eq!(codex.observe(&first), None);
        assert_eq!(codex.observe(&next), Some(15));
        assert_eq!(codex.observe(&first), None);
    }
}
