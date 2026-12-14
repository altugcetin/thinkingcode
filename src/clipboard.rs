use std::path::PathBuf;

pub enum Clip {
    Files(Vec<PathBuf>),
    Image(Vec<u8>),
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    Video {
        ext: String,
        bytes: Vec<u8>,
    },
    Text(String),
    Empty,
    Unavailable,
}

pub use system::{copy, read};

#[cfg(any(windows, target_os = "macos"))]
mod system {
    use super::Clip;
    use arboard::Clipboard;
    use image::{ImageFormat, RgbaImage};
    use std::io::Cursor;

    fn png(img: arboard::ImageData) -> Option<Vec<u8>> {
        let (w, h) = (img.width as u32, img.height as u32);
        let pixels = RgbaImage::from_raw(w, h, img.bytes.into_owned())?;
        let mut out = Cursor::new(Vec::new());
        pixels.write_to(&mut out, ImageFormat::Png).ok()?;
        Some(out.into_inner())
    }

    pub fn read() -> Clip {
        let Ok(mut board) = Clipboard::new() else {
            return Clip::Unavailable;
        };
        if let Ok(files) = board.get().file_list() {
            let files: Vec<_> = files.into_iter().filter(|p| p.exists()).collect();
            if !files.is_empty() {
                return Clip::Files(files);
            }
        }
        if let Some(bytes) = board.get_image().ok().and_then(png) {
            return Clip::Image(bytes);
        }
        match board.get_text() {
            Ok(t) if !t.is_empty() => Clip::Text(t),
            _ => Clip::Empty,
        }
    }

    pub fn copy(text: &str) -> bool {
        Clipboard::new().and_then(|mut b| b.set_text(text)).is_ok()
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    use super::Clip;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    fn output(program: &str, args: &[&str]) -> Option<Vec<u8>> {
        let out = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    }

    fn wayland() -> bool {
        std::env::var_os("WAYLAND_DISPLAY").is_some()
    }

    fn types() -> Option<Vec<String>> {
        let raw = if wayland() {
            Command::new("wl-paste")
                .arg("--list-types")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?
                .stdout
        } else {
            Command::new("xclip")
                .args(["-selection", "clipboard", "-t", "TARGETS", "-o"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?
                .stdout
        };
        Some(
            String::from_utf8_lossy(&raw)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
        )
    }

    fn fetch(mime: &str) -> Option<Vec<u8>> {
        if wayland() {
            output("wl-paste", &["--no-newline", "--type", mime])
        } else {
            output("xclip", &["-selection", "clipboard", "-t", mime, "-o"])
        }
    }

    fn best_image(types: &[String]) -> Option<&String> {
        [
            "image/png",
            "image/jpeg",
            "image/webp",
            "image/gif",
            "image/bmp",
            "image/tiff",
        ]
        .iter()
        .find_map(|want| types.iter().find(|t| t.as_str() == *want))
    }

    fn video_ext(mime: &str) -> String {
        match mime.trim_start_matches("video/") {
            "quicktime" => "mov".into(),
            "x-matroska" => "mkv".into(),
            "x-msvideo" => "avi".into(),
            other => other
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>(),
        }
    }

    pub fn read() -> Clip {
        let Some(types) = types() else {
            return Clip::Unavailable;
        };
        if types.iter().any(|t| t == "text/uri-list")
            && let Some(raw) = fetch("text/uri-list")
        {
            let files: Vec<PathBuf> = String::from_utf8_lossy(&raw)
                .lines()
                .filter(|l| !l.starts_with('#'))
                .filter_map(|l| crate::attach::file_uri(l.trim()))
                .filter(|p| p.exists())
                .collect();
            if !files.is_empty() {
                return Clip::Files(files);
            }
        }
        if let Some(mime) = best_image(&types)
            && let Some(bytes) = fetch(mime).filter(|b| !b.is_empty())
        {
            return Clip::Image(bytes);
        }
        if let Some(mime) = types.iter().find(|t| t.starts_with("video/"))
            && let Some(bytes) = fetch(mime).filter(|b| !b.is_empty())
        {
            return Clip::Video {
                ext: video_ext(mime),
                bytes,
            };
        }
        let text = if wayland() {
            output("wl-paste", &["--no-newline"])
        } else {
            output("xclip", &["-selection", "clipboard", "-o"])
        };
        match text.map(|b| String::from_utf8_lossy(&b).into_owned()) {
            Some(t) if !t.is_empty() => Clip::Text(t),
            _ => Clip::Empty,
        }
    }

    pub fn copy(text: &str) -> bool {
        let tools: &[(&str, &[&str])] = if wayland() {
            &[("wl-copy", &["--type", "text/plain"])]
        } else {
            &[
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        };
        tools.iter().any(|(program, args)| {
            let Ok(mut child) = Command::new(program)
                .args(*args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return false;
            };
            let wrote = child
                .stdin
                .take()
                .is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
            child.wait().is_ok_and(|s| s.success()) && wrote
        })
    }
}
