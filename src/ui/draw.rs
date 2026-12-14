use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Instant;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::anim::{ease_out_cubic, smoothstep};
use super::chat::{age, bar, live_lines, message_lines, pad_spans, spinner};
use super::editor::Editor;
use super::text::{Join, LineText, line_text, pad_to, slice_cells, truncate, word_at, wrap};
use super::theme::{self, Rgb};
use crate::accounts::provider_usage;
use crate::app::{
    AccountRow, App, CachedLines, ChatView, Focus, Overlay, PaneHit, SelectUnit, Selection,
    SideItem,
};
use crate::model::{AUTO, Harness, Permission, Spend, fmt_cost, fmt_tokens, fmt_window};
use crate::update::Status;

pub const SIDEBAR_W: f32 = 32.0;
const PANE_GLIDE: u64 = 240;

fn fill(buf: &mut Buffer, r: Rect, bg: Rgb) {
    buf.set_style(
        r,
        Style::default().bg(theme::c(bg)).fg(theme::c(theme::TEXT)),
    );
}

fn put(buf: &mut Buffer, x: u16, y: u16, spans: Vec<Span<'static>>, max: u16) {
    buf.set_line(x, y, &Line::from(spans), max);
}

fn logo(h: Harness) -> Span<'static> {
    Span::styled(h.glyph().to_string(), theme::bold(theme::accent(h)))
}

fn select(accent: Rgb) -> Rgb {
    theme::lerp(theme::RAISED, accent, 0.3)
}

fn second(accent: Rgb) -> Rgb {
    if accent == theme::CODEX {
        (90, 196, 240)
    } else if accent == theme::CLAUDE {
        (246, 196, 120)
    } else {
        theme::lerp(accent, theme::FG, 0.5)
    }
}

fn orbit(app: &App) -> &'static str {
    ["◐", "◓", "◑", "◒"][(app.started.elapsed().as_millis() / 220) as usize % 4]
}

fn background_spans(app: &App, tid: &str, trim: u8, accent: Rgb) -> Vec<Span<'static>> {
    let Some(list) = app.background.get(tid).filter(|l| !l.is_empty()) else {
        return Vec::new();
    };
    let first = &list[0];
    let secs = (crate::model::now() - first.started).max(0);
    let age = if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs / 60 % 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    };
    let text = match trim {
        0 if list.len() == 1 => format!(
            "in background · {} · {age}",
            truncate(&one_line_desc(&first.description), 40)
        ),
        0 => format!(
            "{} in background · {} …",
            list.len(),
            truncate(&one_line_desc(&first.description), 30)
        ),
        1 | 2 => format!("{} in background", list.len()),
        _ => list.len().to_string(),
    };
    vec![
        Span::styled(format!("{} ", orbit(app)), theme::fg(accent)),
        Span::styled(text, theme::fg(theme::DIM)),
        Span::raw("   "),
    ]
}

fn one_line_desc(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn harness_of_model(model: &str) -> Harness {
    if model.starts_with("claude") {
        Harness::Claude
    } else {
        Harness::Codex
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn spend_label(s: &Spend) -> String {
    if s.tokens() == 0 {
        return String::new();
    }
    if s.cost > 0.0 {
        format!("{} tok  ≈{}", fmt_tokens(s.tokens()), fmt_cost(s.cost))
    } else {
        format!("{} tok", fmt_tokens(s.tokens()))
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let t = app.started.elapsed().as_secs_f32();
    let accent = app.accent();
    fill(f.buffer_mut(), area, theme::BG);
    app.sync_pane();
    let side_target = if app.store.state.settings.sidebar && area.width >= 84 {
        SIDEBAR_W
    } else {
        0.0
    };
    app.sidebar_w.set(side_target, PANE_GLIDE);
    let side_w = (app.sidebar_w.value().round() as u16).min(area.width / 2);
    let status_y = area.bottom().saturating_sub(1);
    let split = !app.zoom && app.panes.len() > 1;
    let gap = if split && area.height >= 20 { 1 } else { 0 };
    let top = area.y + 1;
    let space = |sw: u16| {
        let left = area.x + sw.min(area.width / 2) + 2;
        let width = area.right().saturating_sub(2).saturating_sub(left);
        Rect {
            x: left,
            y: top,
            width,
            height: status_y.saturating_sub(top + gap),
        }
    };
    let workspace = space(side_w);
    let settled = space(side_target as u16);
    let left = workspace.x;
    let width = workspace.width;
    let sidebar = Rect {
        x: area.x,
        y: area.y,
        width: side_w,
        height: area.height,
    };
    app.hits.sidebar = sidebar;
    if side_w > 0 {
        let full = Rect {
            width: (SIDEBAR_W as u16).min(area.width / 2).max(side_w),
            ..sidebar
        };
        let mut drawer = Buffer::empty(full);
        fill(&mut drawer, full, theme::BG);
        draw_sidebar(&mut drawer, app, full, status_y, accent, t);
        let hidden = full.width - side_w;
        let buf = f.buffer_mut();
        for y in full.top()..full.bottom() {
            for x in 0..side_w {
                if let Some(cell) = buf.cell_mut((full.x + x, y)) {
                    *cell = drawer[(full.x + hidden + x, y)].clone();
                }
            }
        }
    }
    let mut tiled = Vec::new();
    app.tree.layout(settled, &mut tiled);
    app.hits.layout = tiled.clone();
    let targets = if app.zoom {
        vec![(app.focused, settled)]
    } else {
        tiled
    };
    for (id, r) in &targets {
        if let Some(p) = app.panes.iter_mut().find(|p| p.id == *id) {
            let vals = [r.x as f32, r.y as f32, r.width as f32, r.height as f32];
            if !p.placed {
                let start = if p.pop && p.pop_vertical {
                    [r.right() as f32, r.y as f32, 0.0, r.height as f32]
                } else if p.pop {
                    [r.x as f32, r.bottom() as f32, r.width as f32, 0.0]
                } else {
                    vals
                };
                for (g, v) in p.geo.iter_mut().zip(start) {
                    g.snap(v);
                }
                p.placed = true;
                p.born = Instant::now();
            }
            for (g, v) in p.geo.iter_mut().zip(vals) {
                g.set(v, PANE_GLIDE);
            }
        }
    }
    let multi = targets.len() > 1;
    app.hits.panes.clear();
    for (id, target) in targets {
        let Some(rect) = app.pane(id).map(|p| p.rect().intersection(workspace)) else {
            continue;
        };
        draw_pane(f, app, id, rect, target, multi, t);
    }
    draw_status(
        f,
        app,
        Rect {
            x: left + 1,
            y: status_y,
            width: width.saturating_sub(1),
            height: 1,
        },
        accent,
        t,
    );
    let input = app.hits.input;
    draw_palette(f, app, input, accent);
    draw_toasts(f, app, workspace);
    if app.overlay.is_some() {
        let p = ease_out_cubic(app.overlay_t.value());
        dim(f.buffer_mut(), area, 0.7 * p);
        draw_overlay(f, app, area, accent, t, p);
    }
}

fn dim(buf: &mut Buffer, area: Rect, amount: f32) {
    if amount <= 0.001 {
        return;
    }
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.fg = theme::blend(cell.fg, theme::SHADE, amount);
                cell.bg = theme::blend(cell.bg, theme::SHADE, amount);
            }
        }
    }
}

fn fade(buf: &mut Buffer, area: Rect, amount: f32, toward: Rgb) {
    if amount <= 0.001 {
        return;
    }
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.fg = theme::blend(cell.fg, toward, amount);
                cell.bg = theme::blend(cell.bg, toward, amount);
            }
        }
    }
}

fn gradient_border(buf: &mut Buffer, r: Rect, a: Rgb, b: Rgb, t: f32) {
    if r.width < 2 || r.height < 2 {
        return;
    }
    let mut cells = Vec::new();
    for x in r.left()..r.right() {
        cells.push((x, r.top()));
    }
    for y in r.top() + 1..r.bottom() {
        cells.push((r.right() - 1, y));
    }
    for x in (r.left()..r.right() - 1).rev() {
        cells.push((x, r.bottom() - 1));
    }
    for y in (r.top() + 1..r.bottom() - 1).rev() {
        cells.push((r.left(), y));
    }
    let n = cells.len() as f32;
    for (i, (x, y)) in cells.into_iter().enumerate() {
        let phase = (i as f32 / n - t * 0.09) * std::f32::consts::TAU;
        let k = smoothstep((phase.sin() + 1.0) / 2.0);
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.fg = theme::c(theme::lerp(a, b, k));
        }
    }
}

fn draw_sidebar(buf: &mut Buffer, app: &mut App, r: Rect, status_y: u16, accent: Rgb, t: f32) {
    let focused = app.focus == Focus::Sidebar && app.overlay.is_none();
    let x = r.x + 2;
    let w = r.width.saturating_sub(5) as usize;
    let edge = r.right().saturating_sub(1);
    let rule = if focused {
        theme::lerp(accent, theme::BG, 0.35)
    } else {
        theme::RULE
    };
    for y in r.y + 1..r.bottom().saturating_sub(1) {
        put(buf, edge, y, vec![Span::styled("│", theme::fg(rule))], 1);
    }
    put(
        buf,
        x,
        r.y + 1,
        vec![
            Span::styled("✦ ", theme::bold(accent)),
            Span::styled("ThinkingCode", theme::bold(theme::FG)),
            Span::styled(
                format!("  {}", crate::update::CURRENT),
                theme::fg(theme::FAINT),
            ),
        ],
        w as u16 + 1,
    );
    let news = match &app.update {
        Some(Status::Installed(v)) => Some((format!("↑ {v} ready · /restart"), theme::OK)),
        Some(Status::Available { version, .. }) => {
            Some((format!("↑ {version} available"), theme::WARN))
        }
        _ => None,
    };
    if let Some((text, color)) = news {
        let line = vec![Span::styled(text, theme::fg(color))];
        put(buf, x, r.y + 2, line, w as u16 + 1);
    }
    let header = if focused {
        vec![
            Span::styled("PROJECTS", theme::bold(accent)),
            Span::styled("   ↑↓ ⏎ s n d", theme::fg(theme::FAINT)),
        ]
    } else {
        vec![Span::styled("PROJECTS", theme::bold(theme::FAINT))]
    };
    put(buf, x, r.y + 3, header, w as u16 + 1);
    let top = r.y + 4;
    let bottom = status_y.saturating_sub(1);
    let height = bottom.saturating_sub(top) as usize;
    let items = app.side_items();
    app.cursor = app.cursor.min(items.len().saturating_sub(1));
    let offset = if height == 0 {
        0
    } else {
        app.cursor.saturating_sub(height.saturating_sub(2).max(1))
    };
    app.hits.side_rows.clear();
    if items.is_empty() {
        put(
            buf,
            x,
            top,
            vec![Span::styled(
                "add a project with /project",
                theme::fg(theme::FAINT),
            )],
            w as u16 + 1,
        );
    }
    let open: Vec<(u64, String)> = app
        .panes
        .iter()
        .filter_map(|p| {
            if p.id == app.focused {
                app.current.clone()
            } else {
                p.thread.clone()
            }
            .map(|t| (p.id, t))
        })
        .collect();
    let leaves = app.tree.leaves();
    for (row, (i, item)) in items
        .iter()
        .enumerate()
        .skip(offset)
        .take(height)
        .enumerate()
    {
        let y = top + row as u16;
        let at_cursor = i == app.cursor;
        let selected = focused && at_cursor;
        let is_current =
            matches!(item, SideItem::Thread(id) if app.current.as_deref() == Some(id.as_str()));
        let row_rect = Rect {
            x: r.x + 1,
            y,
            width: r.width.saturating_sub(3),
            height: 1,
        };
        if selected {
            fill(buf, row_rect, select(accent));
        } else if is_current {
            fill(buf, row_rect, theme::SURFACE);
        }
        if selected {
            put(buf, r.x, y, vec![Span::styled("▌", theme::fg(accent))], 1);
        } else if is_current {
            put(
                buf,
                r.x,
                y,
                vec![Span::styled(
                    "▎",
                    theme::fg(theme::lerp(accent, theme::BG, 0.4)),
                )],
                1,
            );
        } else if at_cursor {
            put(
                buf,
                r.x,
                y,
                vec![Span::styled("▏", theme::fg(theme::FAINT))],
                1,
            );
        }
        let spans = match item {
            SideItem::Project(pid) => {
                let Some(p) = app.store.project(pid) else {
                    continue;
                };
                let arrow = if p.expanded { "▾ " } else { "▸ " };
                let has_current = app.thread().is_some_and(|t| t.project == p.id);
                let name_style = if selected || has_current {
                    theme::bold(theme::FG)
                } else {
                    theme::fg(theme::TEXT)
                };
                let count = p.threads.len().to_string();
                let name = truncate(&p.name, w.saturating_sub(count.width() + 3));
                let gap = w.saturating_sub(2 + name.width() + count.width());
                vec![
                    Span::styled(
                        arrow,
                        theme::fg(if selected { accent } else { theme::FAINT }),
                    ),
                    Span::styled(name, name_style),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(count, theme::fg(theme::FAINT)),
                ]
            }
            SideItem::Thread(tid) => {
                let Some(th) = app.store.threads.get(tid) else {
                    continue;
                };
                let h = th.target.harness;
                let (glyph, gcolor) = if app.perms.iter().any(|p| &p.0 == tid) {
                    ("!".to_string(), theme::WARN)
                } else if app.runs.contains_key(tid) {
                    (spinner(t).to_string(), theme::accent(h))
                } else if app.background.get(tid).is_some_and(|l| !l.is_empty()) {
                    (orbit(app).to_string(), theme::accent(h))
                } else {
                    (
                        h.glyph().to_string(),
                        theme::lerp(
                            theme::accent(h),
                            theme::BG,
                            if is_current || selected { 0.0 } else { 0.45 },
                        ),
                    )
                };
                let pane_no = open
                    .iter()
                    .find(|(_, t)| t == tid)
                    .and_then(|(pid, _)| leaves.iter().position(|l| l == pid))
                    .filter(|_| leaves.len() > 1)
                    .map(|n| format!("{} ", n + 1))
                    .unwrap_or_default();
                let when = age(th.updated);
                let title = truncate(
                    &th.title,
                    w.saturating_sub(5 + when.width() + pane_no.width()),
                );
                let gap = w.saturating_sub(4 + title.width() + when.width() + pane_no.width());
                let title_style = if selected {
                    theme::bold(theme::FG)
                } else if is_current {
                    theme::fg(theme::FG)
                } else {
                    theme::fg(theme::DIM)
                };
                vec![
                    Span::raw("  "),
                    Span::styled(glyph, theme::fg(gcolor)),
                    Span::raw(" "),
                    Span::styled(title, title_style),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(pane_no, theme::fg(accent)),
                    Span::styled(when, theme::fg(theme::FAINT)),
                ]
            }
        };
        put(buf, x, y, spans, w as u16 + 1);
        app.hits.side_rows.push((y, item.clone()));
    }
    let count = |h: Harness| {
        app.accounts
            .iter()
            .filter(|a| a.harness == h && a.logged_in)
            .count()
    };
    let mut spans = vec![
        logo(Harness::Claude),
        Span::styled(
            format!(" {}", count(Harness::Claude)),
            theme::fg(theme::TEXT),
        ),
        Span::raw("   "),
        logo(Harness::Codex),
        Span::styled(
            format!(" {}", count(Harness::Codex)),
            theme::fg(theme::TEXT),
        ),
        Span::styled("  accounts", theme::fg(theme::FAINT)),
    ];
    if !app.runs.is_empty() {
        spans.push(Span::styled(
            format!("   {} {}", spinner(t), app.runs.len()),
            theme::fg(accent),
        ));
    }
    put(buf, x, status_y, spans, w as u16 + 1);
}

fn composer_meta(
    app: &App,
    thread: Option<&String>,
    focused: bool,
    multi: bool,
    accent: Rgb,
    room: usize,
) -> Vec<Span<'static>> {
    let target = thread
        .and_then(|t| app.store.threads.get(t))
        .map(|t| t.target.clone())
        .unwrap_or_else(|| app.store.state.settings.default_target.clone());
    let soft = theme::fg(if focused { theme::DIM } else { theme::FAINT });
    let name = match target.harness {
        Harness::Claude => "Claude",
        Harness::Codex => "Codex",
    };
    let color = if focused {
        accent
    } else {
        theme::lerp(accent, theme::BG, 0.35)
    };
    let mut spans = vec![
        Span::styled(name, theme::fg(color)),
        Span::styled(" · ", theme::fg(theme::FAINT)),
        Span::styled(
            app.model_label(target.harness, &target.model),
            theme::fg(if focused { theme::FG } else { theme::DIM }),
        ),
    ];
    if let Some(p) = &target.program {
        spans.push(Span::styled(
            format!(" · {}", crate::app::program_label(p)),
            theme::fg(theme::WARN),
        ));
    }
    if let Some(e) = &target.effort {
        spans.push(Span::styled(format!(" · {e}"), soft));
    }
    let next = app
        .predicted_account()
        .filter(|_| focused && target.account == AUTO);
    let account = match &next {
        Some(id) => format!("@{} auto", id.split_once(':').map_or(id.as_str(), |x| x.1)),
        None => app.account_label(thread.map(String::as_str), &target),
    };
    spans.push(Span::styled(format!(" · {account}"), soft));
    if multi
        && let Some(n) = thread
            .and_then(|t| app.background.get(t))
            .map(Vec::len)
            .filter(|n| *n > 0)
    {
        spans.push(Span::styled(
            format!(" · {} {n} in background", orbit(app)),
            soft,
        ));
    }
    if multi && let Some((tokens, limit)) = thread.and_then(|t| app.context_info(t)) {
        let left = room.saturating_sub(row_width(&spans));
        let fitting = [
            format!(" · ctx {}/{}", fmt_tokens(tokens), fmt_window(limit)),
            format!(" · ctx {}%", tokens * 100 / limit.max(1)),
        ]
        .into_iter()
        .find(|s| s.width() <= left);
        if let Some(text) = fitting {
            spans.push(Span::styled(text, soft));
        }
    }
    spans
}

fn scanner(t: f32, accent: Rgb, bg: Rgb) -> Vec<Span<'static>> {
    const CELLS: usize = 8;
    let phase = (t / 1.3).fract() * 2.0;
    let forward = phase < 1.0;
    let way = smoothstep(if forward { phase } else { 2.0 - phase });
    let head = way * (CELLS - 1) as f32;
    (0..CELLS)
        .map(|i| {
            let behind = if forward {
                head - i as f32
            } else {
                i as f32 - head
            };
            let glow = if behind >= 0.0 {
                1.0 - behind / 4.0
            } else {
                1.0 + behind
            }
            .clamp(0.0, 1.0);
            let rest = theme::lerp(bg, accent, 0.4);
            Span::styled(
                if glow > 0.1 { "■" } else { "·" },
                theme::fg(theme::lerp(rest, accent, glow)),
            )
        })
        .collect()
}

fn context_bar(fill: f32) -> Vec<Span<'static>> {
    let cells = 5usize;
    let on = ((fill.clamp(0.0, 1.0) * cells as f32).round() as usize).min(cells);
    let color = if fill < 0.6 {
        theme::OK
    } else if fill < 1.0 {
        theme::WARN
    } else {
        theme::ERR
    };
    vec![
        Span::styled("▰".repeat(on), theme::fg(color)),
        Span::styled("▱".repeat(cells - on), theme::fg(theme::FAINT)),
    ]
}

fn git_spans(info: &crate::git::Info, level: u8) -> Vec<Span<'static>> {
    let dot = || Span::styled(" · ", theme::fg(theme::FAINT));
    let mut out = Vec::new();
    if level < 2 && !info.repo.is_empty() {
        out.push(Span::styled(info.repo.clone(), theme::fg(theme::DIM)));
        out.push(dot());
    }
    out.push(Span::styled(
        truncate(&info.branch, if level < 3 { 28 } else { 14 }),
        theme::fg(theme::TEXT),
    ));
    let changed = info.staged + info.modified + info.untracked;
    if level >= 3 {
        let (text, color) = match (info.conflicts, changed) {
            (0, 0) => (" ✓".to_string(), theme::OK),
            (0, n) => (format!(" ●{n}"), theme::WARN),
            (n, _) => (format!(" ●{n}"), theme::ERR),
        };
        out.push(Span::styled(text, theme::fg(color)));
        return out;
    }
    let mut parts: Vec<(String, Rgb)> = Vec::new();
    if info.conflicts > 0 {
        parts.push((format!("{} in conflict", info.conflicts), theme::ERR));
    }
    if info.clean() {
        parts.push(("clean".into(), theme::OK));
    } else if level == 0 {
        for (n, word, color) in [
            (info.staged, "staged", theme::OK),
            (info.modified, "modified", theme::WARN),
            (info.untracked, "new", theme::WARN),
        ] {
            if n > 0 {
                parts.push((format!("{n} {word}"), color));
            }
        }
    } else if changed > 0 {
        parts.push((format!("{changed} changed"), theme::WARN));
    }
    if info.ahead > 0 {
        parts.push((format!("↑{}", info.ahead), theme::DIM));
    }
    if info.behind > 0 {
        parts.push((format!("↓{}", info.behind), theme::WARN));
    }
    if level == 0 && !info.upstream {
        parts.push(("not published".into(), theme::FAINT));
    }
    for (text, color) in parts {
        out.push(dot());
        out.push(Span::styled(text, theme::fg(color)));
    }
    out
}

fn git_line(app: &App, pane: u64, thread: Option<&String>, room: usize) -> Vec<Span<'static>> {
    app.pane_repo(pane, thread)
        .and_then(|id| app.git.get(&id)?.as_ref())
        .and_then(|info| {
            (0..4)
                .map(|level| git_spans(info, level))
                .find(|s| row_width(s) <= room)
        })
        .unwrap_or_default()
}

fn pane_title(
    app: &App,
    thread: Option<&String>,
    pane: u64,
) -> (Vec<Span<'static>>, Option<Harness>) {
    match thread.and_then(|t| app.store.threads.get(t)) {
        Some(th) => {
            let mut spans = Vec::new();
            if let Some(p) = app.store.project(&th.project) {
                spans.push(Span::styled(p.name.clone(), theme::fg(theme::DIM)));
                spans.push(Span::styled("  /  ", theme::fg(theme::FAINT)));
            }
            spans.push(Span::styled(th.title.clone(), theme::bold(theme::FG)));
            (spans, Some(th.target.harness))
        }
        None => {
            let project = app
                .pane_repo(pane, None)
                .and_then(|p| app.store.project(&p).map(|p| p.name.clone()));
            let mut spans = Vec::new();
            if let Some(name) = project {
                spans.push(Span::styled(name, theme::fg(theme::DIM)));
                spans.push(Span::styled("  /  ", theme::fg(theme::FAINT)));
            }
            spans.push(Span::styled("new chat", theme::bold(theme::FG)));
            (spans, None)
        }
    }
}

fn draw_pane(f: &mut Frame, app: &mut App, id: u64, rect: Rect, target: Rect, multi: bool, t: f32) {
    if rect.width < 14 || rect.height < 6 {
        return;
    }
    f.render_widget(Clear, rect);
    fill(f.buffer_mut(), rect, theme::BG);
    let is_focused = id == app.focused;
    let thread = if is_focused {
        app.current.clone()
    } else {
        app.pane(id).and_then(|p| p.thread.clone())
    };
    let harness = thread
        .as_ref()
        .and_then(|t| app.store.threads.get(t))
        .map(|th| th.target.harness)
        .unwrap_or(app.store.state.settings.default_target.harness);
    let accent = if is_focused {
        app.accent()
    } else {
        theme::accent(harness)
    };
    let typing = is_focused && app.focus == Focus::Input && app.overlay.is_none();
    let stats = thread
        .as_ref()
        .and_then(|t| app.store.threads.get(t))
        .map(|th| th.stats.total())
        .unwrap_or_default();
    let (title, _) = pane_title(app, thread.as_ref(), id);
    let (chat_rect, input_rect, width) = if multi {
        let border = if is_focused { accent } else { theme::BORDER };
        let mut head = vec![Span::raw(" ")];
        head.push(Span::styled(
            harness.glyph().to_string(),
            theme::bold(if is_focused {
                accent
            } else {
                theme::lerp(accent, theme::BG, 0.4)
            }),
        ));
        head.push(Span::raw(" "));
        let label = spend_label(&stats);
        let max_title = (rect.width as usize).saturating_sub(label.width() + 12);
        let mut used = 0;
        for s in title {
            let w = s.content.width();
            if used + w > max_title {
                head.push(Span::styled(
                    truncate(&s.content, max_title.saturating_sub(used)),
                    if is_focused {
                        s.style
                    } else {
                        theme::fg(theme::DIM)
                    },
                ));
                break;
            }
            used += w;
            head.push(if is_focused {
                s
            } else {
                Span::styled(s.content.into_owned(), theme::fg(theme::DIM))
            });
        }
        head.push(Span::raw(" "));
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(border))
            .style(Style::default().bg(theme::c(theme::BG)))
            .title(Line::from(head))
            .title(
                Line::from(Span::styled(
                    if label.is_empty() {
                        String::new()
                    } else {
                        format!(" {label} ")
                    },
                    theme::fg(theme::FAINT),
                ))
                .right_aligned(),
            );
        f.render_widget(block, rect);
        if is_focused {
            let title_end = rect.x + 2 + used as u16 + 6;
            let buf = f.buffer_mut();
            let keep: Vec<(u16, u16)> = (rect.x + 1..title_end.min(rect.right()))
                .map(|x| (x, rect.y))
                .collect();
            let saved: Vec<_> = keep
                .iter()
                .filter_map(|p| buf.cell(*p).map(|c| c.fg))
                .collect();
            gradient_border(buf, rect, accent, second(accent), t);
            for (p, fg) in keep.iter().zip(saved) {
                if let Some(c) = buf.cell_mut(*p)
                    && c.symbol() != "─"
                {
                    c.fg = fg;
                }
            }
        }
        let mut git = git_line(
            app,
            id,
            thread.as_ref(),
            (rect.width as usize).saturating_sub(8),
        );
        if !git.is_empty() {
            git.insert(0, Span::raw(" "));
            git.push(Span::raw(" "));
            let w = row_width(&git) as u16;
            let x = rect.right().saturating_sub(w + 2);
            put(f.buffer_mut(), x, rect.bottom() - 1, git, w);
        }
        let inner = Rect {
            x: rect.x + 2,
            y: rect.y + 1,
            width: rect.width.saturating_sub(4),
            height: rect.height.saturating_sub(2),
        };
        let editor = if is_focused {
            &app.editor
        } else {
            &app.pane(id).unwrap().editor
        };
        let input = composer_rect(inner, editor, 6);
        let chat = Rect {
            height: input.y.saturating_sub(inner.y + 1),
            ..inner
        };
        (chat, input, target.width.saturating_sub(7) as usize)
    } else {
        let mut head = title;
        head.truncate(3);
        let buf = f.buffer_mut();
        let label = spend_label(&stats);
        let others = app
            .runs
            .keys()
            .filter(|k| app.current.as_deref() != Some(k.as_str()))
            .count();
        let mut right = Vec::new();
        if others > 0 {
            right.push(Span::styled(
                format!("{} {others} in background   ", spinner(t)),
                theme::fg(theme::lerp(accent, theme::DIM, 0.3)),
            ));
        }
        if !label.is_empty() {
            right.push(Span::styled(label, theme::fg(theme::FAINT)));
        }
        let width = rect.width as usize;
        let keep = row_width(&head).min(width / 3);
        let mut git = git_line(
            app,
            id,
            thread.as_ref(),
            width.saturating_sub(row_width(&right) + keep + 5),
        );
        if !git.is_empty() {
            if !right.is_empty() {
                git.push(Span::raw("     "));
            }
            git.append(&mut right);
            right = git;
        }
        let rw = row_width(&right);
        put(
            buf,
            rect.x + 1,
            rect.y,
            fit(head, width.saturating_sub(rw + 3)),
            rect.width.saturating_sub(rw as u16 + 3),
        );
        put(
            buf,
            rect.right().saturating_sub(rw as u16),
            rect.y,
            right,
            rect.width,
        );
        let editor = if is_focused {
            &app.editor
        } else {
            &app.pane(id).unwrap().editor
        };
        let area = Rect {
            x: rect.x + 1,
            width: rect.width - 1,
            ..rect
        };
        let input = composer_rect(area, editor, 8);
        let chat_y = rect.y + 2;
        let chat = Rect {
            x: rect.x + 1,
            y: chat_y,
            width: rect.width.saturating_sub(1),
            height: input.y.saturating_sub(chat_y + 1),
        };
        (chat, input, target.width.saturating_sub(4) as usize)
    };
    let shift = |a: u16, b: u16, c: u16| (a as i32 + b as i32 - c as i32).max(0) as u16;
    let anchor = Rect {
        x: shift(chat_rect.x, target.x, rect.x),
        y: shift(chat_rect.y, target.y, rect.y),
        width: shift(chat_rect.width, target.width, rect.width),
        height: shift(chat_rect.height, target.height, rect.height),
    };
    let view = draw_chat(
        f,
        app,
        thread.clone(),
        chat_rect,
        anchor,
        width,
        accent,
        t,
        id,
    );
    app.hits.panes.push(PaneHit {
        id,
        rect,
        thread: thread.clone(),
        view,
    });
    if is_focused {
        app.hits.chat = chat_rect;
        app.hits.chat_total = view.total;
        app.hits.chat_height = view.height;
    }
    let running = thread.as_ref().is_some_and(|c| app.runs.contains_key(c));
    let editor = if is_focused {
        &app.editor
    } else {
        &app.pane(id).unwrap().editor
    };
    let meta = composer_meta(
        app,
        thread.as_ref(),
        is_focused,
        multi,
        accent,
        (input_rect.width as usize).saturating_sub(if running && multi { 15 } else { 5 }),
    );
    let (text_rect, scroll) = draw_composer(
        f,
        editor,
        input_rect,
        meta,
        accent,
        typing,
        running.then_some(t),
        !is_focused,
    );
    if is_focused {
        app.hits.input = input_rect;
        app.hits.input_text = text_rect;
        app.hits.input_scroll = scroll;
    }
    if let Some(p) = app.pane(id) {
        let age = p.born.elapsed().as_secs_f32();
        if age < 0.3 {
            fade(
                f.buffer_mut(),
                rect,
                1.0 - ease_out_cubic(age / 0.3),
                theme::BG,
            );
        }
        let switched = p.switched.elapsed().as_secs_f32();
        if switched < 0.24 {
            let from = if multi { chat_rect.y } else { rect.y };
            let content = Rect {
                x: chat_rect.x,
                y: from,
                width: chat_rect.width,
                height: chat_rect.bottom().saturating_sub(from),
            };
            fade(
                f.buffer_mut(),
                content,
                1.0 - ease_out_cubic(switched / 0.24),
                theme::BG,
            );
        }
    }
}

fn welcome(f: &mut Frame, app: &App, r: Rect, anchor: Rect, accent: Rgb, t: f32) {
    let buf = f.buffer_mut();
    let count = |h: Harness| {
        app.accounts
            .iter()
            .filter(|a| a.harness == h && a.logged_in)
            .count()
    };
    let compact = anchor.height < 20 || anchor.width < 56;
    let mut lines = super::logo::lines(anchor.width as usize, anchor.height as usize, t);
    lines.push(Line::default());
    if !compact {
        lines.push(Line::from(vec![
            logo(Harness::Claude),
            Span::styled(
                format!("  Claude  {}", plural(count(Harness::Claude), "account")),
                theme::fg(theme::TEXT),
            ),
            Span::raw("        "),
            logo(Harness::Codex),
            Span::styled(
                format!("  Codex  {}", plural(count(Harness::Codex), "account")),
                theme::fg(theme::TEXT),
            ),
        ]));
        lines.push(Line::default());
    }
    if !compact {
        let first = (count(Harness::Claude) + count(Harness::Codex) == 0)
            .then_some(("Alt+A", "add a Claude or Codex account"));
        let keys = first.into_iter().chain([
            ("/", "commands"),
            ("/model", "change model or harness"),
            ("/account", "accounts and limits"),
            ("/split", "split the window  (Alt+N)"),
            ("/usage", "limits, tokens and cost"),
            ("Ctrl+V", "paste an image or video"),
            ("F1 / F2", "sidebar / all shortcuts"),
        ]);
        for (k, d) in keys {
            lines.push(Line::from(vec![
                Span::styled(format!("{k:>9}   "), theme::fg(accent)),
                Span::styled(pad_to(d, 30), theme::fg(theme::DIM)),
            ]));
        }
    }
    let h = lines.len() as i32;
    let y0 = anchor.y as i32 + (anchor.height as i32 - h).max(0) / 2;
    for (i, l) in lines.into_iter().enumerate() {
        let y = y0 + i as i32;
        if y < r.y as i32 || y >= r.bottom() as i32 {
            continue;
        }
        let lw = l.width() as i32;
        let x = anchor.x as i32 + (anchor.width as i32 - lw).max(0) / 2;
        let mut col = 0i32;
        for span in l.spans {
            for ch in span.content.chars() {
                let cx = x + col;
                col += 1;
                if cx >= r.x as i32
                    && cx < r.right() as i32
                    && let Some(cell) = buf.cell_mut((cx as u16, y as u16))
                {
                    cell.set_symbol(ch.encode_utf8(&mut [0u8; 4]));
                    cell.set_style(span.style);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_chat(
    f: &mut Frame,
    app: &mut App,
    thread: Option<String>,
    r: Rect,
    anchor: Rect,
    width: usize,
    accent: Rgb,
    t: f32,
    pane: u64,
) -> ChatView {
    let blank = ChatView {
        height: r.height as usize,
        ..ChatView::default()
    };
    if r.height == 0 || r.width < 10 {
        return blank;
    }
    let Some(tid) = thread else {
        welcome(f, app, r, anchor, accent, t);
        return blank;
    };
    let has_messages = app
        .store
        .threads
        .get(&tid)
        .is_some_and(|th| !th.messages.is_empty());
    if !has_messages && !app.runs.contains_key(&tid) {
        welcome(f, app, r, anchor, accent, t);
        return blank;
    }
    let width = width.max(10);
    let tools = app.show_tools;
    let count = app
        .store
        .threads
        .get(&tid)
        .map(|th| th.messages.len())
        .unwrap_or(0);
    let want = r.height as usize
        + app
            .scrolls
            .get(&tid)
            .map(|s| s.offset.target.max(s.offset.current) as usize)
            .unwrap_or(0)
        + 40;
    let deadline = Instant::now() + std::time::Duration::from_millis(5);
    let mut lines_ready = 0usize;
    let mut oldest = count;
    for i in (0..count).rev() {
        let Some(m) = app
            .store
            .threads
            .get(&tid)
            .and_then(|th| th.messages.get(i))
        else {
            break;
        };
        let fresh = app
            .cache
            .get(&m.id)
            .is_some_and(|c| c.width as usize == width && c.tools == tools);
        if !fresh {
            if lines_ready >= want && Instant::now() >= deadline {
                break;
            }
            let lines = message_lines(m, width, tools);
            let id = m.id.clone();
            app.cache.insert(
                id,
                CachedLines {
                    width: width as u16,
                    tools,
                    lines: Rc::new(lines),
                },
            );
        }
        if let Some(m) = app
            .store
            .threads
            .get(&tid)
            .and_then(|th| th.messages.get(i))
        {
            lines_ready += app.cache.get(&m.id).map(|c| c.lines.len()).unwrap_or(0);
        }
        oldest = i;
    }
    let complete = oldest == 0;
    if !complete {
        app.chat_pending = true;
    }
    let mut segs: Vec<Rc<Vec<Line<'static>>>> = app
        .store
        .threads
        .get(&tid)
        .map(|th| {
            th.messages[oldest..]
                .iter()
                .filter_map(|m| app.cache.get(&m.id).map(|c| c.lines.clone()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(run) = app.runs.get(&tid) {
        let waiting = app.perms.iter().any(|p| p.0 == tid);
        segs.push(Rc::new(live_lines(run, width, tools, t, waiting)));
    }
    let total: usize = segs.iter().map(|s| s.len()).sum();
    let h = r.height as usize;
    let max_off = total.saturating_sub(h) as f32;
    let s = app.scrolls.entry(tid.clone()).or_default();
    let grew_at_bottom = complete && s.last_width == width && count >= s.last_count;
    if s.follow {
        s.offset.target = 0.0;
    } else if grew_at_bottom && total > s.last_total && s.last_total > 0 {
        let grow = (total - s.last_total) as f32;
        s.offset.target += grow;
        s.offset.current += grow;
    }
    if complete {
        s.last_total = total;
        s.last_width = width;
        s.last_count = count;
    }
    s.offset.target = s.offset.target.clamp(0.0, max_off);
    s.offset.current = s.offset.current.clamp(0.0, max_off);
    let off = s.offset.current.round() as usize;
    let following = s.follow;
    let end = total.saturating_sub(off);
    let start = end.saturating_sub(h);
    let mut visible: Vec<Line<'static>> = Vec::with_capacity(h);
    let mut idx = 0usize;
    for seg in &segs {
        let n = seg.len();
        if idx + n <= start {
            idx += n;
            continue;
        }
        for (j, l) in seg.iter().enumerate() {
            let gi = idx + j;
            if gi >= start && gi < end {
                visible.push(l.clone());
            }
        }
        idx += n;
        if idx >= end {
            break;
        }
    }
    let pad_top = h.saturating_sub(visible.len());
    let body = Rect {
        x: r.x,
        y: r.y + pad_top as u16,
        width: r.width.saturating_sub(2),
        height: r.height.saturating_sub(pad_top as u16),
    };
    f.render_widget(
        Paragraph::new(visible).style(
            Style::default()
                .fg(theme::c(theme::TEXT))
                .bg(theme::c(theme::BG)),
        ),
        body,
    );
    let view = ChatView {
        body,
        first: start,
        total,
        height: h,
    };
    if let Some(sel) = app
        .selection
        .as_mut()
        .filter(|s| s.pane == pane && s.thread == tid)
    {
        if let Some(text) = paint_selection(f.buffer_mut(), sel, &segs, view, accent) {
            app.copied = Some(text);
        }
        if !sel.dragging && !sel.visible() {
            app.selection = None;
        }
    }
    let thumb = ((h * h) as f32 / total.max(1) as f32).max(1.0).round() as usize;
    if total > h && (!following || thumb * 4 < h * 3) {
        let buf = f.buffer_mut();
        let span = h.saturating_sub(thumb);
        let pos = (start as f32 / (total - h) as f32 * span as f32).round() as usize;
        let color = if following {
            theme::RULE
        } else {
            theme::lerp(theme::DIM, accent, 0.4)
        };
        for i in 0..thumb.min(h) {
            let y = r.y + (pos + i) as u16;
            if y < r.bottom() {
                put(
                    buf,
                    r.right() - 1,
                    y,
                    vec![Span::styled("┃", theme::fg(color))],
                    1,
                );
            }
        }
        if !following {
            let label = " ↓ latest  ctrl+end ";
            let x = r.right().saturating_sub(label.width() as u16 + 2);
            put(
                buf,
                x,
                r.bottom() - 1,
                vec![Span::styled(label, theme::fgb(theme::TEXT, theme::RAISED))],
                r.width,
            );
        }
    }
    view
}

fn paint_selection(
    buf: &mut Buffer,
    sel: &mut Selection,
    segs: &[Rc<Vec<Line<'static>>>],
    view: ChatView,
    accent: Rgb,
) -> Option<String> {
    let line_at = |mut i: usize| {
        for seg in segs {
            if i < seg.len() {
                return Some(line_text(&seg[i]));
            }
            i -= seg.len();
        }
        None
    };
    if sel.dragging && sel.dragged {
        sel.head = view.locate(sel.pointer.0, sel.pointer.1);
    }
    if !sel.resolved && sel.unit != SelectUnit::Cell {
        let (row, cell) = sel.anchor;
        let range = line_at(row).and_then(|l| match sel.unit {
            SelectUnit::Word => word_at(&l.text, cell),
            _ => Some((l.gutter, l.text.trim_end().width())),
        });
        if let Some((a, b)) = range.filter(|(a, b)| b > a) {
            sel.anchor.1 = a;
            if !sel.dragged {
                sel.head = (row, b - 1);
            }
            sel.resolved = true;
        }
    }
    if !sel.visible() {
        sel.finish = false;
        return None;
    }
    let (from, to) = if sel.anchor <= sel.head {
        (sel.anchor, sel.head)
    } else {
        (sel.head, sel.anchor)
    };
    let span = |row: usize, l: &LineText| {
        let end = l.text.trim_end().width();
        let a = if row == from.0 {
            from.1.max(l.gutter)
        } else {
            l.gutter
        };
        let b = if row == to.0 {
            (to.1 + 1).min(end)
        } else {
            end
        };
        (a, b)
    };
    let bg = theme::c(theme::lerp(theme::RAISED, accent, 0.45));
    for y in 0..view.body.height {
        let row = view.first + y as usize;
        if row < from.0 || row > to.0 {
            continue;
        }
        let Some(l) = line_at(row) else { break };
        let (a, b) = span(row, &l);
        for x in a..b {
            let at = (view.body.x + x as u16, view.body.y + y);
            if x < view.body.width as usize
                && let Some(c) = buf.cell_mut(at)
            {
                c.bg = bg;
                c.fg = theme::c(theme::FG);
            }
        }
    }
    if !std::mem::take(&mut sel.finish) {
        return None;
    }
    let mut out = String::new();
    for row in from.0..=to.0 {
        let Some(l) = line_at(row) else { break };
        if l.label && from.0 != to.0 {
            continue;
        }
        let (a, b) = span(row, &l);
        let piece = slice_cells(&l.text, a, b);
        out.push_str(&piece);
        if row == to.0 {
            break;
        }
        match l.join {
            Join::Line => out.push('\n'),
            Join::Space => out.push(' '),
            Join::Glue => {
                let full = slice_cells(&l.text, a, usize::MAX);
                out.push_str(&full[piece.len()..]);
            }
        }
    }
    let text = out.trim_matches('\n').to_string();
    if text.trim().is_empty() {
        sel.dragged = false;
        sel.unit = SelectUnit::Cell;
        return None;
    }
    sel.text = text.clone();
    Some(text)
}

fn editor_text(
    f: &mut Frame,
    editor: &Editor,
    area: Rect,
    accent: Rgb,
    typing: bool,
    running: bool,
) -> usize {
    let (rows, (cx, cy)) = editor.layout(area.width as usize);
    let h = area.height as usize;
    let offset = cy.saturating_sub(h.saturating_sub(1));
    let buf = f.buffer_mut();
    if let Some(((r0, c0), (r1, c1))) = editor.selection() {
        let shade = theme::c(theme::lerp(theme::FIELD, accent, 0.45));
        for (i, (line, start, end)) in editor
            .visual_rows(area.width as usize)
            .into_iter()
            .enumerate()
            .skip(offset)
            .take(h)
        {
            if line < r0 || line > r1 {
                continue;
            }
            let from = if line == r0 { c0.max(start) } else { start };
            let to = if line == r1 { c1.min(end) } else { end };
            let breaks = line < r1 && end == editor.lines[line].chars().count();
            if from >= to && !breaks {
                continue;
            }
            let width_of = |a: usize, b: usize| -> u16 {
                editor.lines[line]
                    .chars()
                    .skip(a)
                    .take(b.saturating_sub(a))
                    .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16)
                    .sum()
            };
            let x0 = area.x + width_of(start, from);
            let x1 = area.x + width_of(start, to.max(from)) + u16::from(breaks);
            let y = area.y + (i - offset) as u16;
            for x in x0..x1.min(area.right()) {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.bg = shade;
                }
            }
        }
    }
    if editor.is_empty() && editor.lines.len() == 1 {
        let ph = if running {
            "working · ⏎ queues your message · ctrl+s sends it now"
        } else if typing {
            "type a message  ·  / commands"
        } else {
            "click or Alt+arrows to focus"
        };
        put(
            buf,
            area.x,
            area.y,
            vec![Span::styled(ph, theme::fg(theme::FAINT))],
            area.width,
        );
    } else {
        let command = editor.text().starts_with('/');
        for (i, row) in rows.iter().skip(offset).take(h).enumerate() {
            let style = if command && i + offset == 0 {
                theme::fg(accent)
            } else {
                theme::fg(if typing { theme::FG } else { theme::DIM })
            };
            put(
                buf,
                area.x,
                area.y + i as u16,
                crate::attach::chips(row)
                    .into_iter()
                    .map(|(t, chip)| {
                        Span::styled(
                            t,
                            if chip {
                                theme::bold(theme::USER)
                            } else {
                                style
                            },
                        )
                    })
                    .collect(),
                area.width,
            );
        }
    }
    if typing {
        f.set_cursor_position(Position {
            x: area.x + cx as u16,
            y: area.y + (cy - offset) as u16,
        });
    }
    offset
}

fn composer_rect(area: Rect, editor: &Editor, most: usize) -> Rect {
    let (rows, _) = editor.layout(area.width.saturating_sub(5) as usize);
    let extra = if area.height >= 18 { 4 } else { 2 };
    let height = (rows.len().clamp(1, most) as u16 + extra)
        .min(area.height.saturating_sub(1))
        .max(3);
    Rect {
        y: area.bottom().saturating_sub(height),
        height,
        ..area
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_composer(
    f: &mut Frame,
    editor: &Editor,
    r: Rect,
    meta: Vec<Span<'static>>,
    accent: Rgb,
    typing: bool,
    running: Option<f32>,
    scan: bool,
) -> (Rect, usize) {
    if r.width < 10 || r.height < 3 {
        return (Rect::default(), 0);
    }
    let bar = if typing {
        accent
    } else {
        theme::lerp(accent, theme::BG, 0.6)
    };
    let body = Rect {
        height: r.height - 1,
        ..r
    };
    let buf = f.buffer_mut();
    fill(buf, body, theme::FIELD);
    for y in body.y..body.bottom() {
        put(buf, r.x, y, vec![Span::styled("┃", theme::fg(bar))], 1);
    }
    let edge = vec![
        Span::styled("╹", theme::fg(bar)),
        Span::styled("▀".repeat(r.width as usize - 1), theme::fg(theme::FIELD)),
    ];
    put(buf, r.x, body.bottom(), edge, r.width);
    let pad = u16::from(r.height >= 5 && body.height >= 4);
    let text = Rect {
        x: r.x + 3,
        y: r.y + pad,
        width: r.width - 5,
        height: body.height - 1 - 2 * pad,
    };
    let mut room = text.width;
    if let Some(t) = running.filter(|_| scan && room > 30) {
        room -= 10;
        let dots = scanner(t, accent, theme::FIELD);
        put(buf, text.right() - 8, body.bottom() - 1, dots, 8);
    }
    put(buf, text.x, body.bottom() - 1, meta, room);
    let offset = editor_text(f, editor, text, accent, typing, running.is_some());
    (text, offset)
}

fn status_spans(app: &App, accent: Rgb, t: f32, trim: u8) -> Vec<Span<'static>> {
    let target = app.target();
    let permission = app
        .thread()
        .map(|t| t.permission)
        .unwrap_or(app.store.state.settings.permission);
    let mut spans = Vec::new();
    if app.focus == Focus::Sidebar && app.overlay.is_none() {
        spans.push(Span::styled(
            " PANEL ",
            Style::default()
                .fg(theme::c(theme::BG))
                .bg(theme::c(theme::FG))
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    } else if app.panes.len() > 1 {
        let n = app
            .tree
            .leaves()
            .iter()
            .position(|l| *l == app.focused)
            .map(|i| i + 1)
            .unwrap_or(1);
        let label = if app.zoom {
            format!(" {n}/{} ⤢ ", app.panes.len())
        } else {
            format!(" {n}/{} ", app.panes.len())
        };
        spans.push(Span::styled(label, theme::fgb(theme::FG, theme::RAISED)));
        spans.push(Span::raw(" "));
    }
    let running = app
        .current
        .as_ref()
        .is_some_and(|c| app.runs.contains_key(c));
    if running {
        spans.extend(scanner(t, accent, theme::BG));
        spans.push(Span::styled("  esc ", theme::fg(theme::FG)));
        spans.push(Span::styled("interrupt   ", theme::fg(theme::DIM)));
        if trim < 2 {
            spans.push(Span::styled("ctrl+s ", theme::fg(theme::FG)));
            spans.push(Span::styled("send now   ", theme::fg(theme::DIM)));
        }
    }
    if let Some(tid) = &app.current {
        spans.extend(background_spans(app, tid, trim, accent));
    }
    match app.predicted_account() {
        Some(id) => {
            let usage = app.accounts.iter().find(|a| a.id == id).map(|a| &a.usage);
            let windows = usage.map_or([None, None], |u| [u.five_now(), u.week_now()]);
            for (label, v) in ["5h", "7d"].iter().zip(windows) {
                if let Some(v) = v.filter(|_| trim < 4) {
                    spans.push(Span::styled(format!("{label} "), theme::fg(theme::FAINT)));
                    spans.push(Span::styled(
                        format!("{v:.0}%"),
                        theme::fg(theme::usage_color(v as f32)),
                    ));
                    spans.push(Span::raw("   "));
                }
            }
        }
        None => spans.push(Span::styled(
            format!("no {} account   ", target.harness.label()),
            theme::fg(theme::ERR),
        )),
    }
    let pcolor = match permission {
        Permission::Ask => theme::DIM,
        Permission::Edits => theme::WARN,
        Permission::Yolo => theme::ERR,
    };
    if let Some((tokens, limit)) = app.current.as_ref().and_then(|t| app.context_info(t)) {
        let fill = tokens as f32 / limit.max(1) as f32;
        let color = if fill < 0.6 {
            theme::DIM
        } else if fill < 0.85 {
            theme::WARN
        } else {
            theme::ERR
        };
        spans.push(Span::styled("ctx ", theme::fg(theme::FAINT)));
        if trim < 1 {
            spans.extend(context_bar(fill));
            spans.push(Span::raw(" "));
        }
        let label = if trim < 2 {
            format!("{}/{}", fmt_tokens(tokens), fmt_window(limit))
        } else {
            format!("{:.0}%", fill * 100.0)
        };
        spans.push(Span::styled(label, theme::fg(color)));
        spans.push(Span::raw(if trim < 4 { "   " } else { " " }));
    }
    if !app.store.state.settings.lossless {
        spans.push(Span::styled("lossless off   ", theme::fg(theme::WARN)));
    }
    if trim < 3 {
        spans.push(Span::styled("perms ", theme::fg(theme::FAINT)));
    }
    spans.push(Span::styled(permission.label(), theme::fg(pcolor)));
    spans
}

fn draw_status(f: &mut Frame, app: &App, r: Rect, accent: Rgb, t: f32) {
    let buf = f.buffer_mut();
    let wide = |s: &Vec<Span>| s.iter().map(|s| s.content.width()).sum::<usize>();
    let spans = (0..4)
        .map(|trim| status_spans(app, accent, t, trim))
        .find(|s| wide(s) <= r.width as usize)
        .unwrap_or_else(|| status_spans(app, accent, t, 4));
    let used = wide(&spans);
    put(buf, r.x, r.y, spans, r.width);
    let options: &[&str] = if app.focus == Focus::Sidebar {
        &[
            "↑↓ move   ⏎ open   s new window   n new   d delete   → back",
            "↑↓ ⏎ open   s split   → back",
            "→ back",
        ]
    } else {
        &[
            "/model   /account   /usage   /split   alt+arrows windows   F1 sidebar   F2 help",
            "/model   /account   /usage   /split   F1 sidebar   F2 help",
            "/model   /account   F2 help",
            "F2 help",
        ]
    };
    if let Some(h) = options
        .iter()
        .find(|h| used + h.width() + 4 <= r.width as usize)
    {
        let x = r.right().saturating_sub(h.width() as u16);
        put(
            buf,
            x,
            r.y,
            vec![Span::styled(h.to_string(), theme::fg(theme::FAINT))],
            r.width,
        );
    }
}

fn draw_palette(f: &mut Frame, app: &App, input: Rect, accent: Rgb) {
    if !app.palette_visible() || input.width < 20 {
        return;
    }
    let items = app.palette_items();
    if items.is_empty() {
        return;
    }
    let p = ease_out_cubic(app.palette_t.value());
    let rows = items.len().min(8);
    let h = rows as u16 + 2;
    let y = input.y.saturating_sub(h);
    let rect = Rect {
        x: input.x,
        y,
        width: input.width,
        height: h,
    };
    f.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(theme::lerp(theme::BORDER, accent, 0.35)))
        .style(Style::default().bg(theme::c(theme::OVERLAY)));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let sel = app.palette_sel.min(items.len() - 1);
    let offset = sel.saturating_sub(rows - 1);
    let buf = f.buffer_mut();
    let label_w = items
        .iter()
        .map(|i| i.label.width() + i.hint.width() + 1)
        .max()
        .unwrap_or(10)
        .clamp(10, 34);
    for (row, (i, it)) in items.iter().enumerate().skip(offset).take(rows).enumerate() {
        let y = inner.y + row as u16;
        let selected = i == sel;
        let bg = if selected {
            select(accent)
        } else {
            theme::OVERLAY
        };
        fill(
            buf,
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
            bg,
        );
        let mut spans = vec![
            Span::styled(if selected { "▌" } else { " " }, theme::fgb(accent, bg)),
            Span::styled(" ", theme::fgb(theme::TEXT, bg)),
        ];
        match it.logo {
            Some(h) => spans.push(Span::styled(
                format!("{} ", h.glyph()),
                theme::fgb(theme::accent(h), bg).add_modifier(Modifier::BOLD),
            )),
            None => spans.push(Span::styled("  ", theme::fgb(theme::TEXT, bg))),
        }
        let label_style = if selected {
            theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
        } else if it.command {
            theme::fgb(theme::FG, bg)
        } else {
            theme::fgb(theme::TEXT, bg)
        };
        spans.push(Span::styled(it.label.clone(), label_style));
        if !it.hint.is_empty() {
            spans.push(Span::styled(
                format!(" {}", it.hint),
                theme::fgb(theme::FAINT, bg),
            ));
        }
        let used = it.label.width()
            + if it.hint.is_empty() {
                0
            } else {
                it.hint.width() + 1
            };
        spans.push(Span::styled(
            " ".repeat(label_w.saturating_sub(used) + 3),
            theme::fgb(theme::TEXT, bg),
        ));
        spans.push(Span::styled(
            it.desc.clone(),
            theme::fgb(if selected { theme::TEXT } else { theme::DIM }, bg),
        ));
        put(buf, inner.x, y, spans, inner.width);
    }
    fade(buf, rect, 1.0 - p, theme::BG);
}

fn draw_toasts(f: &mut Frame, app: &App, r: Rect) {
    let now = Instant::now();
    let buf = f.buffer_mut();
    for (i, toast) in app.toasts.iter().rev().enumerate() {
        let age = now.duration_since(toast.born).as_secs_f32();
        let life = toast.ttl.as_secs_f32();
        let text = truncate(&toast.text, (r.width as usize).saturating_sub(8).max(10));
        let w = text.width() as u16 + 5;
        let slide = 1.0 - ease_out_cubic(age / 0.28);
        let out = ((age - (life - 0.45)) / 0.45).clamp(0.0, 1.0);
        let x = r.right().saturating_sub(w) + (slide * (w as f32 + 2.0)) as u16;
        let y = r.y + 2 + i as u16;
        if y >= r.bottom() || x >= r.right() {
            continue;
        }
        let (icon, color) = if toast.error {
            ("✗", theme::ERR)
        } else {
            ("•", theme::USER)
        };
        let spans = vec![
            Span::styled(" ", theme::fgb(theme::TEXT, theme::RAISED)),
            Span::styled(format!("{icon} "), theme::fgb(color, theme::RAISED)),
            Span::styled(format!("{text}  "), theme::fgb(theme::FG, theme::RAISED)),
        ];
        let width = r.right().saturating_sub(x);
        put(buf, x, y, spans, width);
        fade(
            buf,
            Rect {
                x,
                y,
                width: w.min(width),
                height: 1,
            },
            out.max(slide * 0.7),
            theme::BG,
        );
    }
}

fn frame_rect(area: Rect, w: u16, h: u16, p: f32) -> Rect {
    let w = w.min(area.width.saturating_sub(4)).max(20.min(area.width));
    let h = h.min(area.height.saturating_sub(2)).max(3.min(area.height));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let _ = p;
    let y = area.y + area.height.saturating_sub(h) * 2 / 5;
    Rect {
        x,
        y: y.min(area.bottom().saturating_sub(h)),
        width: w,
        height: h,
    }
}

fn frame(f: &mut Frame, rect: Rect, title: &str, accent: Rgb) -> Rect {
    f.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(theme::lerp(theme::BORDER, accent, 0.5)))
        .style(
            Style::default()
                .bg(theme::c(theme::OVERLAY))
                .fg(theme::c(theme::TEXT)),
        )
        .title(Line::from(vec![Span::styled(
            format!(" {title} "),
            theme::bold(theme::FG),
        )]));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    Rect {
        x: inner.x + 2,
        y: inner.y + 1,
        width: inner.width.saturating_sub(4),
        height: inner.height.saturating_sub(2),
    }
}

fn key(k: &str, d: &str, c: Rgb) -> Vec<Span<'static>> {
    vec![
        Span::styled(
            format!(" {k} "),
            Style::default()
                .fg(theme::c(theme::BG))
                .bg(theme::c(c))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {d}    "), theme::fg(theme::TEXT)),
    ]
}

fn until(reset: Option<i64>) -> String {
    let left = reset.map_or(0, |r| r - crate::model::now());
    if left <= 0 {
        return String::new();
    }
    let (d, h, m) = (left / 86_400, left / 3600 % 24, left / 60 % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{}m", m.max(1))
    }
}

fn limit_cells(
    pct: Option<f64>,
    reset: Option<i64>,
    bar_w: usize,
    strong: bool,
) -> Vec<Span<'static>> {
    let Some(v) = pct.map(|v| v as f32) else {
        return vec![
            Span::styled("━".repeat(bar_w), theme::fg(theme::BORDER)),
            Span::styled(pad_to("   —", 19), theme::fg(theme::FAINT)),
        ];
    };
    let color = theme::usage_color(v);
    let mut out = bar(v, bar_w);
    out.push(Span::styled(
        format!(" {v:>3.0}%"),
        if strong {
            theme::bold(color)
        } else {
            theme::fg(color)
        },
    ));
    let left = until(reset.filter(|_| v > 0.0));
    let shown = if left.is_empty() {
        String::new()
    } else {
        format!("  ↻ {left}")
    };
    out.push(Span::styled(pad_to(&shown, 14), theme::fg(theme::FAINT)));
    out
}

type Row = Vec<Span<'static>>;

fn row_width(row: &Row) -> usize {
    row.iter().map(|s| s.content.width()).sum()
}

fn fit(row: Row, width: usize) -> Row {
    let mut out = Vec::new();
    let mut used = 0;
    for s in row {
        let w = s.content.width();
        if used + w > width {
            if used < width {
                out.push(Span::styled(truncate(&s.content, width - used), s.style));
                used = row_width(&out);
            }
            break;
        }
        used += w;
        out.push(s);
    }
    out.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    out
}

fn card(title: Row, note: Row, rows: Vec<Row>, width: usize, edge: Rgb) -> Vec<Row> {
    let line = theme::fg(edge);
    let room = width.saturating_sub(4);
    let note = if row_width(&title) + row_width(&note) + 4 > room {
        Vec::new()
    } else {
        note
    };
    let taken = row_width(&title) + row_width(&note);
    let gap = room.saturating_sub(taken + if note.is_empty() { 2 } else { 4 });
    let mut head = vec![Span::styled("╭─ ", line)];
    head.extend(title);
    head.push(Span::raw(" "));
    head.push(Span::styled("─".repeat(gap), line));
    if !note.is_empty() {
        head.push(Span::raw(" "));
        head.extend(note);
        head.push(Span::raw(" "));
    }
    let mut head = fit(head, width.saturating_sub(2));
    head.push(Span::styled("─╮", line));
    let mut out = vec![head];
    for row in rows {
        let mut body = vec![Span::styled("│ ", line)];
        body.extend(fit(row, room));
        body.push(Span::styled(" │", line));
        out.push(body);
    }
    out.push(vec![Span::styled(
        format!("╰{}╯", "─".repeat(width.saturating_sub(2))),
        line,
    )]);
    out
}

fn vendor(h: Harness) -> &'static str {
    match h {
        Harness::Claude => "Claude",
        Harness::Codex => "OpenAI",
    }
}

fn chat_card(app: &App, width: usize, accent: Rgb) -> Vec<Row> {
    let target = app.target();
    let h = target.harness;
    let dim = theme::fg(theme::DIM);
    let faint = theme::fg(theme::FAINT);
    let room = width.saturating_sub(4);
    let account = app
        .predicted_account()
        .and_then(|id| app.accounts.iter().find(|a| a.id == id));
    let mut title = vec![
        Span::styled("This chat", theme::bold(theme::FG)),
        Span::styled("  ·  ", faint),
        logo(h),
        Span::raw(" "),
    ];
    let mut rows = Vec::new();
    match account {
        Some(a) => {
            title.push(Span::styled(
                format!("{} {}", vendor(h), a.name),
                theme::bold(accent),
            ));
            let mut note = a.plan.clone().unwrap_or_default();
            if target.account == AUTO {
                note.push_str(if note.is_empty() { "auto" } else { " · auto" });
            }
            if !note.is_empty() {
                title.push(Span::styled(format!("  {note}"), dim));
            }
            let u = &a.usage;
            if a.asleep && u.fetched.is_none() {
                rows.push(vec![Span::styled(
                    "idle account · limits show after its next message",
                    faint,
                )]);
            } else {
                let bar_w = room.saturating_sub(15 + 11 + 20).clamp(6, 60);
                for (label, pct, reset) in [
                    ("5-hour limit", u.five_now(), u.five_reset),
                    ("Weekly limit", u.week_now(), u.week_reset),
                ] {
                    let mut row = vec![Span::styled(pad_to(label, 15), theme::fg(theme::TEXT))];
                    match pct {
                        Some(v) => {
                            let v = v as f32;
                            row.extend(bar(v, bar_w));
                            row.push(Span::styled(
                                format!(" {v:>3.0}% used"),
                                theme::bold(theme::usage_color(v)),
                            ));
                            let left = until(reset.filter(|_| v > 0.0));
                            if !left.is_empty() {
                                row.push(Span::styled(format!("   resets in {left}"), dim));
                            }
                        }
                        None => {
                            row.push(Span::styled("━".repeat(bar_w), theme::fg(theme::BORDER)));
                            row.push(Span::styled("   unknown", faint));
                        }
                    }
                    rows.push(row);
                }
            }
        }
        None => {
            title.push(Span::styled(vendor(h), theme::bold(accent)));
            rows.push(vec![Span::styled(
                "no account is available right now",
                theme::fg(theme::ERR),
            )]);
        }
    }
    let spent = app.thread().map(|t| t.stats.total()).unwrap_or_default();
    let mut row = vec![Span::styled(pad_to("Context", 15), theme::fg(theme::TEXT))];
    match app.current.as_ref().and_then(|t| app.context_info(t)) {
        Some((tokens, window)) => row.push(Span::styled(
            format!("{} of {}", fmt_tokens(tokens), fmt_window(window)),
            theme::fg(theme::FG),
        )),
        None => row.push(Span::styled(
            if app.thread().is_some_and(|t| !t.messages.is_empty()) {
                "counted after the next message"
            } else {
                "empty"
            },
            faint,
        )),
    }
    if spent.tokens() > 0 {
        row.push(Span::styled("   ·   spent ", dim));
        row.push(Span::styled(
            format!("{} tokens", fmt_tokens(spent.tokens())),
            theme::fg(theme::FG),
        ));
        if spent.cost > 0.0 {
            row.push(Span::styled(
                format!(" ≈ {}", fmt_cost(spent.cost)),
                theme::bold(accent),
            ));
        }
    }
    rows.push(row);
    let blocked = account.is_some_and(|a| a.usage.blocked());
    let state = match account {
        Some(_) if blocked => vec![Span::styled("limit hit", theme::bold(theme::ERR))],
        Some(_) => vec![Span::styled("ready", theme::fg(theme::OK))],
        None => Vec::new(),
    };
    card(
        title,
        state,
        rows,
        width,
        theme::lerp(accent, theme::BG, 0.25),
    )
}

fn provider_card(app: &App, h: Harness, width: usize) -> Vec<Row> {
    let threshold = app.store.state.settings.limit_threshold;
    let p = provider_usage(&app.accounts, h, threshold);
    if p.accounts == 0 {
        return Vec::new();
    }
    let room = width.saturating_sub(4);
    let plan_w = if room >= 72 { 7 } else { 0 };
    let name_w = 16;
    let bar_w = (room.saturating_sub(2 + name_w + plan_w + 2 * 19 + 9) / 2).clamp(4, 16);
    let here = app.predicted_account();
    let cell = |text: &str, w: usize| {
        if w == 0 {
            String::new()
        } else {
            pad_to(text, w)
        }
    };
    let faint = theme::fg(theme::FAINT);
    let mut rows = vec![vec![
        Span::raw("  "),
        Span::styled(pad_to("account", name_w), faint),
        Span::styled(cell("plan", plan_w), faint),
        Span::styled(pad_to("5-hour", bar_w + 19), faint),
        Span::styled(pad_to("weekly", bar_w + 19), faint),
    ]];
    for a in app
        .accounts
        .iter()
        .filter(|a| a.harness == h && a.logged_in)
    {
        let mine = here.as_deref() == Some(a.id.as_str());
        let mut row = vec![
            Span::styled(if mine { "● " } else { "  " }, theme::fg(theme::accent(h))),
            Span::styled(
                pad_to(&truncate(&a.name, name_w - 1), name_w),
                if mine {
                    theme::bold(theme::FG)
                } else {
                    theme::fg(theme::TEXT)
                },
            ),
            Span::styled(cell(a.plan.as_deref().unwrap_or(""), plan_w), faint),
        ];
        let u = &a.usage;
        if a.asleep && u.fetched.is_none() {
            row.push(Span::styled(
                "idle account · limits show after its next message",
                faint,
            ));
        } else {
            row.extend(limit_cells(u.five_now(), u.five_reset, bar_w, false));
            row.extend(limit_cells(u.week_now(), u.week_reset, bar_w, false));
            if u.blocked() {
                row.push(Span::styled("limit hit", theme::fg(theme::ERR)));
            }
        }
        rows.push(row);
    }
    if p.accounts > 1 {
        let mut all = vec![
            Span::raw("  "),
            Span::styled(
                pad_to("all together", name_w + plan_w),
                theme::bold(theme::FG),
            ),
        ];
        all.extend(limit_cells(p.five, p.five_reset, bar_w, true));
        all.extend(limit_cells(p.week, p.week_reset, bar_w, true));
        rows.push(vec![Span::styled("─".repeat(room), theme::fg(theme::RULE))]);
        rows.push(all);
    }
    let title = vec![
        logo(h),
        Span::styled(format!(" {}", vendor(h)), theme::bold(theme::FG)),
        Span::styled(
            format!("  {}", plural(p.accounts, "account")),
            theme::fg(theme::DIM),
        ),
    ];
    let note = vec![Span::styled(
        format!("{} of {} ready", p.ready, p.accounts),
        theme::fg(if p.ready == 0 { theme::ERR } else { theme::OK }),
    )];
    card(
        title,
        note,
        rows,
        width,
        theme::lerp(theme::accent(h), theme::BG, 0.55),
    )
}

fn limit_page(app: &App, width: usize, accent: Rgb) -> Vec<Row> {
    let mut out = chat_card(app, width, accent);
    for h in Harness::all() {
        let card = provider_card(app, h, width);
        if !card.is_empty() {
            out.push(Vec::new());
            out.extend(card);
        }
    }
    out
}

fn spend_page(app: &App, width: usize) -> Vec<Row> {
    let mut total = Spend::default();
    let mut models: BTreeMap<String, Spend> = BTreeMap::new();
    let mut threads: Vec<(&crate::model::Thread, Spend)> = Vec::new();
    for th in app.store.threads.values() {
        let s = th.stats.total();
        if s.tokens() == 0 {
            continue;
        }
        total.add(&s);
        for (m, sp) in &th.stats.models {
            models.entry(m.clone()).or_default().add(sp);
        }
        threads.push((th, s));
    }
    let by_cost = |a: &Spend, b: &Spend| {
        b.cost
            .partial_cmp(&a.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.tokens().cmp(&a.tokens()))
    };
    threads.sort_by(|a, b| by_cost(&a.1, &b.1));
    let mut models: Vec<(String, Spend)> = models.into_iter().collect();
    models.sort_by(|a, b| by_cost(&a.1, &b.1));
    let heading = |text: &str| vec![Span::styled(text.to_string(), theme::bold(theme::FAINT))];
    let dim = theme::fg(theme::DIM);
    let recalls: u64 = app.store.threads.values().map(|t| t.stats.recalls).sum();
    let mut out = vec![
        vec![
            Span::styled(pad_to("ALL CHATS", 14), theme::bold(theme::FAINT)),
            Span::styled(
                format!("{} tokens", fmt_tokens(total.tokens())),
                theme::fg(theme::FG),
            ),
            Span::styled(
                format!("  ≈ {}", fmt_cost(total.cost)),
                theme::bold(theme::FG),
            ),
            Span::styled(
                format!("   {}", plural(threads.len(), "chat")),
                theme::fg(theme::FAINT),
            ),
        ],
        vec![
            Span::raw(" ".repeat(14)),
            Span::styled(
                format!(
                    "input {}  ·  output {}  ·  cache read {}  ·  cache write {}",
                    fmt_tokens(total.input),
                    fmt_tokens(total.output),
                    fmt_tokens(total.cache_read),
                    fmt_tokens(total.cache_write)
                ),
                dim,
            ),
        ],
        vec![
            Span::raw(" ".repeat(14)),
            Span::styled(
                format!(
                    "lossless archive {}  ·  recall calls {recalls}",
                    app.vault_size
                        .map(|(n, b)| format!(
                            "{n} items, {}",
                            crate::vault::human_bytes(b as usize)
                        ))
                        .unwrap_or_else(|| "—".into())
                ),
                dim,
            ),
        ],
        Vec::new(),
        heading("MODELS"),
    ];
    let price = |s: &Spend| {
        if s.cost > 0.0 {
            fmt_cost(s.cost)
        } else if s.priced {
            "—".into()
        } else {
            "no price".into()
        }
    };
    let top = models.first().map_or(0.0, |m| m.1.cost).max(0.000_001);
    for (m, s) in &models {
        let mut row = vec![
            logo(harness_of_model(m)),
            Span::raw(" "),
            Span::styled(pad_to(m, 28), theme::fg(theme::TEXT)),
            Span::styled(pad_to(&fmt_tokens(s.tokens()), 10), dim),
            Span::styled(pad_to(&price(s), 12), theme::fg(theme::FG)),
        ];
        row.extend(bar((s.cost / top * 100.0) as f32, 18));
        out.push(row);
    }
    out.push(Vec::new());
    out.push(heading("MOST EXPENSIVE CHATS"));
    let title_w = width.saturating_sub(24);
    for (th, s) in &threads {
        let project = app
            .store
            .project(&th.project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let name = truncate(
            &format!("{project} / {}", th.title),
            title_w.saturating_sub(2),
        );
        let here = app.current.as_deref() == Some(th.id.as_str());
        out.push(vec![
            logo(th.target.harness),
            Span::raw(" "),
            Span::styled(
                pad_to(&name, title_w),
                theme::fg(if here { theme::FG } else { theme::TEXT }),
            ),
            Span::styled(pad_to(&fmt_tokens(s.tokens()), 10), dim),
            Span::styled(price(s), theme::fg(theme::FG)),
        ]);
    }
    out
}

fn usage_overlay(f: &mut Frame, app: &App, area: Rect, accent: Rgb, p: f32) -> Rect {
    const CHROME: u16 = 6;
    let width = 108u16.min(area.width.saturating_sub(4)).saturating_sub(6) as usize;
    let limits = limit_page(app, width, accent);
    let rect = frame_rect(
        area,
        108,
        (limits.len() as u16 + CHROME).min(area.height.saturating_sub(2)),
        p,
    );
    let inner = frame(f, rect, "Usage", accent);
    let buf = f.buffer_mut();
    let view = inner.height.saturating_sub(2) as usize;
    let first = limits.len().max(view);
    let mut rows = limits;
    rows.resize(first, Vec::new());
    rows.extend(spend_page(app, width));
    let max = rows.len().saturating_sub(view);
    app.usage_max.set((max as f32, view.max(1) as f32));
    let offset = (app.usage_scroll.current.round().max(0.0) as usize).min(max);
    for (i, row) in rows.into_iter().skip(offset).take(view).enumerate() {
        put(buf, inner.x, inner.y + i as u16, row, inner.width);
    }
    let y = inner.bottom().saturating_sub(1);
    let hint = if offset == 0 {
        "↓ scroll for totals, models and chats"
    } else if offset >= max {
        "↑ back to limits"
    } else {
        "↑↓ scroll"
    };
    put(
        buf,
        inner.x,
        y,
        vec![Span::styled(hint, theme::fg(accent))],
        inner.width,
    );
    let about = if offset + view <= first {
        "together = average by plan size"
    } else {
        "cost = API list price"
    };
    if hint.width() + about.width() + 3 <= inner.width as usize {
        put(
            buf,
            inner.right().saturating_sub(about.width() as u16),
            y,
            vec![Span::styled(about, theme::fg(theme::FAINT))],
            inner.width,
        );
    }
    rect
}

fn draw_overlay(f: &mut Frame, app: &App, area: Rect, accent: Rgb, t: f32, p: f32) {
    let Some(o) = &app.overlay else { return };
    let rect = match o {
        Overlay::Usage => usage_overlay(f, app, area, accent, p),
        Overlay::ProjectChats { project, sel } => {
            let chats = app.project_chats(project);
            let name = app
                .store
                .project(project)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let rows = chats.len() + 1;
            let rect = frame_rect(
                area,
                84,
                (rows as u16 + 6).min(area.height.saturating_sub(2)),
                p,
            );
            let inner = frame(f, rect, &format!("{name} · open which chat?"), accent);
            let buf = f.buffer_mut();
            let list_h = inner.height.saturating_sub(2) as usize;
            let off = sel.saturating_sub(list_h.saturating_sub(1));
            for (row, i) in (0..rows).skip(off).take(list_h).enumerate() {
                let selected = i == *sel;
                let bg = if selected {
                    select(accent)
                } else {
                    theme::OVERLAY
                };
                let spans = match i
                    .checked_sub(1)
                    .and_then(|j| chats.get(j))
                    .and_then(|t| app.store.threads.get(t))
                {
                    None => vec![
                        Span::styled(if selected { "▌" } else { " " }, theme::fgb(accent, bg)),
                        Span::styled(
                            " + New chat in this project",
                            if selected {
                                theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                            } else {
                                theme::fgb(theme::TEXT, bg)
                            },
                        ),
                    ],
                    Some(th) => {
                        let h = th.target.harness;
                        let when = age(th.updated);
                        let stats = th.stats.total();
                        let cost = if stats.cost > 0.0 {
                            fmt_cost(stats.cost)
                        } else {
                            String::new()
                        };
                        vec![
                            Span::styled(if selected { "▌" } else { " " }, theme::fgb(accent, bg)),
                            Span::styled(
                                format!(" {} ", h.glyph()),
                                theme::fgb(theme::accent(h), bg),
                            ),
                            Span::styled(
                                pad_to(&truncate(&th.title, 44), 46),
                                if selected {
                                    theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                                } else {
                                    theme::fgb(theme::TEXT, bg)
                                },
                            ),
                            Span::styled(
                                pad_to(&app.model_label(h, &th.target.model), 16),
                                theme::fgb(theme::DIM, bg),
                            ),
                            Span::styled(pad_to(&when, 6), theme::fgb(theme::FAINT, bg)),
                            Span::styled(cost, theme::fgb(theme::FAINT, bg)),
                        ]
                    }
                };
                let line = Line::from(pad_spans(
                    spans,
                    inner.width as usize,
                    theme::fgb(theme::TEXT, bg),
                ));
                buf.set_line(inner.x, inner.y + row as u16, &line, inner.width);
            }
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![Span::styled(
                    "↑↓ choose   ⏎ open in this window   esc cancel",
                    theme::fg(theme::FAINT),
                )],
                inner.width,
            );
            rect
        }
        Overlay::AccountPick {
            harness,
            label,
            effort,
            options,
            sel,
            ..
        } => {
            let a = theme::accent(*harness);
            let rect = frame_rect(area, 92, options.len() as u16 + 8, p);
            let inner = frame(f, rect, "Account", a);
            let buf = f.buffer_mut();
            put(
                buf,
                inner.x,
                inner.y,
                vec![
                    logo(*harness),
                    Span::styled(
                        format!(
                            "  {label} · {}",
                            effort.as_deref().unwrap_or("default effort")
                        ),
                        theme::bold(theme::FG),
                    ),
                ],
                inner.width,
            );
            for (i, id) in options.iter().enumerate() {
                let selected = i == *sel;
                let bg = if selected { select(a) } else { theme::OVERLAY };
                let mut spans = vec![Span::styled(
                    if selected { "▌" } else { " " },
                    theme::fgb(a, bg),
                )];
                if id == AUTO {
                    spans.push(Span::styled(
                        " Auto",
                        if selected {
                            theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                        } else {
                            theme::fgb(theme::TEXT, bg)
                        },
                    ));
                    spans.push(Span::styled(
                        "   picks the account with the most headroom, switches on limits",
                        theme::fgb(theme::DIM, bg),
                    ));
                } else if let Some(acc) = app.accounts.iter().find(|x| &x.id == id) {
                    let five = acc.usage.five_now().unwrap_or(0.0) as f32;
                    let week = acc.usage.week_now().unwrap_or(0.0) as f32;
                    spans.push(Span::styled(
                        format!(" {}", pad_to(&truncate(&acc.name, 18), 20)),
                        if selected {
                            theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                        } else {
                            theme::fgb(theme::TEXT, bg)
                        },
                    ));
                    spans.push(Span::styled(
                        pad_to(acc.plan.as_deref().unwrap_or(""), 7),
                        theme::fgb(theme::DIM, bg),
                    ));
                    spans.push(Span::styled("5h ", theme::fgb(theme::FAINT, bg)));
                    spans.extend(bar(five, 10).into_iter().map(|s| {
                        let st = s.style.bg(theme::c(bg));
                        s.style(st)
                    }));
                    spans.push(Span::styled(
                        format!(" {five:>3.0}%   7d "),
                        theme::fgb(theme::usage_color(five), bg),
                    ));
                    spans.extend(bar(week, 10).into_iter().map(|s| {
                        let st = s.style.bg(theme::c(bg));
                        s.style(st)
                    }));
                    spans.push(Span::styled(
                        format!(" {week:>3.0}%"),
                        theme::fgb(theme::usage_color(week), bg),
                    ));
                }
                let line = Line::from(pad_spans(
                    spans,
                    inner.width as usize,
                    theme::fgb(theme::TEXT, bg),
                ));
                buf.set_line(inner.x, inner.y + 2 + i as u16, &line, inner.width);
            }
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![Span::styled(
                    "↑↓ choose   ⏎ apply   esc cancel   only accounts with access to this model are listed",
                    theme::fg(theme::FAINT),
                )],
                inner.width,
            );
            rect
        }
        Overlay::Effort {
            harness,
            label,
            options,
            sel,
            ..
        } => {
            let a = theme::accent(*harness);
            let rect = frame_rect(area, 64, options.len() as u16 + 7, p);
            let inner = frame(f, rect, "Effort", a);
            let buf = f.buffer_mut();
            put(
                buf,
                inner.x,
                inner.y,
                vec![
                    logo(*harness),
                    Span::styled(format!("  {label}"), theme::bold(theme::FG)),
                ],
                inner.width,
            );
            for (i, o) in options.iter().enumerate() {
                let selected = i == *sel;
                let bg = if selected { select(a) } else { theme::OVERLAY };
                let desc = match o.as_str() {
                    "default" => "the model's own default",
                    "low" => "fastest, light reasoning",
                    "medium" => "balanced",
                    "high" => "deeper reasoning",
                    "xhigh" => "extra high",
                    "max" => "maximum reasoning",
                    "ultra" => "beyond max",
                    "persistent" => "keeps reasoning across long tasks",
                    _ => "",
                };
                let spans = vec![
                    Span::styled(if selected { "▌" } else { " " }, theme::fgb(a, bg)),
                    Span::styled(
                        format!(" {}", pad_to(o, 14)),
                        if selected {
                            theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                        } else {
                            theme::fgb(theme::TEXT, bg)
                        },
                    ),
                    Span::styled(
                        desc.to_string(),
                        theme::fgb(if selected { theme::TEXT } else { theme::DIM }, bg),
                    ),
                ];
                let line = Line::from(pad_spans(
                    spans,
                    inner.width as usize,
                    theme::fgb(theme::TEXT, bg),
                ));
                buf.set_line(inner.x, inner.y + 2 + i as u16, &line, inner.width);
            }
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![Span::styled(
                    "↑↓ choose   ⏎ apply   esc cancel",
                    theme::fg(theme::FAINT),
                )],
                inner.width,
            );
            rect
        }
        Overlay::Projects { query, sel } => {
            let items = app.project_items(&query.text);
            let rows = items.len() + 1;
            let rect = frame_rect(
                area,
                80,
                (rows as u16 + 8).min(area.height.saturating_sub(2)),
                p,
            );
            let inner = frame(f, rect, "Project for this window", accent);
            let buf = f.buffer_mut();
            put(
                buf,
                inner.x,
                inner.y,
                vec![
                    Span::styled("❯ ", theme::bold(accent)),
                    Span::styled(query.text.clone(), theme::fg(theme::FG)),
                ],
                inner.width,
            );
            let list_h = inner.height.saturating_sub(4) as usize;
            let off = sel.saturating_sub(list_h.saturating_sub(1));
            let current = app.pane_project();
            for (row, i) in (0..rows).skip(off).take(list_h).enumerate() {
                let selected = i == *sel;
                let bg = if selected {
                    select(accent)
                } else {
                    theme::OVERLAY
                };
                let spans = match items.get(i).and_then(|id| app.store.project(id)) {
                    Some(pr) => {
                        let path = pr
                            .path
                            .display()
                            .to_string()
                            .replace(&crate::accounts::home().display().to_string(), "~");
                        vec![
                            Span::styled(if selected { "▌" } else { " " }, theme::fgb(accent, bg)),
                            Span::styled(
                                if current.as_deref() == Some(pr.id.as_str()) {
                                    " ● "
                                } else {
                                    "   "
                                },
                                theme::fgb(accent, bg),
                            ),
                            Span::styled(
                                pad_to(&truncate(&pr.name, 26), 28),
                                if selected {
                                    theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                                } else {
                                    theme::fgb(theme::TEXT, bg)
                                },
                            ),
                            Span::styled(
                                pad_to(&plural(pr.threads.len(), "chat"), 10),
                                theme::fgb(theme::DIM, bg),
                            ),
                            Span::styled(truncate(&path, 30), theme::fgb(theme::FAINT, bg)),
                        ]
                    }
                    None => vec![
                        Span::styled(if selected { "▌" } else { " " }, theme::fgb(accent, bg)),
                        Span::styled(
                            " + Add a new project…",
                            theme::fgb(if selected { theme::FG } else { theme::DIM }, bg),
                        ),
                    ],
                };
                let line = Line::from(pad_spans(
                    spans,
                    inner.width as usize,
                    theme::fgb(theme::TEXT, bg),
                ));
                buf.set_line(inner.x, inner.y + 2 + row as u16, &line, inner.width);
            }
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![Span::styled(
                    "↑↓ choose   ⏎ open here   esc keep current",
                    theme::fg(theme::FAINT),
                )],
                inner.width,
            );
            if p > 0.95 {
                let cx = inner.x
                    + 2
                    + query
                        .text
                        .chars()
                        .take(query.cursor)
                        .collect::<String>()
                        .width() as u16;
                f.set_cursor_position(Position { x: cx, y: inner.y });
            }
            rect
        }
        Overlay::Picker { query, sel } => {
            let items = app.picker_items(&query.text);
            let groups = Harness::all()
                .iter()
                .filter(|h| items.iter().any(|i| i.harness == **h))
                .count();
            let h = ((items.len() + groups * 2) as u16 + 8)
                .min(area.height.saturating_sub(2))
                .min(32);
            let rect = frame_rect(area, 84, h, p);
            let inner = frame(f, rect, "Model", accent);
            let buf = f.buffer_mut();
            put(
                buf,
                inner.x,
                inner.y,
                vec![
                    Span::styled("❯ ", theme::bold(accent)),
                    Span::styled(query.text.clone(), theme::fg(theme::FG)),
                ],
                inner.width,
            );
            let cx = inner.x
                + 2
                + query
                    .text
                    .chars()
                    .take(query.cursor)
                    .collect::<String>()
                    .width() as u16;
            let list_h = inner.height.saturating_sub(4) as usize;
            let cur = app.target();
            let mut rows: Vec<(Option<usize>, Line<'static>)> = Vec::new();
            let mut last: Option<Harness> = None;
            for (i, it) in items.iter().enumerate() {
                if last != Some(it.harness) {
                    if last.is_some() {
                        rows.push((None, Line::default()));
                    }
                    let name = match it.harness {
                        Harness::Claude => "ANTHROPIC · CLAUDE CODE",
                        Harness::Codex => "OPENAI · CODEX",
                    };
                    rows.push((
                        None,
                        Line::from(vec![
                            logo(it.harness),
                            Span::styled(format!("  {name}"), theme::bold(theme::FAINT)),
                        ]),
                    ));
                    last = Some(it.harness);
                }
                let selected = i == *sel;
                let a = theme::accent(it.harness);
                let bg = if selected { select(a) } else { theme::OVERLAY };
                let mark = if cur.harness == it.harness && cur.model == it.model {
                    "✓"
                } else {
                    " "
                };
                let spans = vec![
                    Span::styled(if selected { "▌" } else { " " }, theme::fgb(a, bg)),
                    Span::styled(
                        format!(" {} ", it.harness.glyph()),
                        theme::fgb(a, bg).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        pad_to(&truncate(&it.label, 24), 26),
                        if selected {
                            theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                        } else {
                            theme::fgb(theme::TEXT, bg)
                        },
                    ),
                    Span::styled(
                        pad_to(&truncate(&it.model, 22), 24),
                        theme::fgb(if selected { theme::TEXT } else { theme::DIM }, bg),
                    ),
                    Span::styled(pad_to(&it.detail, 18), theme::fgb(theme::FAINT, bg)),
                    Span::styled(mark.to_string(), theme::fgb(theme::OK, bg)),
                ];
                rows.push((
                    Some(i),
                    Line::from(pad_spans(
                        spans,
                        inner.width as usize,
                        theme::fgb(theme::TEXT, bg),
                    )),
                ));
            }
            let sel_row = rows.iter().position(|r| r.0 == Some(*sel)).unwrap_or(0);
            let off = sel_row.saturating_sub(list_h.saturating_sub(1));
            for (i, (_, l)) in rows.iter().skip(off).take(list_h).enumerate() {
                buf.set_line(inner.x, inner.y + 2 + i as u16, l, inner.width);
            }
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![Span::styled(
                    "↑↓ choose   ⏎ next: effort   esc close   context carries over",
                    theme::fg(theme::FAINT),
                )],
                inner.width,
            );
            if p > 0.95 {
                f.set_cursor_position(Position { x: cx, y: inner.y });
            }
            rect
        }
        Overlay::Accounts { sel } => {
            let rows = app.account_rows();
            let groups = Harness::all().len() as u16;
            let h = (rows.len() as u16 + groups * 2 + 6).min(area.height.saturating_sub(2));
            let rect = frame_rect(area, 108, h, p);
            let inner = frame(f, rect, "Accounts and limits", accent);
            let buf = f.buffer_mut();
            let pinned = app.thread().map(|t| t.target.account.clone());
            let busy = app.busy();
            let mut y = inner.y;
            let mut last: Option<Harness> = None;
            let bar_w = if inner.width > 96 { 12 } else { 8 };
            for (i, row) in rows.iter().enumerate() {
                if y >= inner.bottom().saturating_sub(2) {
                    break;
                }
                let group = match row {
                    AccountRow::Account(k) => app.accounts[*k].harness,
                    AccountRow::Add(h) => *h,
                };
                if last != Some(group) {
                    if last.is_some() {
                        y += 1;
                    }
                    let name = match group {
                        Harness::Claude => "ANTHROPIC · CLAUDE",
                        Harness::Codex => "OPENAI · CODEX",
                    };
                    put(
                        buf,
                        inner.x,
                        y,
                        vec![
                            logo(group),
                            Span::styled(format!("  {name}"), theme::bold(theme::FAINT)),
                        ],
                        inner.width,
                    );
                    y += 1;
                    last = Some(group);
                }
                let selected = i == *sel;
                let a = match row {
                    AccountRow::Account(k) => &app.accounts[*k],
                    AccountRow::Add(h) => {
                        let ha = theme::accent(*h);
                        let bg = if selected { select(ha) } else { theme::OVERLAY };
                        let vendor = match h {
                            Harness::Claude => "Claude",
                            Harness::Codex => "Codex",
                        };
                        let mut spans = vec![
                            Span::styled(if selected { "▌" } else { " " }, theme::fgb(ha, bg)),
                            Span::styled(" + ", theme::fgb(ha, bg)),
                            Span::styled(
                                format!("Add a {vendor} account"),
                                if selected {
                                    theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                                } else {
                                    theme::fgb(theme::DIM, bg)
                                },
                            ),
                        ];
                        if selected {
                            spans.push(Span::styled(
                                "   ⏎ name it, then log in in the browser",
                                theme::fgb(theme::FAINT, bg),
                            ));
                        }
                        let line = Line::from(pad_spans(
                            spans,
                            inner.width as usize,
                            theme::fgb(theme::TEXT, bg),
                        ));
                        buf.set_line(inner.x, y, &line, inner.width);
                        y += 1;
                        continue;
                    }
                };
                let bg = if selected {
                    select(theme::accent(a.harness))
                } else {
                    theme::OVERLAY
                };
                let five = a.bar_five.current;
                let week = a.bar_week.current;
                let (dot, dc) = if !a.logged_in {
                    ("○", theme::FAINT)
                } else if a.usage.blocked() || a.usage.week_now().unwrap_or(0.0) >= 100.0 {
                    ("●", theme::ERR)
                } else if a.usage.five_now().unwrap_or(0.0)
                    >= app.store.state.settings.limit_threshold
                {
                    ("●", theme::WARN)
                } else {
                    ("●", theme::OK)
                };
                let mut spans = vec![
                    Span::styled(
                        if selected { "▌" } else { " " },
                        theme::fgb(theme::accent(a.harness), bg),
                    ),
                    Span::styled(format!(" {dot} "), theme::fgb(dc, bg)),
                    Span::styled(
                        pad_to(&truncate(&a.name, 17), 19),
                        if selected {
                            theme::fgb(theme::FG, bg).add_modifier(Modifier::BOLD)
                        } else {
                            theme::fgb(theme::TEXT, bg)
                        },
                    ),
                    Span::styled(
                        pad_to(a.plan.as_deref().unwrap_or(""), 7),
                        theme::fgb(theme::DIM, bg),
                    ),
                ];
                if a.logged_in {
                    spans.push(Span::styled("5h ", theme::fgb(theme::FAINT, bg)));
                    spans.extend(bar(five, bar_w).into_iter().map(|s| {
                        let st = s.style.bg(theme::c(bg));
                        s.style(st)
                    }));
                    spans.push(Span::styled(
                        format!(" {five:>3.0}%   "),
                        theme::fgb(theme::usage_color(five), bg),
                    ));
                    spans.push(Span::styled("7d ", theme::fgb(theme::FAINT, bg)));
                    spans.extend(bar(week, bar_w).into_iter().map(|s| {
                        let st = s.style.bg(theme::c(bg));
                        s.style(st)
                    }));
                    spans.push(Span::styled(
                        format!(" {week:>3.0}%"),
                        theme::fgb(theme::usage_color(week), bg),
                    ));
                    if let Some(rst) = a.usage.five_reset.filter(|r| *r > crate::model::now()) {
                        let local = chrono::DateTime::from_timestamp(rst, 0)
                            .map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
                            .unwrap_or_default();
                        spans.push(Span::styled(
                            format!("   ↻ {local}"),
                            theme::fgb(theme::FAINT, bg),
                        ));
                    }
                    if a.usage.fetched.is_none() {
                        spans.push(Span::styled("   …", theme::fgb(theme::FAINT, bg)));
                    }
                } else {
                    spans.push(Span::styled(
                        "not logged in  ·  l to log in",
                        theme::fgb(theme::FAINT, bg),
                    ));
                }
                if let Some(n) = busy.get(&a.id) {
                    spans.push(Span::styled(
                        format!("   {} {n} active", spinner(t)),
                        theme::fgb(theme::accent(a.harness), bg),
                    ));
                }
                if pinned.as_deref() == Some(a.id.as_str()) {
                    spans.push(Span::styled("   ◉ pinned", theme::fgb(accent, bg)));
                }
                if let Some(e) = &a.email {
                    let used: usize = spans.iter().map(|s| s.content.width()).sum();
                    if used + e.width() + 4 < inner.width as usize {
                        spans.push(Span::styled(
                            format!("   {e}"),
                            theme::fgb(theme::FAINT, bg),
                        ));
                    }
                }
                let line = Line::from(pad_spans(
                    spans,
                    inner.width as usize,
                    theme::fgb(theme::TEXT, bg),
                ));
                buf.set_line(inner.x, y, &line, inner.width);
                y += 1;
            }
            let mode = match pinned.as_deref() {
                Some(AUTO) | None => "this chat: automatic pick".to_string(),
                Some(id) => format!("this chat: {id}"),
            };
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(2),
                vec![Span::styled(mode, theme::fg(theme::DIM))],
                inner.width,
            );
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![Span::styled(
                    "↑↓ choose   ⏎ pin or add   a auto   l log in   n new account   r refresh   esc close",
                    theme::fg(theme::FAINT),
                )],
                inner.width,
            );
            rect
        }
        Overlay::Approval => {
            let req = app
                .perms
                .iter()
                .find(|p| Some(&p.0) == app.current.as_ref())
                .or(app.perms.first());
            let Some((tid, req)) = req else { return };
            let th = app.store.threads.get(tid);
            let hg = th.map(|t| t.target.harness).unwrap_or(Harness::Claude);
            let h_acc = theme::accent(hg);
            let mut detail: Vec<Line<'static>> = Vec::new();
            for l in req.detail.lines().take(14) {
                detail.extend(wrap(
                    vec![Span::styled(l.to_string(), theme::fg(theme::FG))],
                    74,
                    vec![Span::styled("┃ ", theme::fg(theme::WARN))],
                    vec![Span::styled("┃ ", theme::fg(theme::WARN))],
                ));
            }
            let rect = frame_rect(area, 86, detail.len() as u16 + 10, p);
            let inner = frame(f, rect, "Approval needed", h_acc);
            let buf = f.buffer_mut();
            let title = th.map(|t| t.title.clone()).unwrap_or_default();
            put(
                buf,
                inner.x,
                inner.y,
                vec![
                    logo(hg),
                    Span::styled(format!("  {}", truncate(&title, 60)), theme::fg(theme::DIM)),
                ],
                inner.width,
            );
            put(
                buf,
                inner.x,
                inner.y + 2,
                vec![Span::styled(req.tool.clone(), theme::bold(h_acc))],
                inner.width,
            );
            for (i, l) in detail.iter().enumerate() {
                buf.set_line(inner.x, inner.y + 3 + i as u16, l, inner.width);
            }
            let mut keys = key("y", "allow", theme::OK);
            keys.extend(key("a", "always this session", h_acc));
            keys.extend(key("n", "deny", theme::ERR));
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                keys,
                inner.width,
            );
            let more = app.perms.len().saturating_sub(1);
            if more > 0 {
                let s = format!("+{more} pending");
                put(
                    buf,
                    inner.right().saturating_sub(s.width() as u16),
                    inner.y,
                    vec![Span::styled(s, theme::fg(theme::WARN))],
                    inner.width,
                );
            }
            rect
        }
        Overlay::AddProject { input, error } => {
            let rect = frame_rect(area, 78, 9, p);
            let inner = frame(f, rect, "Add project", accent);
            let buf = f.buffer_mut();
            put(
                buf,
                inner.x,
                inner.y,
                vec![Span::styled("Directory path", theme::fg(theme::DIM))],
                inner.width,
            );
            put(
                buf,
                inner.x,
                inner.y + 1,
                vec![
                    Span::styled("❯ ", theme::bold(accent)),
                    Span::styled(input.text.clone(), theme::fg(theme::FG)),
                ],
                inner.width,
            );
            let msg = match error {
                Some(e) => Span::styled(e.clone(), theme::fg(theme::ERR)),
                None => Span::styled("tab complete   ⏎ add   esc cancel", theme::fg(theme::FAINT)),
            };
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![msg],
                inner.width,
            );
            let cx = inner.x
                + 2
                + input
                    .text
                    .chars()
                    .take(input.cursor)
                    .collect::<String>()
                    .width() as u16;
            if p > 0.95 {
                f.set_cursor_position(Position {
                    x: cx.min(inner.right()),
                    y: inner.y + 1,
                });
            }
            rect
        }
        Overlay::NewAccount {
            harness,
            input,
            error,
        } => {
            let rect = frame_rect(area, 72, 11, p);
            let inner = frame(f, rect, "New account", accent);
            let buf = f.buffer_mut();
            let tab = |h: Harness, on: bool| {
                let a = theme::accent(h);
                let style = if on {
                    Style::default()
                        .fg(theme::c(theme::BG))
                        .bg(theme::c(a))
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::fg(theme::DIM)
                };
                Span::styled(format!(" {} {} ", h.glyph(), h.label()), style)
            };
            put(
                buf,
                inner.x,
                inner.y,
                vec![
                    tab(Harness::Claude, *harness == Harness::Claude),
                    Span::raw("  "),
                    tab(Harness::Codex, *harness == Harness::Codex),
                    Span::styled("   tab to switch", theme::fg(theme::FAINT)),
                ],
                inner.width,
            );
            put(
                buf,
                inner.x,
                inner.y + 2,
                vec![Span::styled(
                    if crate::accounts::takes_default(*harness, "") {
                        "Account name  ·  leave empty for the default account"
                    } else {
                        "Account name"
                    },
                    theme::fg(theme::DIM),
                )],
                inner.width,
            );
            put(
                buf,
                inner.x,
                inner.y + 3,
                vec![
                    Span::styled("❯ ", theme::bold(accent)),
                    Span::styled(input.text.clone(), theme::fg(theme::FG)),
                ],
                inner.width,
            );
            let dir = if crate::accounts::takes_default(*harness, &input.text) {
                format!(
                    "~/.{0}  ·  also used when you run {0} yourself",
                    harness.label()
                )
            } else {
                format!(
                    "~/.{}-{}",
                    harness.label(),
                    if input.text.trim().is_empty() {
                        "<name>"
                    } else {
                        input.text.trim()
                    }
                )
            };
            put(
                buf,
                inner.x,
                inner.y + 4,
                vec![Span::styled(dir, theme::fg(theme::FAINT))],
                inner.width,
            );
            let msg = match error {
                Some(e) => Span::styled(e.clone(), theme::fg(theme::ERR)),
                None => Span::styled("⏎ create and log in   esc cancel", theme::fg(theme::FAINT)),
            };
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                vec![msg],
                inner.width,
            );
            let cx = inner.x
                + 2
                + input
                    .text
                    .chars()
                    .take(input.cursor)
                    .collect::<String>()
                    .width() as u16;
            if p > 0.95 {
                f.set_cursor_position(Position {
                    x: cx.min(inner.right()),
                    y: inner.y + 3,
                });
            }
            rect
        }
        Overlay::Confirm { thread } => {
            let rect = frame_rect(area, 60, 8, p);
            let inner = frame(f, rect, "Delete chat", theme::ERR);
            let buf = f.buffer_mut();
            let title = app
                .store
                .threads
                .get(thread)
                .map(|t| t.title.clone())
                .unwrap_or_default();
            put(
                buf,
                inner.x,
                inner.y,
                vec![Span::styled(
                    truncate(&title, inner.width as usize),
                    theme::fg(theme::FG),
                )],
                inner.width,
            );
            put(
                buf,
                inner.x,
                inner.y + 1,
                vec![Span::styled(
                    "The ThinkingCode record is deleted; CLI session files stay.",
                    theme::fg(theme::DIM),
                )],
                inner.width,
            );
            let mut keys = key("y", "delete", theme::ERR);
            keys.push(Span::styled("esc cancel", theme::fg(theme::FAINT)));
            put(
                buf,
                inner.x,
                inner.bottom().saturating_sub(1),
                keys,
                inner.width,
            );
            rect
        }
        Overlay::Help => {
            let keys: [(&str, &str); 31] = [
                ("/", "command palette: /model /account /usage /split …"),
                (
                    "Alt+← ↑ ↓ →  ·  Alt+hjkl",
                    "focus between windows (left of the first goes to the sidebar)",
                ),
                ("Alt+Shift+arrows", "move the window that way"),
                ("Alt+Ctrl+arrows", "resize the window"),
                ("Alt+N  ·  /split", "split the focused window"),
                ("Alt+Q  ·  /close", "close the window"),
                ("Alt+F  ·  /zoom", "toggle full screen"),
                ("Alt+T", "flip split direction"),
                ("Alt+1 … 9", "jump to window by number"),
                ("Alt+B  ·  Ctrl+B", "show / hide the sidebar"),
                ("Tab", "sidebar ↔ window"),
                ("sidebar: ↑↓ ⏎", "move · open"),
                (
                    "sidebar: s · n · d",
                    "open in new window · new chat · delete",
                ),
                ("Enter", "send (queues while a turn runs)"),
                (
                    "Ctrl+S  ·  ↑",
                    "send now during a turn  ·  edit a queued message",
                ),
                (
                    "Ctrl+A  ·  Shift+arrows",
                    "select in the message box · Ctrl+C copy · Ctrl+X cut",
                ),
                ("Shift/Alt+Enter, Ctrl+J", "new line"),
                (
                    "Ctrl+V  ·  drag and drop",
                    "attach an image, video or file  (/attach)",
                ),
                (
                    "mouse drag  ·  2x / 3x click",
                    "select text, word or line · copied on release",
                ),
                ("Ctrl+P  ·  /model", "model / harness, context carries over"),
                (
                    "Alt+A  ·  /account",
                    "accounts, limits, login, add an account",
                ),
                ("/usage", "limits per account and provider, tokens, cost"),
                ("/update  ·  /restart", "update now  ·  restart the app"),
                ("Ctrl+E  ·  Ctrl+Y", "effort  ·  permission mode"),
                ("/compact", "repack the context losslessly"),
                ("/project", "switch project, then pick a chat"),
                ("Ctrl+N  ·  Ctrl+O", "new chat  ·  add project"),
                ("Ctrl+T", "tool output summary / full"),
                ("Esc  ·  Ctrl+C", "stop the turn"),
                ("PgUp/PgDn  ·  mouse wheel", "scroll"),
                ("Ctrl+Q", "quit"),
            ];
            let rect = frame_rect(area, 86, keys.len() as u16 + 5, p);
            let inner = frame(f, rect, "Shortcuts", accent);
            let buf = f.buffer_mut();
            for (i, (k, d)) in keys.iter().take(inner.height as usize).enumerate() {
                put(
                    buf,
                    inner.x,
                    inner.y + i as u16,
                    vec![
                        Span::styled(pad_to(k, 30), theme::fg(accent)),
                        Span::styled(d.to_string(), theme::fg(theme::TEXT)),
                    ],
                    inner.width,
                );
            }
            rect
        }
    };
    fade(f.buffer_mut(), rect, 1.0 - p, theme::SHADE);
}
