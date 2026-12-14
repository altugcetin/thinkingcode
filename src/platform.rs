use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::style::Color;

static EXE: OnceLock<PathBuf> = OnceLock::new();
static TRUECOLOR: OnceLock<bool> = OnceLock::new();

pub fn exe() -> &'static Path {
    EXE.get_or_init(|| std::env::current_exe().unwrap_or_else(|_| PathBuf::from("thinkingcode")))
}

pub fn program(name: &str) -> String {
    if !cfg!(windows) {
        return name.to_string();
    }
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    find_program(name, &dirs).unwrap_or_else(|| name.to_string())
}

pub fn installed(bin: &str) -> bool {
    if bin.chars().any(has_separator) {
        return Path::new(bin).is_file();
    }
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if cfg!(windows) {
        find_program(bin, &dirs).is_some()
    } else {
        dirs.iter().any(|d| d.join(bin).is_file())
    }
}

fn find_program(name: &str, dirs: &[PathBuf]) -> Option<String> {
    ["exe", "cmd", "bat"].iter().find_map(|ext| {
        dirs.iter()
            .map(|d| d.join(format!("{name}.{ext}")))
            .find(|p| p.is_file())
            .map(|p| p.display().to_string())
    })
}

fn plain(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then_some(rest)
}

pub fn real_path(path: &Path) -> io::Result<PathBuf> {
    let full = fs::canonicalize(path)?;
    Ok(match full.to_str().and_then(plain) {
        Some(p) => PathBuf::from(p),
        None => full,
    })
}

pub fn link_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }
}

pub fn adopt_legacy(base: &Path) {
    let old = base.join("astrocode");
    let new = base.join("thinkingcode");
    if new.exists() || old.is_symlink() || !old.is_dir() {
        return;
    }
    if fs::rename(&old, &new).is_ok() {
        link_dir(&new, &old);
    }
}

pub fn has_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

fn detect_truecolor(var: impl Fn(&str) -> Option<String>) -> bool {
    let is = |k: &str, want: &[&str]| {
        var(k).is_some_and(|v| {
            let v = v.to_lowercase();
            want.iter().any(|w| v.contains(w))
        })
    };
    if is("THINKINGCODE_COLOR", &["256"]) {
        return false;
    }
    is("THINKINGCODE_COLOR", &["true", "24"])
        || is("COLORTERM", &["truecolor", "24bit"])
        || !(is("TERM_PROGRAM", &["apple_terminal"]) || is("TERM", &["linux", "screen"]))
}

pub fn truecolor() -> bool {
    *TRUECOLOR.get_or_init(|| detect_truecolor(|k| std::env::var(k).ok()))
}

fn indexed(r: u8, g: u8, b: u8) -> u8 {
    let level = |v: u8| -> (u8, i32) {
        let steps = [0i32, 95, 135, 175, 215, 255];
        let (i, s) = steps
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| (**s - v as i32).abs())
            .unwrap_or((0, &0));
        (i as u8, *s)
    };
    let (ri, rs) = level(r);
    let (gi, gs) = level(g);
    let (bi, bs) = level(b);
    let dist = |x: i32, y: i32, z: i32| {
        (x - r as i32).pow(2) + (y - g as i32).pow(2) + (z - b as i32).pow(2)
    };
    let mean = (r as i32 + g as i32 + b as i32) / 3;
    let step = ((mean - 8 + 5) / 10).clamp(0, 23);
    let gray = 8 + step * 10;
    if dist(gray, gray, gray) < dist(rs, gs, bs) {
        232 + step as u8
    } else {
        16 + 36 * ri + 6 * gi + bi
    }
}

pub fn reduce_colors(buf: &mut Buffer) {
    let map = |c: Color| match c {
        Color::Rgb(r, g, b) => Color::Indexed(indexed(r, g, b)),
        other => other,
    };
    for cell in &mut buf.content {
        cell.fg = map(cell.fg);
        cell.bg = map(cell.bg);
    }
}

fn typed(ev: &Event) -> Option<Option<char>> {
    let Event::Key(k) = ev else { return None };
    if k.kind == KeyEventKind::Release {
        return Some(None);
    }
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
    match k.code {
        KeyCode::Char(c) if plain || k.modifiers.contains(altgr) => Some(Some(c)),
        KeyCode::Enter if k.modifiers.is_empty() => Some(Some('\n')),
        KeyCode::Tab if k.modifiers.is_empty() => Some(Some('\t')),
        _ => None,
    }
}

fn settle(run: &mut Vec<Event>, out: &mut Vec<Event>) {
    let text: String = run.iter().filter_map(|e| typed(e).flatten()).collect();
    let n = text.chars().count();
    let inner_break = text.trim_end_matches('\n').contains('\n');
    if n >= 16 || (n >= 3 && inner_break) {
        run.clear();
        out.push(Event::Paste(text));
    } else {
        out.append(run);
    }
}

pub fn join_pasted_keys(events: Vec<Event>) -> Vec<Event> {
    let mut out = Vec::new();
    let mut run = Vec::new();
    for ev in events {
        if typed(&ev).is_some() {
            run.push(ev);
        } else {
            settle(&mut run, &mut out);
            out.push(ev);
        }
    }
    settle(&mut run, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEvent;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn keys(s: &str) -> Vec<Event> {
        s.chars()
            .flat_map(|c| {
                let code = if c == '\n' {
                    KeyCode::Enter
                } else {
                    KeyCode::Char(c)
                };
                let mut up = KeyEvent::new(code, KeyModifiers::NONE);
                up.kind = KeyEventKind::Release;
                [key(code), Event::Key(up)]
            })
            .collect()
    }

    #[test]
    fn pasted_key_bursts_become_one_paste() {
        let text = "line one\nline two\n";
        assert_eq!(
            join_pasted_keys(keys(text)),
            vec![Event::Paste(text.into())]
        );
        assert_eq!(join_pasted_keys(keys("hi\n")), keys("hi\n"));
        assert_eq!(join_pasted_keys(keys("a")), keys("a"));
        let path = r"C:\Users\me\shot.png";
        let mut mixed = keys(path);
        mixed.push(key(KeyCode::Esc));
        assert_eq!(
            join_pasted_keys(mixed),
            vec![Event::Paste(path.into()), key(KeyCode::Esc)]
        );
    }

    #[test]
    fn colors_fall_back_only_where_needed() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(detect_truecolor(env(&[("TERM", "xterm-kitty")])));
        assert!(detect_truecolor(env(&[])));
        assert!(!detect_truecolor(env(&[(
            "TERM_PROGRAM",
            "Apple_Terminal"
        )])));
        assert!(detect_truecolor(env(&[
            ("TERM_PROGRAM", "Apple_Terminal"),
            ("COLORTERM", "truecolor"),
        ])));
        assert!(!detect_truecolor(env(&[
            ("THINKINGCODE_COLOR", "256"),
            ("COLORTERM", "truecolor"),
        ])));
        assert_eq!(indexed(0, 0, 0), 16);
        assert_eq!(indexed(255, 255, 255), 231);
        assert_eq!(indexed(217, 119, 87), 173);
        assert!((232..=255).contains(&indexed(44, 44, 47)));
    }

    #[test]
    fn verbatim_windows_paths_are_simplified() {
        assert_eq!(plain(r"\\?\C:\Users\me"), Some(r"C:\Users\me"));
        assert_eq!(plain(r"\\?\UNC\server\share"), None);
        assert_eq!(plain("/home/me"), None);
    }

    #[test]
    fn windows_programs_prefer_native_binaries() {
        let dir = std::env::temp_dir().join(format!("thinkingcode-bin-{}", crate::model::new_id()));
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("codex.cmd"), "").unwrap();
        let dirs = [a.clone(), b.clone()];
        assert!(find_program("codex", &dirs).unwrap().ends_with("codex.cmd"));
        fs::write(b.join("codex.exe"), "").unwrap();
        assert!(find_program("codex", &dirs).unwrap().ends_with("codex.exe"));
        assert!(find_program("claude", &dirs).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn old_data_moves_once_and_stays_reachable() {
        let base =
            std::env::temp_dir().join(format!("thinkingcode-move-{}", crate::model::new_id()));
        fs::create_dir_all(base.join("astrocode/vault")).unwrap();
        fs::write(base.join("astrocode/vault/x.txt"), "kept").unwrap();
        adopt_legacy(&base);
        let read = |p: &str| fs::read_to_string(base.join(p)).ok();
        assert_eq!(read("thinkingcode/vault/x.txt").as_deref(), Some("kept"));
        if cfg!(unix) {
            assert_eq!(read("astrocode/vault/x.txt").as_deref(), Some("kept"));
        }
        fs::write(base.join("thinkingcode/new"), "1").unwrap();
        adopt_legacy(&base);
        assert_eq!(read("thinkingcode/new").as_deref(), Some("1"));
        let _ = fs::remove_dir_all(base);
    }
}
