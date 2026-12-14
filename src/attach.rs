use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::{DynamicImage, ImageFormat};
use serde_json::{Value, json};

use crate::vault;

const VIEW_SIDE: u32 = 2000;
const VIEW_BYTES: u64 = 3_500_000;
const FRAMES: usize = 8;
const EXTRACT_LIMIT: Duration = Duration::from_secs(60);
const INLINE_IMAGES: usize = 10;
const INLINE_BYTES: u64 = 12_000_000;
const RECALL: &str = " · recall id=";
const FROM: &str = " · from ";

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Image {
        id: String,
        from: Option<PathBuf>,
    },
    Video {
        path: PathBuf,
        secs: f64,
        frames: Vec<(f64, String)>,
    },
    File(PathBuf),
}

#[derive(Debug)]
pub enum Loaded {
    Items(Vec<Item>),
    Text(String),
    Failed(String),
}

pub enum Source {
    Clipboard,
    Paths(Vec<PathBuf>),
}

fn ext_of(p: &Path) -> String {
    p.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn is_image(p: &Path) -> bool {
    matches!(
        ext_of(p).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
    )
}

pub fn is_video(p: &Path) -> bool {
    matches!(
        ext_of(p).as_str(),
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" | "ogv" | "mpg" | "mpeg" | "wmv" | "flv"
    )
}

pub fn is_media(p: &Path) -> bool {
    p.is_file() && (is_image(p) || is_video(p))
}

pub fn file_uri(s: &str) -> Option<PathBuf> {
    let rest = s.strip_prefix("file://")?;
    let mut rest = &rest[rest.find('/')?..];
    if cfg!(windows) && rest.as_bytes().get(2) == Some(&b':') {
        rest = &rest[1..];
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| rest.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

fn shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut open = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => cur.push(c),
            (_, '\\') if !cfg!(windows) => {
                cur.extend(chars.next());
                open = true;
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                open = true;
            }
            (None, c) if c.is_whitespace() => {
                if open {
                    out.push(std::mem::take(&mut cur));
                    open = false;
                }
            }
            (None, c) => {
                cur.push(c);
                open = true;
            }
        }
    }
    if open {
        out.push(cur);
    }
    out
}

fn existing(s: &str) -> Option<PathBuf> {
    let p = if s.starts_with("file://") {
        file_uri(s)?
    } else if let Some(rest) = s.strip_prefix("~/") {
        dirs::home_dir()?.join(rest)
    } else {
        PathBuf::from(s)
    };
    (p.is_absolute() && p.exists()).then_some(p)
}

pub fn dropped(s: &str) -> Option<Vec<PathBuf>> {
    let s = s.trim();
    let drive = cfg!(windows) && (s.as_bytes().get(1) == Some(&b':') || s.starts_with(r"\\"));
    let rooted = drive || s.starts_with(['/', '~', 'f', '\'', '"']);
    if s.is_empty() || s.len() > 64 * 1024 || !rooted {
        return None;
    }
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let by_line: Option<Vec<PathBuf>> = lines.iter().map(|l| existing(l)).collect();
    by_line.or_else(|| {
        let words = shell_words(s);
        (!words.is_empty())
            .then(|| words.iter().map(|w| existing(w)).collect())
            .flatten()
    })
}

fn media_of(bytes: &[u8]) -> Option<(&'static str, ImageFormat)> {
    let f = image::guess_format(bytes).ok()?;
    let media = match f {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::WebP => "image/webp",
        _ => "",
    };
    Some((media, f))
}

pub fn store_image(bytes: &[u8]) -> Option<String> {
    let (media, format) = media_of(bytes)?;
    let id = if media.is_empty() {
        let img = image::load_from_memory_with_format(bytes, format).ok()?;
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, ImageFormat::Png).ok()?;
        vault::put_image("image/png", &STANDARD.encode(png.into_inner()))
    } else {
        image::load_from_memory_with_format(bytes, format).ok()?;
        vault::put_image(media, &STANDARD.encode(bytes))
    };
    view(&id)?;
    Some(id)
}

fn encode_view(img: &DynamicImage, original_png: bool) -> Option<(&'static str, Vec<u8>)> {
    if original_png {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).ok()?;
        let bytes = out.into_inner();
        if bytes.len() as u64 <= VIEW_BYTES {
            return Some(("png", bytes));
        }
    }
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(img.to_rgb8())
        .write_to(&mut out, ImageFormat::Jpeg)
        .ok()?;
    Some(("jpg", out.into_inner()))
}

pub fn view(id: &str) -> Option<PathBuf> {
    let original = vault::image_path(id)?;
    let root = vault::root();
    if let Some(p) = ["png", "jpg"]
        .iter()
        .map(|e| root.join(format!("{id}.view.{e}")))
        .find(|p| p.exists())
    {
        return Some(p);
    }
    let size = fs::metadata(&original).ok()?.len();
    let (w, h) = image::image_dimensions(&original).ok()?;
    if w.max(h) <= VIEW_SIDE && size <= VIEW_BYTES {
        return Some(original);
    }
    let bytes = fs::read(&original).ok()?;
    let (_, format) = media_of(&bytes)?;
    let img = image::load_from_memory_with_format(&bytes, format).ok()?;
    let img = if w.max(h) > VIEW_SIDE {
        img.resize(VIEW_SIDE, VIEW_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let (ext, bytes) = encode_view(&img, format == ImageFormat::Png)?;
    let path = root.join(format!("{id}.view.{ext}"));
    crate::store::write_atomic(&path, &bytes).ok()?;
    Some(path)
}

fn view_data(id: &str) -> Option<(&'static str, String)> {
    let bytes = fs::read(view(id)?).ok()?;
    let (media, _) = media_of(&bytes)?;
    (!media.is_empty()).then(|| (media, STANDARD.encode(bytes)))
}

fn quiet(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_for(program: &str, args: &[&str], limit: Duration) {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let start = Instant::now();
    while let Ok(None) = child.try_wait() {
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

pub fn clock(s: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in s.trim().split(':') {
        total = total * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(total)
}

fn duration(path: &str) -> Option<f64> {
    if let Some(out) = quiet("gst-discoverer-1.0", &[path])
        && let Some(d) = out
            .lines()
            .find_map(|l| l.trim().strip_prefix("Duration:"))
            .and_then(clock)
        && d > 0.0
    {
        return Some(d);
    }
    quiet(
        "ffprobe",
        &[
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
            path,
        ],
    )
    .and_then(|o| o.trim().parse::<f64>().ok())
    .filter(|d| *d > 0.0)
}

fn extract(path: &str, dir: &Path, secs: f64, count: usize) -> Vec<PathBuf> {
    let rate = format!("{}/{}", count * 1000, (secs * 1000.0).ceil() as u64);
    let target = dir.join("f%03d.jpg").display().to_string();
    run_for(
        "gst-launch-1.0",
        &[
            "-q",
            "filesrc",
            &format!("location={path}"),
            "!",
            "decodebin",
            "!",
            "videoconvert",
            "!",
            "videoscale",
            "!",
            "videorate",
            "!",
            &format!(
                "video/x-raw,framerate={rate},width=[1,1280],height=[1,1280],pixel-aspect-ratio=1/1"
            ),
            "!",
            "jpegenc",
            "quality=85",
            "!",
            "multifilesink",
            &format!("location={target}"),
        ],
        EXTRACT_LIMIT,
    );
    let found = |dir: &Path| {
        let mut v: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
            .collect();
        v.sort();
        v
    };
    let mut frames = found(dir);
    if frames.is_empty() {
        run_for(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-i",
                path,
                "-vf",
                &format!("fps={rate},scale='min(1280,iw)':-2"),
                "-frames:v",
                &count.to_string(),
                &target,
            ],
            EXTRACT_LIMIT,
        );
        frames = found(dir);
    }
    frames.truncate(count);
    frames
}

fn load_video(path: PathBuf) -> Item {
    let shown = path.display().to_string();
    let secs = duration(&shown).unwrap_or(0.0);
    let mut frames = Vec::new();
    if secs > 0.0 {
        let dir =
            std::env::temp_dir().join(format!("thinkingcode-frames-{}", crate::model::new_id()));
        if fs::create_dir_all(&dir).is_ok() {
            let count = (secs.ceil() as usize).clamp(2, FRAMES);
            for (i, f) in extract(&shown, &dir, secs, count).iter().enumerate() {
                if let Some(id) = fs::read(f).ok().and_then(|b| store_image(&b)) {
                    frames.push((secs * i as f64 / count as f64, id));
                }
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
    Item::Video { path, secs, frames }
}

fn load_path(p: PathBuf) -> Item {
    if is_video(&p) && p.is_file() {
        return load_video(p);
    }
    if is_image(&p)
        && let Some(id) = fs::read(&p).ok().and_then(|b| store_image(&b))
    {
        return Item::Image { id, from: Some(p) };
    }
    Item::File(p)
}

pub fn load(source: Source) -> Loaded {
    use crate::clipboard::{Clip, read};
    match source {
        Source::Paths(paths) => Loaded::Items(paths.into_iter().map(load_path).collect()),
        Source::Clipboard => match read() {
            Clip::Files(paths) => Loaded::Items(paths.into_iter().map(load_path).collect()),
            Clip::Image(bytes) => match store_image(&bytes) {
                Some(id) => Loaded::Items(vec![Item::Image { id, from: None }]),
                None => Loaded::Failed("The clipboard image could not be read".into()),
            },
            Clip::Video { ext, bytes } => {
                let id = vault::hash(&bytes);
                let path = vault::root().join(format!("{id}.{ext}"));
                let _ = fs::create_dir_all(vault::root());
                match crate::store::write_atomic(&path, &bytes) {
                    Ok(_) => Loaded::Items(vec![load_video(path)]),
                    Err(e) => Loaded::Failed(e.to_string()),
                }
            }
            Clip::Text(t) => Loaded::Text(t),
            Clip::Empty => Loaded::Failed("The clipboard is empty".into()),
            Clip::Unavailable => Loaded::Failed(
                "Clipboard access needs wl-clipboard (Wayland) or xclip (X11)".into(),
            ),
        },
    }
}

fn stamp(secs: f64) -> String {
    let s = secs.round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn image_marker(kind: &str, id: &str, from: Option<&Path>) -> String {
    let path = vault::image_path(id)
        .map(|p| format!(" · {}", p.display()))
        .unwrap_or_default();
    let from = from
        .map(|p| p.display().to_string())
        .filter(|p| !p.contains([']', '\n']))
        .map(|p| format!("{FROM}{p}"))
        .unwrap_or_default();
    format!("[{kind}{RECALL}{id}{path}{from}]")
}

pub fn quoted(p: &Path) -> String {
    let s = p.display().to_string();
    if s.contains(char::is_whitespace) {
        format!("\"{s}\"")
    } else {
        s
    }
}

impl Item {
    pub fn token(&self, n: usize) -> String {
        match self {
            Item::Image { .. } => format!("[Image #{n}]"),
            Item::Video { .. } => format!("[Video #{n}]"),
            Item::File(p) => quoted(p),
        }
    }

    pub fn archived(&self) -> String {
        match self {
            Item::Image { id, from } => image_marker("image", id, from.as_deref()),
            other => other.marker(0),
        }
    }

    pub fn marker(&self, n: usize) -> String {
        match self {
            Item::Image { id, from } => image_marker(&format!("image #{n}"), id, from.as_deref()),
            Item::Video { path, secs, frames } => {
                let mut out = format!(
                    "[video #{n} · {} · {} · {} frames]",
                    path.display(),
                    stamp(*secs),
                    frames.len()
                );
                for (at, id) in frames {
                    out.push_str(&image_marker(&format!("frame {}", stamp(*at)), id, None));
                }
                out
            }
            Item::File(p) => quoted(p),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Part<'a> {
    Text(&'a str),
    Image {
        kind: &'a str,
        id: &'a str,
        from: Option<&'a str>,
        raw: &'a str,
    },
    Video {
        number: &'a str,
        path: &'a str,
        raw: &'a str,
    },
}

fn marker_at(s: &str) -> Option<(Part<'_>, usize)> {
    let line = &s[1..s.find('\n').unwrap_or(s.len())];
    if let Some(body) = line.strip_prefix("video #") {
        let end = body.find(" frames]")?;
        let (number, rest) = body[..end].split_once(" · ")?;
        let path = rest.rsplitn(3, " · ").nth(2)?;
        let len = 1 + "video #".len() + end + " frames]".len();
        let raw = &s[..len];
        return Some((Part::Video { number, path, raw }, len));
    }
    if !["image", "görsel", "frame"]
        .iter()
        .any(|k| line.starts_with(k))
    {
        return None;
    }
    let at = line.find(RECALL).filter(|i| *i <= 32)?;
    let kind = &line[..at];
    if kind.contains(']') {
        return None;
    }
    let after = &line[at + RECALL.len()..];
    let id = after.get(..17).filter(|i| vault::valid(i))?;
    let tail = &after[17..];
    let close = tail.find(']')?;
    if close > 0 && !tail.starts_with(" · ") {
        return None;
    }
    let from = tail[..close].split_once(FROM).map(|(_, p)| p);
    let len = 1 + at + RECALL.len() + 17 + close + 1;
    let raw = &s[..len];
    Some((
        Part::Image {
            kind,
            id,
            from,
            raw,
        },
        len,
    ))
}

pub fn parts(text: &str) -> Vec<Part<'_>> {
    let mut out = Vec::new();
    let mut plain = 0;
    let mut i = 0;
    while let Some(p) = text[i..].find('[') {
        let at = i + p;
        match marker_at(&text[at..]) {
            Some((part, len)) => {
                if at > plain {
                    out.push(Part::Text(&text[plain..at]));
                }
                out.push(part);
                i = at + len;
                plain = i;
            }
            None => i = at + 1,
        }
    }
    if plain < text.len() {
        out.push(Part::Text(&text[plain..]));
    }
    out
}

fn image_name(kind: &str) -> String {
    match kind.split_once(' ') {
        Some(("frame", at)) => format!("Frame {at}"),
        Some((_, n)) => format!("Image {n}"),
        None => "Image".into(),
    }
}

pub fn display(text: &str) -> String {
    if !text.contains('[') {
        return text.to_string();
    }
    let mut out = String::new();
    for p in parts(text) {
        match p {
            Part::Text(t) => out.push_str(t),
            Part::Image { kind, .. } if kind.starts_with("frame") => {}
            Part::Image { kind, .. } => out.push_str(&format!("[{}]", image_name(kind))),
            Part::Video { number, .. } => out.push_str(&format!("[Video #{number}]")),
        }
    }
    out
}

pub fn chips(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut rest = text;
    while let Some(at) = rest
        .find("[Image")
        .into_iter()
        .chain(rest.find("[Video"))
        .min()
    {
        let len = chip_len(&rest[at..]);
        if len == 0 {
            let cut = at + 1;
            out.push((rest[..cut].to_string(), false));
            rest = &rest[cut..];
            continue;
        }
        if at > 0 {
            out.push((rest[..at].to_string(), false));
        }
        out.push((rest[at..at + len].to_string(), true));
        rest = &rest[at + len..];
    }
    if !rest.is_empty() {
        out.push((rest.to_string(), false));
    }
    out
}

pub fn chip_len(s: &str) -> usize {
    let Some(body) = s
        .strip_prefix("[Image")
        .or_else(|| s.strip_prefix("[Video"))
    else {
        return 0;
    };
    let head = s.len() - body.len();
    if body.starts_with(']') {
        return head + 1;
    }
    let Some(num) = body.strip_prefix(" #") else {
        return 0;
    };
    let digits = num.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && num[digits..].starts_with(']') {
        head + 2 + digits + 1
    } else {
        0
    }
}

pub fn expand(text: &str, markers: &std::collections::HashMap<String, String>) -> String {
    chips(text)
        .into_iter()
        .map(|(t, chip)| {
            if chip {
                markers.get(&t).cloned().unwrap_or(t)
            } else {
                t
            }
        })
        .collect()
}

enum Piece {
    Text(String),
    Image(&'static str, String),
    Local(PathBuf),
}

fn pieces(text: &str, skip: usize, local: bool) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut seen = 0;
    for p in parts(text) {
        let (kind, id, from, raw) = match p {
            Part::Text(t) => {
                buf.push_str(t);
                continue;
            }
            Part::Video { raw, .. } => {
                buf.push_str(raw);
                continue;
            }
            Part::Image {
                kind,
                id,
                from,
                raw,
            } => (kind, id, from, raw),
        };
        seen += 1;
        let image = if seen <= skip {
            None
        } else if local {
            view(id).map(Piece::Local)
        } else {
            view_data(id).map(|(m, d)| Piece::Image(m, d))
        };
        let Some(image) = image else {
            buf.push_str(raw);
            continue;
        };
        let path = from
            .map(str::to_string)
            .or_else(|| vault::image_path(id).map(|p| p.display().to_string()))
            .unwrap_or_default();
        buf.push_str(&format!("[{} · {path}]", image_name(kind)));
        out.push(Piece::Text(std::mem::take(&mut buf)));
        out.push(image);
    }
    if !buf.trim().is_empty() || out.is_empty() {
        out.push(Piece::Text(buf));
    }
    out
}

fn image_ids(text: &str) -> Vec<String> {
    if !text.contains(RECALL) {
        return Vec::new();
    }
    parts(text)
        .iter()
        .filter_map(|p| match p {
            Part::Image { id, .. } => Some(id.to_string()),
            _ => None,
        })
        .collect()
}

pub struct Budget {
    archived: usize,
}

impl Budget {
    pub fn new(texts: &[String]) -> Budget {
        let ids: Vec<String> = texts.iter().flat_map(|t| image_ids(t)).collect();
        let mut bytes = 0;
        let mut inline = 0;
        for id in ids.iter().rev() {
            bytes += view(id)
                .and_then(|p| fs::metadata(p).ok())
                .map(|m| m.len())
                .unwrap_or(0);
            if inline == INLINE_IMAGES || bytes > INLINE_BYTES {
                break;
            }
            inline += 1;
        }
        Budget {
            archived: ids.len() - inline,
        }
    }

    pub fn skip(&mut self, text: &str) -> usize {
        let n = image_ids(text).len().min(self.archived);
        self.archived -= n;
        n
    }
}

pub fn image_bytes(content: &[Value]) -> usize {
    content
        .iter()
        .filter_map(|c| c.pointer("/source/data").or_else(|| c.get("image_url")))
        .filter_map(Value::as_str)
        .map(str::len)
        .sum()
}

pub fn claude_content(text: &str, skip: usize) -> Vec<Value> {
    pieces(text, skip, false)
        .into_iter()
        .map(|p| match p {
            Piece::Image(media, data) => json!({
                "type": "image",
                "source": {"type": "base64", "media_type": media, "data": data}
            }),
            Piece::Text(t) => json!({"type": "text", "text": t}),
            Piece::Local(p) => json!({"type": "text", "text": p.display().to_string()}),
        })
        .collect()
}

pub fn codex_content(text: &str, skip: usize) -> Vec<Value> {
    pieces(text, skip, false)
        .into_iter()
        .map(|p| match p {
            Piece::Image(media, data) => json!({
                "type": "input_image",
                "image_url": format!("data:{media};base64,{data}")
            }),
            Piece::Text(t) => json!({"type": "input_text", "text": t}),
            Piece::Local(p) => json!({"type": "input_text", "text": p.display().to_string()}),
        })
        .collect()
}

pub fn codex_input(text: &str) -> Vec<Value> {
    pieces(text, 0, true)
        .into_iter()
        .map(|p| match p {
            Piece::Local(p) => json!({"type": "localImage", "path": p}),
            Piece::Text(t) => json!({"type": "text", "text": t}),
            Piece::Image(_, d) => json!({"type": "text", "text": d}),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn scratch() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("thinkingcode-attach-{}", crate::model::new_id()));
        fs::create_dir_all(&dir).unwrap();
        vault::init(dir.join("vault"));
        dir
    }

    fn picture(w: u32, h: u32, format: ImageFormat) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        });
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img)
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn dropped_paths_in_every_terminal_dialect() {
        let dir = scratch();
        let a = dir.join("my shot (1).png");
        let b = dir.join("clip [1080p].mp4");
        fs::write(&a, b"x").unwrap();
        fs::write(&b, b"x").unwrap();
        let (sa, sb) = (a.display().to_string(), b.display().to_string());
        let both = Some(vec![a.clone(), b.clone()]);
        assert_eq!(dropped(&format!("{sa}\n{sb}\n")), both);
        assert_eq!(dropped(&format!("'{sa}' '{sb}' ")), both);
        assert_eq!(dropped(&format!("\"{sa}\" \"{sb}\"")), both);
        let escaped = |s: &str| {
            s.replace(' ', "\\ ")
                .replace('(', "\\(")
                .replace(')', "\\)")
                .replace('[', "\\[")
                .replace(']', "\\]")
        };
        if !cfg!(windows) {
            assert_eq!(dropped(&format!("{} {}", escaped(&sa), escaped(&sb))), both);
        }
        let slashes = sa
            .replace(std::path::MAIN_SEPARATOR, "/")
            .replace(' ', "%20");
        let uri = format!("file:///{}", slashes.trim_start_matches('/'));
        assert_eq!(dropped(&uri), Some(vec![a.clone()]));
        assert_eq!(dropped("/home/nobody/missing.png"), None);
        assert_eq!(dropped(&format!("look at {sa}")), None);
        assert_eq!(dropped("/model opus"), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn images_reach_both_harnesses_and_survive_as_text() {
        let dir = scratch();
        let small = picture(40, 30, ImageFormat::Png);
        let id = store_image(&small).unwrap();
        let file = dir.join("ui bug.png");
        let item = Item::Image {
            id: id.clone(),
            from: Some(file.clone()),
        };
        let token = item.token(3);
        assert_eq!(token, "[Image #3]");
        let markers = HashMap::from([(token.clone(), item.marker(3))]);
        let sent = expand("fix [Image #3] please [Image #9]", &markers);
        assert_eq!(display(&sent), "fix [Image #3] please [Image #9]");

        let claude = claude_content(&sent, 0);
        assert_eq!(claude.len(), 3);
        assert!(
            claude[0]["text"]
                .as_str()
                .unwrap()
                .contains(&file.display().to_string())
        );
        assert_eq!(claude[1]["source"]["media_type"], "image/png");
        assert_eq!(
            claude[1]["source"]["data"].as_str().unwrap(),
            STANDARD.encode(&small),
            "küçük görsel bayt bayt aynı gitmeli"
        );
        assert_eq!(claude[2]["text"], " please [Image #9]");

        let codex = codex_input(&sent);
        assert_eq!(codex[1]["type"], "localImage");
        assert_eq!(fs::read(codex[1]["path"].as_str().unwrap()).unwrap(), small);
        assert!(
            codex_content(&sent, 0)[1]["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        let archived = claude_content(&sent, 1);
        assert_eq!(archived.len(), 1);
        assert!(archived[0]["text"].as_str().unwrap().contains(&id));
        assert_eq!(claude_content("plain [x] text", 0).len(), 1);
        assert_eq!(
            display(&format!("eski [görsel · recall id={id} · /a/b.png]")),
            "eski [Image]"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn big_images_are_shrunk_for_the_model_but_kept_whole_in_the_vault() {
        let dir = scratch();
        let big = picture(2400, 1200, ImageFormat::Png);
        let id = store_image(&big).unwrap();
        assert_eq!(fs::read(vault::image_path(&id).unwrap()).unwrap(), big);
        let seen = view(&id).unwrap();
        assert_ne!(Some(seen.clone()), vault::image_path(&id));
        assert_eq!(image::image_dimensions(&seen).unwrap(), (2000, 1000));
        assert!(fs::metadata(&seen).unwrap().len() <= VIEW_BYTES);
        let bmp = store_image(&picture(20, 20, ImageFormat::Bmp)).unwrap();
        assert!(
            vault::image_path(&bmp)
                .unwrap()
                .extension()
                .is_some_and(|e| e == "png")
        );
        assert!(store_image(b"not an image").is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn old_images_move_to_the_archive_first() {
        let dir = scratch();
        let texts: Vec<String> = (0..14)
            .map(|i| {
                let id = store_image(&picture(10 + i, 10, ImageFormat::Png)).unwrap();
                Item::Image { id, from: None }.marker(i as usize)
            })
            .collect();
        let mut b = Budget::new(&texts);
        let skipped: Vec<usize> = texts.iter().map(|t| b.skip(t)).collect();
        assert_eq!(skipped.iter().sum::<usize>(), 14 - INLINE_IMAGES);
        assert!(skipped[..4].iter().all(|n| *n == 1));
        assert!(skipped[4..].iter().all(|n| *n == 0));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn video_frames_from_a_real_file() {
        let dir = scratch();
        let sample = std::env::var_os("THINKINGCODE_TEST_VIDEO").map(PathBuf::from);
        let ext = sample.as_deref().map(ext_of).unwrap_or("webm".into());
        let path = dir.join(format!("demo clip [720p] · x.{ext}"));
        match &sample {
            Some(src) => {
                fs::copy(src, &path).unwrap();
            }
            None => {
                let ok = Command::new("gst-launch-1.0")
                    .args(["-q", "videotestsrc", "num-buffers=180", "!"])
                    .args(["video/x-raw,width=1920,height=1080,framerate=30/1", "!"])
                    .args(["vp8enc", "deadline=1", "!", "webmmux", "name=m", "!"])
                    .args(["filesink", &format!("location={}", path.display())])
                    .args(["audiotestsrc", "num-buffers=200", "!", "opusenc", "!", "m."])
                    .status()
                    .unwrap();
                assert!(ok.success());
            }
        }
        let start = Instant::now();
        let item = load_path(path.clone());
        println!("video {:?}", start.elapsed());
        let Item::Video { secs, frames, .. } = &item else {
            panic!("not a video")
        };
        println!("{secs}s {} frames", frames.len());
        assert!(*secs > 2.0);
        assert_eq!(frames.len(), (secs.ceil() as usize).clamp(2, FRAMES));
        let (w, h) = image::image_dimensions(view(&frames[0].1).unwrap()).unwrap();
        println!("{w}x{h}");
        assert!(w <= 1280 && h <= 1280);
        let text = format!("watch {} now", item.marker(2));
        assert_eq!(display(&text), "watch [Video #2] now");
        let content = claude_content(&text, 0);
        assert_eq!(
            content.iter().filter(|c| c["type"] == "image").count(),
            frames.len()
        );
        assert!(
            content[0]["text"]
                .as_str()
                .unwrap()
                .contains(&path.display().to_string())
        );
        let _ = fs::remove_dir_all(dir);
    }
}
