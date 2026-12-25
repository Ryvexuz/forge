//! Named colours, spacing and text sizes, in one place, for dark and light.
//!
//! Controls take colours from [`Palette::of`] by name, never as literals.
//! [`contrast`] measures any pair, and the tests hold every text colour to at
//! least 4.5:1 on every surface it can appear on.

use egui::epaint::Shadow;
use egui::style::{HandleShape, ScrollStyle, Selection, WidgetVisuals, Widgets};
use egui::{
    Color32, Context, CornerRadius, FontFamily, FontId, Margin, RichText, Stroke, Style, TextStyle,
    Ui, Visuals, vec2,
};

/// Dark or light.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

impl Theme {
    pub const ALL: [Self; 2] = [Self::Dark, Self::Light];

    pub fn palette(self) -> &'static Palette {
        match self {
            Self::Dark => &DARK,
            Self::Light => &LIGHT,
        }
    }

    /// Switches the whole context to this theme.
    pub fn apply(self, ctx: &Context) {
        ctx.set_theme(match self {
            Self::Dark => egui::Theme::Dark,
            Self::Light => egui::Theme::Light,
        });
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }
}

/// Every colour Studio's interface uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Behind and between panels.
    pub window: Color32,
    /// Panel and dialog background.
    pub panel: Color32,
    /// Tab strips, toolbars, headers and the status bar.
    pub bar: Color32,
    /// Text fields, trees and tables.
    pub field: Color32,
    /// Every other row in a table.
    pub stripe: Color32,
    /// Hairlines between areas.
    pub border: Color32,
    /// Outline of a control you can operate. At least 3:1 on its surroundings.
    pub control_border: Color32,

    pub button: Color32,
    pub button_hover: Color32,
    pub button_pressed: Color32,
    /// The one button a dialog wants you to press.
    pub primary: Color32,
    pub primary_hover: Color32,
    pub primary_pressed: Color32,
    pub on_primary: Color32,

    pub text: Color32,
    pub text_weak: Color32,
    pub text_disabled: Color32,

    /// Selected rows and text.
    pub selection: Color32,
    /// Selected rows while another control has the focus.
    pub selection_idle: Color32,
    pub on_selection: Color32,
    /// Row under the pointer.
    pub row_hover: Color32,

    /// Links, checked marks, sliders and the active tab's line.
    pub accent: Color32,
    /// The ring around the control the keyboard is on.
    pub focus: Color32,

    pub error: Color32,
    pub warning: Color32,
    pub success: Color32,

    /// X, Y, Z and W in vector fields and gizmos.
    pub axis: [Color32; 4],
    /// Darkens the interface behind a dialog.
    pub scrim: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub static DARK: Palette = Palette {
    window: rgb(0x17181b),
    panel: rgb(0x222327),
    bar: rgb(0x1b1c1f),
    field: rgb(0x151619),
    stripe: rgb(0x1a1b1e),
    border: rgb(0x34363c),
    control_border: rgb(0x767a84),
    button: rgb(0x33353b),
    button_hover: rgb(0x3e4148),
    button_pressed: rgb(0x292b30),
    primary: rgb(0x2f66c4),
    primary_hover: rgb(0x386fcd),
    primary_pressed: rgb(0x2656a8),
    on_primary: rgb(0xffffff),
    text: rgb(0xe3e4e8),
    text_weak: rgb(0xa9acb4),
    text_disabled: rgb(0x9194a0),
    selection: rgb(0x2b4f8a),
    selection_idle: rgb(0x3a3d45),
    on_selection: rgb(0xffffff),
    row_hover: rgb(0x272930),
    accent: rgb(0x7db0ff),
    focus: rgb(0x6fa8ff),
    error: rgb(0xff8a80),
    warning: rgb(0xf2b84b),
    success: rgb(0x6fcf97),
    axis: [rgb(0xff8a80), rgb(0x8fd694), rgb(0x82b1ff), rgb(0xc9b3f5)],
    scrim: Color32::from_black_alpha(120),
};

pub static LIGHT: Palette = Palette {
    window: rgb(0xdcdee3),
    panel: rgb(0xf5f6f8),
    bar: rgb(0xe8e9ed),
    field: rgb(0xffffff),
    stripe: rgb(0xf6f7f9),
    border: rgb(0xc9ccd3),
    control_border: rgb(0x7d828d),
    button: rgb(0xe6e8ec),
    button_hover: rgb(0xdadde3),
    button_pressed: rgb(0xcbcfd7),
    primary: rgb(0x1f5fcc),
    primary_hover: rgb(0x1a53b5),
    primary_pressed: rgb(0x16469a),
    on_primary: rgb(0xffffff),
    text: rgb(0x1d1f24),
    text_weak: rgb(0x4d525c),
    text_disabled: rgb(0x5f646f),
    selection: rgb(0xc6daff),
    selection_idle: rgb(0xdde0e6),
    on_selection: rgb(0x10131a),
    row_hover: rgb(0xeceff4),
    accent: rgb(0x1a56bd),
    focus: rgb(0x1f5fcc),
    error: rgb(0xb3261e),
    warning: rgb(0x7a4f00),
    success: rgb(0x1b6e3c),
    axis: [rgb(0xb3261e), rgb(0x1b6e3c), rgb(0x1a56bd), rgb(0x6b3fa0)],
    scrim: Color32::from_black_alpha(70),
};

impl Palette {
    /// The palette the given area is drawn with.
    pub fn of(ui: &Ui) -> &'static Self {
        Self::of_visuals(ui.visuals())
    }

    pub fn of_visuals(visuals: &Visuals) -> &'static Self {
        if visuals.dark_mode { &DARK } else { &LIGHT }
    }

    /// Fully opaque surfaces that carry ordinary text.
    pub fn surfaces(&self) -> [(&'static str, Color32); 9] {
        [
            ("window", self.window),
            ("panel", self.panel),
            ("bar", self.bar),
            ("field", self.field),
            ("stripe", self.stripe),
            ("button", self.button),
            ("button_hover", self.button_hover),
            ("button_pressed", self.button_pressed),
            ("row_hover", self.row_hover),
        ]
    }

    /// Surfaces a disabled control or a message can sit on.
    pub fn resting_surfaces(&self) -> [(&'static str, Color32); 5] {
        [
            ("panel", self.panel),
            ("bar", self.bar),
            ("field", self.field),
            ("stripe", self.stripe),
            ("row_hover", self.row_hover),
        ]
    }
}

/// WCAG 2 contrast ratio of two opaque colours, from 1 to 21.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let luminance = |c: Color32| {
        let channel = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Text and control sizes, in points.
pub mod size {
    pub const SMALL: f32 = 11.0;
    pub const BODY: f32 = 13.0;
    pub const MONO: f32 = 12.5;
    pub const HEADING: f32 = 15.0;

    /// Height of buttons, fields and rows.
    pub const CONTROL: f32 = 22.0;
    /// Height of toolbars and tab strips.
    pub const BAR: f32 = 30.0;
    /// Icons in buttons and rows.
    pub const ICON: f32 = 16.0;
    /// One level of nesting in a tree.
    pub const INDENT: f32 = 16.0;
    /// Width of the ring around the focused control.
    pub const FOCUS_RING: f32 = 2.0;
    pub const SCROLLBAR: f32 = 10.0;
}

/// Gaps between things, in points.
pub mod space {
    pub const XS: f32 = 2.0;
    pub const S: f32 = 4.0;
    pub const M: f32 = 8.0;
    pub const L: f32 = 12.0;
    pub const XL: f32 = 20.0;
}

/// Corner radius of controls.
pub const RADIUS: CornerRadius = CornerRadius::same(3);
/// Corner radius of menus, dialogs and toasts.
pub const RADIUS_LARGE: CornerRadius = CornerRadius::same(6);

/// Medium weight, for labels that head a group.
pub fn medium() -> FontFamily {
    FontFamily::Name("Medium".into())
}

/// Semi-bold weight, for titles.
pub fn semibold() -> FontFamily {
    FontFamily::Name("SemiBold".into())
}

pub fn body() -> FontId {
    FontId::new(size::BODY, FontFamily::Proportional)
}

pub fn body_medium() -> FontId {
    FontId::new(size::BODY, medium())
}

pub fn small() -> FontId {
    FontId::new(size::SMALL, FontFamily::Proportional)
}

pub fn mono() -> FontId {
    FontId::new(size::MONO, FontFamily::Monospace)
}

pub fn heading() -> FontId {
    FontId::new(size::HEADING, semibold())
}

/// Text in the medium weight.
pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).font(body_medium())
}

/// Installs both themes. [`Theme::apply`] then picks one.
pub fn install(ctx: &Context) {
    ctx.set_style_of(egui::Theme::Dark, style(Theme::Dark));
    ctx.set_style_of(egui::Theme::Light, style(Theme::Light));
}

/// The egui style for a theme, so egui's own widgets match Studio's.
pub fn style(theme: Theme) -> Style {
    let p = theme.palette();
    let text_styles = [
        (TextStyle::Small, small()),
        (TextStyle::Body, body()),
        (TextStyle::Button, body()),
        (TextStyle::Heading, heading()),
        (TextStyle::Monospace, mono()),
    ];
    let mut style = Style {
        text_styles: text_styles.into(),
        ..Style::default()
    };

    let spacing = &mut style.spacing;
    spacing.item_spacing = vec2(6.0, 4.0);
    spacing.button_padding = vec2(8.0, 3.0);
    spacing.interact_size = vec2(size::CONTROL, size::CONTROL);
    spacing.indent = size::INDENT;
    spacing.icon_width = 14.0;
    spacing.icon_width_inner = 8.0;
    spacing.icon_spacing = 6.0;
    spacing.combo_width = 80.0;
    spacing.text_edit_width = 160.0;
    spacing.slider_width = 120.0;
    spacing.slider_rail_height = 4.0;
    spacing.tooltip_width = 320.0;
    spacing.menu_width = 260.0;
    spacing.menu_margin = Margin::same(4);
    spacing.window_margin = Margin::same(12);
    spacing.scroll = ScrollStyle {
        floating: false,
        bar_width: size::SCROLLBAR - 2.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 0.0,
        handle_min_length: 24.0,
        dormant_background_opacity: 0.0,
        dormant_handle_opacity: 0.7,
        active_background_opacity: 0.0,
        active_handle_opacity: 0.8,
        interact_background_opacity: 0.0,
        interact_handle_opacity: 1.0,
        ..ScrollStyle::solid()
    };

    style.interaction.tooltip_delay = 0.45;
    style.interaction.selectable_labels = false;
    style.animation_time = 0.08;
    style.visuals = visuals(theme, p);
    style
}

fn visuals(theme: Theme, p: &Palette) -> Visuals {
    let base = match theme {
        Theme::Dark => Visuals::dark(),
        Theme::Light => Visuals::light(),
    };
    let widget = |fill, stroke: Stroke, text| WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: stroke,
        corner_radius: RADIUS,
        fg_stroke: Stroke::new(1.0, text),
        expansion: 0.0,
    };
    let shadow_strength = match theme {
        Theme::Dark => 110,
        Theme::Light => 45,
    };
    Visuals {
        widgets: Widgets {
            noninteractive: widget(p.panel, Stroke::new(1.0, p.border), p.text),
            inactive: widget(p.button, Stroke::NONE, p.text),
            hovered: widget(p.button_hover, Stroke::NONE, p.text),
            // egui draws both the pressed and the focused widget with this.
            active: widget(p.button_pressed, Stroke::new(1.5, p.focus), p.text),
            open: widget(p.button_pressed, Stroke::new(1.0, p.border), p.text),
        },
        selection: Selection {
            bg_fill: p.selection,
            stroke: Stroke::new(1.5, p.focus),
        },
        weak_text_color: Some(p.text_weak),
        hyperlink_color: p.accent,
        faint_bg_color: p.stripe,
        extreme_bg_color: p.field,
        text_edit_bg_color: Some(p.field),
        warn_fg_color: p.warning,
        error_fg_color: p.error,
        panel_fill: p.panel,
        window_fill: p.panel,
        window_stroke: Stroke::new(1.0, p.border),
        window_corner_radius: RADIUS_LARGE,
        menu_corner_radius: RADIUS_LARGE,
        window_shadow: Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(shadow_strength),
        },
        popup_shadow: Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(shadow_strength),
        },
        window_highlight_topmost: false,
        slider_trailing_fill: true,
        handle_shape: HandleShape::Circle,
        // Our own controls use `text_disabled`; egui fades its own. These keep
        // the faded text above 4.5:1 on a panel.
        disabled_alpha: match theme {
            Theme::Dark => 0.62,
            Theme::Light => 0.72,
        },
        text_cursor: egui::style::TextCursorStyle {
            stroke: Stroke::new(1.5, p.text),
            ..base.text_cursor
        },
        ..base
    }
}
