use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const REPO: &str = "altugcetin/thinkingcode";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Current,
    Installed(String),
    Available { version: String, why: String },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub sha256: String,
}

pub fn asset_name() -> Option<String> {
    let os = match std::env::consts::OS {
        os @ ("linux" | "macos" | "windows") => os,
        _ => return None,
    };
    let ext = std::env::consts::EXE_SUFFIX;
    Some(format!("thinkingcode-{os}-{}{ext}", std::env::consts::ARCH))
}

fn numbers(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.trim().trim_start_matches('v').split('.');
    let mut next = || it.next()?.parse::<u64>().ok();
    let out = (next()?, next()?, next()?);
    it.next().is_none().then_some(out)
}

pub fn newer(candidate: &str, than: &str) -> bool {
    match (numbers(candidate), numbers(than)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

pub fn parse_release(v: &Value, asset: &str) -> Option<Release> {
    let version = v
        .get("tag_name")?
        .as_str()?
        .trim_start_matches('v')
        .to_string();
    numbers(&version)?;
    let a = v
        .get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(asset))?;
    Some(Release {
        version,
        url: a.get("url")?.as_str()?.to_string(),
        sha256: a
            .get("digest")?
            .as_str()?
            .strip_prefix("sha256:")?
            .to_lowercase(),
    })
}

fn clean(raw: String) -> Option<String> {
    let s = raw.trim();
    let safe = |c: char| c.is_ascii_graphic() && !matches!(c, '"' | '\\');
    (!s.is_empty() && s.chars().all(safe)).then(|| s.to_string())
}

fn token() -> Option<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .find_map(|k| std::env::var(k).ok().and_then(clean))
        .or_else(|| {
            let out = Command::new(crate::platform::program("gh"))
                .args(["auth", "token", "--hostname", "github.com"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8(out.stdout).ok())
                .flatten()
                .and_then(clean)
        })
}

fn request(url: &str, accept: &str, token: Option<&str>, limit: u32) -> Result<Vec<u8>> {
    if !url.starts_with("https://api.github.com/repos/") {
        bail!("unexpected download address");
    }
    let mut cfg = format!(
        "url = \"{url}\"\nheader = \"Accept: {accept}\"\nheader = \"X-GitHub-Api-Version: 2022-11-28\"\nuser-agent = \"thinkingcode\"\nproto = \"=https\"\nlocation\nsilent\nfail\nconnect-timeout = 10\nmax-time = {limit}\n"
    );
    if let Some(t) = token {
        cfg.push_str(&format!("header = \"Authorization: Bearer {t}\"\n"));
    }
    let mut child = Command::new("curl")
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("curl is not available")?;
    child
        .stdin
        .take()
        .context("no stdin")?
        .write_all(cfg.as_bytes())?;
    let out = child.wait_with_output()?;
    match out.status.code() {
        Some(0) => {}
        Some(22 | 56) => bail!("no release found, or no access to the repository"),
        _ => bail!("GitHub could not be reached"),
    }
    Ok(out.stdout)
}

fn latest() -> Result<(Release, Option<String>)> {
    let asset = asset_name().context("no release for this platform")?;
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let json = "application/vnd.github+json";
    let (body, token) = match request(&url, json, None, 20) {
        Ok(b) => (b, None),
        Err(e) => {
            let Some(t) = token() else {
                return Err(e).context("no access to the releases, log in with `gh auth login`");
            };
            (request(&url, json, Some(&t), 20)?, Some(t))
        }
    };
    let v: Value = serde_json::from_slice(&body)?;
    let release =
        parse_release(&v, &asset).with_context(|| format!("no {asset} in the release"))?;
    Ok((release, token))
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn source_build(exe: &Path) -> bool {
    let parts: Vec<&str> = exe
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    parts
        .windows(2)
        .any(|w| w[0] == "target" && matches!(w[1], "debug" | "release"))
}

fn says_version(bin: &Path, version: &str) -> bool {
    for _ in 0..10 {
        match Command::new(bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            Ok(o) => {
                return String::from_utf8_lossy(&o.stdout).trim()
                    == format!("thinkingcode {version}");
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    false
}

fn old_copy(exe: &Path) -> PathBuf {
    exe.with_extension("old.exe")
}

pub fn sweep() {
    if cfg!(windows) {
        let _ = fs::remove_file(old_copy(crate::platform::exe()));
    }
}

pub fn install(exe: &Path, bytes: &[u8], version: &str) -> Result<()> {
    let dir = exe.parent().context("no install folder")?;
    let fresh = dir.join(format!(
        ".thinkingcode-{version}-{}{}",
        std::process::id(),
        std::env::consts::EXE_SUFFIX
    ));
    let place = || -> Result<()> {
        fs::write(&fresh, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fresh, fs::Permissions::from_mode(0o755))?;
        }
        if !says_version(&fresh, version) {
            bail!("the downloaded file does not run here");
        }
        if cfg!(windows) {
            let old = old_copy(exe);
            let _ = fs::remove_file(&old);
            fs::rename(exe, &old)?;
            if let Err(e) = fs::rename(&fresh, exe) {
                let _ = fs::rename(&old, exe);
                return Err(e.into());
            }
        } else {
            fs::rename(&fresh, exe)?;
        }
        Ok(())
    };
    let res = place();
    if res.is_err() {
        let _ = fs::remove_file(&fresh);
    }
    res
}

pub fn run(have: &str, apply: bool) -> Status {
    let (release, token) = match latest() {
        Ok(r) => r,
        Err(e) => return Status::Failed(format!("{e:#}")),
    };
    if !newer(&release.version, have) {
        return Status::Current;
    }
    let hold = |why: &str| Status::Available {
        version: release.version.clone(),
        why: why.to_string(),
    };
    let exe = crate::platform::exe();
    if source_build(exe) {
        return hold("built from source · git pull and rebuild");
    }
    if !apply {
        return hold("/update installs it");
    }
    let bytes = match request(
        &release.url,
        "application/octet-stream",
        token.as_deref(),
        600,
    ) {
        Ok(b) => b,
        Err(e) => return Status::Failed(format!("{e:#}")),
    };
    if sha256(&bytes) != release.sha256 {
        return Status::Failed("the download is damaged (checksum mismatch)".into());
    }
    match install(exe, &bytes, &release.version) {
        Ok(()) => Status::Installed(release.version),
        Err(e) => hold(&format!("could not install: {e:#}")),
    }
}

pub fn command() -> i32 {
    println!("ThinkingCode {CURRENT} · checking {REPO}");
    match run(CURRENT, true) {
        Status::Current => println!("Already up to date."),
        Status::Installed(v) => println!("Updated to {v}."),
        Status::Available { version, why } => println!("{version} is available · {why}"),
        Status::Failed(e) => {
            eprintln!("Update failed: {e}");
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0.0", "0.99.0"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("nightly", "0.1.0"));
        assert!(!newer("1.2.3.4", "0.1.0"));
    }

    #[test]
    fn release_needs_the_right_asset_and_a_checksum() {
        let v = json!({"tag_name": "v0.2.0", "assets": [
            {"name": "thinkingcode-linux-x86_64", "url": "https://api.github.com/repos/a/b/releases/assets/1", "digest": "sha256:AB12"},
            {"name": "thinkingcode-macos-aarch64", "url": "https://api.github.com/repos/a/b/releases/assets/2"}
        ]});
        let r = parse_release(&v, "thinkingcode-linux-x86_64").unwrap();
        assert_eq!((r.version.as_str(), r.sha256.as_str()), ("0.2.0", "ab12"));
        assert!(parse_release(&v, "thinkingcode-macos-aarch64").is_none());
        assert!(parse_release(&v, "thinkingcode-windows-x86_64.exe").is_none());
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(request("https://example.com/x", "a", None, 1).is_err());
    }

    #[test]
    fn tokens_of_every_format_pass_but_quotes_do_not() {
        for ok in ["gho_abc123", "ghs_a1.eyJ-b_c.d-e=\n"] {
            assert_eq!(clean(ok.into()).as_deref(), Some(ok.trim()));
        }
        for bad in ["", " ", "a\"b", "a\\b", "a\nheader = x"] {
            assert_eq!(clean(bad.into()), None);
        }
    }

    #[test]
    fn source_builds_are_left_alone() {
        assert!(source_build(Path::new(
            "/x/repo/target/release/thinkingcode"
        )));
        assert!(!source_build(Path::new("/home/me/.local/bin/thinkingcode")));
    }

    #[cfg(unix)]
    #[test]
    fn install_replaces_the_binary_only_when_it_runs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("thinkingcode-up-{}", crate::model::new_id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("thinkingcode");
        fs::write(&exe, "old").unwrap();
        assert!(install(&exe, b"#!/bin/sh\nexit 1\n", "0.2.0").is_err());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
        let script = b"#!/bin/sh\necho thinkingcode 0.2.0\n";
        assert!(install(&exe, script, "0.3.0").is_err());
        install(&exe, script, "0.2.0").unwrap();
        assert_eq!(fs::read(&exe).unwrap(), script);
        assert_eq!(
            fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(dir);
    }
}
