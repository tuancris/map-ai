//! Map AI visual system: palette, type scale, controls and painted icons.
//!
//! Every control shares one height (`CONTROL`) and one corner radius so rows
//! line up; icons are painted with strokes instead of an icon font to keep the
//! binary and the font atlas small.

use crate::provider::Provider;
use eframe::egui::{
    self, epaint::Shadow, pos2, vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions,
    FontFamily, FontId, Frame, Margin, Pos2, Rect, Response, RichText, Sense, Stroke, Ui,
    WidgetText,
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    Light,
    Dark,
}

impl Appearance {
    pub fn theme(self) -> egui::Theme {
        match self {
            Self::Light => egui::Theme::Light,
            Self::Dark => egui::Theme::Dark,
        }
    }
}

pub struct Palette {
    pub ink: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub action: Color32,
    pub action_hover: Color32,
    pub accent_soft: Color32,
    pub canvas: Color32,
    pub side: Color32,
    pub card: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub bubble: Color32,
    pub code_bg: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub selection: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const LIGHT: Palette = Palette {
    ink: rgb(0x252628),
    muted: rgb(0x57595E),
    faint: rgb(0x717378),
    accent: rgb(0xAD412D),
    action: rgb(0xAE412D),
    action_hover: rgb(0x933625),
    accent_soft: rgb(0xFFF0EB),
    canvas: rgb(0xFDFDFD),
    side: rgb(0xF7F7F8),
    card: rgb(0xFFFFFF),
    border: rgb(0xE2E3E5),
    border_strong: rgb(0xCACCD0),
    hover: rgb(0xEBECEE),
    selected: rgb(0xE6E7E9),
    bubble: rgb(0xF0F0F1),
    code_bg: rgb(0xF4F5F6),
    success: rgb(0x236447),
    success_soft: rgb(0xE6F2EA),
    warning: rgb(0x86551D),
    selection: rgb(0xE1E3E8),
};

pub const DARK: Palette = Palette {
    ink: rgb(0xE7E7E7),
    muted: rgb(0xB9B9B9),
    faint: rgb(0xA5A5A5),
    accent: rgb(0xFF9E86),
    action: rgb(0xB34431),
    action_hover: rgb(0xA33E2C),
    accent_soft: rgb(0x343434),
    canvas: rgb(0x191919),
    side: rgb(0x212121),
    card: rgb(0x2D2D2D),
    border: rgb(0x383838),
    border_strong: rgb(0x555555),
    hover: rgb(0x333333),
    selected: rgb(0x3D3D3D),
    bubble: rgb(0x272727),
    code_bg: rgb(0x242424),
    success: rgb(0x93D6B3),
    success_soft: rgb(0x293A31),
    warning: rgb(0xE9B87E),
    selection: rgb(0x434343),
};

pub fn colors(ctx: &egui::Context) -> &'static Palette {
    if ctx.theme() == egui::Theme::Dark {
        &DARK
    } else {
        &LIGHT
    }
}

pub const CONTROL: f32 = 34.0;
pub const RADIUS: u8 = 9;
pub const READING_WIDTH: f32 = 740.0;

pub fn provider_color(provider: Provider) -> Color32 {
    match provider {
        Provider::Codex => Color32::from_rgb(16, 143, 112),
        Provider::Claude => Color32::from_rgb(217, 119, 87),
        Provider::Grok => Color32::from_rgb(127, 119, 160),
        Provider::Antigravity => Color32::from_rgb(66, 133, 244),
        Provider::Free => Color32::from_rgb(22, 163, 102),
    }
}

fn family(name: &str) -> FontFamily {
    FontFamily::Name(Arc::from(name))
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn medium_font(size: f32) -> FontId {
    FontId::new(size, family("medium"))
}

pub fn bold_font(size: f32) -> FontId {
    FontId::new(size, family("bold"))
}

pub fn medium(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(medium_font(size))
}

pub fn headline(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(bold_font(size))
}

pub fn note(text: impl Into<String>) -> RichText {
    RichText::new(text).size(13.0).weak()
}

pub fn caption(text: impl Into<String>) -> RichText {
    RichText::new(text).font(medium_font(12.0)).weak()
}

pub fn panel(ctx: &egui::Context) -> Frame {
    let p = colors(ctx);
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(12)
}

pub fn shadow() -> Shadow {
    Shadow {
        offset: [0, 12],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(48),
    }
}

pub fn soft_shadow() -> Shadow {
    Shadow {
        offset: [0, 2],
        blur: 10,
        spread: 0,
        color: Color32::from_black_alpha(18),
    }
}

/// Standard modal frame.
pub fn dialog(ctx: &egui::Context) -> Frame {
    panel(ctx)
        .corner_radius(16)
        .inner_margin(Margin::same(24))
        .shadow(shadow())
}

pub fn backdrop() -> Color32 {
    Color32::from_black_alpha(105)
}

/// Outlined control, same height as combo boxes.
pub fn secondary(text: impl Into<WidgetText>) -> egui::Button<'static> {
    egui::Button::new(text)
        .min_size(vec2(0.0, CONTROL))
        .corner_radius(RADIUS)
}

pub fn primary(ctx: &egui::Context, text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(text)
            .font(medium_font(13.5))
            .color(Color32::WHITE),
    )
    .fill(colors(ctx).action)
    .stroke(Stroke::NONE)
    .corner_radius(RADIUS)
    .min_size(vec2(84.0, CONTROL))
}

/// Text-only action that shows a background on hover.
pub fn quiet(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).size(13.0).weak())
        .frame_when_inactive(false)
        .min_size(vec2(0.0, 28.0))
        .corner_radius(RADIUS)
}

pub fn chip(text: impl Into<WidgetText>) -> egui::Button<'static> {
    egui::Button::new(text)
        .corner_radius(9)
        .min_size(vec2(0.0, 30.0))
}

#[derive(Clone, Copy)]
pub enum Feedback {
    Success,
    Info,
    Error,
}

pub fn feedback(ui: &mut Ui, kind: Feedback, text: &str, dismissible: bool) -> bool {
    let p = colors(ui.ctx());
    let (fill, ink) = match kind {
        Feedback::Success => (p.success_soft, p.success),
        Feedback::Info => (p.side, p.muted),
        Feedback::Error => (p.accent_soft, p.accent),
    };
    Frame::new()
        .fill(fill)
        .corner_radius(10)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (icon, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                let c = icon.center();
                let pen = Stroke::new(1.35_f32, ink);
                ui.painter().circle_stroke(c, 6.5, pen);
                if matches!(kind, Feedback::Success) {
                    ui.painter().line(
                        vec![
                            c + vec2(-3.0, 0.0),
                            c + vec2(-0.7, 2.4),
                            c + vec2(3.4, -2.2),
                        ],
                        pen,
                    );
                } else {
                    ui.painter()
                        .line_segment([c + vec2(0.0, -3.0), c + vec2(0.0, 0.7)], pen);
                    ui.painter().circle_filled(c + vec2(0.0, 3.0), 0.8, ink);
                }
                let label = egui::Label::new(RichText::new(text).size(13.0).color(ink)).wrap();
                if dismissible {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let close = icon_button(ui, Icon::Close, "Đóng thông báo", true).clicked();
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(label);
                        });
                        close
                    })
                    .inner
                } else {
                    ui.add(label);
                    false
                }
            })
            .inner
        })
        .inner
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Plus,
    Send,
    Stop,
    Copy,
    Check,
    Folder,
    File,
    Image,
    Project,
    Settings,
    User,
    Download,
    Close,
    Pin,
    Compose,
    Display,
    Sun,
    Moon,
    Chat,
    Terminal,
    Server,
    Key,
    Search,
    Edit,
    Upload,
    ArrowUp,
    FolderPlus,
    Grid,
    Eye,
    Database,
    NewWindow,
    Back,
    Forward,
    /// Request out, response back, with the letters API in between.
    Api,
}

/// Paints `icon` centred in `rect`.
pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 16.0;
    let p = |x: f32, y: f32| c + vec2(x * s, y * s);
    let pen = Stroke::new(1.55 * s.max(0.85), color);
    match icon {
        Icon::Plus => {
            painter.line_segment([p(-5.5, 0.0), p(5.5, 0.0)], pen);
            painter.line_segment([p(0.0, -5.5), p(0.0, 5.5)], pen);
        }
        Icon::Compose => {
            painter.rect_stroke(
                Rect::from_min_max(p(-6.0, -5.0), p(5.0, 6.0)),
                2.0 * s,
                pen,
                egui::StrokeKind::Middle,
            );
            painter.line_segment([p(-1.0, 1.0), p(6.5, -6.5)], pen);
        }
        Icon::Send => {
            painter.line_segment([p(0.0, 5.5), p(0.0, -5.5)], pen);
            painter.line(vec![p(-4.5, -1.0), p(0.0, -5.5), p(4.5, -1.0)], pen);
        }
        Icon::Stop => {
            painter.rect_filled(
                Rect::from_center_size(c, vec2(8.0 * s, 8.0 * s)),
                1.5 * s,
                color,
            );
        }
        Icon::Copy => {
            let front = Rect::from_min_max(p(-2.0, -2.0), p(5.5, 5.5));
            painter.line(
                vec![p(-5.2, 2.4), p(-5.2, -3.7), p(-3.7, -5.2), p(2.4, -5.2)],
                pen,
            );
            painter.rect_stroke(front, 1.5 * s, pen, egui::StrokeKind::Middle);
        }
        Icon::Check => {
            painter.line(vec![p(-5.0, 0.5), p(-1.5, 4.0), p(5.0, -4.0)], pen);
        }
        Icon::Folder | Icon::Project => {
            painter.line(
                vec![
                    p(-6.5, -4.5),
                    p(-2.0, -4.5),
                    p(-0.5, -2.8),
                    p(6.5, -2.8),
                    p(6.5, 5.0),
                    p(-6.5, 5.0),
                    p(-6.5, -4.5),
                ],
                pen,
            );
            if icon == Icon::Project {
                painter.line_segment([p(-2.2, 1.1), p(2.2, 1.1)], pen);
                painter.line_segment([p(0.0, -1.0), p(0.0, 3.1)], pen);
            }
        }
        Icon::File => {
            painter.line(
                vec![
                    p(1.0, -6.0),
                    p(-4.5, -6.0),
                    p(-5.5, -5.0),
                    p(-5.5, 5.0),
                    p(-4.5, 6.0),
                    p(4.5, 6.0),
                    p(5.5, 5.0),
                    p(5.5, -1.5),
                    p(1.0, -6.0),
                    p(1.0, -1.5),
                    p(5.5, -1.5),
                ],
                pen,
            );
        }
        Icon::Image => {
            painter.rect_stroke(
                Rect::from_min_max(p(-6.0, -5.3), p(6.0, 5.3)),
                2.0 * s,
                pen,
                egui::StrokeKind::Middle,
            );
            painter.circle_filled(p(-2.7, -2.1), 0.9 * s, color);
            painter.line(
                vec![
                    p(-5.3, 4.1),
                    p(-1.9, 0.8),
                    p(0.0, 2.6),
                    p(3.0, -0.3),
                    p(5.4, 2.0),
                ],
                pen,
            );
        }
        Icon::Settings => {
            let rim: Vec<Pos2> = (0..32)
                .map(|step| {
                    let a = step as f32 * std::f32::consts::TAU / 32.0;
                    let radius = if step % 4 < 2 { 6.2 } else { 4.7 };
                    p(radius * a.cos(), radius * a.sin())
                })
                .collect();
            painter.add(egui::Shape::closed_line(rim, pen));
            painter.circle_stroke(c, 2.0 * s, pen);
        }
        Icon::User => {
            painter.circle_stroke(p(0.0, -2.5), 3.0 * s, pen);
            let points: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let a = std::f32::consts::PI * (1.0 + i as f32 / 16.0);
                    p(5.5 * a.cos(), 6.5 + 4.5 * a.sin())
                })
                .collect();
            painter.line(points, pen);
        }
        Icon::Download => {
            painter.line_segment([p(0.0, -6.0), p(0.0, 2.5)], pen);
            painter.line(vec![p(-3.8, -1.0), p(0.0, 2.8), p(3.8, -1.0)], pen);
            painter.line_segment([p(-6.0, 6.0), p(6.0, 6.0)], pen);
        }
        Icon::Close => {
            painter.line_segment([p(-4.0, -4.0), p(4.0, 4.0)], pen);
            painter.line_segment([p(4.0, -4.0), p(-4.0, 4.0)], pen);
        }
        Icon::Display => {
            painter.rect_stroke(
                Rect::from_min_max(p(-6.5, -5.5), p(6.5, 3.5)),
                2.0 * s,
                pen,
                egui::StrokeKind::Middle,
            );
            painter.line_segment([p(0.0, 3.5), p(0.0, 6.0)], pen);
            painter.line_segment([p(-3.0, 6.0), p(3.0, 6.0)], pen);
        }
        Icon::Sun => {
            painter.circle_stroke(c, 3.0 * s, pen);
            for step in 0..8 {
                let a = step as f32 * std::f32::consts::FRAC_PI_4;
                let ray = vec2(a.cos(), a.sin()) * s;
                painter.line_segment([c + ray * 5.0, c + ray * 6.5], pen);
            }
        }
        Icon::Moon => {
            painter.line(
                vec![
                    p(2.5, -6.0),
                    p(-0.8, -5.9),
                    p(-3.7, -4.0),
                    p(-5.4, -1.1),
                    p(-5.0, 2.1),
                    p(-3.0, 4.7),
                    p(0.1, 5.9),
                    p(3.5, 5.1),
                    p(5.8, 2.6),
                    p(2.7, 2.7),
                    p(0.0, 1.0),
                    p(-0.8, -1.9),
                    p(2.5, -6.0),
                ],
                pen,
            );
        }
        Icon::Chat => {
            // Speech bubble with a tail at the lower left.
            painter.line(
                vec![
                    p(-4.0, 4.5),
                    p(-5.0, 4.5),
                    p(-6.5, 3.0),
                    p(-6.5, -3.5),
                    p(-5.0, -5.0),
                    p(5.0, -5.0),
                    p(6.5, -3.5),
                    p(6.5, 3.0),
                    p(5.0, 4.5),
                    p(-0.5, 4.5),
                    p(-4.0, 7.0),
                    p(-4.0, 4.5),
                ],
                pen,
            );
        }
        Icon::Terminal => {
            painter.rect_stroke(
                Rect::from_min_max(p(-7.0, -5.5), p(7.0, 5.5)),
                2.0 * s,
                pen,
                egui::StrokeKind::Middle,
            );
            painter.line(vec![p(-4.0, -2.0), p(-1.5, 0.3), p(-4.0, 2.6)], pen);
            painter.line_segment([p(0.5, 2.6), p(4.0, 2.6)], pen);
        }
        Icon::Server => {
            for top in [-6.0, 0.6] {
                painter.rect_stroke(
                    Rect::from_min_max(p(-6.5, top), p(6.5, top + 5.4)),
                    1.6 * s,
                    pen,
                    egui::StrokeKind::Middle,
                );
                painter.circle_filled(p(-3.8, top + 2.7), 0.9 * s, color);
                painter.line_segment([p(0.5, top + 2.7), p(4.0, top + 2.7)], pen);
            }
        }
        Icon::Key => {
            painter.circle_stroke(p(-3.0, 0.0), 3.4 * s, pen);
            painter.line_segment([p(0.4, 0.0), p(7.0, 0.0)], pen);
            painter.line_segment([p(4.4, 0.0), p(4.4, 2.8)], pen);
            painter.line_segment([p(6.6, 0.0), p(6.6, 2.2)], pen);
        }
        Icon::Search => {
            painter.circle_stroke(p(-1.2, -1.2), 4.6 * s, pen);
            painter.line_segment([p(2.3, 2.3), p(6.0, 6.0)], pen);
        }
        Icon::Edit => {
            painter.line(
                vec![p(-5.5, 5.5), p(-5.0, 2.5), p(3.0, -5.5), p(5.5, -3.0), p(-2.5, 5.0), p(-5.5, 5.5)],
                pen,
            );
            painter.line_segment([p(1.0, -3.5), p(3.5, -1.0)], pen);
        }
        Icon::Upload => {
            painter.line_segment([p(0.0, 3.0), p(0.0, -6.0)], pen);
            painter.line(vec![p(-3.8, -2.2), p(0.0, -6.0), p(3.8, -2.2)], pen);
            painter.line_segment([p(-6.0, 6.0), p(6.0, 6.0)], pen);
        }
        Icon::ArrowUp => {
            painter.line_segment([p(0.0, 5.5), p(0.0, -5.0)], pen);
            painter.line(vec![p(-4.5, -0.5), p(0.0, -5.0), p(4.5, -0.5)], pen);
        }
        Icon::FolderPlus => {
            painter.line(
                vec![
                    p(-6.5, -4.5),
                    p(-2.0, -4.5),
                    p(-0.5, -2.8),
                    p(6.5, -2.8),
                    p(6.5, 5.0),
                    p(-6.5, 5.0),
                    p(-6.5, -4.5),
                ],
                pen,
            );
            painter.line_segment([p(-2.2, 1.1), p(2.2, 1.1)], pen);
            painter.line_segment([p(0.0, -1.0), p(0.0, 3.1)], pen);
        }
        Icon::Grid => {
            for (x, y) in [(-6.0, -6.0), (1.0, -6.0), (-6.0, 1.0), (1.0, 1.0)] {
                painter.rect_stroke(
                    Rect::from_min_max(p(x, y), p(x + 5.0, y + 5.0)),
                    1.4 * s,
                    pen,
                    egui::StrokeKind::Middle,
                );
            }
        }
        Icon::Eye => {
            let top: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.0;
                    let x = -7.0 + 14.0 * t;
                    p(x, -4.2 * (std::f32::consts::PI * t).sin())
                })
                .collect();
            let bottom: Vec<Pos2> = top.iter().map(|q| pos2(q.x, 2.0 * c.y - q.y)).collect();
            painter.line(top, pen);
            painter.line(bottom, pen);
            painter.circle_stroke(c, 2.0 * s, pen);
        }
        Icon::Database => {
            // Cylinder: top ellipse, sides and two lower arcs.
            let ellipse = |cy: f32, full: bool| -> Vec<Pos2> {
                let steps = 24;
                let range = if full { std::f32::consts::TAU } else { std::f32::consts::PI };
                (0..=steps)
                    .map(|i| {
                        let a = i as f32 / steps as f32 * range;
                        p(6.0 * a.cos(), cy + 2.3 * a.sin())
                    })
                    .collect()
            };
            painter.add(egui::Shape::closed_line(ellipse(-4.5, true), pen));
            painter.line(ellipse(0.2, false), pen);
            painter.line(ellipse(4.8, false), pen);
            painter.line_segment([p(-6.0, -4.5), p(-6.0, 4.8)], pen);
            painter.line_segment([p(6.0, -4.5), p(6.0, 4.8)], pen);
        }
        Icon::NewWindow => {
            // Two overlapping windows to signify opening another Map AI window.
            painter.line(
                vec![
                    p(-6.2, 2.2),
                    p(-6.2, -5.8),
                    p(2.2, -5.8),
                    p(2.2, -3.4),
                ],
                pen,
            );
            painter.rect_stroke(
                Rect::from_min_max(p(-2.5, -2.5), p(6.2, 5.8)),
                1.6 * s,
                pen,
                egui::StrokeKind::Middle,
            );
            painter.line_segment([p(-2.5, -0.3), p(6.2, -0.3)], pen);
        }
        Icon::Back => {
            painter.line(vec![p(2.5, -5.0), p(-2.5, 0.0), p(2.5, 5.0)], pen);
        }
        Icon::Forward => {
            painter.line(vec![p(-2.5, -5.0), p(2.5, 0.0), p(-2.5, 5.0)], pen);
        }
        Icon::Api => {
            let pen = Stroke::new(1.35 * s.max(0.85), color);
            painter.line_segment([p(-7.2, -6.6), p(6.8, -6.6)], pen);
            painter.line(vec![p(4.4, -9.0), p(7.0, -6.6), p(4.4, -4.2)], pen);
            painter.line_segment([p(7.2, 6.6), p(-6.8, 6.6)], pen);
            painter.line(vec![p(-4.4, 4.2), p(-7.0, 6.6), p(-4.4, 9.0)], pen);
            painter.text(c, Align2::CENTER_CENTER, "API", bold_font(8.4 * s), color);
        }
        Icon::Pin => {
            // Classic push pin, tilted 45° with the head to the upper right.
            let (sin, cos) = std::f32::consts::FRAC_PI_4.sin_cos();
            let r = |x: f32, y: f32| p(x * cos - y * sin, x * sin + y * cos);
            let fill = |points: Vec<Pos2>| {
                painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
            };
            // Head cap.
            fill(vec![
                r(-3.4, -7.0),
                r(3.4, -7.0),
                r(3.4, -5.4),
                r(-3.4, -5.4),
            ]);
            // Barrel.
            fill(vec![
                r(-2.0, -5.6),
                r(2.0, -5.6),
                r(2.0, -1.0),
                r(-2.0, -1.0),
            ]);
            // Flared base.
            fill(vec![r(-2.0, -1.2), r(2.0, -1.2), r(4.6, 1.8), r(-4.6, 1.8)]);
            // Needle.
            painter.line_segment(
                [r(0.0, 1.6), r(0.0, 7.2)],
                Stroke::new(1.3 * s.max(0.9), color),
            );
        }
    }
}

/// Circular arrow with a solid head; `turn` rotates it (radians) for spinning.
pub fn paint_refresh(painter: &egui::Painter, rect: Rect, color: Color32, turn: f32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.36;
    let pen = Stroke::new((r * 0.24).clamp(1.3, 1.9), color);
    let start = -std::f32::consts::FRAC_PI_2 + 1.15 + turn;
    let sweep = std::f32::consts::TAU - 1.25;
    let at = |a: f32| c + vec2(a.cos(), a.sin()) * r;
    let points: Vec<Pos2> = (0..=32)
        .map(|i| at(start + sweep * i as f32 / 32.0))
        .collect();
    painter.line(points, pen);
    // Solid arrow head tangent to the end of the arc.
    let end = start + sweep;
    let tip = at(end);
    let along = vec2(-end.sin(), end.cos());
    let out = vec2(end.cos(), end.sin());
    let size = r * 0.62;
    painter.add(egui::Shape::convex_polygon(
        vec![
            tip + along * size,
            tip + out * size * 0.72,
            tip - out * size * 0.72,
        ],
        color,
        Stroke::NONE,
    ));
}

/// Round refresh button; spins while `busy`.
pub fn refresh_button(ui: &mut Ui, tooltip: &str, busy: bool) -> Response {
    let p = colors(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    let response = if busy {
        response.interact(Sense::hover())
    } else {
        response
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, !busy, tooltip));
    let hovered = !busy && response.hovered();
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id.with("hover"), hovered, 0.12);
    if t > 0.0 {
        ui.painter()
            .circle_filled(rect.center(), 14.0, p.hover.gamma_multiply(t));
    }
    let turn = if busy {
        ui.ctx().request_repaint();
        (ui.input(|input| input.time) as f32 * 7.0) % std::f32::consts::TAU
    } else {
        // A small nudge on hover hints that the button spins.
        t * 0.35
    };
    let color = if busy {
        p.accent
    } else if hovered {
        p.ink
    } else {
        p.muted
    };
    paint_refresh(ui.painter(), rect.shrink(6.0), color, turn);
    if busy {
        response.on_hover_text("Đang làm mới…")
    } else {
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tooltip)
    }
}

/// Square, frameless icon button that highlights on hover.
pub fn icon_button(ui: &mut Ui, icon: Icon, tooltip: &str, enabled: bool) -> Response {
    let p = colors(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    let response = if enabled {
        response
    } else {
        response.interact(Sense::hover())
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tooltip));
    if ui.is_rect_visible(rect) {
        let active = response.hovered() || response.has_focus();
        if enabled && active {
            ui.painter().rect_filled(rect, RADIUS, p.hover);
        }
        let color = if !enabled {
            p.border_strong
        } else if active {
            p.ink
        } else {
            p.muted
        };
        paint_icon(ui.painter(), rect.shrink(6.0), icon, color);
    }
    if enabled {
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tooltip)
    } else {
        response
    }
}

/// Round accent button used for send / stop in the composer.
pub fn round_button(ui: &mut Ui, icon: Icon, enabled: bool, tooltip: &str) -> Response {
    let p = colors(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(CONTROL, CONTROL), Sense::click());
    let response = if enabled {
        response
    } else {
        response.interact(Sense::hover())
    };
    let fill = match (enabled, response.hovered()) {
        (false, _) => p.selected,
        (true, true) => p.action_hover,
        (true, false) => p.action,
    };
    ui.painter()
        .circle_filled(rect.center(), CONTROL / 2.0, fill);
    paint_icon(
        ui.painter(),
        rect.shrink(8.0),
        icon,
        if enabled { Color32::WHITE } else { p.faint },
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tooltip));
    if enabled {
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tooltip)
    } else {
        response
    }
}

/// Left-aligned list row with optional leading dot and trailing marker.
pub fn list_row(
    ui: &mut Ui,
    label: &str,
    selected: bool,
    dot: Option<Color32>,
    trailing: Option<Icon>,
    height: f32,
) -> Response {
    let p = colors(ui.ctx());
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            p.selected
        } else if response.hovered() || response.has_focus() {
            p.hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, RADIUS, fill);
        let mut left = rect.left() + 10.0;
        if let Some(color) = dot {
            ui.painter()
                .circle_filled(pos2(left + 3.0, rect.center().y), 3.0, color);
            left += 14.0;
        }
        let right = rect.right() - if trailing.is_some() { 26.0 } else { 10.0 };
        let galley = ui.painter().layout(
            label.to_owned(),
            if selected {
                medium_font(13.5)
            } else {
                font(13.5)
            },
            p.ink,
            f32::INFINITY,
        );
        let available = (right - left).max(10.0);
        let galley = if galley.size().x > available {
            let mut job = egui::text::LayoutJob::simple_singleline(
                label.to_owned(),
                if selected {
                    medium_font(13.5)
                } else {
                    font(13.5)
                },
                p.ink,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(available);
            ui.fonts(|fonts| fonts.layout_job(job))
        } else {
            galley
        };
        ui.painter().galley(
            pos2(left, rect.center().y - galley.size().y / 2.0),
            galley,
            p.ink,
        );
        if let Some(icon) = trailing {
            paint_icon(
                ui.painter(),
                Rect::from_center_size(
                    pos2(rect.right() - 14.0, rect.center().y),
                    if icon == Icon::Pin {
                        vec2(14.0, 14.0)
                    } else {
                        vec2(12.0, 12.0)
                    },
                ),
                icon,
                if icon == Icon::Pin { p.muted } else { p.faint },
            );
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Checkbox drawn in the app style (visible on every surface).
pub fn checkbox(ui: &mut Ui, value: &mut bool, label: &str) -> Response {
    let p = colors(ui.ctx());
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font(13.0), p.ink);
    let (rect, mut response) = ui.allocate_exact_size(vec2(22.0 + galley.size().x, 24.0), Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, *value, label));
    let bx = Rect::from_center_size(pos2(rect.left() + 8.0, rect.center().y), vec2(15.0, 15.0));
    if *value {
        ui.painter().rect_filled(bx, 4, p.action);
        let c = bx.center();
        ui.painter().line(
            vec![c + vec2(-3.6, 0.2), c + vec2(-1.0, 2.8), c + vec2(3.8, -2.6)],
            Stroke::new(1.8_f32, Color32::WHITE),
        );
    } else {
        let stroke = if response.hovered() { p.muted } else { p.border_strong };
        ui.painter().rect(bx, 4, p.card, Stroke::new(1.3_f32, stroke), egui::StrokeKind::Inside);
    }
    ui.painter().galley(pos2(rect.left() + 22.0, rect.center().y - galley.size().y / 2.0), galley, p.ink);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Sidebar action with a leading icon.
pub fn nav_row(ui: &mut Ui, icon: Icon, label: &str, badge: bool) -> Response {
    navigation(ui, icon, label, badge, NavStyle::Plain)
}

/// Highlighted sidebar action (accent tint), like "new chat".
pub fn primary_row(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    navigation(ui, icon, label, false, NavStyle::Primary)
}

pub fn new_chat_button(ui: &mut Ui) -> Response {
    navigation(
        ui,
        Icon::Compose,
        "Cuộc trò chuyện mới",
        false,
        NavStyle::Primary,
    )
}

#[derive(Clone, Copy)]
enum NavStyle {
    Plain,
    Primary,
    Section { selected: bool },
}

pub fn section_row(ui: &mut Ui, icon: Icon, label: &str, selected: bool) -> Response {
    navigation(ui, icon, label, false, NavStyle::Section { selected })
}

fn navigation(ui: &mut Ui, icon: Icon, label: &str, badge: bool, style: NavStyle) -> Response {
    let primary = matches!(style, NavStyle::Primary);
    let selected = matches!(style, NavStyle::Section { selected: true });
    let p = colors(ui.ctx());
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(
        vec2(width, if primary { 38.0 } else { 32.0 }),
        Sense::click(),
    );
    response.widget_info(|| match style {
        NavStyle::Section { selected } => {
            egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
        }
        _ => egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label),
    });
    if ui.is_rect_visible(rect) {
        let fill = if response.hovered() || response.has_focus() {
            p.hover
        } else if primary || selected {
            p.accent_soft
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, RADIUS, fill);
        paint_icon(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 19.0, rect.center().y), vec2(16.0, 16.0)),
            icon,
            if badge || primary || selected {
                p.accent
            } else {
                p.muted
            },
        );
        ui.painter().text(
            pos2(rect.left() + 36.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            if primary || selected {
                medium_font(13.5)
            } else {
                font(13.5)
            },
            if badge || primary || selected {
                p.accent
            } else {
                p.ink
            },
        );
        if badge {
            ui.painter()
                .circle_filled(pos2(rect.right() - 14.0, rect.center().y), 3.5, p.accent);
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Pill-shaped segmented control. Returns the option clicked this frame.
pub fn segmented<T: Copy + PartialEq>(
    ui: &mut Ui,
    options: &[(T, &str)],
    selected: T,
    enabled: bool,
) -> Option<T> {
    let p = colors(ui.ctx());
    let mut clicked = None;
    Frame::new()
        .fill(p.side)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(10)
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for &(value, label) in options {
                    let active = value == selected;
                    let galley = ui.painter().layout_no_wrap(
                        label.to_owned(),
                        if active {
                            medium_font(13.0)
                        } else {
                            font(13.0)
                        },
                        if active {
                            p.accent
                        } else if enabled {
                            p.muted
                        } else {
                            p.faint
                        },
                    );
                    let size = vec2(galley.size().x + 24.0, 26.0);
                    let (rect, response) = ui.allocate_exact_size(
                        size,
                        if enabled {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::SelectableLabel,
                            enabled,
                            active,
                            label,
                        )
                    });
                    let fill = if active {
                        p.accent_soft
                    } else if enabled && response.hovered() {
                        p.hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    ui.painter().rect_filled(rect, 7, fill);
                    let color = if active {
                        p.accent
                    } else if enabled {
                        p.muted
                    } else {
                        p.faint
                    };
                    ui.painter()
                        .galley(rect.center() - galley.size() / 2.0, galley, color);
                    if enabled && response.clicked() && !active {
                        clicked = Some(value);
                    }
                    if enabled {
                        response.on_hover_cursor(egui::CursorIcon::PointingHand);
                    }
                }
            });
        });
    clicked
}

pub fn divider(ui: &mut Ui) {
    let p = colors(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, p.border),
    );
}

pub fn connection(ui: &mut Ui, text: &str, connected: bool) {
    let p = colors(ui.ctx());
    let color = if connected { p.success } else { p.muted };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (dot, _) = ui.allocate_exact_size(vec2(6.0, 12.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.0, color);
        ui.label(RichText::new(text).size(12.0).color(color));
    });
}

/// Three pulsing dots shown while an agent has not produced text yet.
pub fn typing(ui: &mut Ui) {
    let p = colors(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(34.0, 18.0), Sense::hover());
    let time = ui.input(|input| input.time);
    for i in 0..3 {
        let phase = ((time * 3.2 - i as f64 * 0.45).sin() * 0.5 + 0.5) as f32;
        let color = Color32::from_rgba_unmultiplied(
            p.muted.r(),
            p.muted.g(),
            p.muted.b(),
            (70.0 + 150.0 * phase) as u8,
        );
        ui.painter().circle_filled(
            pos2(rect.left() + 6.0 + i as f32 * 10.0, rect.center().y),
            3.0,
            color,
        );
    }
    // Animation only: ~12 fps is smooth enough and keeps idle CPU low.
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(80));
}

pub fn mark(ui: &mut Ui, icon: &egui::TextureHandle, size: f32) {
    ui.add(egui::Image::new((icon.id(), vec2(size, size))).corner_radius(size * 0.22));
}

/// Maps a system font file read-only. Pages stay file-backed, so fonts cost
/// no private RAM (a plain read would copy several MB into the heap).
fn system_font(path: &str) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    // Safety: system font files are not modified while the app runs.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    if map.is_empty() {
        return None;
    }
    // The mapping lives for the whole process.
    Some(&**Box::leak(Box::new(map)))
}

fn theme_style(ctx: &egui::Context, theme: egui::Theme, p: &Palette) {
    let mut style = (*ctx.style_of(theme)).clone();
    style.visuals = theme.default_visuals();
    style.visuals.override_text_color = None;
    style.visuals.weak_text_color = Some(p.muted);
    style.visuals.panel_fill = p.canvas;
    style.visuals.window_fill = p.card;
    style.visuals.window_stroke = Stroke::new(1.0_f32, p.border);
    style.visuals.window_shadow = shadow();
    style.visuals.window_corner_radius = CornerRadius::same(12);
    style.visuals.menu_corner_radius = CornerRadius::same(10);
    style.visuals.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(54),
    };
    style.visuals.extreme_bg_color = p.card;
    style.visuals.faint_bg_color = p.side;
    style.visuals.code_bg_color = p.code_bg;
    style.visuals.hyperlink_color = p.accent;
    style.visuals.selection.bg_fill = p.selection;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
    style.visuals.text_cursor.stroke = Stroke::new(1.5_f32, p.accent);
    style.visuals.indent_has_left_vline = false;
    style.visuals.collapsing_header_frame = false;
    style.visuals.button_frame = true;
    for (visual, fill, stroke) in [
        (
            &mut style.visuals.widgets.noninteractive,
            p.canvas,
            p.border,
        ),
        (&mut style.visuals.widgets.inactive, p.card, p.border),
        (&mut style.visuals.widgets.hovered, p.hover, p.border_strong),
        (
            &mut style.visuals.widgets.active,
            p.selected,
            p.border_strong,
        ),
        (&mut style.visuals.widgets.open, p.hover, p.border_strong),
    ] {
        visual.bg_fill = fill;
        visual.weak_bg_fill = fill;
        visual.bg_stroke = Stroke::new(1.0_f32, stroke);
        visual.fg_stroke = Stroke::new(1.0_f32, p.ink);
        visual.corner_radius = CornerRadius::same(RADIUS);
        visual.expansion = 0.0;
    }
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.ink);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.ink);
    style.spacing.item_spacing = vec2(8.0, 9.0);
    style.spacing.button_padding = vec2(12.0, 6.0);
    style.spacing.interact_size.y = CONTROL;
    style.spacing.combo_width = 140.0;
    style.spacing.menu_margin = Margin::same(6);
    style.spacing.scroll.floating = true;
    style.spacing.scroll.bar_width = 5.0;
    style.spacing.icon_width = 12.0;
    style.spacing.icon_spacing = 6.0;
    style.interaction.selectable_labels = true;
    for (text_style, size) in [
        (egui::TextStyle::Body, 14.0),
        (egui::TextStyle::Button, 13.5),
        (egui::TextStyle::Small, 11.5),
        (egui::TextStyle::Heading, 20.0),
        (egui::TextStyle::Monospace, 13.0),
    ] {
        if let Some(id) = style.text_styles.get_mut(&text_style) {
            id.size = size;
        }
    }
    ctx.set_style_of(theme, style);
}

pub fn apply_appearance(ctx: &egui::Context, appearance: Appearance) {
    ctx.set_theme(appearance.theme());
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(match appearance {
        Appearance::Light => egui::SystemTheme::Light,
        Appearance::Dark => egui::SystemTheme::Dark,
    }));
    #[cfg(target_os = "macos")]
    native_appearance(appearance);
    ctx.request_repaint();
}

pub fn configure(ctx: &egui::Context) {
    theme_style(ctx, egui::Theme::Light, &LIGHT);
    theme_style(ctx, egui::Theme::Dark, &DARK);
    // Tests and the first layout before a saved preference is applied use light.
    ctx.set_theme(egui::Theme::Light);

    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, path: &str, index: u32| -> bool {
        match system_font(path) {
            Some(bytes) => {
                let mut data = FontData::from_static(bytes);
                data.index = index;
                fonts.font_data.insert(name.into(), data.into());
                true
            }
            None => false,
        }
    };
    let [regular, medium, bold, mono] = crate::platform::ui_fonts();
    let have_regular = add("ui", regular.0, regular.1);
    let have_medium = add("ui-medium", medium.0, medium.1);
    let have_bold = add("ui-bold", bold.0, bold.1);
    let have_mono = add("mono", mono.0, mono.1)
        || crate::platform::mono_fallback().is_some_and(|path| add("mono", path, 0));
    // Text blocks and ordinary replies can contain Unicode tree diagrams.
    // Keep the bundled monospace glyphs (Hack) behind the usual UI fonts.
    let mut fallback = fonts.families[&FontFamily::Proportional].clone();
    for name in &fonts.families[&FontFamily::Monospace] {
        if !fallback.contains(name) {
            fallback.push(name.clone());
        }
    }
    let chain = |first: Option<&str>| {
        let mut list: Vec<String> = first.map(str::to_owned).into_iter().collect();
        if have_regular {
            list.push("ui".into());
        }
        list.extend(fallback.iter().cloned());
        list.dedup();
        list
    };
    fonts.families.insert(FontFamily::Proportional, chain(None));
    fonts
        .families
        .insert(family("medium"), chain(have_medium.then_some("ui-medium")));
    fonts
        .families
        .insert(family("bold"), chain(have_bold.then_some("ui-bold")));
    if have_mono {
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "mono".into());
    }
    if have_regular {
        // Code comments in Vietnamese still need accented glyphs.
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .push("ui".into());
    }
    ctx.set_fonts(fonts);
}

#[test]
fn chat_fonts_support_tree_diagrams() {
    let ctx = egui::Context::default();
    configure(&ctx);
    let _ = ctx.run(Default::default(), |ctx| {
        for face in [
            FontFamily::Proportional,
            family("medium"),
            family("bold"),
            FontFamily::Monospace,
        ] {
            let id = egui::FontId::new(15.0, face);
            assert!(ctx.fonts(|fonts| fonts.has_glyphs(&id, "?????????????")));
        }
    });
}

#[cfg(target_os = "macos")]
fn native_appearance(mode: Appearance) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    };
    if let Some(main) = MainThreadMarker::new() {
        // App-local appearance, including the native window title bar.
        let name = unsafe {
            match mode {
                Appearance::Light => NSAppearanceNameAqua,
                Appearance::Dark => NSAppearanceNameDarkAqua,
            }
        };
        let appearance = NSAppearance::appearanceNamed(name);
        NSApplication::sharedApplication(main).setAppearance(appearance.as_deref());
    }
}

/// Compact preview of the same colors used by the sidebar, chat and composer.
pub fn appearance_choice(ui: &mut Ui, mode: Appearance, selected: bool) -> Response {
    let theme = colors(ui.ctx());
    let (label, icon, preview) = match mode {
        Appearance::Light => ("Sáng", Icon::Sun, &LIGHT),
        Appearance::Dark => ("Tối", Icon::Moon, &DARK),
    };
    let size = vec2(ui.available_width().min(192.0), 124.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    let painter = ui.painter();
    let highlighted = response.hovered() || response.has_focus();
    painter.rect(
        rect,
        12,
        if highlighted { theme.hover } else { theme.card },
        Stroke::new(
            if selected || highlighted {
                1.5_f32
            } else {
                1.0_f32
            },
            if selected { theme.accent } else { theme.border },
        ),
        egui::StrokeKind::Inside,
    );
    let preview_rect = Rect::from_min_max(
        rect.min + vec2(10.0, 10.0),
        rect.right_top() + vec2(-10.0, 84.0),
    );
    painter.rect_filled(preview_rect, 7, preview.canvas);
    let left = Rect::from_min_size(preview_rect.min, vec2(35.0, preview_rect.height()));
    painter.rect_filled(
        left,
        CornerRadius {
            nw: 7,
            sw: 7,
            ..CornerRadius::ZERO
        },
        preview.side,
    );
    let snap = |x: f32, y: f32, width: f32, height: f32, fill: Color32| {
        painter.rect_filled(
            Rect::from_min_size(preview_rect.min + vec2(x, y), vec2(width, height)),
            2,
            fill,
        );
    };
    snap(7.0, 10.0, 15.0, 5.0, preview.accent);
    snap(7.0, 24.0, 20.0, 9.0, preview.selected);
    snap(7.0, 39.0, 16.0, 3.0, preview.border_strong);
    snap(44.0, 11.0, 29.0, 5.0, preview.accent_soft);
    snap(89.0, 22.0, 64.0, 11.0, preview.bubble);
    snap(44.0, 40.0, 74.0, 3.0, preview.muted);
    snap(44.0, 47.0, 53.0, 3.0, preview.border_strong);
    snap(44.0, 57.0, 109.0, 10.0, preview.border);
    snap(46.0, 59.0, 105.0, 6.0, preview.card);

    let y = rect.bottom() - 20.0;
    let ink = if selected { theme.accent } else { theme.ink };
    paint_icon(
        painter,
        Rect::from_center_size(pos2(rect.left() + 20.0, y), vec2(15.0, 15.0)),
        icon,
        ink,
    );
    painter.text(
        pos2(rect.left() + 34.0, y),
        Align2::LEFT_CENTER,
        label,
        medium_font(14.0),
        ink,
    );
    if selected {
        paint_icon(
            painter,
            Rect::from_center_size(pos2(rect.right() - 20.0, y), vec2(14.0, 14.0)),
            Icon::Check,
            ink,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn agent_logo(ctx: &egui::Context, provider: Provider) -> egui::TextureHandle {
    // Product marks from the desktop apps and the Google Antigravity press kit.
    let (name, png): (&str, &[u8]) = match provider {
        Provider::Codex => ("codex", include_bytes!("../assets/agents/codex.png")),
        Provider::Claude => ("claude", include_bytes!("../assets/agents/claude.png")),
        Provider::Grok => ("cursor", include_bytes!("../assets/agents/cursor.png")),
        Provider::Antigravity => (
            "antigravity",
            include_bytes!("../assets/agents/antigravity.png"),
        ),
        Provider::Free => ("free", include_bytes!("../assets/agents/free.png")),
    };
    let id = egui::Id::new(("agent-logo", name));
    if let Some(texture) = ctx.data(|data| data.get_temp(id)) {
        return texture;
    }
    let icon = eframe::icon_data::from_png_bytes(png).expect("embedded agent logo is a valid PNG");
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    let texture = ctx.load_texture(name, image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

pub fn agent_label(ui: &mut Ui, provider: Provider) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(vec2(23.0, 23.0), Sense::hover());
        if ui.is_rect_visible(rect) {
            let texture = agent_logo(ui.ctx(), provider);
            let size = texture.size_vec2();
            let max_side = if provider == Provider::Codex { 18.0 } else { 23.0 };
            ui.painter().image(
                texture.id(),
                Rect::from_center_size(rect.center(), size * (max_side / size.x.max(size.y))),
                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        ui.label(medium(provider.label(), 13.5));
    });
}

pub fn paint_disclosure(ui: &mut Ui, openness: f32, response: &Response) {
    let p = colors(ui.ctx());
    let center = response.rect.center();
    let turn = egui::emath::Rot2::from_angle(openness * std::f32::consts::FRAC_PI_2);
    let points =
        [vec2(-2.5, -4.0), vec2(2.5, 0.0), vec2(-2.5, 4.0)].map(|point| center + turn * point);
    ui.painter()
        .line(points.to_vec(), Stroke::new(1.5_f32, p.muted));
}
