//! Theme format v1 (`schema=1`): named RGBA colors and integer metrics.

use core::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    pub bg: u32,
    pub panel_bg: u32,
    pub header_bg: u32,
    pub header_active_bg: u32,
    pub border: u32,
    pub text: u32,
    pub text_muted: u32,
    pub accent: u32,
    pub error_bg: u32,
    pub dormant_bg: u32,
    pub header_height: i32,
    pub border_width: i32,
    pub tab_padding: i32,
    pub font_cell_w: i32,
    pub font_cell_h: i32,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            name: "dark_v1".to_string(),
            bg: 0x181a1fff,
            panel_bg: 0x20232aff,
            header_bg: 0x282c34ff,
            header_active_bg: 0x353b45ff,
            border: 0x3e4451ff,
            text: 0xdcdfe4ff,
            text_muted: 0x8b929eff,
            accent: 0x528bffff,
            error_bg: 0x6b2226ff,
            dormant_bg: 0x2b2938ff,
            header_height: 22,
            border_width: 1,
            tab_padding: 6,
            font_cell_w: 8,
            font_cell_h: 16,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeError {
    EmptyInput,
    InvalidCarriageReturn,
    UnsupportedSchema(String),
    InvalidLine { line: usize, detail: String },
    InvalidColor(String),
    InvalidInt(String),
    MissingKey(&'static str),
}

impl fmt::Display for ThemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "empty theme file"),
            Self::InvalidCarriageReturn => write!(f, "CR (\\r) forbidden in theme file"),
            Self::UnsupportedSchema(s) => write!(f, "unsupported theme schema '{s}'"),
            Self::InvalidLine { line, detail } => write!(f, "line {line}: {detail}"),
            Self::InvalidColor(s) => write!(f, "invalid #rrggbbaa color '{s}'"),
            Self::InvalidInt(s) => write!(f, "invalid positive integer '{s}'"),
            Self::MissingKey(k) => write!(f, "missing required theme key '{k}'"),
        }
    }
}

impl std::error::Error for ThemeError {}

pub fn save(theme: &Theme) -> String {
    format!(
        "schema=1\n\
name={}\n\
bg=#{:08x}\n\
panel_bg=#{:08x}\n\
header_bg=#{:08x}\n\
header_active_bg=#{:08x}\n\
border=#{:08x}\n\
text=#{:08x}\n\
text_muted=#{:08x}\n\
accent=#{:08x}\n\
error_bg=#{:08x}\n\
dormant_bg=#{:08x}\n\
header_height={}\n\
border_width={}\n\
tab_padding={}\n\
font_cell_w={}\n\
font_cell_h={}\n",
        theme.name,
        theme.bg,
        theme.panel_bg,
        theme.header_bg,
        theme.header_active_bg,
        theme.border,
        theme.text,
        theme.text_muted,
        theme.accent,
        theme.error_bg,
        theme.dormant_bg,
        theme.header_height,
        theme.border_width,
        theme.tab_padding,
        theme.font_cell_w,
        theme.font_cell_h,
    )
}

pub fn load(text: &str) -> Result<Theme, ThemeError> {
    if text.contains('\r') {
        return Err(ThemeError::InvalidCarriageReturn);
    }
    if text.trim().is_empty() {
        return Err(ThemeError::EmptyInput);
    }

    let mut lines = text
        .split('\n')
        .enumerate()
        .filter(|(_, l)| !l.is_empty());

    let Some((_, first)) = lines.next() else {
        return Err(ThemeError::EmptyInput);
    };
    let Some(schema) = first.strip_prefix("schema=") else {
        return Err(ThemeError::MissingKey("schema"));
    };
    if schema != "1" {
        return Err(ThemeError::UnsupportedSchema(schema.to_string()));
    }

    let mut name: Option<String> = None;
    let mut bg: Option<u32> = None;
    let mut panel_bg: Option<u32> = None;
    let mut header_bg: Option<u32> = None;
    let mut header_active_bg: Option<u32> = None;
    let mut border: Option<u32> = None;
    let mut text_col: Option<u32> = None;
    let mut text_muted: Option<u32> = None;
    let mut accent: Option<u32> = None;
    let mut error_bg: Option<u32> = None;
    let mut dormant_bg: Option<u32> = None;
    let mut header_height: Option<i32> = None;
    let mut border_width: Option<i32> = None;
    let mut tab_padding: Option<i32> = None;
    let mut font_cell_w: Option<i32> = None;
    let mut font_cell_h: Option<i32> = None;

    for (idx, line) in lines {
        let ln = idx + 1;
        let Some((k, v)) = line.split_once('=') else {
            return Err(ThemeError::InvalidLine {
                line: ln,
                detail: format!("expected key=value, got '{line}'"),
            });
        };
        match k {
            "name" => {
                if v.is_empty() {
                    return Err(ThemeError::InvalidLine {
                        line: ln,
                        detail: "empty theme name".into(),
                    });
                }
                name = Some(v.to_string());
            }
            "bg" => bg = Some(parse_color(v)?),
            "panel_bg" => panel_bg = Some(parse_color(v)?),
            "header_bg" => header_bg = Some(parse_color(v)?),
            "header_active_bg" => header_active_bg = Some(parse_color(v)?),
            "border" => border = Some(parse_color(v)?),
            "text" => text_col = Some(parse_color(v)?),
            "text_muted" => text_muted = Some(parse_color(v)?),
            "accent" => accent = Some(parse_color(v)?),
            "error_bg" => error_bg = Some(parse_color(v)?),
            "dormant_bg" => dormant_bg = Some(parse_color(v)?),
            "header_height" => header_height = Some(parse_pos_int(v)?),
            "border_width" => border_width = Some(parse_pos_int(v)?),
            "tab_padding" => tab_padding = Some(parse_pos_int(v)?),
            "font_cell_w" => font_cell_w = Some(parse_pos_int(v)?),
            "font_cell_h" => font_cell_h = Some(parse_pos_int(v)?),
            other => {
                return Err(ThemeError::InvalidLine {
                    line: ln,
                    detail: format!("unknown theme key '{other}'"),
                });
            }
        }
    }

    Ok(Theme {
        name: name.ok_or(ThemeError::MissingKey("name"))?,
        bg: bg.ok_or(ThemeError::MissingKey("bg"))?,
        panel_bg: panel_bg.ok_or(ThemeError::MissingKey("panel_bg"))?,
        header_bg: header_bg.ok_or(ThemeError::MissingKey("header_bg"))?,
        header_active_bg: header_active_bg.ok_or(ThemeError::MissingKey("header_active_bg"))?,
        border: border.ok_or(ThemeError::MissingKey("border"))?,
        text: text_col.ok_or(ThemeError::MissingKey("text"))?,
        text_muted: text_muted.ok_or(ThemeError::MissingKey("text_muted"))?,
        accent: accent.ok_or(ThemeError::MissingKey("accent"))?,
        error_bg: error_bg.ok_or(ThemeError::MissingKey("error_bg"))?,
        dormant_bg: dormant_bg.ok_or(ThemeError::MissingKey("dormant_bg"))?,
        header_height: header_height.ok_or(ThemeError::MissingKey("header_height"))?,
        border_width: border_width.ok_or(ThemeError::MissingKey("border_width"))?,
        tab_padding: tab_padding.ok_or(ThemeError::MissingKey("tab_padding"))?,
        font_cell_w: font_cell_w.ok_or(ThemeError::MissingKey("font_cell_w"))?,
        font_cell_h: font_cell_h.ok_or(ThemeError::MissingKey("font_cell_h"))?,
    })
}

fn parse_color(v: &str) -> Result<u32, ThemeError> {
    let Some(hex) = v.strip_prefix('#') else {
        return Err(ThemeError::InvalidColor(v.to_string()));
    };
    if hex.len() != 8 {
        return Err(ThemeError::InvalidColor(v.to_string()));
    }
    u32::from_str_radix(hex, 16).map_err(|_| ThemeError::InvalidColor(v.to_string()))
}

fn parse_pos_int(v: &str) -> Result<i32, ThemeError> {
    let val: i32 = v
        .parse()
        .map_err(|_| ThemeError::InvalidInt(v.to_string()))?;
    if val <= 0 {
        return Err(ThemeError::InvalidInt(v.to_string()));
    }
    Ok(val)
}
