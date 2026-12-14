use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::theme::{self, Rgb};

pub fn width_of(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.width()).sum()
}

fn tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut ws: Option<bool> = None;
    for (i, ch) in s.char_indices() {
        let w = ch.is_whitespace();
        match ws {
            Some(prev) if prev != w => {
                out.push(&s[start..i]);
                start = i;
            }
            _ => {}
        }
        ws = Some(w);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Join {
    Line,
    Space,
    Glue,
}

fn mark(m: Modifier) -> Span<'static> {
    Span::styled("", Style::default().add_modifier(Modifier::HIDDEN | m))
}

const SPACE: Modifier = Modifier::HIDDEN;
const GLUE: Modifier = Modifier::CROSSED_OUT;
const START: Modifier = Modifier::SLOW_BLINK;

fn broken(mut spans: Vec<Span<'static>>, join: Join) -> Line<'static> {
    match join {
        Join::Line => {}
        Join::Space => spans.push(mark(SPACE)),
        Join::Glue => spans.push(mark(GLUE)),
    }
    Line::from(spans)
}

fn continuation(rest: &[Span<'static>]) -> Vec<Span<'static>> {
    let mut spans = rest.to_vec();
    spans.push(mark(START));
    spans
}

pub struct LineText {
    pub text: String,
    pub join: Join,
    pub gutter: usize,
    pub label: bool,
}

pub fn line_text(line: &Line) -> LineText {
    let mut text = String::new();
    let mut join = Join::Line;
    let mut start = None;
    for s in &line.spans {
        if s.content.is_empty() {
            if s.style == mark(START).style {
                start = Some(text.width());
            } else if s.style == mark(SPACE).style {
                join = Join::Space;
                break;
            } else if s.style == mark(GLUE).style {
                join = Join::Glue;
                break;
            }
        }
        text.push_str(&s.content);
    }
    let framed = line
        .spans
        .first()
        .is_some_and(|s| s.style.bg == Some(theme::c(theme::SURFACE)) && s.content.width() == 3);
    let gutter = start.unwrap_or_else(|| {
        if framed {
            return 3;
        }
        let pad = text.chars().take_while(|c| *c == ' ').count();
        let rest = &text[pad..];
        if ["▏ ", "▎ ", "└ "].iter().any(|g| rest.starts_with(g)) {
            pad + 2
        } else {
            pad.min(2)
        }
    });
    let label = line
        .spans
        .iter()
        .any(|s| s.style.bg == Some(theme::c(theme::RAISED)));
    LineText {
        text,
        join,
        gutter,
        label,
    }
}

pub fn slice_cells(text: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut x = 0;
    for ch in text.chars() {
        if x >= from && x < to {
            out.push(ch);
        }
        x += ch.width().unwrap_or(0);
    }
    out
}

pub fn word_at(text: &str, cell: usize) -> Option<(usize, usize)> {
    let mut x = 0;
    let cells: Vec<(usize, usize, bool)> = text
        .chars()
        .map(|ch| {
            let w = ch.width().unwrap_or(0);
            let at = x;
            x += w;
            let word = ch.is_alphanumeric() || "_-./~:@#%+=&?".contains(ch);
            (at, at + w, word)
        })
        .collect();
    let hit = cells
        .iter()
        .position(|(a, b, _)| (*a..*b).contains(&cell))?;
    if !cells[hit].2 {
        return None;
    }
    let first = cells[..hit].iter().rposition(|c| !c.2).map_or(0, |i| i + 1);
    let last = cells[hit..]
        .iter()
        .position(|c| !c.2)
        .map_or(cells.len(), |i| hit + i);
    Some((cells[first].0, cells[last - 1].1))
}

pub fn wrap(
    spans: Vec<Span<'static>>,
    width: usize,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let width = width.max(6);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cur = first.clone();
    let mut cur_w = width_of(&first);
    let mut has = false;
    let mut pending: Option<(String, Style)> = None;
    let rest_w = width_of(&rest);
    for span in spans {
        let style = span.style;
        for tok in tokens(&span.content) {
            if tok.chars().all(char::is_whitespace) {
                if has {
                    pending = Some((tok.replace('\t', "    "), style));
                }
                continue;
            }
            let w = tok.width();
            let space_w = pending.as_ref().map_or(0, |p| p.0.width());
            if has && cur_w + space_w + w > width {
                let join = if pending.is_some() {
                    Join::Space
                } else {
                    Join::Glue
                };
                lines.push(broken(
                    std::mem::replace(&mut cur, continuation(&rest)),
                    join,
                ));
                cur_w = rest_w;
                has = false;
                pending = None;
            } else if let Some((p, st)) = pending.take() {
                cur.push(Span::styled(p, st));
                cur_w += space_w;
            }
            if cur_w + w <= width {
                cur.push(Span::styled(tok.to_string(), style));
                cur_w += w;
                has = true;
                continue;
            }
            let mut buf = String::new();
            for ch in tok.chars() {
                let cw = ch.width().unwrap_or(0);
                if cur_w + cw > width && (has || !buf.is_empty()) {
                    if !buf.is_empty() {
                        cur.push(Span::styled(std::mem::take(&mut buf), style));
                    }
                    lines.push(broken(
                        std::mem::replace(&mut cur, continuation(&rest)),
                        Join::Glue,
                    ));
                    cur_w = rest_w;
                    has = false;
                }
                buf.push(ch);
                cur_w += cw;
            }
            if !buf.is_empty() {
                cur.push(Span::styled(buf, style));
                has = true;
            }
        }
    }
    if has || lines.is_empty() {
        lines.push(Line::from(cur));
    }
    lines
}

pub fn wrap_chars(
    text: &str,
    width: usize,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
    style: Style,
) -> Vec<Line<'static>> {
    let width = width.max(6);
    let mut lines = Vec::new();
    let mut cur = first.clone();
    let mut cur_w = width_of(&first);
    let rest_w = width_of(&rest);
    let mut buf = String::new();
    for ch in text.replace('\t', "    ").chars() {
        let cw = ch.width().unwrap_or(0);
        if cur_w + cw > width {
            cur.push(Span::styled(std::mem::take(&mut buf), style));
            lines.push(broken(
                std::mem::replace(&mut cur, continuation(&rest)),
                Join::Glue,
            ));
            cur_w = rest_w;
        }
        buf.push(ch);
        cur_w += cw;
    }
    cur.push(Span::styled(buf, style));
    lines.push(Line::from(cur));
    lines
}

pub fn inline(s: &str, base: Style, accent: Rgb) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut bold = false;
    let mut italic = false;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let style_of = |b: bool, it: bool| {
        let mut st = base;
        if b {
            st = st.add_modifier(Modifier::BOLD).fg(theme::c(theme::FG));
        }
        if it {
            st = st.add_modifier(Modifier::ITALIC);
        }
        st
    };
    let flush = |buf: &mut String, out: &mut Vec<Span<'static>>, b: bool, it: bool| {
        if !buf.is_empty() {
            out.push(Span::styled(std::mem::take(buf), style_of(b, it)));
        }
    };
    while i < chars.len() {
        let ch = chars[i];
        if ch == '`'
            && let Some(end) = chars[i + 1..].iter().position(|c| *c == '`')
        {
            flush(&mut buf, &mut out, bold, italic);
            let code: String = chars[i + 1..i + 1 + end].iter().collect();
            out.push(Span::styled(
                code,
                Style::default()
                    .fg(theme::c(theme::CODE))
                    .bg(theme::c(theme::SURFACE)),
            ));
            i += end + 2;
            continue;
        }
        if ch == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            flush(&mut buf, &mut out, bold, italic);
            bold = !bold;
            i += 2;
            continue;
        }
        if ch == '*' {
            let prev_ok = i == 0 || !chars[i - 1].is_alphanumeric();
            let next_ok = i + 1 < chars.len() && !chars[i + 1].is_whitespace();
            if (italic && !prev_ok)
                || (italic && i > 0 && !chars[i - 1].is_whitespace())
                || (!italic && prev_ok && next_ok)
            {
                flush(&mut buf, &mut out, bold, italic);
                italic = !italic;
                i += 1;
                continue;
            }
        }
        if ch == '['
            && let Some(close) = chars[i + 1..].iter().position(|c| *c == ']')
        {
            let after = i + 1 + close + 1;
            if after < chars.len()
                && chars[after] == '('
                && let Some(pclose) = chars[after + 1..].iter().position(|c| *c == ')')
            {
                flush(&mut buf, &mut out, bold, italic);
                let label: String = chars[i + 1..i + 1 + close].iter().collect();
                let url: String = chars[after + 1..after + 1 + pclose].iter().collect();
                out.push(Span::styled(
                    label,
                    style_of(bold, italic)
                        .fg(theme::c(accent))
                        .add_modifier(Modifier::UNDERLINED),
                ));
                out.push(Span::styled(
                    format!(" ({url})"),
                    Style::default().fg(theme::c(theme::FAINT)),
                ));
                i = after + 1 + pclose + 1;
                continue;
            }
        }
        buf.push(ch);
        i += 1;
    }
    flush(&mut buf, &mut out, bold, italic);
    out
}

fn indent(n: usize) -> Vec<Span<'static>> {
    if n == 0 {
        Vec::new()
    } else {
        vec![Span::raw(" ".repeat(n))]
    }
}

pub fn markdown(text: &str, width: usize, pad: usize, accent: Rgb) -> Vec<Line<'static>> {
    let base = theme::fg(theme::TEXT);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_code = false;
    let code_style = theme::fgb(theme::TEXT, theme::SURFACE);
    let gutter = |s: &'static str| Span::styled(s, theme::fgb(theme::FAINT, theme::SURFACE));
    for raw in text.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") {
            if !in_code {
                let lang = trimmed.trim_start_matches('`').trim();
                let label = if lang.is_empty() {
                    "code".to_string()
                } else {
                    lang.to_string()
                };
                let mut first = indent(pad);
                first.push(Span::styled(
                    format!(" {label} "),
                    theme::fgb(theme::DIM, theme::RAISED),
                ));
                out.push(Line::from(first));
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            let mut first = indent(pad);
            first.push(gutter("▏ "));
            let mut rest = indent(pad);
            rest.push(gutter("▏ "));
            let mut lines = wrap_chars(raw, width, first, rest, code_style);
            for l in &mut lines {
                let w = l.width();
                if w < width {
                    l.spans
                        .push(Span::styled(" ".repeat(width - w), code_style));
                }
            }
            out.extend(lines);
            continue;
        }
        if trimmed.is_empty() {
            out.push(Line::default());
            continue;
        }
        if trimmed.starts_with('#') {
            let level = trimmed.chars().take_while(|c| *c == '#').count();
            let title = trimmed[level..].trim();
            let st = if level <= 2 {
                theme::bold(accent)
            } else {
                theme::bold(theme::FG)
            };
            out.extend(wrap(
                inline(title, st, accent),
                width,
                indent(pad),
                indent(pad),
            ));
            continue;
        }
        if trimmed.chars().all(|c| c == '-' || c == '*' || c == '_') && trimmed.len() >= 3 {
            let mut l = indent(pad);
            l.push(Span::styled(
                "─".repeat(width.saturating_sub(pad)),
                theme::fg(theme::BORDER),
            ));
            out.push(Line::from(l));
            continue;
        }
        let lead = raw.len() - trimmed.len();
        let depth = pad + (lead / 2) * 2;
        if let Some(rest) = trimmed.strip_prefix("> ") {
            let mut first = indent(pad);
            first.push(Span::styled("▎ ", theme::fg(theme::FAINT)));
            let st = theme::fg(theme::DIM).add_modifier(Modifier::ITALIC);
            out.extend(wrap(inline(rest, st, accent), width, first.clone(), first));
            continue;
        }
        let bullet = ["- ", "* ", "+ "]
            .iter()
            .find_map(|b| trimmed.strip_prefix(b));
        if let Some(rest) = bullet {
            let (mark, body) = if let Some(b) = rest.strip_prefix("[ ] ") {
                ("☐ ", b)
            } else if let Some(b) = rest
                .strip_prefix("[x] ")
                .or_else(|| rest.strip_prefix("[X] "))
            {
                ("☑ ", b)
            } else {
                ("• ", rest)
            };
            let mut first = indent(depth);
            first.push(Span::styled(mark, theme::fg(accent)));
            out.extend(wrap(
                inline(body, base, accent),
                width,
                first,
                indent(depth + 2),
            ));
            continue;
        }
        let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && trimmed[digits..].starts_with(". ") {
            let num = &trimmed[..digits + 2];
            let mut first = indent(depth);
            first.push(Span::styled(num.to_string(), theme::fg(accent)));
            out.extend(wrap(
                inline(&trimmed[digits + 2..], base, accent),
                width,
                first,
                indent(depth + digits + 2),
            ));
            continue;
        }
        if trimmed.starts_with('|') {
            let mut first = indent(pad);
            let st = if trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
                theme::fg(theme::FAINT)
            } else {
                base
            };
            first.push(Span::styled(String::new(), st));
            out.extend(wrap_chars(trimmed, width, first, indent(pad), st));
            continue;
        }
        out.extend(wrap(
            inline(trimmed, base, accent),
            width,
            indent(depth),
            indent(depth),
        ));
    }
    while out.last().is_some_and(|l| l.width() == 0) {
        out.pop();
    }
    out
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

pub fn pad_to(s: &str, w: usize) -> String {
    let cur = s.width();
    if cur >= w {
        truncate(s, w)
    } else {
        format!("{s}{}", " ".repeat(w - cur))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_respects_width_and_prefixes() {
        let spans = vec![Span::raw("the quick brown fox jumps over the lazy dog")];
        let lines = wrap(spans, 12, vec![Span::raw("> ")], vec![Span::raw("  ")]);
        assert!(lines.iter().all(|l| l.width() <= 12));
        assert!(lines[0].to_string().starts_with("> the"));
        assert!(lines[1].to_string().starts_with("  "));
        let long = wrap(vec![Span::raw("x".repeat(30))], 10, Vec::new(), Vec::new());
        assert_eq!(long.len(), 3);
    }

    #[test]
    fn wrapped_lines_remember_how_to_rejoin() {
        let words = "the quick brown fox jumps over";
        let lines = wrap(
            vec![Span::raw(words)],
            12,
            vec![Span::raw("  ")],
            vec![Span::raw("    ")],
        );
        assert!(lines.len() > 2);
        let mut out = String::new();
        for l in &lines {
            let t = line_text(l);
            out.push_str(&slice_cells(&t.text, t.gutter, usize::MAX));
            match t.join {
                Join::Space => out.push(' '),
                Join::Glue | Join::Line => {}
            }
        }
        assert_eq!(out, words);
        assert_eq!(word_at("run src/main.rs now", 7), Some((4, 15)));
        assert_eq!(word_at("run src/main.rs now", 3), None);
        assert_eq!(word_at("şu çığlık", 4), Some((3, 9)));
    }

    #[test]
    fn markdown_handles_code_and_lists() {
        let md =
            "# Title\n\n- one **bold**\n1. first\n```rust\nfn main() {}\n```\nplain `code` text";
        let lines = markdown(md, 40, 2, theme::CLAUDE);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert!(text.iter().any(|l| l.contains("• one bold")));
        assert!(text.iter().any(|l| l.contains("1. first")));
        assert!(text.iter().any(|l| l.contains("fn main() {}")));
        assert!(text.iter().any(|l| l.contains("plain code text")));
    }
}
