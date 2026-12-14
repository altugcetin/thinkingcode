use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use super::text::{self, markdown, truncate, wrap, wrap_chars};
use super::theme::{self, Rgb};
use crate::app::{PartialKind, Run};
use crate::model::{Block, Harness, Message, Role, tool_summary};

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner(t: f32) -> &'static str {
    SPINNER[((t * 12.5) as usize) % SPINNER.len()]
}

pub fn shimmer(label: &str, t: f32, base: Rgb, glow: Rgb) -> Vec<Span<'static>> {
    let chars: Vec<char> = label.chars().collect();
    let len = chars.len() as f32;
    let pos = (t * 13.0) % (len + 12.0) - 6.0;
    chars
        .iter()
        .enumerate()
        .map(|(i, ch)| {
            let d = (i as f32 - pos).abs();
            let k = (1.0 - d / 4.5).max(0.0);
            Span::styled(ch.to_string(), theme::fg(theme::lerp(base, glow, k * k)))
        })
        .collect()
}

fn account_short(id: &str) -> &str {
    id.split_once(':').map(|(_, n)| n).unwrap_or(id)
}

fn header(harness: Harness, model: &str, account: &str) -> Line<'static> {
    let a = theme::accent(harness);
    Line::from(vec![
        Span::styled(harness.glyph().to_string(), theme::bold(a)),
        Span::raw(" "),
        Span::styled(harness.label().to_string(), theme::fg(a)),
        Span::styled(" · ", theme::fg(theme::FAINT)),
        Span::styled(model.to_string(), theme::fg(theme::DIM)),
        Span::styled(
            format!("  {}", account_short(account)),
            theme::fg(theme::FAINT),
        ),
    ])
}

pub fn message_lines(m: &Message, width: usize, show_tools: bool) -> Vec<Line<'static>> {
    match m.role {
        Role::User if m.steered => {
            let mut out = user_lines(&crate::attach::display(&m.text()), width);
            out.push(tag_line("↳ sent during the turn"));
            out
        }
        Role::User => user_lines(&crate::attach::display(&m.text()), width),
        Role::Notice => notice_lines(&m.text(), width),
        Role::Assistant => {
            let (h, model, account) = m
                .origin
                .as_ref()
                .map(|o| {
                    (
                        o.harness,
                        o.label.clone().unwrap_or_else(|| o.model.clone()),
                        o.account.clone(),
                    )
                })
                .unwrap_or((Harness::Claude, String::new(), String::new()));
            let mut out = vec![Line::default(), header(h, &model, &account)];
            blocks_lines(
                &mut out,
                &m.blocks,
                width,
                show_tools,
                theme::accent(h),
                None,
                0.0,
            );
            if let Some(meter) = &m.meter {
                out.push(meter_line(meter, width));
            }
            out
        }
    }
}

pub fn clock(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs / 60 % 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

fn meter_segments(
    requests: u32,
    spend: &crate::model::Spend,
    ctx: u64,
    limit: Option<f64>,
) -> Vec<Vec<Span<'static>>> {
    use crate::model::{fmt_cost, fmt_tokens};
    let num = |s: String| Span::styled(s, theme::fg(theme::DIM));
    let label = |s: &str| Span::styled(s.to_string(), theme::fg(theme::FAINT));
    let mut segs = Vec::new();
    if ctx > 0 {
        segs.push(vec![label("ctx "), num(fmt_tokens(ctx))]);
    }
    let input = spend.input + spend.cache_read + spend.cache_write;
    if input > 0 {
        let mut seg = vec![label("in "), num(fmt_tokens(input))];
        if spend.cache_read > 0 {
            let pct = spend.cache_read as f64 * 100.0 / input as f64;
            seg.push(label(&format!(" {pct:.0}% cached")));
        }
        segs.push(seg);
    }
    segs.push(vec![label("out "), num(fmt_tokens(spend.output))]);
    if requests > 0 {
        let word = if requests == 1 { " req" } else { " reqs" };
        segs.push(vec![num(requests.to_string()), label(word)]);
    }
    if spend.priced {
        segs.push(vec![Span::styled(
            format!("≈{}", fmt_cost(spend.cost)),
            theme::fg(theme::DIM),
        )]);
    }
    if let Some(l) = limit {
        let color = if l >= 5.0 {
            theme::ERR
        } else if l >= 2.0 {
            theme::WARN
        } else {
            theme::DIM
        };
        let shown = if l > 0.0 && l < 1.0 {
            "<1".to_string()
        } else {
            format!("{l:.0}")
        };
        segs.push(vec![
            label("5h "),
            Span::styled(format!("+{shown}%"), theme::fg(color)),
        ]);
    }
    segs
}

fn fit_segments(
    mut head: Vec<Span<'static>>,
    segs: Vec<Vec<Span<'static>>>,
    tail: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let w = |spans: &[Span<'static>]| spans.iter().map(|s| s.content.width()).sum::<usize>();
    let sep = 3;
    let mut keep = segs.len();
    loop {
        let total = w(&head) + w(&tail) + segs[..keep].iter().map(|s| w(s) + sep).sum::<usize>();
        if total <= width || keep == 0 {
            break;
        }
        keep -= 1;
    }
    for seg in segs.into_iter().take(keep) {
        head.push(Span::styled(" · ", theme::fg(theme::FAINT)));
        head.extend(seg);
    }
    head.extend(tail);
    Line::from(head)
}

pub fn meter_line(meter: &crate::model::Meter, width: usize) -> Line<'static> {
    let head = vec![Span::styled(
        format!("   ◷ {}", clock(meter.secs)),
        theme::fg(theme::FAINT),
    )];
    fit_segments(
        head,
        meter_segments(meter.requests, &meter.spend, 0, meter.limit),
        Vec::new(),
        width,
    )
}

fn tag_line(text: &str) -> Line<'static> {
    Line::from(Span::styled(format!("   {text}"), theme::fg(theme::FAINT)))
}

pub fn queued_lines(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut out = styled_user(
        &crate::attach::display(text),
        width,
        theme::DIM,
        theme::FAINT,
    );
    out.push(tag_line(
        "◷ queued · sends when this turn ends · ctrl+s sends now · ↑ edits",
    ));
    out
}

fn user_lines(text: &str, width: usize) -> Vec<Line<'static>> {
    styled_user(text, width, theme::FG, theme::USER)
}

fn styled_user(text: &str, width: usize, fg: theme::Rgb, mark: theme::Rgb) -> Vec<Line<'static>> {
    let bg = theme::SURFACE;
    let body = theme::fgb(fg, bg);
    let mut out = vec![Line::default()];
    let w = width.saturating_sub(1).max(8);
    for para in text.split('\n') {
        let bar = vec![Span::styled("┃  ", theme::fgb(mark, bg))];
        let chip = theme::bold(mark).bg(theme::c(bg));
        let spans = crate::attach::chips(para)
            .into_iter()
            .map(|(t, on)| Span::styled(t, if on { chip } else { body }))
            .collect();
        for mut l in wrap(spans, w, bar.clone(), bar) {
            let lw = l.width();
            if lw < width {
                l.spans.push(Span::styled(" ".repeat(width - lw), body));
            }
            out.push(l);
        }
    }
    out
}

fn notice_lines(text: &str, width: usize) -> Vec<Line<'static>> {
    let color = if text.starts_with('✗') {
        theme::ERR
    } else if text.starts_with('⚠') {
        theme::WARN
    } else if text.starts_with('⇄') {
        theme::USER
    } else {
        theme::FAINT
    };
    let mut out = vec![Line::default()];
    let tw = text.width();
    if tw + 8 <= width {
        let side = (width - tw - 2) / 2;
        let left = side.min(6);
        out.push(Line::from(vec![
            Span::styled("─".repeat(left), theme::fg(theme::BORDER)),
            Span::styled(format!(" {text} "), theme::fg(color)),
            Span::styled("─".repeat(left), theme::fg(theme::BORDER)),
        ]));
    } else {
        out.extend(wrap(
            vec![Span::styled(text.to_string(), theme::fg(color))],
            width,
            Vec::new(),
            vec![Span::raw("  ")],
        ));
    }
    out
}

fn blocks_lines(
    out: &mut Vec<Line<'static>>,
    blocks: &[Block],
    width: usize,
    show_tools: bool,
    accent: Rgb,
    live: Option<&Run>,
    t: f32,
) {
    let mut prev_tool = false;
    for (i, b) in blocks.iter().enumerate() {
        match b {
            Block::Text { text } => {
                if i > 0 {
                    out.push(Line::default());
                }
                out.extend(markdown(text, width, 2, accent));
                prev_tool = false;
            }
            Block::Thinking { text } => {
                if i > 0 && !prev_tool {
                    out.push(Line::default());
                }
                out.extend(thinking_lines(text, width, show_tools));
                prev_tool = false;
            }
            Block::Tool {
                id,
                name,
                input,
                output,
                is_error,
            } => {
                if i > 0 && !prev_tool {
                    out.push(Line::default());
                }
                let live_out = live.and_then(|r| r.tool_live.get(id)).map(String::as_str);
                out.extend(tool_lines(
                    name,
                    input,
                    output.as_deref(),
                    *is_error,
                    live_out,
                    width,
                    show_tools,
                    accent,
                    t,
                ));
                prev_tool = true;
            }
        }
    }
}

fn thinking_lines(text: &str, width: usize, show_tools: bool) -> Vec<Line<'static>> {
    let st = theme::fg(theme::FAINT).add_modifier(Modifier::ITALIC);
    let first = vec![Span::raw("  "), Span::styled("∴ ", theme::fg(theme::FAINT))];
    let rest = vec![Span::raw("    ")];
    let mut lines = Vec::new();
    for (i, para) in text
        .trim()
        .split('\n')
        .filter(|p| !p.trim().is_empty())
        .enumerate()
    {
        let f = if i == 0 { first.clone() } else { rest.clone() };
        lines.extend(wrap(
            vec![Span::styled(para.to_string(), st)],
            width,
            f,
            rest.clone(),
        ));
    }
    let cap = if show_tools { usize::MAX } else { 3 };
    if lines.len() > cap {
        let more = lines.len() - cap;
        lines.truncate(cap);
        lines.push(Line::from(vec![
            Span::raw("    "),
            Span::styled(
                format!("… +{more} lines of thinking · Ctrl+T"),
                theme::fg(theme::FAINT),
            ),
        ]));
    }
    lines
}

fn diff_lines(input: &Value, name: &str) -> Vec<(char, String)> {
    let mut out = Vec::new();
    if name == "apply_patch" {
        for c in input
            .get("changes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(path) = c.get("path").and_then(Value::as_str) {
                out.push(('@', path.to_string()));
            }
            for l in c.get("diff").and_then(Value::as_str).unwrap_or("").lines() {
                let k = l.chars().next().unwrap_or(' ');
                out.push((if k == '+' || k == '-' { k } else { ' ' }, l.to_string()));
            }
        }
    } else if name == "Edit" || name == "MultiEdit" {
        let edits: Vec<&Value> = match input.get("edits").and_then(Value::as_array) {
            Some(e) => e.iter().collect(),
            None => vec![input],
        };
        for e in edits {
            for l in e
                .get("old_string")
                .and_then(Value::as_str)
                .unwrap_or("")
                .lines()
            {
                out.push(('-', format!("-{l}")));
            }
            for l in e
                .get("new_string")
                .and_then(Value::as_str)
                .unwrap_or("")
                .lines()
            {
                out.push(('+', format!("+{l}")));
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn tool_lines(
    name: &str,
    input: &Value,
    output: Option<&str>,
    is_error: bool,
    live: Option<&str>,
    width: usize,
    show_tools: bool,
    accent: Rgb,
    t: f32,
) -> Vec<Line<'static>> {
    let running = output.is_none();
    let dot = if running {
        let k = ((t * 4.0).sin() + 1.0) / 2.0;
        theme::lerp(theme::FAINT, accent, 0.35 + 0.65 * k)
    } else if is_error {
        theme::ERR
    } else {
        theme::OK
    };
    let summary = tool_summary(name, input);
    let first = vec![
        Span::raw("  "),
        Span::styled("● ", theme::fg(dot)),
        Span::styled(name.to_string(), theme::bold(theme::FG)),
        Span::raw("  "),
    ];
    let mut out = wrap(
        vec![Span::styled(summary, theme::fg(theme::DIM))],
        width,
        first,
        vec![Span::raw("      ")],
    );
    if show_tools {
        let diff = diff_lines(input, name);
        if !diff.is_empty() {
            for (k, l) in diff.into_iter().take(400) {
                let color = match k {
                    '+' => theme::OK,
                    '-' => theme::ERR,
                    '@' => theme::USER,
                    _ => theme::DIM,
                };
                out.extend(wrap_chars(
                    &l,
                    width,
                    vec![Span::raw("      ")],
                    vec![Span::raw("      ")],
                    theme::fg(color),
                ));
            }
        }
    }
    let body = match (output, live) {
        (Some(o), _) => o.to_string(),
        (None, Some(l)) => l.to_string(),
        (None, None) => String::new(),
    };
    let all: Vec<&str> = body.lines().collect();
    let cap = if show_tools { 200 } else { 3 };
    let (shown, hidden): (Vec<&str>, usize) = if running && !show_tools {
        let start = all.len().saturating_sub(cap);
        (all[start..].to_vec(), 0)
    } else if all.len() > cap {
        (all[..cap].to_vec(), all.len() - cap)
    } else {
        (all.clone(), 0)
    };
    let color = if is_error {
        theme::lerp(theme::ERR, theme::DIM, 0.3)
    } else {
        theme::DIM
    };
    if output.is_some_and(|o| o.trim().is_empty()) {
        out.push(Line::from(vec![
            Span::styled("    └ ", theme::fg(theme::FAINT)),
            Span::styled("(no output)", theme::fg(theme::FAINT)),
        ]));
    }
    for (i, l) in shown.iter().enumerate() {
        let prefix = if i == 0 { "    └ " } else { "      " };
        let avail = width.saturating_sub(6).max(4);
        if show_tools {
            out.extend(wrap_chars(
                l,
                width,
                vec![Span::styled(prefix, theme::fg(theme::FAINT))],
                vec![Span::raw("      ")],
                theme::fg(color),
            ));
        } else {
            out.push(Line::from(vec![
                Span::styled(prefix, theme::fg(theme::FAINT)),
                Span::styled(truncate(&l.replace('\t', "  "), avail), theme::fg(color)),
            ]));
        }
    }
    if hidden > 0 {
        out.push(Line::from(vec![
            Span::raw("      "),
            Span::styled(
                format!("… +{hidden} lines · Ctrl+T"),
                theme::fg(theme::FAINT),
            ),
        ]));
    }
    out
}

pub fn live_lines(
    run: &Run,
    width: usize,
    show_tools: bool,
    t: f32,
    waiting: bool,
) -> Vec<Line<'static>> {
    let accent = theme::accent(run.harness);
    let mut out = vec![
        Line::default(),
        header(run.harness, &run.label, &run.account),
    ];
    let mut start = 0;
    let mut later = Vec::new();
    for (at, text) in &run.steered {
        if *at > run.blocks.len() {
            later.push(text);
            continue;
        }
        blocks_lines(
            &mut out,
            &run.blocks[start..*at],
            width,
            show_tools,
            accent,
            Some(run),
            t,
        );
        start = *at;
        out.extend(user_lines(&crate::attach::display(text), width));
        out.push(tag_line("↳ sent during the turn"));
        out.push(Line::default());
        out.push(header(run.harness, &run.label, &run.account));
    }
    blocks_lines(
        &mut out,
        &run.blocks[start..],
        width,
        show_tools,
        accent,
        Some(run),
        t,
    );
    if let Some(p) = &run.partial {
        let shown: String = p.text.chars().take(p.shown.floor() as usize).collect();
        if !run.blocks.is_empty() {
            out.push(Line::default());
        }
        match p.kind {
            PartialKind::Text => {
                let mut lines = markdown(&shown, width, 2, accent);
                let glow = ((t * 5.0).sin() + 1.0) / 2.0;
                let caret = Span::styled("▍", theme::fg(theme::lerp(theme::FAINT, accent, glow)));
                match lines.last_mut() {
                    Some(l) => l.spans.push(caret),
                    None => lines.push(Line::from(vec![Span::raw("  "), caret])),
                }
                out.extend(lines);
            }
            PartialKind::Thinking => out.extend(thinking_lines(&shown, width, show_tools)),
        }
    }
    for text in later {
        out.extend(user_lines(&crate::attach::display(text), width));
        out.push(tag_line("↳ sent during the turn"));
    }
    out.push(Line::default());
    let elapsed = clock(run.started.elapsed().as_secs());
    let label = if run.interrupted.is_some() {
        "stopping".to_string()
    } else if waiting {
        "waiting for approval".to_string()
    } else if let Some(tool) = run.running_tool() {
        format!("working · {tool}")
    } else {
        match run.partial.as_ref().map(|p| p.kind) {
            Some(PartialKind::Text) => "writing".to_string(),
            _ => "thinking".to_string(),
        }
    };
    let mut status = vec![
        Span::raw("  "),
        Span::styled(spinner(t).to_string(), theme::fg(accent)),
        Span::raw(" "),
    ];
    let glow = theme::lerp(accent, theme::FG, 0.45);
    status.extend(shimmer(&format!("{label}…"), t, theme::DIM, glow));
    status.push(Span::styled(
        format!("  {elapsed}"),
        theme::fg(theme::FAINT),
    ));
    let tail = if run.queue.is_empty() {
        Vec::new()
    } else {
        vec![Span::styled(
            format!(" · {} queued", run.queue.len()),
            theme::fg(theme::FAINT),
        )]
    };
    let (requests, spend) = run.tally.view(run.harness, &run.model);
    out.push(fit_segments(
        status,
        meter_segments(requests, &spend, run.context, None),
        tail,
        width,
    ));
    for text in &run.queue {
        out.extend(queued_lines(text, width));
    }
    out
}

pub fn age(ts: i64) -> String {
    let d = (crate::model::now() - ts).max(0);
    match d {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", d / 60),
        3600..=86399 => format!("{}h", d / 3600),
        _ => format!("{}d", d / 86400),
    }
}

pub fn bar(pct: f32, width: usize) -> Vec<Span<'static>> {
    let pct = pct.clamp(0.0, 100.0);
    let color = theme::usage_color(pct);
    let cells = pct / 100.0 * width as f32;
    let full = cells.floor() as usize;
    let half = cells - full as f32 >= 0.5 && full < width;
    let mut out = vec![Span::styled("━".repeat(full), theme::fg(color))];
    let mut used = full;
    if half {
        out.push(Span::styled("╸", theme::fg(color)));
        used += 1;
    }
    out.push(Span::styled(
        "━".repeat(width.saturating_sub(used)),
        theme::fg(theme::BORDER),
    ));
    out
}

pub fn pad_spans(mut spans: Vec<Span<'static>>, width: usize, style: Style) -> Vec<Span<'static>> {
    let w = text::width_of(&spans);
    if w < width {
        spans.push(Span::styled(" ".repeat(width - w), style));
    }
    spans
}
