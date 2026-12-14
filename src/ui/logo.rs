use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::theme::{self, Rgb};

const ROWS: usize = 8;
const QUIET: Rgb = (112, 112, 116);

fn glyph(c: char) -> [&'static str; ROWS] {
    match c {
        't' => ["   ", "#  ", "###", "#  ", "#oo", "#oo", "###", "   "],
        'h' => [
            "#   ", "#   ", "####", "#  #", "#oo#", "#oo#", "#oo#", "    ",
        ],
        'i' => ["#", " ", "#", "#", "#", "#", "#", " "],
        'n' => [
            "    ", "    ", "####", "#  #", "#oo#", "#oo#", "#oo#", "    ",
        ],
        'k' => [
            "#   ", "#   ", "#  #", "# # ", "##  ", "# # ", "#  #", "    ",
        ],
        'g' => [
            "    ", "    ", "####", "#  #", "#oo#", "####", "ooo#", "####",
        ],
        'c' => [
            "    ", "    ", "####", "#   ", "#ooo", "#ooo", "####", "    ",
        ],
        'o' => [
            "    ", "    ", "####", "#  #", "#oo#", "#oo#", "####", "    ",
        ],
        'd' => [
            "   #", "   #", "####", "#  #", "#oo#", "#oo#", "####", "    ",
        ],
        'e' => [
            "    ", "    ", "####", "#  #", "####", "#ooo", "####", "    ",
        ],
        _ => [""; ROWS],
    }
}

fn pixels(word: &str) -> Vec<Vec<char>> {
    (0..ROWS)
        .map(|r| {
            word.chars()
                .map(|c| glyph(c)[r])
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .collect()
        })
        .collect()
}

fn paint(parts: &[(&str, Rgb)], t: f32) -> Vec<Line<'static>> {
    let mut rows: Vec<Vec<(char, Rgb)>> = vec![Vec::new(); ROWS];
    for (i, (word, color)) in parts.iter().enumerate() {
        for (row, px) in rows.iter_mut().zip(pixels(word)) {
            if i > 0 {
                row.push((' ', *color));
            }
            row.extend(px.into_iter().map(|p| (p, *color)));
        }
    }
    let width = rows[0].len() as f32;
    let glint = (t * 22.0) % (width * 2.6 + 40.0) - 10.0;
    let tone = |(p, color): (char, Rgb), x: usize| {
        let near = (1.0 - (x as f32 - glint).abs() / 8.0).max(0.0);
        let lit = theme::lerp(color, (255, 255, 255), near * near * 0.6);
        match p {
            '#' => Some(lit),
            'o' => Some(theme::lerp(theme::BG, lit, 0.26)),
            _ => None,
        }
    };
    rows.chunks(2)
        .map(|pair| {
            let cells = pair[0].iter().zip(&pair[1]).enumerate();
            Line::from(
                cells
                    .map(
                        |(x, (top, bottom))| match (tone(*top, x), tone(*bottom, x)) {
                            (None, None) => Span::raw(" "),
                            (Some(a), None) => Span::styled("▀", theme::fg(a)),
                            (None, Some(b)) => Span::styled("▄", theme::fg(b)),
                            (Some(a), Some(b)) if a == b => Span::styled("█", theme::fg(a)),
                            (Some(a), Some(b)) => Span::styled("▀", theme::fgb(a, b)),
                        },
                    )
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

pub fn lines(width: usize, height: usize, t: f32) -> Vec<Line<'static>> {
    let (quiet, loud) = (("thinking", QUIET), ("code", theme::FG));
    if width >= 56 && height >= 6 {
        return paint(&[quiet, loud], t);
    }
    if width >= 36 && height >= 12 {
        let mut out = paint(&[quiet], t);
        out.extend(paint(&[loud], t));
        return out;
    }
    let plain = |(word, color): (&'static str, Rgb)| {
        Span::styled(word, Style::default().fg(theme::c(color)))
    };
    vec![Line::from(vec![plain(quiet), plain(loud)])]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_fits_and_keeps_its_rows_aligned() {
        for c in "thinkingcode".chars() {
            let g = glyph(c);
            assert!(!g[0].is_empty() && g.iter().all(|r| r.len() == g[0].len()));
        }
        for (w, h, rows) in [
            (120, 30, 4),
            (56, 8, 4),
            (40, 20, 8),
            (40, 8, 1),
            (20, 30, 1),
        ] {
            let out = lines(w, h, 1.0);
            assert_eq!(out.len(), rows, "{w}x{h}");
            assert!(out.iter().all(|l| l.width() <= w));
        }
        for l in lines(80, 20, 0.0) {
            println!("{l}");
        }
    }
}
