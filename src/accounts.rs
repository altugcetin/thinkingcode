use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::model::{Harness, now};
use crate::ui::anim::Smooth;

#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub five: Option<f64>,
    pub week: Option<f64>,
    pub five_reset: Option<i64>,
    pub week_reset: Option<i64>,
    pub blocked_until: Option<i64>,
    pub fetched: Option<i64>,
}

impl Usage {
    pub fn five_now(&self) -> Option<f64> {
        match (self.five, self.five_reset) {
            (Some(_), Some(r)) if r < now() => Some(0.0),
            (v, _) => v,
        }
    }

    pub fn week_now(&self) -> Option<f64> {
        match (self.week, self.week_reset) {
            (Some(_), Some(r)) if r < now() => Some(0.0),
            (v, _) => v,
        }
    }

    pub fn blocked(&self) -> bool {
        self.blocked_until.is_some_and(|b| b > now())
    }

    pub fn merge(&mut self, other: Usage) {
        if other.five.is_some() {
            self.five = other.five;
            self.five_reset = other.five_reset.or(self.five_reset);
        }
        if other.week.is_some() {
            self.week = other.week;
            self.week_reset = other.week_reset.or(self.week_reset);
        }
        if other.blocked_until.is_some() {
            self.blocked_until = other.blocked_until;
        }
        self.fetched = Some(now());
    }
}

#[derive(Clone, Debug)]
pub struct Account {
    pub id: String,
    pub harness: Harness,
    pub name: String,
    pub home: PathBuf,
    pub default_home: bool,
    pub logged_in: bool,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub weight: f64,
    pub asleep: bool,
    pub usage: Usage,
    pub bar_five: Smooth,
    pub bar_week: Smooth,
}

impl Account {
    pub fn new(harness: Harness, name: String, home: PathBuf, default_home: bool) -> Account {
        Account {
            id: format!("{}:{}", harness.label(), name),
            harness,
            name,
            home,
            default_home,
            logged_in: false,
            email: None,
            plan: None,
            weight: 1.0,
            asleep: false,
            usage: Usage::default(),
            bar_five: Smooth::new(0.0),
            bar_week: Smooth::new(0.0),
        }
    }

    pub fn sync_bars(&mut self) {
        self.bar_five.target = self.usage.five_now().unwrap_or(0.0) as f32;
        self.bar_week.target = self.usage.week_now().unwrap_or(0.0) as f32;
    }
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn discover() -> Vec<Account> {
    let h = home();
    let mut out = Vec::new();
    let mut claude_dirs = vec![(String::from("default"), default_home(Harness::Claude), true)];
    let mut codex_dirs = vec![(String::from("default"), default_home(Harness::Codex), true)];
    let mut extra: Vec<(String, PathBuf, bool)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&h) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            if !p.is_dir() || p.is_symlink() {
                continue;
            }
            if let Some(n) = name.strip_prefix(".claude-") {
                if valid_name(n) {
                    extra.push((format!("claude:{n}"), p, false));
                }
            } else if let Some(n) = name.strip_prefix(".codex-")
                && valid_name(n)
            {
                extra.push((format!("codex:{n}"), p, false));
            }
        }
    }
    extra.sort_by(|a, b| a.0.cmp(&b.0));
    for (key, p, d) in extra {
        let (kind, n) = key.split_once(':').unwrap_or(("", ""));
        if kind == "claude" {
            claude_dirs.push((n.to_string(), p, d));
        } else {
            codex_dirs.push((n.to_string(), p, d));
        }
    }
    for (name, dir, default_home) in claude_dirs {
        if !dir.exists() {
            continue;
        }
        let mut a = Account::new(Harness::Claude, name, dir, default_home);
        refresh_claude_meta(&mut a);
        out.push(a);
    }
    for (name, dir, default_home) in codex_dirs {
        if !dir.exists() {
            continue;
        }
        let mut a = Account::new(Harness::Codex, name, dir, default_home);
        a.logged_in = a.home.join("auth.json").is_file();
        out.push(a);
    }
    out
}

pub fn valid_name(n: &str) -> bool {
    let mut chars = n.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
}

fn keychain_service(home: &Path, default_home: bool) -> String {
    use sha2::{Digest, Sha256};
    if default_home {
        return "Claude Code-credentials".into();
    }
    let hash = Sha256::digest(home.display().to_string().as_bytes());
    let short: String = hash.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("Claude Code-credentials-{short}")
}

fn keychain(home: &Path, default_home: bool) -> Option<Value> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("security")
        .args(["find-generic-password", "-w", "-s"])
        .arg(keychain_service(home, default_home))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

fn claude_credentials(home: &Path, default_home: bool) -> Option<Value> {
    keychain(home, default_home).or_else(|| read_json(&home.join(".credentials.json")))
}

fn expired(creds: &Value) -> bool {
    creds
        .pointer("/claudeAiOauth/expiresAt")
        .and_then(Value::as_i64)
        .is_some_and(|at| at / 1000 < now())
}

fn tier(plan: &str, rate: &str) -> (String, f64) {
    for (mark, size) in [("max_20x", 20.0), ("max_5x", 5.0)] {
        if rate.contains(mark) {
            return (format!("{plan} {size:.0}x"), size);
        }
    }
    (plan.to_string(), 1.0)
}

pub fn refresh_claude_meta(a: &mut Account) {
    let creds = claude_credentials(&a.home, a.default_home);
    let field = |k: &str| {
        creds
            .as_ref()
            .and_then(|c| c.get("claudeAiOauth")?.get(k)?.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    a.logged_in = field("accessToken").is_some();
    let (plan, weight) = match field("subscriptionType") {
        Some(p) => {
            let (p, w) = tier(&p, &field("rateLimitTier").unwrap_or_default());
            (Some(p), w)
        }
        None => (None, 1.0),
    };
    a.plan = plan;
    a.weight = weight;
    a.asleep = creds.as_ref().is_some_and(expired);
    let cfg = if a.default_home {
        home().join(".claude.json")
    } else {
        a.home.join(".claude.json")
    };
    a.email = read_json(&cfg).and_then(|c| {
        c.pointer("/oauthAccount/emailAddress")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    if cfg!(target_os = "macos") && a.email.is_some() {
        a.logged_in = true;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderUsage {
    pub accounts: usize,
    pub known: usize,
    pub ready: usize,
    pub five: Option<f64>,
    pub week: Option<f64>,
    pub five_reset: Option<i64>,
    pub week_reset: Option<i64>,
}

pub fn provider_usage(accounts: &[Account], harness: Harness, threshold: f64) -> ProviderUsage {
    let mine: Vec<&Account> = accounts
        .iter()
        .filter(|a| a.harness == harness && a.logged_in)
        .collect();
    let mean = |get: fn(&Usage) -> Option<f64>| {
        let known: Vec<(f64, f64)> = mine
            .iter()
            .filter_map(|a| get(&a.usage).map(|v| (v.min(100.0), a.weight)))
            .collect();
        let size: f64 = known.iter().map(|k| k.1).sum();
        (size > 0.0).then(|| known.iter().map(|(v, w)| v * w).sum::<f64>() / size)
    };
    let soonest = |get: fn(&Usage) -> (Option<f64>, Option<i64>)| {
        mine.iter()
            .filter_map(|a| match get(&a.usage) {
                (Some(v), Some(r)) if v > 0.0 && r > now() => Some(r),
                _ => None,
            })
            .min()
    };
    ProviderUsage {
        accounts: mine.len(),
        known: mine
            .iter()
            .filter(|a| a.usage.five.is_some() || a.usage.week.is_some())
            .count(),
        ready: mine
            .iter()
            .filter(|a| {
                !a.usage.blocked()
                    && a.usage.five_now().unwrap_or(0.0) < threshold
                    && a.usage.week_now().unwrap_or(0.0) < 100.0
            })
            .count(),
        five: mean(Usage::five_now),
        week: mean(Usage::week_now),
        five_reset: soonest(|u| (u.five_now(), u.five_reset)),
        week_reset: soonest(|u| (u.week_now(), u.week_reset)),
    }
}

pub fn default_home(harness: Harness) -> PathBuf {
    default_home_in(&home(), harness)
}

fn default_home_in(base: &Path, harness: Harness) -> PathBuf {
    base.join(format!(".{}", harness.label()))
}

pub fn takes_default(harness: Harness, name: &str) -> bool {
    takes_default_in(&home(), harness, name)
}

fn takes_default_in(base: &Path, harness: Harness, name: &str) -> bool {
    matches!(name.trim(), "" | "default") && !default_home_in(base, harness).exists()
}

pub fn new_account_dir(harness: Harness, name: &str) -> anyhow::Result<(String, PathBuf)> {
    new_account_dir_in(&home(), harness, name)
}

fn new_account_dir_in(
    base: &Path,
    harness: Harness,
    name: &str,
) -> anyhow::Result<(String, PathBuf)> {
    let name = name.trim();
    let (name, dir) = if takes_default_in(base, harness, name) {
        ("default".to_string(), default_home_in(base, harness))
    } else if name.is_empty() {
        anyhow::bail!("type a name for the account, for example work");
    } else if name == "default" || !valid_name(name) {
        anyhow::bail!(
            "pick another name: start with a letter or digit and use only letters, digits, - and _"
        );
    } else {
        (
            name.to_string(),
            base.join(format!(".{}-{}", harness.label(), name)),
        )
    };
    if dir.exists() {
        anyhow::bail!("{} already exists", dir.display());
    }
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    if harness == Harness::Claude
        && let Some(shared) = shared_claude_projects(base)
    {
        crate::platform::link_dir(&shared, &dir.join("projects"));
    }
    Ok((name, dir))
}

pub fn shared_claude_projects(base: &Path) -> Option<PathBuf> {
    let link = base.join(".claude").join("projects");
    if link.is_symlink() {
        return fs::canonicalize(&link).ok();
    }
    for e in fs::read_dir(base).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with(".claude-") {
            let p = e.path().join("projects");
            if p.is_symlink() {
                return fs::canonicalize(&p).ok();
            }
        }
    }
    None
}

pub fn usable(a: &Account, threshold: f64) -> bool {
    a.logged_in
        && !a.usage.blocked()
        && a.usage.five_now().unwrap_or(0.0) < threshold
        && a.usage.week_now().unwrap_or(0.0) < 100.0
}

pub fn pick(
    accounts: &[Account],
    harness: Harness,
    threshold: f64,
    exclude: &[String],
    busy: &HashMap<String, usize>,
) -> Option<String> {
    let mut candidates: Vec<(&Account, bool, bool, usize, f64)> = accounts
        .iter()
        .filter(|a| {
            a.harness == harness && a.logged_in && !exclude.contains(&a.id) && !a.usage.blocked()
        })
        .map(|a| {
            let five = a.usage.five_now().unwrap_or(0.0);
            let week = a.usage.week_now().unwrap_or(0.0);
            let ok = five < threshold && week < 100.0;
            let known = a.usage.five.is_some() || a.usage.week.is_some();
            (a, ok, known, busy.get(&a.id).copied().unwrap_or(0), five)
        })
        .collect();
    candidates.sort_by(|x, y| {
        y.1.cmp(&x.1)
            .then(y.2.cmp(&x.2))
            .then(x.3.cmp(&y.3))
            .then(x.4.partial_cmp(&y.4).unwrap_or(std::cmp::Ordering::Equal))
    });
    candidates.first().map(|c| c.0.id.clone())
}

pub async fn fetch_claude_usage(home: PathBuf, default_home: bool) -> Option<Usage> {
    let creds = claude_credentials(&home, default_home)?;
    let token = creds
        .pointer("/claudeAiOauth/accessToken")?
        .as_str()?
        .to_string();
    if expired(&creds) {
        return None;
    }
    let cfg = format!(
        "url = \"https://api.anthropic.com/api/oauth/usage\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\nsilent\nfail\nmax-time = 8\n"
    );
    let mut child = tokio::process::Command::new("curl")
        .arg("-K")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    stdin.write_all(cfg.as_bytes()).await.ok()?;
    drop(stdin);
    let out = child.wait_with_output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let window = |k: &str| -> (Option<f64>, Option<i64>) {
        let w = v.get(k);
        let util = w.and_then(|w| w.get("utilization")).and_then(Value::as_f64);
        let reset = w
            .and_then(|w| w.get("resets_at"))
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp());
        (util, reset)
    };
    let (five, five_reset) = window("five_hour");
    let (week, week_reset) = window("seven_day");
    Some(Usage {
        five,
        week,
        five_reset,
        week_reset,
        blocked_until: None,
        fetched: Some(now()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(harness: Harness, weight: f64, five: Option<f64>, week: Option<f64>) -> Account {
        let mut a = Account::new(harness, "x".into(), PathBuf::new(), false);
        a.logged_in = true;
        a.weight = weight;
        a.usage.five = five;
        a.usage.week = week;
        a.usage.five_reset = five.map(|_| now() + 600);
        a.usage.week_reset = week.map(|w| now() + 1000 + w as i64);
        a
    }

    #[test]
    fn the_first_account_becomes_the_default_and_later_ones_need_a_name() {
        let base =
            std::env::temp_dir().join(format!("thinkingcode-acct-{}", crate::model::new_id()));
        fs::create_dir_all(&base).unwrap();
        for h in Harness::all() {
            assert!(takes_default_in(&base, h, ""));
            let (name, dir) = new_account_dir_in(&base, h, " ").unwrap();
            assert_eq!(name, "default");
            assert_eq!(dir, base.join(format!(".{}", h.label())));
            assert!(dir.is_dir() && !takes_default_in(&base, h, ""));
            assert!(new_account_dir_in(&base, h, "").is_err());
            assert!(new_account_dir_in(&base, h, "default").is_err());
            assert!(new_account_dir_in(&base, h, "-bad").is_err());
            let (name, dir) = new_account_dir_in(&base, h, "work").unwrap();
            assert_eq!(name, "work");
            assert_eq!(dir, base.join(format!(".{}-work", h.label())));
            assert!(new_account_dir_in(&base, h, "work").is_err());
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn provider_totals_weigh_plans_and_skip_unknown_accounts() {
        let mut out = account(Harness::Claude, 1.0, Some(50.0), Some(50.0));
        out.logged_in = false;
        let list = [
            account(Harness::Claude, 5.0, Some(20.0), Some(40.0)),
            account(Harness::Claude, 1.0, Some(80.0), Some(100.0)),
            account(Harness::Claude, 1.0, None, None),
            account(Harness::Codex, 1.0, Some(7.0), Some(9.0)),
            out,
        ];
        let p = provider_usage(&list, Harness::Claude, 92.0);
        assert_eq!((p.accounts, p.known, p.ready), (3, 2, 2));
        assert_eq!(p.five, Some(30.0));
        assert_eq!(p.week, Some(50.0));
        assert_eq!(p.week_reset, list[0].usage.week_reset);
        let c = provider_usage(&list, Harness::Codex, 92.0);
        assert_eq!((c.five, c.week, c.ready), (Some(7.0), Some(9.0), 1));
        assert_eq!(
            provider_usage(&[], Harness::Codex, 92.0),
            ProviderUsage::default()
        );
    }

    #[test]
    fn plan_names_and_keychain_entries() {
        assert_eq!(
            tier("max", "default_claude_max_20x"),
            ("max 20x".into(), 20.0)
        );
        assert_eq!(tier("pro", "default_claude_ai"), ("pro".into(), 1.0));
        assert_eq!(
            keychain_service(Path::new("/x"), true),
            "Claude Code-credentials"
        );
        let named = keychain_service(Path::new("/Users/me/.claude-work"), false);
        assert_eq!(named.len(), "Claude Code-credentials-".len() + 8);
    }
}
