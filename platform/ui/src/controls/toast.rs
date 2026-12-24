//! Short messages in the corner of the window.

use egui::accesskit::{Live, Role};
use egui::{Align2, Area, Color32, Context, Id, Order, Rect, vec2};

use super::button::{Button, ButtonKind};
use super::text_at;
use crate::Icon;
use crate::theme::{Palette, RADIUS_LARGE, body, size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    /// Stays until it is closed.
    Error,
}

impl ToastKind {
    fn icon(self) -> Icon {
        match self {
            Self::Info => Icon::Info,
            Self::Success => Icon::Success,
            Self::Warning => Icon::Warning,
            Self::Error => Icon::Error,
        }
    }

    fn color(self, p: &Palette) -> Color32 {
        match self {
            Self::Info => p.accent,
            Self::Success => p.success,
            Self::Warning => p.warning,
            Self::Error => p.error,
        }
    }
}

#[derive(Clone, Debug)]
struct Toast {
    number: u64,
    kind: ToastKind,
    text: String,
    /// A button in the message, such as “Undo”, and the command it runs.
    action: Option<(String, &'static str)>,
    /// Seconds left. `None` stays.
    left: Option<f32>,
}

/// The messages on show. Keep one for the whole window.
#[derive(Clone, Debug, Default)]
pub struct Toasts {
    list: Vec<Toast>,
    next: u64,
    /// When the messages were last shown. Between messages the window may sleep
    /// for hours, and that time must not count.
    shown_at: Option<f64>,
}

const WIDTH: f32 = 320.0;
/// More than this and the oldest that would go away anyway goes first.
const MOST: usize = 5;

impl Toasts {
    pub fn push(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.add(kind, text.into(), None);
    }

    /// Adds a message with a button that runs a command.
    pub fn push_with_action(
        &mut self,
        kind: ToastKind,
        text: impl Into<String>,
        label: impl Into<String>,
        command: &'static str,
    ) {
        self.add(kind, text.into(), Some((label.into(), command)));
    }

    fn add(&mut self, kind: ToastKind, text: String, action: Option<(String, &'static str)>) {
        // Long enough to read: at least five seconds and more for long texts.
        let reading = 5.0 + text.chars().count() as f32 * 0.05;
        let left = match kind {
            ToastKind::Error => None,
            _ if action.is_some() => Some(reading.max(10.0)),
            _ => Some(reading),
        };
        self.next += 1;
        self.list.push(Toast {
            number: self.next,
            kind,
            text,
            action,
            left,
        });
        if self.list.len() > MOST
            && let Some(at) = self.list.iter().position(|toast| toast.left.is_some())
        {
            self.list.remove(at);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Shows the messages in the lower right corner, newest at the bottom.
    /// They wait while the pointer or the keyboard is on them. Returns the
    /// command of a button that was pressed.
    pub fn show(&mut self, ctx: &Context) -> Option<&'static str> {
        if self.list.is_empty() {
            self.shown_at = None;
            return None;
        }
        let now = ctx.input(|input| input.time);
        let passed = self.shown_at.map_or(0.0, |then| (now - then) as f32);
        self.shown_at = Some(now);
        let p = Palette::of_visuals(&ctx.global_style().visuals);
        let mut picked = None;
        let mut closed = Vec::new();
        let mut held = false;
        let id = Id::unique("studio toasts");
        Area::new(id)
            .order(Order::Tooltip)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -14.0))
            .role(Role::Log)
            .accessible_name("Messages")
            .show(ctx, |ui| {
                ui.set_width(WIDTH);
                ui.spacing_mut().item_spacing.y = 8.0;
                for toast in &self.list {
                    let frame = egui::Frame::new()
                        .fill(p.panel)
                        .stroke(egui::Stroke::new(1.0, p.border))
                        .corner_radius(RADIUS_LARGE)
                        .shadow(ui.visuals().popup_shadow)
                        .inner_margin(egui::Margin {
                            left: 36,
                            right: 8,
                            top: 8,
                            bottom: 8,
                        });
                    let shown = frame.show(ui, |ui| {
                        ui.set_width(WIDTH - 44.0);
                        ui.push_id(toast.number, |ui| {
                            ui.horizontal_top(|ui| {
                                let room = ui.available_width() - size::CONTROL - 6.0;
                                let galley =
                                    ui.painter()
                                        .layout(toast.text.clone(), body(), p.text, room);
                                let height = galley.size().y.max(size::CONTROL);
                                let (rect, text) = ui
                                    .allocate_exact_size(vec2(room, height), egui::Sense::hover());
                                text.widget_info(|| {
                                    egui::WidgetInfo::labeled(Role::Alert, true, &toast.text)
                                });
                                ui.ctx().accesskit_node_builder(text.id, |node| {
                                    node.set_live(if toast.kind == ToastKind::Error {
                                        Live::Assertive
                                    } else {
                                        Live::Polite
                                    });
                                });
                                text_at(ui.painter(), rect.left(), rect.center().y, galley);
                                let close = Button::icon_only(Icon::Close, "Close message");
                                let close = ui.add(close);
                                held |= close.has_focus();
                                if close.clicked() {
                                    closed.push(toast.number);
                                }
                            });
                            if let Some((label, command)) = &toast.action {
                                let button = ui.add(Button::new(label).kind(ButtonKind::Normal));
                                held |= button.has_focus();
                                if button.clicked() {
                                    picked = Some(*command);
                                    closed.push(toast.number);
                                }
                            }
                        });
                    });
                    let rect = shown.response.rect;
                    let icon = Rect::from_center_size(
                        egui::pos2(rect.left() + 19.0, rect.top() + 8.0 + size::CONTROL / 2.0),
                        egui::Vec2::splat(size::ICON),
                    );
                    toast
                        .kind
                        .icon()
                        .paint(ui.painter(), icon, toast.kind.color(p));
                }
                held |= ui.ui_contains_pointer();
            });
        self.list.retain(|toast| !closed.contains(&toast.number));

        if !held {
            for toast in &mut self.list {
                if let Some(left) = &mut toast.left {
                    *left -= passed;
                }
            }
            self.list
                .retain(|toast| toast.left.is_none_or(|left| left > 0.0));
        }
        if let Some(next) = self
            .list
            .iter()
            .filter_map(|toast| toast.left)
            .reduce(f32::min)
        {
            ctx.request_repaint_after(std::time::Duration::from_secs_f32(next.max(0.05)));
        }
        picked
    }
}
