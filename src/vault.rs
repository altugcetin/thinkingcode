use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

static ROOT: OnceLock<PathBuf> = OnceLock::new();

pub fn init(root: PathBuf) {
    let _ = fs::create_dir_all(&root);
    let _ = ROOT.set(root);
}

pub fn data_root() -> PathBuf {
    if let Some(home) = std::env::var_os("THINKINGCODE_HOME") {
        return PathBuf::from(home);
    }
    let Some(base) = dirs::data_dir() else {
        return PathBuf::from(".thinkingcode");
    };
    if !cfg!(test) {
        crate::platform::adopt_legacy(&base);
    }
    base.join("thinkingcode")
}

pub fn root() -> PathBuf {
    if cfg!(test) && !std::env::args().any(|a| a == "--ignored") {
        return std::env::temp_dir().join("thinkingcode-test-vault");
    }
    ROOT.get()
        .cloned()
        .unwrap_or_else(|| data_root().join("vault"))
}

pub fn hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("v{h:016x}")
}

pub fn valid(id: &str) -> bool {
    id.len() == 17 && id.starts_with('v') && id[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn store(id: &str, ext: &str, bytes: &[u8]) {
    let dir = root();
    let path = dir.join(format!("{id}.{ext}"));
    if path.exists() {
        return;
    }
    let _ = fs::create_dir_all(&dir);
    let _ = crate::store::write_atomic(&path, bytes);
}

pub fn put_text(text: &str) -> String {
    let id = hash(text.as_bytes());
    store(&id, "txt", text.as_bytes());
    id
}

fn image_ext(media: &str) -> &'static str {
    match media {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

fn media_of(ext: &str) -> &'static str {
    match ext {
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/png",
    }
}

pub fn image_path(id: &str) -> Option<PathBuf> {
    ["png", "jpg", "gif", "webp"]
        .iter()
        .map(|e| root().join(format!("{id}.{e}")))
        .find(|p| p.exists())
}

pub fn put_image(media: &str, data: &str) -> String {
    let id = hash(data.as_bytes());
    if image_path(&id).is_none() {
        match STANDARD.decode(data.trim()) {
            Ok(bytes) => store(&id, image_ext(media), &bytes),
            Err(_) => store(&id, "txt", data.as_bytes()),
        }
    }
    id
}

pub enum Item {
    Text(String),
    Image { media: String, data: String },
}

pub fn get(id: &str) -> Option<Item> {
    if !valid(id) {
        return None;
    }
    let dir = root();
    if let Ok(t) = fs::read_to_string(dir.join(format!("{id}.txt"))) {
        return Some(Item::Text(t));
    }
    let path = image_path(id)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_string();
    let bytes = fs::read(&path).ok()?;
    Some(Item::Image {
        media: media_of(&ext).to_string(),
        data: STANDARD.encode(bytes),
    })
}

pub fn image_placeholder(block: &Value) -> String {
    let media = block
        .pointer("/source/media_type")
        .and_then(Value::as_str)
        .unwrap_or("image/png");
    match block.pointer("/source/data").and_then(Value::as_str) {
        Some(data) if !data.is_empty() => {
            let id = put_image(media, data);
            match image_path(&id) {
                Some(p) => format!("[image · recall id={id} · {}]", p.display()),
                None => format!("[image · recall id={id}]"),
            }
        }
        _ => "[image]".into(),
    }
}

pub fn human_bytes(n: usize) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1 << 20) as f64)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_addressed_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("thinkingcode-vault-{}", crate::model::new_id()));
        init(dir.clone());
        let id = put_text("merhaba dünya");
        assert_eq!(id, put_text("merhaba dünya"));
        assert_ne!(id, put_text("merhaba dünya!"));
        match get(&id) {
            Some(Item::Text(t)) => assert_eq!(t, "merhaba dünya"),
            _ => panic!("metin bulunamadı"),
        }
        let img = put_image("image/png", "iVBORw0KGgo=");
        match get(&img) {
            Some(Item::Image { media, data }) => {
                assert_eq!(media, "image/png");
                assert_eq!(data, "iVBORw0KGgo=");
            }
            _ => panic!("görsel bulunamadı"),
        }
        assert!(image_path(&img).is_some_and(|p| p.extension().is_some_and(|e| e == "png")));
        assert!(get("../etc/passwd").is_none());
        let _ = dir;
    }
}
