use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    Claude,
    Codex,
}

impl Harness {
    pub fn label(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Harness::Claude => "✻",
            Harness::Codex => "⬡",
        }
    }

    pub fn all() -> [Harness; 2] {
        [Harness::Claude, Harness::Codex]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Ask,
    Edits,
    #[default]
    Yolo,
}

impl Permission {
    pub fn label(self) -> &'static str {
        match self {
            Permission::Ask => "ask",
            Permission::Edits => "auto-edit",
            Permission::Yolo => "bypass",
        }
    }

    pub fn next(self) -> Permission {
        match self {
            Permission::Ask => Permission::Edits,
            Permission::Edits => Permission::Yolo,
            Permission::Yolo => Permission::Ask,
        }
    }
}

pub const AUTO: &str = "auto";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub harness: Harness,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "auto_account")]
    pub account: String,
    #[serde(default)]
    pub program: Option<String>,
}

fn auto_account() -> String {
    AUTO.to_string()
}

impl Default for Target {
    fn default() -> Self {
        Target {
            harness: Harness::Claude,
            model: "opus".into(),
            effort: None,
            account: AUTO.into(),
            program: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    Notice,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Block {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    Tool {
        id: String,
        name: String,
        input: Value,
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        is_error: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub harness: Harness,
    pub model: String,
    pub account: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub blocks: Vec<Block>,
    #[serde(default)]
    pub origin: Option<Origin>,
    pub ts: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub steered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meter: Option<Meter>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Meter {
    #[serde(default)]
    pub requests: u32,
    #[serde(default)]
    pub spend: Spend,
    #[serde(default)]
    pub secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_from: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Message {
    pub fn user(text: String) -> Message {
        Message {
            meter: None,
            id: new_id(),
            role: Role::User,
            blocks: vec![Block::Text { text }],
            origin: None,
            ts: now(),
            steered: false,
        }
    }

    pub fn notice(text: String) -> Message {
        Message {
            meter: None,
            id: new_id(),
            role: Role::Notice,
            blocks: vec![Block::Text { text }],
            origin: None,
            ts: now(),
            steered: false,
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            if let Block::Text { text } = b {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(text);
            }
        }
        out
    }

    pub fn conversational(&self) -> bool {
        matches!(self.role, Role::User | Role::Assistant)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Binding {
    pub harness: Harness,
    pub account: String,
    pub native_id: String,
    pub synced: usize,
    #[serde(default)]
    pub context: u64,
    #[serde(default)]
    pub window: u64,
    #[serde(default)]
    pub used_at: i64,
    #[serde(default)]
    pub floor: u64,
    #[serde(default)]
    pub packer: u32,
}

pub const PACKER: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    pub project: String,
    pub title: String,
    pub created: i64,
    pub updated: i64,
    pub target: Target,
    #[serde(default)]
    pub permission: Permission,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub bindings: Vec<Binding>,
    #[serde(default)]
    pub stats: Stats,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spend {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub cost: f64,
    #[serde(default)]
    pub priced: bool,
}

impl Spend {
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    pub fn add(&mut self, other: &Spend) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cost += other.cost;
        self.priced = self.priced || other.priced;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    #[serde(default)]
    pub models: BTreeMap<String, Spend>,
    #[serde(default)]
    pub recalls: u64,
}

impl Stats {
    pub fn add(&mut self, model: &str, spend: &Spend) {
        self.models.entry(model.to_string()).or_default().add(spend);
    }

    pub fn raise(&mut self, other: &Stats) -> bool {
        let before = self.total();
        self.models
            .retain(|m, s| s.priced || s.cost > 0.0 || !m.starts_with("claude"));
        for (model, s) in &other.models {
            let mine = self.models.entry(model.clone()).or_default();
            if s.cost > mine.cost || (s.cost == mine.cost && s.tokens() > mine.tokens()) {
                *mine = s.clone();
            }
        }
        let after = self.total();
        after.cost != before.cost || after.tokens() != before.tokens()
    }

    pub fn reprice(&mut self) -> bool {
        let mut changed = false;
        for (model, s) in &mut self.models {
            if let Some(floor) = crate::pricing::claude_floor(model, s)
                && s.cost < floor * 0.9
            {
                s.cost = floor;
                s.priced = true;
                changed = true;
            }
        }
        changed
    }

    pub fn total(&self) -> Spend {
        let mut t = Spend::default();
        for s in self.models.values() {
            t.add(s);
        }
        t.priced =
            self.models.values().all(|s| s.priced || s.tokens() == 0) && !self.models.is_empty();
        t
    }
}

pub fn fmt_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.2}B", n as f64 / 1e9),
    }
}

pub fn fmt_window(n: u64) -> String {
    if n > 0 && n.is_multiple_of(1_000_000) {
        format!("{}M", n / 1_000_000)
    } else if n > 0 && n.is_multiple_of(1_000) {
        format!("{}k", n / 1_000)
    } else {
        fmt_tokens(n)
    }
}

pub fn fmt_cost(c: f64) -> String {
    if c >= 100.0 {
        format!("${c:.0}")
    } else if c >= 1.0 {
        format!("${c:.2}")
    } else if c > 0.0 {
        format!("${c:.3}")
    } else {
        "$0".into()
    }
}

impl Thread {
    pub fn conversational_len(&self) -> usize {
        self.messages.iter().filter(|m| m.conversational()).count()
    }

    pub fn set_binding(&mut self, binding: Binding) {
        self.bindings
            .retain(|b| !(b.harness == binding.harness && b.account == binding.account));
        self.bindings.push(binding);
    }

    pub fn last_origin(&self) -> Option<&Origin> {
        self.messages
            .iter()
            .rev()
            .filter(|m| m.role == Role::Assistant)
            .find_map(|m| m.origin.as_ref())
    }
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn tool_summary(name: &str, input: &Value) -> String {
    let field = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);
    let summary = match name {
        "Bash" | "shell" => field("command"),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            field("file_path").or_else(|| field("notebook_path"))
        }
        "Grep" | "Glob" => field("pattern"),
        "WebFetch" => field("url"),
        "WebSearch" | "web_search" => field("query"),
        "Task" | "Agent" => field("description"),
        "TodoWrite" => Some("todo list updated".into()),
        "apply_patch" => input.get("changes").and_then(Value::as_array).map(|c| {
            c.iter()
                .filter_map(|x| x.get("path").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        }),
        _ => None,
    };
    let s = summary.unwrap_or_else(|| {
        let raw = input.to_string();
        if raw == "{}" || raw == "null" {
            String::new()
        } else {
            raw
        }
    });
    one_line(&s, 160)
}

pub fn one_line(s: &str, max: usize) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .collect();
    let trimmed = flat.trim();
    if trimmed.chars().count() > max {
        let mut out: String = trimmed.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        trimmed.to_string()
    }
}
