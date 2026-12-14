use ratatui::style::{Color, Modifier, Style};

use crate::model::Harness;

pub type Rgb = (u8, u8, u8);

pub const BG: Rgb = (0, 0, 0);
pub const SHADE: Rgb = (0, 0, 0);
pub const SURFACE: Rgb = (15, 15, 16);
pub const OVERLAY: Rgb = (9, 9, 10);
pub const FIELD: Rgb = (20, 20, 22);
pub const RAISED: Rgb = (28, 28, 30);
pub const RULE: Rgb = (24, 24, 26);
pub const BORDER: Rgb = (44, 44, 47);
pub const FG: Rgb = (236, 236, 236);
pub const TEXT: Rgb = (208, 208, 210);
pub const DIM: Rgb = (140, 140, 145);
pub const FAINT: Rgb = (86, 86, 90);
pub const USER: Rgb = (170, 180, 255);
pub const OK: Rgb = (120, 204, 142);
pub const WARN: Rgb = (230, 190, 112);
pub const ERR: Rgb = (236, 112, 112);
pub const CODE: Rgb = (206, 182, 250);
pub const CLAUDE: Rgb = (217, 119, 87);
pub const CODEX: Rgb = (16, 163, 127);

pub fn c(rgb: Rgb) -> Color {
    Color::Rgb(rgb.0, rgb.1, rgb.2)
}

pub fn fg(rgb: Rgb) -> Style {
    Style::default().fg(c(rgb))
}

pub fn fgb(rgb: Rgb, bg: Rgb) -> Style {
    Style::default().fg(c(rgb)).bg(c(bg))
}

pub fn bold(rgb: Rgb) -> Style {
    fg(rgb).add_modifier(Modifier::BOLD)
}

pub fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

pub fn accent(h: Harness) -> Rgb {
    match h {
        Harness::Claude => CLAUDE,
        Harness::Codex => CODEX,
    }
}

pub fn blend(color: Color, toward: Rgb, t: f32) -> Color {
    match color {
        Color::Rgb(r, g, b) => c(lerp((r, g, b), toward, t)),
        other => other,
    }
}

pub fn usage_color(pct: f32) -> Rgb {
    if pct < 60.0 {
        lerp(OK, WARN, pct / 60.0 * 0.35)
    } else if pct < 85.0 {
        lerp(WARN, ERR, (pct - 60.0) / 25.0 * 0.5)
    } else {
        ERR
    }
}
