use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::accounts::{self, Account};
use crate::attach::{self, Loaded, Source};
use crate::bus::{AppMsg, Bus, Decision, HarnessEvent, ModelInfo, PermKey, PermissionRequest};
use crate::harness::claude::{self, ClaudeSpec, RunnerCmd, RunnerKey};
use crate::harness::codex::{CodexHub, CodexTurn};
use crate::model::{AUTO, Block, Harness, Message, Origin, Role, Target, new_id, now, one_line};
use crate::store::Store;
use crate::transfer::{self, Pack};
use crate::ui::anim::{Glide, Smooth, Tween};
use crate::ui::editor::Editor;
use crate::ui::theme::{self, Rgb};
use crate::update::{self, Status};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Sidebar,
    Input,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideItem {
    Project(String),
    Thread(String),
}

#[derive(Default, Clone)]
pub struct LineInput {
    pub text: String,
    pub cursor: usize,
}

impl LineInput {
    pub fn with(text: &str) -> LineInput {
        LineInput {
            text: text.to_string(),
            cursor: text.chars().count(),
        }
    }

    fn byte(&self) -> usize {
        self.text
            .char_indices()
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    pub fn handle(&mut self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('u') if ctrl => {
                self.text.clear();
                self.cursor = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let chars: Vec<char> = self.text.chars().collect();
                let mut i = self.cursor;
                while i > 0 && chars[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && chars[i - 1] != ' ' && chars[i - 1] != '/' {
                    i -= 1;
                }
                let a = self
                    .text
                    .char_indices()
                    .nth(i)
                    .map(|(b, _)| b)
                    .unwrap_or(self.text.len());
                let b = self.byte();
                self.text.replace_range(a..b, "");
                self.cursor = i;
            }
            KeyCode::Char(c) if !ctrl => {
                let b = self.byte();
                self.text.insert(b, c);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                let b = self.byte();
                self.text.remove(b);
            }
            KeyCode::Delete if self.cursor < self.text.chars().count() => {
                let b = self.byte();
                self.text.remove(b);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.chars().count()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.chars().count(),
            _ => return false,
        }
        true
    }

    pub fn paste(&mut self, s: &str) {
        for c in s.chars().filter(|c| !c.is_control()) {
            let b = self.byte();
            self.text.insert(b, c);
            self.cursor += 1;
        }
    }
}

pub enum Overlay {
    Picker {
        query: LineInput,
        sel: usize,
    },
    Accounts {
        sel: usize,
    },
    Approval,
    Usage,
    Effort {
        harness: Harness,
        model: String,
        label: String,
        program: Option<String>,
        options: Vec<String>,
        sel: usize,
    },
    Projects {
        query: LineInput,
        sel: usize,
    },
    ProjectChats {
        project: String,
        sel: usize,
    },
    AccountPick {
        harness: Harness,
        model: String,
        label: String,
        program: Option<String>,
        effort: Option<String>,
        options: Vec<String>,
        sel: usize,
    },
    AddProject {
        input: LineInput,
        error: Option<String>,
    },
    NewAccount {
        harness: Harness,
        input: LineInput,
        error: Option<String>,
    },
    Help,
    Confirm {
        thread: String,
    },
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub born: Instant,
    pub ttl: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PartialKind {
    Text,
    Thinking,
}

pub struct Partial {
    pub kind: PartialKind,
    pub item: Option<String>,
    pub text: String,
    pub shown: f32,
}

pub struct Run {
    pub prompt: String,
    pub account: String,
    pub auto: bool,
    pub harness: Harness,
    pub model: String,
    pub generation: u64,
    pub native: Option<String>,
    pub blocks: Vec<Block>,
    pub partial: Option<Partial>,
    pub tool_live: HashMap<String, String>,
    pub started: Instant,
    pub interrupted: Option<Instant>,
    pub excluded: Vec<String>,
    pub queue: VecDeque<String>,
    pub steered: Vec<(usize, String)>,
    pub floor: Option<u64>,
    pub cost: Option<f64>,
    pub label: String,
    pub context: u64,
    pub window: u64,
    pub tally: Tally,
}

#[derive(Clone, Debug, Default)]
pub struct Tally {
    pub requests: u32,
    pub live: crate::model::Spend,
    pub model: String,
    pub req_out: u64,
    pub est: u64,
    pub billed: crate::model::Spend,
    pub billed_n: u32,
    pub limit_from: Option<f64>,
}

impl Tally {
    pub fn view(&self, harness: Harness, model: &str) -> (u32, crate::model::Spend) {
        let draft = self.est / 4;
        if harness == Harness::Codex {
            let mut s = self.billed.clone();
            if draft > 0 {
                s.add(&crate::pricing::codex_spend(model, 0, 0, draft, 0));
            }
            return (self.billed_n + u32::from(draft > 0), s);
        }
        if self.billed.tokens() > 0 {
            return (self.requests.max(1), self.billed.clone());
        }
        let mut s = self.live.clone();
        if draft > 0 {
            s.add(&crate::pricing::claude_spend(
                &self.model,
                &serde_json::json!({ "output_tokens": draft }),
            ));
        }
        (self.requests, s)
    }

    fn meter(&self, harness: Harness, model: &str, secs: u64) -> Option<crate::model::Meter> {
        let (requests, spend) = self.view(harness, model);
        (spend.tokens() > 0).then_some(crate::model::Meter {
            requests,
            spend,
            secs,
            limit_from: self.limit_from,
            limit: None,
        })
    }
}

impl Run {
    fn commit_partial(&mut self) {
        if let Some(p) = self.partial.take()
            && !p.text.trim().is_empty()
        {
            self.blocks.push(match p.kind {
                PartialKind::Text => Block::Text { text: p.text },
                PartialKind::Thinking => Block::Thinking { text: p.text },
            });
        }
    }

    pub fn running_tool(&self) -> Option<&str> {
        self.blocks.iter().rev().find_map(|b| match b {
            Block::Tool {
                name, output: None, ..
            } => Some(name.as_str()),
            _ => None,
        })
    }
}

pub struct Scroll {
    pub offset: Smooth,
    pub follow: bool,
    pub last_total: usize,
    pub last_width: usize,
    pub last_count: usize,
}

impl Default for Scroll {
    fn default() -> Self {
        Scroll {
            offset: Smooth::new(0.0),
            follow: true,
            last_total: 0,
            last_width: 0,
            last_count: 0,
        }
    }
}

pub struct Suspend {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub banner: String,
    pub account: String,
}

#[derive(Default)]
pub struct Hits {
    pub sidebar: Rect,
    pub chat: Rect,
    pub input: Rect,
    pub input_text: Rect,
    pub input_scroll: usize,
    pub side_rows: Vec<(u16, SideItem)>,
    pub chat_total: usize,
    pub chat_height: usize,
    pub layout: Vec<(u64, Rect)>,
    pub panes: Vec<PaneHit>,
}

pub struct PaneHit {
    pub id: u64,
    pub rect: Rect,
    pub thread: Option<String>,
    pub view: ChatView,
}

#[derive(Clone, Copy, Default)]
pub struct ChatView {
    pub body: Rect,
    pub first: usize,
    pub total: usize,
    pub height: usize,
}

impl ChatView {
    pub fn locate(&self, col: u16, row: u16) -> (usize, usize) {
        let last = self.body.bottom().saturating_sub(1).max(self.body.y);
        let y = row.clamp(self.body.y, last) - self.body.y;
        let x = col.clamp(self.body.x, self.body.right().max(self.body.x)) - self.body.x;
        let line = (self.first + y as usize).min(self.total.saturating_sub(1));
        (line, x as usize)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum SelectUnit {
    Cell,
    Word,
    Line,
}

pub struct Selection {
    pub pane: u64,
    pub thread: String,
    pub anchor: (usize, usize),
    pub head: (usize, usize),
    pub unit: SelectUnit,
    pub resolved: bool,
    pub pointer: (u16, u16),
    pub dragging: bool,
    pub dragged: bool,
    pub finish: bool,
    pub text: String,
}

impl Selection {
    pub fn visible(&self) -> bool {
        self.dragged || (self.unit != SelectUnit::Cell && self.resolved)
    }
}

pub struct Pane {
    pub id: u64,
    pub thread: Option<String>,
    pub project: Option<String>,
    pub editor: Editor,
    pub geo: [Glide; 4],
    pub born: Instant,
    pub switched: Instant,
    pub placed: bool,
    pub pop: bool,
    pub pop_vertical: bool,
}

impl Pane {
    fn new(id: u64, project: Option<String>) -> Pane {
        Pane {
            id,
            thread: None,
            project,
            editor: Editor::new(),
            geo: [Glide::new(0.0); 4],
            born: Instant::now(),
            switched: Instant::now(),
            pop: false,
            pop_vertical: true,
            placed: false,
        }
    }

    pub fn rect(&self) -> Rect {
        let v = |i: usize| self.geo[i].value().round().max(0.0) as u16;
        Rect {
            x: v(0),
            y: v(1),
            width: v(2),
            height: v(3),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountRow {
    Account(usize),
    Add(Harness),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Still,
    Ambient,
    Motion,
}

pub const CLAUDE_PACK_AT: u64 = 360_000;
pub const CLAUDE_PACK_TO: u64 = 42_000;

pub const MOTION_FRAME: Duration = Duration::from_millis(8);
pub const AMBIENT_FRAME: Duration = Duration::from_millis(16);

pub struct CachedLines {
    pub width: u16,
    pub tools: bool,
    pub lines: Rc<Vec<Line<'static>>>,
}

pub struct App {
    pub store: Store,
    pub accounts: Vec<Account>,
    pub bus: Bus,
    pub codex: Arc<CodexHub>,
    pub claude: HashMap<String, claude::ClaudeRunner>,
    claude_generations: HashMap<String, u64>,
    claude_idle: HashMap<String, Instant>,
    pub claude_bin: String,
    pub claude_version: String,
    pub catalog: HashMap<String, Vec<ModelInfo>>,
    pub focus: Focus,
    pub current: Option<String>,
    pub cursor: usize,
    pub editor: Editor,
    pub overlay: Option<Overlay>,
    pub overlay_t: Tween,
    pub closing: bool,
    pub toasts: Vec<Toast>,
    pub runs: HashMap<String, Run>,
    pub perms: Vec<(String, PermissionRequest)>,
    pub scrolls: HashMap<String, Scroll>,
    pub accent_from: Rgb,
    pub accent_to: Rgb,
    pub accent_t: Tween,
    pub sidebar_w: Glide,
    pub show_tools: bool,
    pub vault_size: Option<(usize, u64)>,
    pub repack_next: std::collections::HashSet<String>,
    pub chat_pending: bool,
    pub panes: Vec<Pane>,
    pub tree: crate::ui::tiling::Node,
    pub focused: u64,
    pub zoom: bool,
    next_pane: u64,
    pub palette_sel: usize,
    pub palette_t: Tween,
    palette_text: String,
    palette_dismissed: Option<String>,
    palette_shown: bool,
    pub cache: HashMap<String, CachedLines>,
    pub hits: Hits,
    pub suspend: Option<Suspend>,
    pub quit: bool,
    pub dirty: bool,
    pub started: Instant,
    last_tick: Instant,
    last_usage: Instant,
    limit_wait: Vec<(String, String, String, Instant)>,
    last_flush: Instant,
    ctrl_c: Option<Instant>,
    generation: u64,
    markers: HashMap<String, String>,
    attached: usize,
    attaching: Vec<Instant>,
    pub selection: Option<Selection>,
    last_click: Option<(Instant, (u16, u16), u8)>,
    input_drag: bool,
    pub last_copy: Option<String>,
    pub copied: Option<String>,
    pub osc52: Option<String>,
    pub restart: bool,
    pub update: Option<Status>,
    installed: Option<String>,
    pub git: HashMap<String, Option<crate::git::Info>>,
    pub background: HashMap<String, Vec<crate::bus::BgTask>>,
    bg_phase: u128,
    git_next: Instant,
    git_busy: Option<Instant>,
    pub usage_scroll: Smooth,
    pub usage_max: std::cell::Cell<(f32, f32)>,
    update_checked: Instant,
}

const CLAUDE_MODELS: [(&str, &str, &str); 4] = [
    ("fable", "Claude Fable", "most capable"),
    ("opus", "Claude Opus", "deep reasoning"),
    ("sonnet", "Claude Sonnet", "fast and balanced"),
    ("haiku", "Claude Haiku", "fastest"),
];

const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub struct Command {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub args: &'static str,
    pub desc: &'static str,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "model",
        aliases: &["m"],
        args: "[name]",
        desc: "pick model or harness, context carries over",
    },
    Command {
        name: "claude",
        aliases: &[],
        args: "[model]",
        desc: "switch to Claude Code",
    },
    Command {
        name: "codex",
        aliases: &[],
        args: "[model]",
        desc: "switch to Codex",
    },
    Command {
        name: "account",
        aliases: &["hesap", "accounts"],
        args: "[name|auto|add]",
        desc: "pin an account, add one or see limits",
    },
    Command {
        name: "attach",
        aliases: &["paste", "image", "video", "ekle"],
        args: "[path]",
        desc: "attach an image, video or file  (Ctrl+V)",
    },
    Command {
        name: "usage",
        aliases: &["kullanım", "maliyet", "cost", "stats", "tokens"],
        args: "",
        desc: "limits per account and provider, tokens, cost",
    },
    Command {
        name: "split",
        aliases: &["böl", "bol"],
        args: "[v|h]",
        desc: "split the window  (Alt+N)",
    },
    Command {
        name: "close",
        aliases: &["kapat"],
        args: "",
        desc: "close the window  (Alt+Q)",
    },
    Command {
        name: "repack",
        aliases: &["paketle", "compact"],
        args: "",
        desc: "repack context losslessly (on the next message)",
    },
    Command {
        name: "lossless",
        aliases: &["kayıpsız", "kayipsiz"],
        args: "[on|off]",
        desc: "turn lossless context saving on / off",
    },
    Command {
        name: "zoom",
        aliases: &["tam"],
        args: "",
        desc: "make the window full screen  (Alt+F)",
    },
    Command {
        name: "effort",
        aliases: &["e"],
        args: "[level]",
        desc: "reasoning effort",
    },
    Command {
        name: "perm",
        aliases: &["izin", "permission", "permissions"],
        args: "[ask|auto-edit|bypass]",
        desc: "permission mode",
    },
    Command {
        name: "new",
        aliases: &["yeni", "clear"],
        args: "",
        desc: "new chat",
    },
    Command {
        name: "project",
        aliases: &["proje"],
        args: "[path]",
        desc: "switch project, or add one by path",
    },
    Command {
        name: "rename",
        aliases: &["ad"],
        args: "<title>",
        desc: "rename the chat",
    },
    Command {
        name: "delete",
        aliases: &["sil"],
        args: "",
        desc: "delete this chat",
    },
    Command {
        name: "login",
        aliases: &["giriş", "giris"],
        args: "[account]",
        desc: "log in to an account",
    },
    Command {
        name: "stop",
        aliases: &["durdur"],
        args: "",
        desc: "stop the running turn",
    },
    Command {
        name: "tools",
        aliases: &["araçlar"],
        args: "",
        desc: "tool output summary / full",
    },
    Command {
        name: "panel",
        aliases: &["sidebar"],
        args: "",
        desc: "show / hide the sidebar",
    },
    Command {
        name: "update",
        aliases: &["güncelle", "guncelle", "upgrade"],
        args: "[on|off]",
        desc: "update now, or turn automatic updates on / off",
    },
    Command {
        name: "restart",
        aliases: &[],
        args: "",
        desc: "restart ThinkingCode",
    },
    Command {
        name: "help",
        aliases: &["yardım", "?"],
        args: "",
        desc: "shortcuts",
    },
    Command {
        name: "quit",
        aliases: &["çık", "exit", "q"],
        args: "",
        desc: "quit",
    },
];

pub fn find_command(name: &str) -> Option<&'static Command> {
    let n = name.to_lowercase();
    COMMANDS
        .iter()
        .find(|c| c.name == n || c.aliases.contains(&n.as_str()))
}

pub struct Suggestion {
    pub insert: String,
    pub label: String,
    pub hint: String,
    pub desc: String,
    pub logo: Option<Harness>,
    pub command: bool,
    pub run: bool,
}

pub struct PickItem {
    pub harness: Harness,
    pub model: String,
    pub label: String,
    pub detail: String,
    pub program: Option<String>,
    pub efforts: Vec<String>,
}

pub fn program_label(p: &str) -> String {
    match p {
        "daybreakBlue" | "daybreak_blue" => "Daybreak Blue".into(),
        "daybreakRed" | "daybreak_red" => "Daybreak Red".into(),
        other => other.to_string(),
    }
}

fn snake(p: &str) -> String {
    let mut out = String::new();
    for c in p.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub fn missing_cli(h: Harness) -> &'static str {
    match h {
        Harness::Claude => "Claude Code is not installed · see code.claude.com/docs/en/setup",
        Harness::Codex => "Codex CLI is not installed · see developers.openai.com/codex/cli",
    }
}

fn resolve_bin(custom: &Option<String>, name: &str) -> String {
    if let Some(c) = custom {
        return c.clone();
    }
    let native = accounts::home()
        .join(".local")
        .join("bin")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if name == "claude" && native.exists() {
        native.display().to_string()
    } else {
        crate::platform::program(name)
    }
}

fn codex_default_model() -> Option<String> {
    let cfg = std::fs::read_to_string(accounts::home().join(".codex/config.toml")).ok()?;
    cfg.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("model")
                .map(str::trim)
                .and_then(|r| r.strip_prefix('='))
        })
        .map(|v| v.trim().trim_matches('"').to_string())
}

impl App {
    pub fn new(store: Store, bus: Bus) -> App {
        let claude_bin = resolve_bin(&store.state.settings.claude_bin, "claude");
        let codex_bin = resolve_bin(&store.state.settings.codex_bin, "codex");
        let claude_version = claude::version(&claude_bin);
        let mut accounts = accounts::discover();
        for a in &mut accounts {
            a.sync_bars();
        }
        let current = store
            .state
            .settings
            .last_thread
            .clone()
            .filter(|t| store.threads.contains_key(t));
        let h = current
            .as_ref()
            .and_then(|t| store.threads.get(t))
            .map(|t| t.target.harness)
            .unwrap_or(store.state.settings.default_target.harness);
        let sidebar = store.state.settings.sidebar;
        let catalog = store.state.catalog.clone();
        let mut app = App {
            store,
            accounts,
            codex: Arc::new(CodexHub::new(codex_bin, bus.clone())),
            bus,
            claude: HashMap::new(),
            claude_generations: HashMap::new(),
            claude_idle: HashMap::new(),
            claude_bin,
            claude_version,
            catalog,
            focus: Focus::Input,
            current,
            cursor: 0,
            editor: Editor::new(),
            overlay: None,
            overlay_t: Tween::new(0.0),
            closing: false,
            toasts: Vec::new(),
            runs: HashMap::new(),
            perms: Vec::new(),
            scrolls: HashMap::new(),
            accent_from: theme::accent(h),
            accent_to: theme::accent(h),
            accent_t: Tween::new(1.0),
            sidebar_w: Glide::new(if sidebar { 32.0 } else { 0.0 }),
            show_tools: false,
            vault_size: None,
            repack_next: std::collections::HashSet::new(),
            chat_pending: false,
            panes: vec![Pane::new(1, None)],
            tree: crate::ui::tiling::Node::Leaf(1),
            focused: 1,
            zoom: false,
            next_pane: 2,
            palette_sel: 0,
            palette_t: Tween::new(0.0),
            palette_text: String::new(),
            palette_dismissed: None,
            palette_shown: false,
            cache: HashMap::new(),
            hits: Hits::default(),
            suspend: None,
            quit: false,
            dirty: true,
            started: Instant::now(),
            last_tick: Instant::now(),
            last_usage: Instant::now(),
            limit_wait: Vec::new(),
            last_flush: Instant::now(),
            ctrl_c: None,
            generation: 0,
            markers: HashMap::new(),
            attached: 0,
            attaching: Vec::new(),
            selection: None,
            last_click: None,
            input_drag: false,
            last_copy: None,
            copied: None,
            osc52: None,
            restart: false,
            update: None,
            installed: None,
            git: HashMap::new(),
            background: HashMap::new(),
            bg_phase: 0,
            git_next: Instant::now(),
            git_busy: None,
            usage_scroll: Smooth::new(0.0),
            usage_max: std::cell::Cell::new((0.0, 1.0)),
            update_checked: Instant::now(),
        };
        app.sync_cursor();
        if app.store.state.version < 2 {
            app.store.state.settings.permission = crate::model::Permission::Yolo;
            app.store.state.settings.default_target.program = None;
            let ids: Vec<String> = app.store.threads.keys().cloned().collect();
            for id in ids {
                if let Some(th) = app.store.threads.get_mut(&id)
                    && th.permission == crate::model::Permission::Ask
                {
                    th.permission = crate::model::Permission::Yolo;
                    app.store.save_thread(&id);
                }
            }
            app.store.state.version = 2;
            app.store.save_state();
        }
        if let Ok(cwd) = std::env::current_dir()
            && cwd != accounts::home()
            && let Ok(pid) = app.store.add_project(&cwd.display().to_string())
        {
            app.set_expanded(&pid, true);
            if !app.thread().is_some_and(|t| t.project == pid) {
                app.current = None;
                let latest = app.store.project(&pid).and_then(|p| {
                    p.threads
                        .iter()
                        .filter_map(|t| app.store.threads.get(t))
                        .max_by_key(|t| t.updated)
                        .map(|t| t.id.clone())
                });
                match latest {
                    Some(t) => app.open_thread(&t),
                    None => {
                        if let Some(p) = app.panes.first_mut() {
                            p.project = Some(pid.clone());
                        }
                    }
                }
            }
            app.cursor = app
                .side_items()
                .iter()
                .position(|i| match (i, &app.current) {
                    (SideItem::Thread(t), Some(c)) => t == c,
                    (SideItem::Project(p), None) => *p == pid,
                    _ => false,
                })
                .unwrap_or(0);
        }
        app
    }

    fn import_snapshot(&mut self) -> crate::import::Snapshot {
        let migrate = self.store.imports.version < crate::import::IMPORT_VERSION;
        if migrate {
            for e in self.store.imports.entries.values_mut() {
                e.stamp.clear();
            }
            self.store.imports.version = crate::import::IMPORT_VERSION;
            self.store.save_imports();
        }
        let imported: std::collections::HashSet<&String> = self
            .store
            .imports
            .entries
            .values()
            .map(|e| &e.thread)
            .collect();
        let mut skip = self.store.imports.owned.clone();
        for t in self
            .store
            .threads
            .values()
            .filter(|t| !imported.contains(&t.id))
        {
            for b in &t.bindings {
                skip.insert(b.native_id.clone());
            }
        }
        if migrate {
            let held: Vec<String> = self
                .store
                .imports
                .entries
                .iter()
                .filter(|(k, _)| k.split_once(':').is_some_and(|(_, id)| skip.contains(id)))
                .map(|(_, e)| e.thread.clone())
                .collect();
            for tid in held {
                if let Some(th) = self.store.threads.get_mut(&tid)
                    && th.stats.reprice()
                {
                    self.store.save_thread(&tid);
                }
            }
        }
        crate::import::Snapshot {
            stamps: self
                .store
                .imports
                .entries
                .iter()
                .map(|(k, e)| (k.clone(), e.stamp.clone()))
                .collect(),
            skip,
        }
    }

    fn merge_imports(&mut self, items: Vec<crate::import::Imported>) {
        let mut added = 0;
        let mut refreshed = 0;
        let pointed = self.side_items().get(self.cursor).cloned();
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|c| crate::platform::real_path(&c).ok());
        for imp in items {
            let existing = self
                .store
                .imports
                .entries
                .get(&imp.key)
                .map(|e| e.thread.clone())
                .filter(|t| self.store.threads.contains_key(t));
            let record = |store: &mut Store, thread: String| {
                store.imports.entries.insert(
                    imp.key.clone(),
                    crate::import::IndexEntry {
                        thread,
                        stamp: imp.stamp.clone(),
                    },
                );
            };
            if imp.messages.is_empty() {
                record(&mut self.store, existing.unwrap_or_default());
                continue;
            }
            let claimed = existing.is_none()
                && (self.store.imports.owned.contains(&imp.native_id)
                    || self
                        .store
                        .threads
                        .values()
                        .any(|t| t.bindings.iter().any(|b| b.native_id == imp.native_id)));
            if claimed {
                continue;
            }
            match existing {
                Some(tid) => {
                    if self.runs.contains_key(&tid) {
                        continue;
                    }
                    let th = self.store.threads.get_mut(&tid).unwrap();
                    let len = th.conversational_len();
                    let in_sync = th.bindings.iter().any(|b| {
                        b.harness == imp.harness && b.native_id == imp.native_id && b.synced == len
                    });
                    let repriced = th.stats.raise(&imp.stats);
                    if in_sync {
                        th.messages = imp.messages.clone();
                        th.updated = th.updated.max(imp.updated);
                        let synced = th.conversational_len();
                        for b in th
                            .bindings
                            .iter_mut()
                            .filter(|b| b.native_id == imp.native_id)
                        {
                            b.synced = synced;
                            if imp.context > 0 {
                                b.context = imp.context;
                            }
                        }
                        self.store.save_thread(&tid);
                        refreshed += 1;
                    } else if repriced {
                        self.store.save_thread(&tid);
                    }
                    record(&mut self.store, tid);
                }
                None => {
                    let expanded = cwd.as_ref().is_some_and(|c| *c == imp.cwd);
                    let Ok(pid) = self
                        .store
                        .ensure_project(&imp.cwd.display().to_string(), expanded)
                    else {
                        record(&mut self.store, String::new());
                        continue;
                    };
                    let model = match imp.harness {
                        Harness::Claude => {
                            let m = imp.model.clone().unwrap_or_default();
                            ["fable", "opus", "sonnet", "haiku"]
                                .into_iter()
                                .find(|a| m.contains(a))
                                .unwrap_or("opus")
                                .to_string()
                        }
                        Harness::Codex => imp
                            .model
                            .clone()
                            .unwrap_or_else(|| self.default_model(Harness::Codex)),
                    };
                    let mut thread = crate::model::Thread {
                        id: new_id(),
                        project: pid,
                        title: imp.title.clone(),
                        created: imp.created,
                        updated: imp.updated,
                        target: Target {
                            harness: imp.harness,
                            model,
                            effort: Some(&self.store.state.settings.default_target)
                                .filter(|d| d.harness == imp.harness)
                                .and_then(|d| d.effort.clone()),
                            account: AUTO.into(),
                            program: None,
                        },
                        permission: self.store.state.settings.permission,
                        messages: imp.messages.clone(),
                        bindings: Vec::new(),
                        stats: imp.stats.clone(),
                    };
                    let synced = thread.conversational_len();
                    thread.bindings.push(crate::model::Binding {
                        harness: imp.harness,
                        account: imp.account.clone(),
                        native_id: imp.native_id.clone(),
                        synced,
                        context: imp.context,
                        window: 0,
                        used_at: imp.updated,
                        floor: 0,
                        packer: 0,
                    });
                    let tid = thread.id.clone();
                    self.store.insert_thread(thread);
                    record(&mut self.store, tid);
                    added += 1;
                }
            }
        }
        if let Some(at) = pointed.and_then(|p| self.side_items().iter().position(|i| *i == p)) {
            self.cursor = at;
        }
        self.store.save_imports();
        self.store.save_state();
        if refreshed > 0 {
            self.cache.clear();
        }
        if added > 0 || refreshed > 0 {
            let mut parts = Vec::new();
            if added > 0 {
                parts.push(format!("{added} past chats imported"));
            }
            if refreshed > 0 {
                parts.push(format!("{refreshed} chats updated"));
            }
            self.toast(parts.join(" · "), false);
            self.sync_cursor();
        }
    }

    fn check_update(&mut self, asked: bool) {
        self.update_checked = Instant::now();
        let have = self
            .installed
            .clone()
            .unwrap_or_else(|| update::CURRENT.into());
        let apply = asked || self.store.state.settings.auto_update;
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            let status = update::run(&have, apply);
            let _ = bus.send(AppMsg::Update { status, asked });
        });
    }

    fn on_update(&mut self, status: Status, asked: bool) {
        match &status {
            Status::Installed(v) => {
                self.installed = Some(v.clone());
                self.toast(format!("Updated to {v} · /restart to use it"), false);
            }
            Status::Available { version, why } => {
                self.toast(format!("Version {version} is available · {why}"), false);
            }
            Status::Current if asked => match &self.installed {
                Some(v) => self.toast(format!("{v} is installed · /restart to use it"), false),
                None => self.toast(format!("Up to date · {}", update::CURRENT), false),
            },
            Status::Failed(e) if asked => self.toast(format!("Update failed: {e}"), true),
            _ => {}
        }
        if matches!(status, Status::Installed(_) | Status::Available { .. }) {
            self.update = Some(status);
        }
    }

    pub fn pane_repo(&self, pane: u64, thread: Option<&String>) -> Option<String> {
        thread
            .and_then(|t| self.store.threads.get(t))
            .map(|t| t.project.clone())
            .or_else(|| self.pane(pane).and_then(|p| p.project.clone()))
            .or_else(|| {
                (pane == self.focused)
                    .then(|| self.selected_project())
                    .flatten()
            })
    }

    fn watch_git(&mut self) {
        if self.git_busy.is_some() {
            return;
        }
        let shown: Vec<(String, PathBuf)> = self
            .panes
            .iter()
            .filter_map(|p| {
                let thread = if p.id == self.focused {
                    self.current.as_ref()
                } else {
                    p.thread.as_ref()
                };
                let id = self.pane_repo(p.id, thread)?;
                let path = self.store.project(&id)?.path.clone();
                Some((id, path))
            })
            .collect();
        let due = Instant::now() >= self.git_next;
        if !due && shown.iter().all(|(id, _)| self.git.contains_key(id)) {
            return;
        }
        self.git_busy = Some(Instant::now());
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            let list = shown
                .into_iter()
                .map(|(id, path)| (id, crate::git::read(&path)))
                .collect();
            let _ = bus.send(AppMsg::Git(list));
        });
    }

    pub fn startup(&mut self) {
        self.check_update(false);
        self.refresh_usage();
        let fresh = now() - self.store.state.catalog_at < 6 * 3600;
        let probes: Vec<(String, PathBuf, bool)> = self
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Claude && a.logged_in)
            .filter(|a| !fresh || !self.catalog.contains_key(&a.id))
            .map(|a| (a.id.clone(), a.home.clone(), a.default_home))
            .collect();
        let bin = self.claude_bin.clone();
        let bus = self.bus.clone();
        tokio::spawn(async move {
            for (id, home, default_home) in probes {
                if let Some(models) = claude::probe_models(&bin, &home, default_home).await {
                    let _ = bus.send(AppMsg::Models {
                        harness: Harness::Claude,
                        account: id,
                        models,
                    });
                }
            }
        });
        let snap = self.import_snapshot();
        let claude_accounts: Vec<(String, PathBuf)> = self
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Claude)
            .map(|a| (a.id.clone(), a.home.clone()))
            .collect();
        let bus = self.bus.clone();
        let claude_snap = snap.clone();
        std::thread::spawn(move || {
            let items = crate::import::scan_claude(&claude_accounts, &claude_snap);
            if !items.is_empty() {
                let _ = bus.send(AppMsg::Imported(items));
            }
        });
        let codex_accounts: Vec<(String, PathBuf)> = self
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Codex && a.logged_in)
            .map(|a| (a.id.clone(), a.home.clone()))
            .collect();
        for (id, home) in codex_accounts.into_iter() {
            let hub = self.codex.clone();
            let bus = self.bus.clone();
            let snap = snap.clone();
            tokio::spawn(async move {
                match hub.get(&id, &home).await {
                    Ok(c) => {
                        c.refresh_meta(true).await;
                        let items = crate::import::scan_codex(&c, &id, &snap).await;
                        if !items.is_empty() {
                            let _ = bus.send(AppMsg::Imported(items));
                        }
                    }
                    Err(e) => {
                        let _ = bus.send(AppMsg::Toast {
                            text: format!("codex: {e}"),
                            error: true,
                        });
                    }
                }
            });
        }
    }

    fn fetch_usage(&self, account: &str) {
        let Some(a) = self
            .accounts
            .iter()
            .find(|a| a.id == account && a.logged_in)
        else {
            return;
        };
        let bus = self.bus.clone();
        let id = a.id.clone();
        match a.harness {
            Harness::Claude => {
                let home = a.home.clone();
                let default_home = a.default_home;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    if let Some(usage) = accounts::fetch_claude_usage(home, default_home).await {
                        let _ = bus.send(AppMsg::Usage { account: id, usage });
                    }
                });
            }
            Harness::Codex => {
                let hub = self.codex.clone();
                tokio::spawn(async move {
                    if let Some(c) = hub.existing(&id).await {
                        c.refresh_meta(false).await;
                    }
                });
            }
        }
    }

    fn settle_limits(&mut self, account: &str) {
        self.limit_wait
            .retain(|w| w.3.elapsed() < Duration::from_secs(300));
        let Some(now5) = self
            .accounts
            .iter()
            .find(|a| a.id == account)
            .and_then(|a| a.usage.five_now())
        else {
            return;
        };
        let mut touched = Vec::new();
        for (tid, mid, acct, _) in &self.limit_wait {
            if acct != account {
                continue;
            }
            let Some(m) = self
                .store
                .threads
                .get_mut(tid)
                .and_then(|th| th.messages.iter_mut().find(|m| m.id == *mid))
            else {
                continue;
            };
            let Some(meter) = m.meter.as_mut() else {
                continue;
            };
            let Some(from) = meter.limit_from else {
                continue;
            };
            let delta = now5 - from;
            if delta >= 0.0 && meter.limit != Some(delta) {
                meter.limit = Some(delta);
                self.cache.remove(mid);
                touched.push(tid.clone());
            }
        }
        touched.dedup();
        for tid in touched {
            self.store.save_thread(&tid);
            self.chat_pending = true;
        }
    }

    fn limit_baseline(&mut self, account: &str) -> Option<f64> {
        self.settle_limits(account);
        self.limit_wait.retain(|w| w.2 != account);
        let mut shared = false;
        for run in self.runs.values_mut().filter(|r| r.account == account) {
            run.tally.limit_from = None;
            shared = true;
        }
        if shared {
            return None;
        }
        self.accounts
            .iter()
            .find(|a| a.id == account)
            .and_then(|a| a.usage.five_now())
    }

    pub fn refresh_usage(&mut self) {
        self.last_usage = Instant::now();
        for a in self
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Claude && a.logged_in)
        {
            let bus = self.bus.clone();
            let id = a.id.clone();
            let home = a.home.clone();
            let default_home = a.default_home;
            tokio::spawn(async move {
                if let Some(usage) = accounts::fetch_claude_usage(home, default_home).await {
                    let _ = bus.send(AppMsg::Usage { account: id, usage });
                }
            });
        }
        let codex: Vec<String> = self
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Codex && a.logged_in)
            .map(|a| a.id.clone())
            .collect();
        for id in codex {
            let hub = self.codex.clone();
            tokio::spawn(async move {
                if let Some(c) = hub.existing(&id).await {
                    c.refresh_meta(false).await;
                }
            });
        }
    }

    pub fn accent(&self) -> Rgb {
        theme::lerp(self.accent_from, self.accent_to, self.accent_t.value())
    }

    fn set_accent(&mut self, h: Harness) {
        let target = theme::accent(h);
        if target == self.accent_to {
            return;
        }
        self.accent_from = self.accent();
        self.accent_to = target;
        self.accent_t = Tween::new(0.0);
        self.accent_t.to(1.0, 650);
    }

    pub fn thread(&self) -> Option<&crate::model::Thread> {
        self.current
            .as_ref()
            .and_then(|t| self.store.threads.get(t))
    }

    pub fn target(&self) -> Target {
        self.thread()
            .map(|t| t.target.clone())
            .unwrap_or_else(|| self.store.state.settings.default_target.clone())
    }

    pub fn busy(&self) -> HashMap<String, usize> {
        let mut m = HashMap::new();
        for r in self.runs.values() {
            *m.entry(r.account.clone()).or_insert(0) += 1;
        }
        m
    }

    pub fn account_rows(&self) -> Vec<AccountRow> {
        let mut out = Vec::new();
        for h in Harness::all() {
            out.extend(
                self.accounts
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| a.harness == h)
                    .map(|(i, _)| AccountRow::Account(i)),
            );
            out.push(AccountRow::Add(h));
        }
        out
    }

    fn account_row(&self, want: Option<usize>, h: Harness) -> usize {
        let rows = self.account_rows();
        let fallback = self
            .accounts
            .iter()
            .position(|a| a.harness == h)
            .map(AccountRow::Account)
            .unwrap_or(AccountRow::Add(h));
        let want = want.map(AccountRow::Account).unwrap_or(fallback);
        rows.iter().position(|r| *r == want).unwrap_or(0)
    }

    pub fn open_accounts(&mut self) {
        let want = self
            .predicted_account()
            .and_then(|id| self.accounts.iter().position(|a| a.id == id));
        let sel = self.account_row(want, self.target().harness);
        self.open(Overlay::Accounts { sel });
    }

    fn add_account(&mut self, harness: Harness) {
        let form = Overlay::NewAccount {
            harness,
            input: LineInput::default(),
            error: None,
        };
        if self.overlay.is_some() && !self.closing {
            self.overlay = Some(form);
        } else {
            self.open(form);
        }
    }

    pub fn predicted_account(&self) -> Option<String> {
        if let Some(r) = self.current.as_ref().and_then(|t| self.runs.get(t)) {
            return Some(r.account.clone());
        }
        let t = self.target();
        if t.account != AUTO {
            return Some(t.account);
        }
        accounts::pick(
            &self.accounts,
            t.harness,
            self.store.state.settings.limit_threshold,
            &[],
            &self.busy(),
        )
    }

    pub fn side_items(&self) -> Vec<SideItem> {
        let recency = |p: &crate::store::Project| {
            p.threads
                .iter()
                .filter_map(|t| self.store.threads.get(t))
                .map(|t| t.updated)
                .max()
                .unwrap_or(0)
                .max(p.added)
        };
        let mut projects: Vec<&crate::store::Project> = self.store.state.projects.iter().collect();
        projects.sort_by_key(|p| std::cmp::Reverse(recency(p)));
        let mut out = Vec::new();
        for p in projects {
            out.push(SideItem::Project(p.id.clone()));
            if p.expanded {
                let mut threads: Vec<&crate::model::Thread> = p
                    .threads
                    .iter()
                    .filter_map(|t| self.store.threads.get(t))
                    .collect();
                threads.sort_by_key(|t| std::cmp::Reverse(t.updated));
                out.extend(threads.into_iter().map(|t| SideItem::Thread(t.id.clone())));
            }
        }
        out
    }

    fn sync_cursor(&mut self) {
        if let Some(cur) = &self.current
            && let Some(i) = self
                .side_items()
                .iter()
                .position(|i| *i == SideItem::Thread(cur.clone()))
        {
            self.cursor = i;
        }
    }

    pub fn selected_project(&self) -> Option<String> {
        if self.focus != Focus::Sidebar {
            let from_pane = self
                .thread()
                .map(|t| t.project.clone())
                .or_else(|| self.pane(self.focused).and_then(|p| p.project.clone()));
            if from_pane.is_some() {
                return from_pane;
            }
        }
        let items = self.side_items();
        match items.get(self.cursor) {
            Some(SideItem::Project(p)) => Some(p.clone()),
            Some(SideItem::Thread(t)) => self.store.threads.get(t).map(|t| t.project.clone()),
            None => self
                .thread()
                .map(|t| t.project.clone())
                .or_else(|| self.store.state.projects.first().map(|p| p.id.clone())),
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            born: Instant::now(),
            ttl: Duration::from_millis(if error { 6000 } else { 3200 }),
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.dirty = true;
    }

    fn open(&mut self, o: Overlay) {
        let fresh = self.overlay.is_none() || self.closing;
        self.overlay = Some(o);
        self.closing = false;
        if fresh {
            self.overlay_t = Tween::new(0.0);
        }
        self.overlay_t.to(1.0, 230);
        self.dirty = true;
    }

    pub fn close(&mut self) {
        if self.overlay.is_some() && !self.closing {
            self.closing = true;
            self.overlay_t.to(0.0, 170);
        }
    }

    pub fn pane(&self, id: u64) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    fn pane_mut(&mut self, id: u64) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.id == id)
    }

    pub fn sync_pane(&mut self) {
        let cur = self.current.clone();
        let f = self.focused;
        if let Some(p) = self.pane_mut(f) {
            p.thread = cur;
        }
    }

    fn load_pane(&mut self, id: u64) {
        self.focused = id;
        let (ed, thread) = match self.pane_mut(id) {
            Some(p) => (
                std::mem::replace(&mut p.editor, Editor::new()),
                p.thread.clone(),
            ),
            None => (Editor::new(), None),
        };
        self.editor = ed;
        self.current = thread.filter(|t| self.store.threads.contains_key(t));
        self.focus = Focus::Input;
        self.palette_dismissed = None;
        self.palette_refresh();
        let h = self.target().harness;
        self.set_accent(h);
        if let Some(t) = self.current.clone() {
            self.store.state.settings.last_thread = Some(t.clone());
            if self.perms.iter().any(|p| p.0 == t) {
                self.open(Overlay::Approval);
            }
        }
        self.sync_cursor();
        self.dirty = true;
    }

    pub fn focus_pane(&mut self, id: u64) {
        if self.pane(id).is_none() {
            return;
        }
        if id == self.focused {
            self.focus = Focus::Input;
            return;
        }
        self.sync_pane();
        let ed = std::mem::replace(&mut self.editor, Editor::new());
        let old = self.focused;
        if let Some(p) = self.pane_mut(old) {
            p.editor = ed;
        }
        self.load_pane(id);
    }

    fn focus_dir(&mut self, dir: crate::ui::tiling::Dir) {
        use crate::ui::tiling::{Dir, neighbor};
        if self.focus == Focus::Sidebar {
            if dir == Dir::Right {
                self.focus = Focus::Input;
            }
            return;
        }
        let found = if self.zoom {
            None
        } else {
            neighbor(&self.hits.layout, self.focused, dir)
        };
        match found {
            Some(id) => self.focus_pane(id),
            None if dir == Dir::Left && self.store.state.settings.sidebar => {
                self.focus = Focus::Sidebar;
                self.sync_cursor();
            }
            None => {}
        }
    }

    pub fn split_pane(&mut self, thread: Option<String>, vertical: Option<bool>) {
        self.sync_pane();
        let id = self.next_pane;
        self.next_pane += 1;
        let base = self
            .hits
            .layout
            .iter()
            .find(|(i, _)| *i == self.focused)
            .map(|(_, r)| *r)
            .unwrap_or_default();
        let vertical = vertical.unwrap_or_else(|| crate::ui::tiling::prefer_vertical(base));
        self.zoom = false;
        let focused = self.focused;
        self.tree.split(focused, id, vertical);
        let project = self
            .thread()
            .map(|t| t.project.clone())
            .or_else(|| self.selected_project());
        let mut pane = Pane::new(id, project);
        pane.pop = true;
        pane.pop_vertical = vertical;
        self.panes.push(pane);
        self.focus_pane(id);
        match thread {
            Some(t) => self.open_thread(&t),
            None => self.open_projects(),
        }
    }

    pub fn close_pane(&mut self) {
        use crate::ui::tiling::{Dir, neighbor};
        if self.panes.len() <= 1 {
            self.toast("The last window can't be closed", true);
            return;
        }
        let id = self.focused;
        let next = [Dir::Left, Dir::Up, Dir::Right, Dir::Down]
            .into_iter()
            .find_map(|d| neighbor(&self.hits.layout, id, d))
            .or_else(|| self.tree.leaves().into_iter().find(|x| *x != id));
        self.tree.remove(id);
        self.panes.retain(|p| p.id != id);
        let next = next
            .filter(|n| self.pane(*n).is_some())
            .unwrap_or(self.panes[0].id);
        self.zoom = false;
        self.load_pane(next);
    }

    fn swap_dir(&mut self, dir: crate::ui::tiling::Dir) {
        if let Some(n) = crate::ui::tiling::neighbor(&self.hits.layout, self.focused, dir) {
            let f = self.focused;
            self.tree.swap(f, n);
        }
    }

    fn resize_dir(&mut self, dir: crate::ui::tiling::Dir) {
        let f = self.focused;
        self.tree.resize(f, dir, 0.05);
    }

    fn wm_key(&mut self, k: &KeyEvent) -> bool {
        use crate::ui::tiling::Dir;
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if !alt {
            return false;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let dir = match k.code {
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('H') => Some(Dir::Left),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('L') => Some(Dir::Right),
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('K') => Some(Dir::Up),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('J') => Some(Dir::Down),
            _ => None,
        };
        let upper = matches!(k.code, KeyCode::Char(c) if c.is_ascii_uppercase());
        if let Some(d) = dir {
            if ctrl {
                self.resize_dir(d);
            } else if shift || upper {
                self.swap_dir(d);
            } else {
                self.focus_dir(d);
            }
            return true;
        }
        match k.code {
            KeyCode::Char('n') => self.split_pane(None, None),
            KeyCode::Char('a') if !ctrl => self.open_accounts(),
            KeyCode::Char('v') if !ctrl => {
                self.focus = Focus::Input;
                self.attach(Source::Clipboard);
            }
            KeyCode::Char('q') | KeyCode::Char('w') => self.close_pane(),
            KeyCode::Char('f') => {
                self.zoom = !self.zoom && self.panes.len() > 1;
            }
            KeyCode::Char('t') => {
                let f = self.focused;
                self.tree.toggle(f);
            }
            KeyCode::Char('b') => {
                self.store.state.settings.sidebar = !self.store.state.settings.sidebar;
                self.store.save_state();
                if !self.store.state.settings.sidebar {
                    self.focus = Focus::Input;
                }
            }
            KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
                let n = c as usize - '1' as usize;
                if let Some(id) = self.tree.leaves().get(n).copied() {
                    self.focus_pane(id);
                }
            }
            _ => return false,
        }
        true
    }

    pub fn open_thread(&mut self, id: &str) {
        if !self.store.threads.contains_key(id) {
            return;
        }
        self.sync_pane();
        let shown = self
            .panes
            .iter()
            .find(|p| p.id != self.focused && p.thread.as_deref() == Some(id))
            .map(|p| p.id);
        if let Some(other) = shown {
            self.focus_pane(other);
            return;
        }
        if self.current.as_deref() != Some(id) {
            let f = self.focused;
            if let Some(p) = self.pane_mut(f) {
                p.switched = Instant::now();
            }
        }
        self.current = Some(id.to_string());
        self.sync_pane();
        self.store.state.settings.last_thread = Some(id.to_string());
        self.store.save_state();
        let h = self.store.threads[id].target.harness;
        self.set_accent(h);
        self.sync_cursor();
        self.scrolls.entry(id.to_string()).or_default();
        if self.perms.iter().any(|p| p.0 == id) {
            self.open(Overlay::Approval);
        }
        self.dirty = true;
    }

    fn new_thread(&mut self) {
        let Some(project) = self.selected_project() else {
            self.open(Overlay::AddProject {
                input: LineInput::with("~/"),
                error: None,
            });
            return;
        };
        if let Some(cur) = self.thread() {
            let target = cur.target.clone();
            let perm = cur.permission;
            self.store.state.settings.default_target = target;
            self.store.state.settings.permission = perm;
        }
        if let Some(id) = self.store.new_thread(&project) {
            self.open_thread(&id);
            self.focus = Focus::Input;
        }
    }

    pub fn handle(&mut self, msg: AppMsg) {
        if let AppMsg::Term(Event::Mouse(m)) = &msg
            && m.kind == MouseEventKind::Moved
        {
            return;
        }
        self.dirty = true;
        match msg {
            AppMsg::Attached { pane, loaded } => self.on_attached(pane, loaded),
            AppMsg::Update { status, asked } => self.on_update(status, asked),
            AppMsg::SteerFailed { thread, text } => {
                if let Some(run) = self.runs.get_mut(&thread) {
                    run.steered.retain(|(_, t)| *t != text);
                    run.queue.push_front(text);
                    self.toast("Couldn't send it during the turn · it's queued", true);
                } else {
                    self.send_user(&thread, text);
                }
            }
            AppMsg::Git(list) => {
                let took = self.git_busy.take().map_or(Duration::ZERO, |t| t.elapsed());
                self.git_next = Instant::now() + (took * 10).max(Duration::from_secs(3));
                self.git.extend(list);
            }
            AppMsg::CopyFailed(text) => {
                self.osc52 = Some(text);
            }
            AppMsg::Term(ev) => self.on_term(ev),
            AppMsg::Harness {
                thread,
                generation,
                ev,
            } => self.on_harness(&thread, generation, ev),
            AppMsg::Usage { account, usage } => {
                if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account) {
                    a.usage.merge(usage);
                    a.sync_bars();
                }
                self.settle_limits(&account);
            }
            AppMsg::AccountMeta {
                account,
                email,
                plan,
            } => {
                if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account) {
                    if email.is_some() {
                        a.email = email;
                    }
                    if plan.is_some() {
                        a.plan = plan;
                    }
                }
            }
            AppMsg::Models {
                harness,
                account,
                models,
            } => {
                if harness == Harness::Claude {
                    self.store.state.catalog_at = now();
                    self.store.save_state();
                }
                if self.catalog.get(&account) != Some(&models) {
                    self.catalog.insert(account, models);
                    self.store.state.catalog = self.catalog.clone();
                    self.store.save_state();
                }
            }
            AppMsg::Toast { text, error } => self.toast(text, error),
            AppMsg::Imported(items) => self.merge_imports(items),
        }
    }

    pub fn on_tick(&mut self) -> Pace {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.1);
        self.last_tick = now;
        let mut moving = false;
        let mut ambient = false;
        moving |= self.sidebar_w.active();
        if !cfg!(test) {
            self.watch_git();
        }
        moving |= self.usage_scroll.step(dt, 18.0);
        for s in self.scrolls.values_mut() {
            moving |= s.offset.step(dt, 15.0);
        }
        for p in &mut self.panes {
            moving |= p.geo.iter().any(|g| g.active());
            moving |= p.born.elapsed() < Duration::from_millis(300)
                || p.switched.elapsed() < Duration::from_millis(260);
        }
        let bars = matches!(self.overlay, Some(Overlay::Accounts { .. }));
        for a in &mut self.accounts {
            if bars {
                moving |= a.bar_five.step(dt, 5.0);
                moving |= a.bar_week.step(dt, 5.0);
            } else {
                a.bar_five = Smooth::new(a.bar_five.target);
                a.bar_week = Smooth::new(a.bar_week.target);
            }
        }
        for r in self.runs.values_mut() {
            if let Some(p) = &mut r.partial {
                let len = p.text.chars().count() as f32;
                if p.shown < len {
                    let gap = len - p.shown;
                    let step = (gap * (1.0 - (-dt * 10.0).exp())).max(dt * 70.0).min(gap);
                    p.shown += step;
                    ambient = true;
                }
            }
        }
        ambient |= !self.runs.is_empty();
        moving |= std::mem::take(&mut self.chat_pending);
        moving |= self.drag_scroll();
        if let Some(text) = self.copied.take() {
            self.copy_selection(text);
            moving = true;
        }
        if self
            .attaching
            .first()
            .is_some_and(|t| t.elapsed() > Duration::from_millis(400))
            && self.toasts.is_empty()
        {
            self.toast("Reading the attachment…", false);
        }
        moving |= self.overlay_t.active() || self.accent_t.active();
        let visible = self.palette_visible();
        if visible != self.palette_shown {
            self.palette_shown = visible;
            if visible {
                self.palette_t = Tween::new(0.0);
                self.palette_t.to(1.0, 160);
            }
            moving = true;
        }
        moving |= self.palette_t.active();
        let toasts = self.toasts.len();
        self.toasts.retain(|t| now.duration_since(t.born) < t.ttl);
        moving |= self.toasts.len() != toasts;
        ambient |= !self.toasts.is_empty();
        if self.closing && !self.overlay_t.active() {
            self.overlay = None;
            self.closing = false;
            moving = true;
        }
        let stuck: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, r)| {
                r.harness == Harness::Claude
                    && r.interrupted
                        .is_some_and(|t| now.duration_since(t) > Duration::from_secs(5))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for t in stuck {
            self.claude.remove(&t);
        }
        if now.duration_since(self.last_flush) > Duration::from_millis(300) && self.store.pending()
        {
            self.last_flush = now;
            self.store.flush(2 << 20);
        }
        if self.update_checked.elapsed() > Duration::from_secs(6 * 3600) {
            self.check_update(false);
        }
        if now.duration_since(self.last_usage) > Duration::from_secs(300) {
            self.refresh_usage();
            let idle: Vec<String> = self
                .claude_idle
                .iter()
                .filter(|(t, since)| {
                    !self.runs.contains_key(*t)
                        && !self.background.contains_key(*t)
                        && now.duration_since(**since) > Duration::from_secs(600)
                })
                .map(|(t, _)| t.clone())
                .collect();
            for t in idle {
                self.claude.remove(&t);
                self.claude_idle.remove(&t);
            }
        }
        let phase = self.started.elapsed().as_millis() / 220;
        if !self.background.is_empty() && phase != self.bg_phase {
            self.bg_phase = phase;
            self.dirty = true;
        }
        ambient |= self.panes.iter().any(|p| {
            let thread = if p.id == self.focused {
                self.current.as_ref()
            } else {
                p.thread.as_ref()
            };
            thread
                .and_then(|t| self.store.threads.get(t))
                .is_none_or(|t| t.messages.is_empty())
        });
        if moving {
            self.dirty = true;
            Pace::Motion
        } else if ambient {
            Pace::Ambient
        } else {
            Pace::Still
        }
    }

    fn on_term(&mut self, ev: Event) {
        match ev {
            Event::Key(k) if k.kind == KeyEventKind::Press => self.on_key(k),
            Event::Paste(s) => self.on_paste(&s),
            Event::Mouse(m) => {
                let inside = |r: Rect| {
                    m.column >= r.x
                        && m.column < r.x + r.width
                        && m.row >= r.y
                        && m.row < r.y + r.height
                };
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left)
                        if self.overlay.is_none() && inside(self.hits.input_text) =>
                    {
                        let extend = m.modifiers.contains(KeyModifiers::SHIFT);
                        self.press_input(m.column, m.row, extend);
                    }
                    MouseEventKind::Down(MouseButton::Middle)
                        if self.overlay.is_none() && inside(self.hits.input) =>
                    {
                        self.focus = Focus::Input;
                        self.attach(Source::Clipboard);
                    }
                    MouseEventKind::Drag(MouseButton::Left) if self.input_drag => {
                        let at = self.input_pos(m.column, m.row);
                        self.editor.place(at);
                    }
                    MouseEventKind::Up(MouseButton::Left) if self.input_drag => {
                        self.input_drag = false;
                        if let Some(text) = self.editor.selected() {
                            self.copy_selection(text);
                        }
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        if self.overlay.is_none() =>
                    {
                        let up = matches!(m.kind, MouseEventKind::ScrollUp);
                        if inside(self.hits.sidebar) {
                            let n = self.side_items().len().saturating_sub(1);
                            self.cursor = if up {
                                self.cursor.saturating_sub(1)
                            } else {
                                (self.cursor + 1).min(n)
                            };
                        } else if let Some(id) = self
                            .hits
                            .panes
                            .iter()
                            .find(|h| inside(h.rect))
                            .map(|h| h.id)
                        {
                            self.scroll_pane(id, if up { 3.0 } else { -3.0 });
                        }
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        if matches!(self.overlay, Some(Overlay::Usage)) =>
                    {
                        let up = matches!(m.kind, MouseEventKind::ScrollUp);
                        self.scroll_usage(if up { -3.0 } else { 3.0 });
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some(s) = self.selection.as_mut().filter(|s| s.dragging) {
                            s.dragged |= s.pointer != (m.column, m.row);
                            s.pointer = (m.column, m.row);
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some(s) = self.selection.as_mut().filter(|s| s.dragging) {
                            s.dragging = false;
                            s.finish = true;
                        }
                    }
                    MouseEventKind::Down(button) if self.overlay.is_none() => {
                        if button == MouseButton::Left {
                            self.press(m.column, m.row);
                        }
                        if inside(self.hits.sidebar) {
                            let hit = self
                                .hits
                                .side_rows
                                .iter()
                                .find(|(y, _)| *y == m.row)
                                .map(|(_, i)| i.clone());
                            if let Some(item) = hit {
                                self.focus = Focus::Sidebar;
                                if let Some(i) = self.side_items().iter().position(|x| *x == item) {
                                    self.cursor = i;
                                }
                                self.activate(item);
                            }
                        } else if let Some(id) = self
                            .hits
                            .panes
                            .iter()
                            .find(|h| inside(h.rect))
                            .map(|h| h.id)
                        {
                            self.focus_pane(id);
                            self.focus = Focus::Input;
                        }
                    }
                    _ => {}
                }
            }
            Event::Resize(..) => self.cache.clear(),
            _ => {}
        }
    }

    fn on_paste(&mut self, s: &str) {
        match &mut self.overlay {
            Some(Overlay::Picker { query, .. }) => query.paste(s),
            Some(Overlay::AddProject { input, .. }) | Some(Overlay::NewAccount { input, .. }) => {
                input.paste(s)
            }
            Some(_) => {}
            None => {
                self.focus = Focus::Input;
                if s.trim().is_empty() {
                    self.attach(Source::Clipboard);
                    return;
                }
                match attach::dropped(s) {
                    Some(paths) if paths.iter().any(|p| attach::is_media(p)) => {
                        self.attach(Source::Paths(paths));
                    }
                    Some(paths) if s.trim_start().starts_with("file://") => {
                        let list: Vec<String> = paths.iter().map(|p| attach::quoted(p)).collect();
                        self.editor.insert_str(&list.join(" "));
                    }
                    _ => self.editor.insert_str(s),
                }
                self.palette_refresh();
            }
        }
    }

    fn attach(&mut self, source: Source) {
        self.attaching.push(Instant::now());
        let bus = self.bus.clone();
        let pane = self.focused;
        std::thread::spawn(move || {
            let loaded = attach::load(source);
            let _ = bus.send(AppMsg::Attached { pane, loaded });
        });
    }

    fn on_attached(&mut self, pane: u64, loaded: Loaded) {
        if !self.attaching.is_empty() {
            self.attaching.remove(0);
        }
        let items = match loaded {
            Loaded::Items(items) => items,
            Loaded::Text(t) => {
                match attach::dropped(&t) {
                    Some(paths) if paths.iter().any(|p| attach::is_media(p)) => {
                        self.attach(Source::Paths(paths));
                    }
                    _ => {
                        self.pane_editor(pane).insert_str(&t);
                        self.palette_refresh();
                    }
                }
                return;
            }
            Loaded::Failed(e) => return self.toast(e, true),
        };
        for item in items {
            let file = matches!(item, attach::Item::File(_));
            if !file {
                self.attached += 1;
            }
            let token = item.token(self.attached);
            if !file {
                self.markers
                    .insert(token.clone(), item.marker(self.attached));
            }
            let ed = self.pane_editor(pane);
            ed.insert_str(&token);
            ed.insert(' ');
            if let attach::Item::Video { frames, .. } = &item {
                let n = frames.len();
                if n > 0 {
                    self.toast(format!("Video attached · {n} frames for the model"), false);
                } else {
                    self.toast(
                        "Video attached as a path · frames need GStreamer or ffmpeg",
                        true,
                    );
                }
            }
        }
        self.palette_refresh();
    }

    fn pane_editor(&mut self, pane: u64) -> &mut Editor {
        if pane != self.focused
            && let Some(i) = self.panes.iter().position(|p| p.id == pane)
        {
            return &mut self.panes[i].editor;
        }
        &mut self.editor
    }

    fn press(&mut self, col: u16, row: u16) {
        self.selection = None;
        let Some((pane, thread, view)) = self
            .hits
            .panes
            .iter()
            .find(|h| h.view.total > 0 && h.view.body.contains((col, row).into()))
            .and_then(|h| h.thread.clone().map(|t| (h.id, t, h.view)))
        else {
            self.last_click = None;
            return;
        };
        let clicks = match self.last_click {
            Some((at, pos, n))
                if at.elapsed() < Duration::from_millis(400) && pos == (col, row) =>
            {
                n % 3 + 1
            }
            _ => 1,
        };
        self.last_click = Some((Instant::now(), (col, row), clicks));
        let at = view.locate(col, row);
        self.selection = Some(Selection {
            pane,
            thread,
            anchor: at,
            head: at,
            unit: match clicks {
                2 => SelectUnit::Word,
                3 => SelectUnit::Line,
                _ => SelectUnit::Cell,
            },
            resolved: false,
            pointer: (col, row),
            dragging: true,
            dragged: false,
            finish: false,
            text: String::new(),
        });
    }

    fn input_pos(&self, col: u16, row: u16) -> (usize, usize) {
        let r = self.hits.input_text;
        let x = col.saturating_sub(r.x) as usize;
        let y = row.saturating_sub(r.y).min(r.height.saturating_sub(1)) as usize;
        self.editor
            .pos_at(r.width as usize, x, y + self.hits.input_scroll)
    }

    fn press_input(&mut self, col: u16, row: u16, extend: bool) {
        self.focus = Focus::Input;
        self.selection = None;
        let at = self.input_pos(col, row);
        let clicks = match self.last_click {
            Some((when, pos, n))
                if when.elapsed() < Duration::from_millis(400) && pos == (col, row) =>
            {
                n % 3 + 1
            }
            _ => 1,
        };
        self.last_click = Some((Instant::now(), (col, row), clicks));
        let (from, to) = match clicks {
            2 => self.editor.word_at(at),
            3 => ((at.0, 0), (at.0, self.editor.lines[at.0].chars().count())),
            _ => {
                if extend {
                    self.editor.shift(true);
                } else {
                    self.editor.anchor = Some(at);
                }
                self.editor.place(at);
                self.input_drag = true;
                return;
            }
        };
        self.editor.anchor = Some(from);
        self.editor.place(to);
        self.input_drag = true;
    }

    fn copy_selection(&mut self, text: String) {
        let lines = text.lines().count();
        self.toast(
            if lines > 1 {
                format!("Copied {lines} lines")
            } else {
                "Copied".to_string()
            },
            false,
        );
        if cfg!(test) {
            self.last_copy = Some(text);
            return;
        }
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            if !crate::clipboard::copy(&text) {
                let _ = bus.send(AppMsg::CopyFailed(text));
            }
        });
    }

    fn drag_scroll(&mut self) -> bool {
        let Some((pane, row)) = self
            .selection
            .as_ref()
            .filter(|s| s.dragging && s.dragged)
            .map(|s| (s.pane, s.pointer.1))
        else {
            return false;
        };
        let Some(body) = self
            .hits
            .panes
            .iter()
            .find(|h| h.id == pane)
            .map(|h| h.view.body)
        else {
            return false;
        };
        let delta = if row < body.y {
            0.3 + (body.y - row) as f32 * 0.15
        } else if row >= body.bottom() {
            -0.3 - (row - body.bottom()) as f32 * 0.15
        } else {
            return false;
        };
        self.scroll_pane(pane, delta);
        true
    }

    fn scroll_usage(&mut self, delta: f32) {
        let (max, _) = self.usage_max.get();
        self.usage_scroll.target = (self.usage_scroll.target + delta).clamp(0.0, max);
    }

    pub fn scroll_by(&mut self, delta: f32) {
        let f = self.focused;
        self.scroll_pane(f, delta);
    }

    fn scroll_pane(&mut self, pane: u64, delta: f32) {
        let Some(hit) = self.hits.panes.iter().find(|h| h.id == pane) else {
            return;
        };
        let Some(t) = hit.thread.clone() else { return };
        let max = hit.view.total.saturating_sub(hit.view.height) as f32;
        let s = self.scrolls.entry(t).or_default();
        s.offset.target = (s.offset.target + delta).clamp(0.0, max);
        s.follow = s.offset.target <= 0.0;
    }

    fn on_key(&mut self, mut k: KeyEvent) {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        if k.modifiers.contains(altgr)
            && matches!(k.code, KeyCode::Char(c) if !c.is_ascii_alphanumeric())
        {
            k.modifiers = KeyModifiers::NONE;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('q') {
            self.quit = true;
            return;
        }
        if let Some(s) = self.selection.take().filter(|s| !s.text.is_empty()) {
            if ctrl && matches!(k.code, KeyCode::Char('c' | 'C')) {
                self.copy_selection(s.text);
                return;
            }
            if k.code == KeyCode::Esc {
                return;
            }
        }
        if self.overlay.is_some() && !self.closing {
            self.on_overlay_key(k);
            return;
        }
        if self.wm_key(&k) {
            return;
        }
        if ctrl {
            match k.code {
                KeyCode::Char('c') if self.editor.selection().is_some() => {
                    if let Some(text) = self.editor.selected() {
                        self.copy_selection(text);
                    }
                    return;
                }
                KeyCode::Char('c') => {
                    if let Some(t) = self.current.clone().filter(|t| self.runs.contains_key(t)) {
                        self.interrupt(&t);
                    } else if !self.editor.is_empty() {
                        self.editor.clear();
                    } else if self
                        .ctrl_c
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
                    {
                        self.quit = true;
                    } else {
                        self.ctrl_c = Some(Instant::now());
                        self.toast("Press Ctrl+C again to quit", false);
                    }
                    return;
                }
                KeyCode::Char('p') => {
                    self.open(Overlay::Picker {
                        query: LineInput::default(),
                        sel: self.picker_current_index(),
                    });
                    return;
                }
                KeyCode::Char('a') => {
                    self.focus = Focus::Input;
                    self.editor.select_all();
                    return;
                }
                KeyCode::Char('x') => {
                    if let Some(text) = self.editor.selected() {
                        self.editor.delete_selection();
                        self.palette_refresh();
                        self.copy_selection(text);
                    }
                    return;
                }
                KeyCode::Char('n') => return self.new_thread(),
                KeyCode::Char('v' | 'V') => {
                    self.focus = Focus::Input;
                    return self.attach(Source::Clipboard);
                }
                KeyCode::Char('o') => {
                    self.open(Overlay::AddProject {
                        input: LineInput::with("~/"),
                        error: None,
                    });
                    return;
                }
                KeyCode::Char('e') => return self.cycle_effort(),
                KeyCode::Char('s') => return self.send_now(),
                KeyCode::Char('y') => return self.cycle_permission(),
                KeyCode::Char('t') => {
                    self.show_tools = !self.show_tools;
                    self.cache.clear();
                    self.toast(
                        if self.show_tools {
                            "Tool output: full"
                        } else {
                            "Tool output: summary"
                        },
                        false,
                    );
                    return;
                }
                KeyCode::Char('b') => {
                    self.store.state.settings.sidebar = !self.store.state.settings.sidebar;
                    self.store.save_state();
                    if !self.store.state.settings.sidebar {
                        self.focus = Focus::Input;
                    }
                    return;
                }
                KeyCode::Home => {
                    self.scroll_by(1e9);
                    return;
                }
                KeyCode::End => {
                    self.scroll_by(-1e9);
                    return;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::F(1) => {
                self.store.state.settings.sidebar = !self.store.state.settings.sidebar;
                self.store.save_state();
                if !self.store.state.settings.sidebar {
                    self.focus = Focus::Input;
                }
                return;
            }
            KeyCode::F(2) => return self.open(Overlay::Help),
            KeyCode::PageUp => {
                return self.scroll_by((self.hits.chat_height as f32 * 0.8).max(3.0));
            }
            KeyCode::PageDown => {
                return self.scroll_by(-(self.hits.chat_height as f32 * 0.8).max(3.0));
            }
            KeyCode::Tab | KeyCode::BackTab
                if !(self.focus == Focus::Input && self.palette_visible()) =>
            {
                self.focus = if self.focus == Focus::Input && self.store.state.settings.sidebar {
                    Focus::Sidebar
                } else {
                    Focus::Input
                };
                if self.focus == Focus::Sidebar {
                    self.sync_cursor();
                }
                return;
            }
            KeyCode::Esc if self.focus == Focus::Input && self.editor.selection().is_some() => {
                self.editor.anchor = None;
                return;
            }
            KeyCode::Esc if self.focus == Focus::Input && self.palette_visible() => {
                self.palette_dismissed = Some(self.editor.text());
                return;
            }
            KeyCode::Esc => {
                if let Some(t) = self.current.clone().filter(|t| self.runs.contains_key(t)) {
                    self.interrupt(&t);
                } else if self.focus == Focus::Input && self.store.state.settings.sidebar {
                    self.focus = Focus::Sidebar;
                    self.sync_cursor();
                }
                return;
            }
            _ => {}
        }
        match self.focus {
            Focus::Sidebar => self.on_sidebar_key(k),
            Focus::Input => self.on_input_key(k),
        }
    }

    fn on_sidebar_key(&mut self, k: KeyEvent) {
        let items = self.side_items();
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(items.len().saturating_sub(1))
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(item) = items.get(self.cursor).cloned() {
                    self.activate(item);
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(SideItem::Project(p)) = items.get(self.cursor) {
                    self.set_expanded(&p.clone(), true);
                }
            }
            KeyCode::Left | KeyCode::Char('h') => match items.get(self.cursor).cloned() {
                Some(SideItem::Project(p)) => self.set_expanded(&p, false),
                Some(SideItem::Thread(t)) => {
                    if let Some(pid) = self.store.threads.get(&t).map(|t| t.project.clone())
                        && let Some(i) = items
                            .iter()
                            .position(|i| *i == SideItem::Project(pid.clone()))
                    {
                        self.cursor = i;
                    }
                }
                None => {}
            },
            KeyCode::Char('n') => self.new_thread(),
            KeyCode::Char('s') => {
                if let Some(SideItem::Thread(t)) = items.get(self.cursor) {
                    let t = t.clone();
                    self.split_pane(Some(t), None);
                }
            }
            KeyCode::Char('a') | KeyCode::Char('o') => self.open(Overlay::AddProject {
                input: LineInput::with("~/"),
                error: None,
            }),
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(SideItem::Thread(t)) = items.get(self.cursor) {
                    self.open(Overlay::Confirm { thread: t.clone() });
                } else if let Some(SideItem::Project(p)) = items.get(self.cursor) {
                    let empty = self.store.project(p).is_some_and(|p| p.threads.is_empty());
                    if empty {
                        self.store.state.projects.retain(|x| &x.id != p);
                        self.store.save_state();
                        self.cursor = self.cursor.saturating_sub(1);
                        self.toast("Project removed from the list", false);
                    } else {
                        self.toast("Delete the project's chats first", true);
                    }
                }
            }
            KeyCode::Char('?') => self.open(Overlay::Help),
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.focus = Focus::Input;
                self.editor.insert(c);
                self.palette_refresh();
            }
            _ => {}
        }
    }

    fn set_expanded(&mut self, project: &str, v: bool) {
        if let Some(p) = self
            .store
            .state
            .projects
            .iter_mut()
            .find(|p| p.id == project)
        {
            p.expanded = v;
        }
        self.store.save_state();
    }

    fn activate(&mut self, item: SideItem) {
        match item {
            SideItem::Project(p) => {
                let exp = self.store.project(&p).is_some_and(|p| p.expanded);
                self.set_expanded(&p, !exp);
                if self.current.is_none() {
                    let f = self.focused;
                    if let Some(pane) = self.pane_mut(f) {
                        pane.project = Some(p.clone());
                    }
                }
            }
            SideItem::Thread(t) => {
                self.open_thread(&t);
                self.focus = Focus::Input;
            }
        }
    }

    pub fn palette_visible(&self) -> bool {
        self.focus == Focus::Input
            && self.overlay.is_none()
            && self.editor.lines.len() == 1
            && self.editor.lines[0].starts_with('/')
            && self.palette_dismissed.as_deref() != Some(self.editor.lines[0].as_str())
            && !self.palette_items().is_empty()
    }

    fn palette_refresh(&mut self) {
        let text = self.editor.text();
        if text != self.palette_text {
            self.palette_text = text;
            self.palette_sel = 0;
        }
    }

    pub fn palette_items(&self) -> Vec<Suggestion> {
        let Some(line) = self
            .editor
            .lines
            .first()
            .filter(|_| self.editor.lines.len() == 1)
        else {
            return Vec::new();
        };
        let Some(body) = line.strip_prefix('/') else {
            return Vec::new();
        };
        match body.split_once(' ') {
            None => {
                let q = body.to_lowercase();
                let mut out: Vec<(usize, Suggestion)> = COMMANDS
                    .iter()
                    .filter_map(|c| {
                        let rank = if c.name.starts_with(&q) {
                            0
                        } else if c.aliases.iter().any(|a| a.starts_with(&q)) {
                            1
                        } else if c.name.contains(&q) || c.desc.to_lowercase().contains(&q) {
                            2
                        } else {
                            return None;
                        };
                        let takes = !c.args.is_empty();
                        Some((
                            rank,
                            Suggestion {
                                insert: if takes {
                                    format!("/{} ", c.name)
                                } else {
                                    format!("/{}", c.name)
                                },
                                label: format!("/{}", c.name),
                                hint: c.args.to_string(),
                                desc: c.desc.to_string(),
                                logo: match c.name {
                                    "claude" => Some(Harness::Claude),
                                    "codex" => Some(Harness::Codex),
                                    _ => None,
                                },
                                command: true,
                                run: !c.args.starts_with('<'),
                            },
                        ))
                    })
                    .collect();
                out.sort_by_key(|(r, _)| *r);
                out.into_iter().map(|(_, s)| s).collect()
            }
            Some((name, arg)) => match find_command(name) {
                Some(c) => self.arg_suggestions(c, arg.trim_start()),
                None => Vec::new(),
            },
        }
    }

    fn arg_suggestions(&self, c: &Command, arg: &str) -> Vec<Suggestion> {
        let q = arg.to_lowercase();
        let models = |only: Option<Harness>| -> Vec<Suggestion> {
            self.picker_items(arg)
                .into_iter()
                .filter(|i| only.is_none_or(|h| h == i.harness))
                .map(|i| Suggestion {
                    insert: format!("/{} {}", i.harness.label(), i.model),
                    label: i.label.clone(),
                    hint: if i.label == i.model {
                        String::new()
                    } else {
                        i.model.clone()
                    },
                    desc: i.detail.clone(),
                    logo: Some(i.harness),
                    command: false,
                    run: true,
                })
                .collect()
        };
        let simple = |cmd: &str, opts: Vec<(String, String)>| -> Vec<Suggestion> {
            opts.into_iter()
                .filter(|(v, _)| q.is_empty() || v.to_lowercase().contains(&q))
                .map(|(v, d)| Suggestion {
                    insert: format!("/{cmd} {v}"),
                    label: v,
                    hint: String::new(),
                    desc: d,
                    logo: None,
                    command: false,
                    run: true,
                })
                .collect()
        };
        match c.name {
            "model" => models(None),
            "claude" => models(Some(Harness::Claude)),
            "codex" => models(Some(Harness::Codex)),
            "account" | "login" => {
                let mut out = Vec::new();
                if c.name == "account" {
                    for h in Harness::all() {
                        let insert = format!("/account add {}", h.label());
                        if insert[9..].starts_with(&q)
                            || (!q.is_empty() && h.label().starts_with(&q))
                        {
                            out.push(Suggestion {
                                insert,
                                label: format!("add {}", h.label()),
                                hint: String::new(),
                                desc: format!(
                                    "add a new {} account and log in",
                                    match h {
                                        Harness::Claude => "Claude",
                                        Harness::Codex => "Codex",
                                    }
                                ),
                                logo: Some(h),
                                command: false,
                                run: true,
                            });
                        }
                    }
                }
                if c.name == "account" && ("oto".contains(&q) || "auto".contains(&q)) {
                    out.push(Suggestion {
                        insert: "/account auto".into(),
                        label: "auto".into(),
                        hint: String::new(),
                        desc: "the best available account is picked".into(),
                        logo: None,
                        command: false,
                        run: true,
                    });
                }
                for a in self
                    .accounts
                    .iter()
                    .filter(|a| q.is_empty() || a.id.to_lowercase().contains(&q))
                {
                    let desc = if !a.logged_in {
                        "not logged in".to_string()
                    } else {
                        let pct = |v: Option<f64>| {
                            v.map(|v| format!("{v:.0}%")).unwrap_or_else(|| "–".into())
                        };
                        format!(
                            "5s {}  ·  7g {}",
                            pct(a.usage.five_now()),
                            pct(a.usage.week_now())
                        )
                    };
                    out.push(Suggestion {
                        insert: format!("/{} {}", c.name, a.id),
                        label: a.name.clone(),
                        hint: a.plan.clone().unwrap_or_default(),
                        desc,
                        logo: Some(a.harness),
                        command: false,
                        run: true,
                    });
                }
                out
            }
            "effort" => {
                let mut opts: Vec<(String, String)> = self
                    .effort_options()
                    .into_iter()
                    .map(|e| (e, String::new()))
                    .collect();
                opts.push(("default".into(), "the model's default".into()));
                simple("effort", opts)
            }
            "perm" => simple(
                "perm",
                vec![
                    ("bypass".into(), "skip every approval (default)".into()),
                    ("auto-edit".into(), "auto-accept file edits".into()),
                    ("ask".into(), "ask before every risky action".into()),
                ],
            ),
            _ => Vec::new(),
        }
    }

    fn effort_options(&self) -> Vec<String> {
        let target = self.target();
        self.model_efforts(target.harness, &target.model)
    }

    fn palette_key(&mut self, k: &KeyEvent) -> bool {
        if !self.palette_visible()
            || k.modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL)
        {
            return false;
        }
        let items = self.palette_items();
        let n = items.len();
        let sel = self.palette_sel.min(n.saturating_sub(1));
        match k.code {
            KeyCode::Up => self.palette_sel = sel.saturating_sub(1),
            KeyCode::Down => self.palette_sel = (sel + 1).min(n.saturating_sub(1)),
            KeyCode::Tab => {
                self.editor.set(&items[sel].insert);
                self.palette_refresh();
            }
            KeyCode::Enter => {
                let s = &items[sel];
                self.editor.set(&s.insert);
                self.palette_refresh();
                if s.run {
                    self.submit();
                }
            }
            _ => return false,
        }
        true
    }

    fn run_command(&mut self, raw: &str) -> bool {
        let body = raw.trim().trim_start_matches('/');
        let (name, arg) = match body.split_once(char::is_whitespace) {
            Some((n, a)) => (n, a.trim()),
            None => (body, ""),
        };
        let Some(c) = find_command(name) else {
            return false;
        };
        match c.name {
            "model" => {
                if arg.is_empty() {
                    self.open(Overlay::Picker {
                        query: LineInput::default(),
                        sel: self.picker_current_index(),
                    });
                } else if let Some(it) = self.picker_items(arg).into_iter().next() {
                    self.open_effort(&it);
                }
            }
            "claude" | "codex" => {
                let h = if c.name == "claude" {
                    Harness::Claude
                } else {
                    Harness::Codex
                };
                let query = if arg.is_empty() {
                    let t = self.target();
                    if t.harness == h {
                        t.model
                    } else {
                        self.default_model(h)
                    }
                } else {
                    arg.to_string()
                };
                let items = self.picker_items(&query);
                let it = items
                    .iter()
                    .find(|i| i.harness == h && i.model == query)
                    .or_else(|| items.iter().find(|i| i.harness == h));
                if let Some(it) = it {
                    let it = PickItem {
                        harness: it.harness,
                        model: it.model.clone(),
                        label: it.label.clone(),
                        detail: it.detail.clone(),
                        program: it.program.clone(),
                        efforts: it.efforts.clone(),
                    };
                    self.open_effort(&it);
                }
            }
            "account" => {
                let q = arg.to_lowercase();
                let mut words = q.split_whitespace();
                let first = words.next().unwrap_or("");
                if q.is_empty() {
                    self.open_accounts();
                } else if matches!(first, "add" | "new" | "ekle") {
                    let h = match words.next() {
                        Some("codex" | "openai" | "chatgpt") => Harness::Codex,
                        Some("claude" | "anthropic") => Harness::Claude,
                        _ => self.target().harness,
                    };
                    self.add_account(h);
                } else if q == "oto" || q == "auto" {
                    self.pin_account(None);
                } else {
                    let found = self
                        .accounts
                        .iter()
                        .find(|a| a.id.to_lowercase() == q || a.name.to_lowercase() == q)
                        .or_else(|| {
                            self.accounts
                                .iter()
                                .find(|a| a.id.to_lowercase().contains(&q))
                        })
                        .cloned();
                    match found {
                        Some(a) => self.pin_account(Some(&a)),
                        None => self.toast(format!("no account named '{arg}'"), true),
                    }
                }
            }
            "effort" => {
                if arg.is_empty() {
                    self.cycle_effort();
                } else if let Some(tid) = self.current.clone() {
                    let value = match arg.to_lowercase().as_str() {
                        "default" | "varsayılan" | "auto" | "oto" => None,
                        v => Some(v.to_string()),
                    };
                    if let Some(th) = self.store.threads.get_mut(&tid) {
                        th.target.effort = value.clone();
                        self.store.state.settings.default_target = th.target.clone();
                    }
                    self.store.save_thread(&tid);
                    self.store.save_state();
                    self.toast(
                        format!("Effort: {}", value.unwrap_or_else(|| "default".into())),
                        false,
                    );
                }
            }
            "perm" => {
                let next = match arg.to_lowercase().as_str() {
                    "" => None,
                    "sor" | "ask" => Some(crate::model::Permission::Ask),
                    "düzenle" | "duzenle" | "edits" | "edit" | "auto-edit" => {
                        Some(crate::model::Permission::Edits)
                    }
                    "serbest" | "yolo" | "bypass" => Some(crate::model::Permission::Yolo),
                    _ => {
                        self.toast("permission: ask, auto-edit or bypass", true);
                        return true;
                    }
                };
                match (next, self.current.clone()) {
                    (None, _) => self.cycle_permission(),
                    (Some(p), Some(tid)) => {
                        if let Some(th) = self.store.threads.get_mut(&tid) {
                            th.permission = p;
                        }
                        self.store.state.settings.permission = p;
                        self.store.save_thread(&tid);
                        self.store.save_state();
                        self.toast(
                            format!("Permission mode: {}", p.label()),
                            p == crate::model::Permission::Yolo,
                        );
                    }
                    (Some(p), None) => {
                        self.store.state.settings.permission = p;
                        self.store.save_state();
                    }
                }
            }
            "usage" => {
                self.vault_size = std::fs::read_dir(crate::vault::root()).ok().map(|rd| {
                    rd.flatten().fold((0usize, 0u64), |(n, b), e| {
                        (n + 1, b + e.metadata().map(|m| m.len()).unwrap_or(0))
                    })
                });
                if self.last_usage.elapsed() > Duration::from_secs(20) {
                    self.refresh_usage();
                }
                self.usage_scroll = Smooth::new(0.0);
                self.open(Overlay::Usage);
            }
            "attach" => {
                if arg.is_empty() {
                    self.attach(Source::Clipboard);
                } else {
                    let local = self
                        .pane_project()
                        .and_then(|p| self.store.project(&p).map(|p| p.path.join(arg)))
                        .filter(|p| p.exists())
                        .map(|p| vec![p]);
                    match attach::dropped(arg).or(local) {
                        Some(paths) => self.attach(Source::Paths(paths)),
                        None => self.toast(format!("No such file: {arg}"), true),
                    }
                }
            }
            "split" => {
                let vertical = match arg.to_lowercase().as_str() {
                    "yan" | "v" | "vertical" | "dikey" => Some(true),
                    "alt" | "h" | "horizontal" | "yatay" => Some(false),
                    _ => None,
                };
                self.split_pane(None, vertical);
            }
            "close" => self.close_pane(),
            "repack" => match self.current.clone() {
                Some(t) => {
                    self.repack_next.insert(t);
                    self.toast(
                        "Context will be repacked losslessly on the next message",
                        false,
                    );
                }
                None => self.toast("No open chat", true),
            },
            "update" => match arg.to_lowercase().as_str() {
                a @ ("on" | "off") => {
                    self.store.state.settings.auto_update = a == "on";
                    self.store.save_state();
                    self.toast(format!("Automatic updates {a}"), false);
                }
                _ => {
                    self.toast("Checking for updates…", false);
                    self.check_update(true);
                }
            },
            "restart" => {
                if self.runs.is_empty() {
                    self.restart = true;
                    self.quit = true;
                } else {
                    self.toast("A turn is still running · stop it first", true);
                }
            }
            "lossless" => {
                let on = match arg.to_lowercase().as_str() {
                    "aç" | "ac" | "on" | "açık" => true,
                    "kapa" | "kapat" | "off" | "kapalı" => false,
                    _ => !self.store.state.settings.lossless,
                };
                self.store.state.settings.lossless = on;
                self.store.save_state();
                self.toast(
                    if on {
                        "Lossless saving: on"
                    } else {
                        "Lossless saving: off (full history is sent as is)"
                    },
                    false,
                );
            }
            "zoom" => self.zoom = !self.zoom && self.panes.len() > 1,
            "new" => self.new_thread(),
            "project" => {
                if arg.is_empty() {
                    self.open_projects();
                } else {
                    match self.store.add_project(arg) {
                        Ok(id) => {
                            self.set_expanded(&id, true);
                            if let Some(t) = self.store.new_thread(&id) {
                                self.open_thread(&t);
                            }
                            self.toast("Project added", false);
                        }
                        Err(e) => self.toast(e.to_string(), true),
                    }
                }
            }
            "rename" => match self.current.clone() {
                Some(tid) if !arg.is_empty() => {
                    if let Some(th) = self.store.threads.get_mut(&tid) {
                        th.title = one_line(arg, 80);
                    }
                    self.store.save_thread(&tid);
                }
                Some(_) => self.toast("Usage: /rename <title>", true),
                None => self.toast("No open chat", true),
            },
            "delete" => {
                if let Some(t) = self.current.clone() {
                    self.open(Overlay::Confirm { thread: t });
                }
            }
            "login" => {
                let id = if arg.is_empty() {
                    self.predicted_account()
                } else {
                    let q = arg.to_lowercase();
                    self.accounts
                        .iter()
                        .find(|a| a.id.to_lowercase() == q || a.id.to_lowercase().contains(&q))
                        .map(|a| a.id.clone())
                };
                match id {
                    Some(id) => self.begin_login(&id, None),
                    None if arg.is_empty() => self.open_accounts(),
                    None => self.toast("Account not found", true),
                }
            }
            "stop" => {
                if let Some(t) = self.current.clone() {
                    self.interrupt(&t);
                }
            }
            "tools" => {
                self.show_tools = !self.show_tools;
                self.cache.clear();
                self.toast(
                    if self.show_tools {
                        "Tool output: full"
                    } else {
                        "Tool output: summary"
                    },
                    false,
                );
            }
            "panel" => {
                self.store.state.settings.sidebar = !self.store.state.settings.sidebar;
                self.store.save_state();
            }
            "help" => self.open(Overlay::Help),
            "quit" => self.quit = true,
            _ => return false,
        }
        true
    }

    fn on_input_key(&mut self, k: KeyEvent) {
        if self.palette_key(&k) {
            return;
        }
        self.input_key(k);
        self.palette_refresh();
    }

    fn input_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        if matches!(
            k.code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
        ) {
            self.editor.shift(shift);
        }
        match k.code {
            KeyCode::Up if shift => {
                self.editor.up();
            }
            KeyCode::Down if shift => {
                self.editor.down();
            }
            KeyCode::Enter if shift || alt || ctrl => self.editor.newline(),
            KeyCode::Char('j') if ctrl => self.editor.newline(),
            KeyCode::Enter => self.submit(),
            KeyCode::Char('w') if ctrl => self.editor.delete_word(),
            KeyCode::Char('u') if ctrl => self.editor.kill_to_start(),
            KeyCode::Backspace if ctrl || alt => self.editor.delete_word(),
            KeyCode::Char(c) if !ctrl => self.editor.insert(c),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            KeyCode::Left if ctrl => self.editor.word_left(),
            KeyCode::Right if ctrl => self.editor.word_right(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            KeyCode::Up if self.editor.is_empty() && self.take_queued() => {}
            KeyCode::Up => {
                if !self.editor.up() {
                    self.editor.history_prev();
                }
            }
            KeyCode::Down if !self.editor.down() => {
                self.editor.history_next();
            }
            _ => {}
        }
    }

    fn on_overlay_key(&mut self, k: KeyEvent) {
        let Some(mut o) = self.overlay.take() else {
            return;
        };
        let keep = match &mut o {
            Overlay::Usage => {
                let (max, page) = self.usage_max.get();
                match k.code {
                    KeyCode::Down | KeyCode::Char('j') => self.scroll_usage(2.0),
                    KeyCode::Up | KeyCode::Char('k') => self.scroll_usage(-2.0),
                    KeyCode::PageDown | KeyCode::Char(' ') | KeyCode::Tab => {
                        self.scroll_usage(page)
                    }
                    KeyCode::PageUp | KeyCode::BackTab => self.scroll_usage(-page),
                    KeyCode::End => self.scroll_usage(max),
                    KeyCode::Home => self.scroll_usage(-max),
                    _ => {}
                }
                !matches!(k.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q'))
            }
            Overlay::Help => !matches!(
                k.code,
                KeyCode::Esc
                    | KeyCode::Enter
                    | KeyCode::F(2)
                    | KeyCode::Char('q')
                    | KeyCode::Char('?')
            ),
            Overlay::Confirm { thread } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('e') | KeyCode::Enter => {
                    let t = thread.clone();
                    self.overlay = Some(o);
                    self.delete_thread(&t);
                    self.close();
                    return;
                }
                _ => false,
            },
            Overlay::Approval => {
                let d = match k.code {
                    KeyCode::Char('y') | KeyCode::Char('e') | KeyCode::Enter => {
                        Some(Decision::Allow)
                    }
                    KeyCode::Char('a') | KeyCode::Char('h') => Some(Decision::AllowAlways),
                    KeyCode::Char('n') | KeyCode::Char('r') | KeyCode::Esc => Some(Decision::Deny),
                    _ => None,
                };
                self.overlay = Some(o);
                if let Some(d) = d {
                    self.decide(d);
                }
                return;
            }
            Overlay::AddProject { input, error } => match k.code {
                KeyCode::Esc => false,
                KeyCode::Enter => match self.store.add_project(&input.text) {
                    Ok(id) => {
                        self.set_expanded(&id, true);
                        if let Some(i) = self
                            .side_items()
                            .iter()
                            .position(|i| *i == SideItem::Project(id.clone()))
                        {
                            self.cursor = i;
                        }
                        if let Some(t) = self.store.new_thread(&id) {
                            self.open_thread(&t);
                        }
                        self.focus = Focus::Input;
                        self.toast("Project added", false);
                        false
                    }
                    Err(e) => {
                        *error = Some(e.to_string());
                        true
                    }
                },
                KeyCode::Tab => {
                    complete_path(input);
                    *error = None;
                    true
                }
                _ => {
                    input.handle(&k);
                    *error = None;
                    true
                }
            },
            Overlay::NewAccount {
                harness,
                input,
                error,
            } => match k.code {
                KeyCode::Esc => false,
                KeyCode::Tab | KeyCode::BackTab => {
                    *harness = if *harness == Harness::Claude {
                        Harness::Codex
                    } else {
                        Harness::Claude
                    };
                    true
                }
                KeyCode::Enter => {
                    let h = *harness;
                    let bin = match h {
                        Harness::Claude => &self.claude_bin,
                        Harness::Codex => &self.codex.bin,
                    };
                    if !crate::platform::installed(bin) {
                        *error = Some(missing_cli(h).into());
                        true
                    } else {
                        match accounts::new_account_dir(h, &input.text) {
                            Ok((name, dir)) => {
                                self.accounts = merge_accounts(std::mem::take(&mut self.accounts));
                                self.begin_login(&format!("{}:{name}", h.label()), Some(dir));
                                false
                            }
                            Err(e) => {
                                *error = Some(e.to_string());
                                true
                            }
                        }
                    }
                }
                _ => {
                    input.handle(&k);
                    *error = None;
                    true
                }
            },
            Overlay::Accounts { sel } => {
                let rows = self.account_rows();
                let row = rows.get(*sel).copied();
                let account = match row {
                    Some(AccountRow::Account(i)) => self.accounts.get(i).cloned(),
                    _ => None,
                };
                let harness = match (&account, row) {
                    (Some(a), _) => a.harness,
                    (None, Some(AccountRow::Add(h))) => h,
                    _ => self.target().harness,
                };
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => false,
                    KeyCode::Up | KeyCode::Char('k') => {
                        *sel = sel.saturating_sub(1);
                        true
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        *sel = (*sel + 1).min(rows.len().saturating_sub(1));
                        true
                    }
                    KeyCode::Enter | KeyCode::Char('l') if account.is_none() => {
                        return self.add_account(harness);
                    }
                    KeyCode::Char('n') => return self.add_account(harness),
                    KeyCode::Enter => {
                        self.pin_account(account.as_ref());
                        false
                    }
                    KeyCode::Char('a') => {
                        self.pin_account(None);
                        false
                    }
                    KeyCode::Char('l') => {
                        if let Some(a) = account {
                            self.begin_login(&a.id, None);
                        }
                        false
                    }
                    KeyCode::Char('r') => {
                        self.accounts = merge_accounts(std::mem::take(&mut self.accounts));
                        self.refresh_usage();
                        self.toast("Refreshing usage…", false);
                        true
                    }
                    _ => true,
                }
            }
            Overlay::Picker { query, sel } => {
                let count = self.picker_items(&query.text).len();
                match k.code {
                    KeyCode::Esc => false,
                    KeyCode::Up => {
                        *sel = sel.saturating_sub(1);
                        true
                    }
                    KeyCode::Down | KeyCode::Tab => {
                        *sel = (*sel + 1).min(count.saturating_sub(1));
                        true
                    }
                    KeyCode::Enter => {
                        let items = self.picker_items(&query.text);
                        if let Some(it) = items.get(*sel) {
                            self.choose_effort(it);
                            return;
                        }
                        false
                    }
                    _ => {
                        if query.handle(&k) {
                            *sel = 0;
                        }
                        true
                    }
                }
            }
            Overlay::Effort {
                harness,
                model,
                label,
                program,
                options,
                sel,
            } => match k.code {
                KeyCode::Esc => false,
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    true
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    *sel = (*sel + 1).min(options.len().saturating_sub(1));
                    true
                }
                KeyCode::Enter => {
                    let effort = options
                        .get(*sel)
                        .filter(|e| e.as_str() != "default")
                        .cloned();
                    let (h, m, p, l) = (*harness, model.clone(), program.clone(), label.clone());
                    let target = Target {
                        harness: h,
                        model: m.clone(),
                        effort: effort.clone(),
                        account: AUTO.into(),
                        program: p.clone(),
                    };
                    let mut accounts: Vec<String> = self
                        .accounts
                        .iter()
                        .filter(|a| a.harness == h && a.logged_in && self.supports(&a.id, &target))
                        .map(|a| a.id.clone())
                        .collect();
                    if accounts.len() > 1 {
                        let cur = self.target();
                        let sel = if cur.harness == h {
                            accounts
                                .iter()
                                .position(|a| *a == cur.account)
                                .map(|i| i + 1)
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        accounts.insert(0, AUTO.to_string());
                        self.overlay = Some(Overlay::AccountPick {
                            harness: h,
                            model: m,
                            label: l,
                            program: p,
                            effort,
                            options: accounts,
                            sel,
                        });
                        return;
                    }
                    self.apply_target(h, m, p, effort);
                    false
                }
                _ => true,
            },
            Overlay::AccountPick {
                harness,
                model,
                program,
                effort,
                options,
                sel,
                ..
            } => match k.code {
                KeyCode::Esc => false,
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    true
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    *sel = (*sel + 1).min(options.len().saturating_sub(1));
                    true
                }
                KeyCode::Enter => {
                    let (h, m, p, e) = (*harness, model.clone(), program.clone(), effort.clone());
                    let account = options.get(*sel).cloned().unwrap_or_else(|| AUTO.into());
                    self.apply_target(h, m, p, e);
                    self.set_account(&account);
                    false
                }
                _ => true,
            },
            Overlay::ProjectChats { project, sel } => {
                let chats = self.project_chats(project);
                match k.code {
                    KeyCode::Esc => false,
                    KeyCode::Up | KeyCode::Char('k') => {
                        *sel = sel.saturating_sub(1);
                        true
                    }
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                        *sel = (*sel + 1).min(chats.len());
                        true
                    }
                    KeyCode::Enter => {
                        let pid = project.clone();
                        match sel.checked_sub(1).and_then(|i| chats.get(i)).cloned() {
                            None => self.choose_project(&pid),
                            Some(tid) => {
                                let f = self.focused;
                                if let Some(p) = self.pane_mut(f) {
                                    p.project = Some(pid.clone());
                                }
                                self.open_thread(&tid);
                                self.focus = Focus::Input;
                            }
                        }
                        false
                    }
                    _ => true,
                }
            }
            Overlay::Projects { query, sel } => {
                let items = self.project_items(&query.text);
                match k.code {
                    KeyCode::Esc => false,
                    KeyCode::Up => {
                        *sel = sel.saturating_sub(1);
                        true
                    }
                    KeyCode::Down | KeyCode::Tab => {
                        *sel = (*sel + 1).min(items.len());
                        true
                    }
                    KeyCode::Enter => match items.get(*sel) {
                        Some(pid) => {
                            let pid = pid.clone();
                            if self.project_chats(&pid).is_empty() {
                                self.choose_project(&pid);
                                false
                            } else {
                                self.overlay = Some(Overlay::ProjectChats {
                                    project: pid,
                                    sel: 0,
                                });
                                return;
                            }
                        }
                        None => {
                            self.overlay = Some(Overlay::AddProject {
                                input: LineInput::with("~/"),
                                error: None,
                            });
                            return;
                        }
                    },
                    _ => {
                        if query.handle(&k) {
                            *sel = 0;
                        }
                        true
                    }
                }
            }
        };
        if self.overlay.is_none() {
            self.overlay = Some(o);
            if !keep {
                self.close();
            }
        }
    }

    pub fn project_items(&self, query: &str) -> Vec<String> {
        let q = query.trim().to_lowercase();
        self.side_items()
            .into_iter()
            .filter_map(|i| match i {
                SideItem::Project(p) => Some(p),
                SideItem::Thread(_) => None,
            })
            .filter(|id| {
                q.is_empty()
                    || self.store.project(id).is_some_and(|p| {
                        p.name.to_lowercase().contains(&q)
                            || p.path.display().to_string().to_lowercase().contains(&q)
                    })
            })
            .collect()
    }

    pub fn context_info(&self, tid: &str) -> Option<(u64, u64)> {
        let th = self.store.threads.get(tid)?;
        let latest = th.bindings.iter().max_by_key(|b| b.used_at);
        let tokens = self
            .runs
            .get(tid)
            .map(|r| r.context)
            .filter(|c| *c > 0)
            .or(latest.map(|b| b.context))
            .filter(|c| *c > 0)?;
        let h = th.target.harness;
        let seen = self
            .runs
            .get(tid)
            .filter(|r| r.harness == h)
            .map(|r| r.window)
            .filter(|w| *w > 0)
            .or(latest.filter(|b| b.harness == h).map(|b| b.window))
            .unwrap_or(0);
        Some((tokens, self.window(tid, h, seen)))
    }

    fn window(&self, tid: &str, h: Harness, seen: u64) -> u64 {
        if h == Harness::Codex {
            return if seen > 0 { seen } else { 258_400 };
        }
        let Some(th) = self.store.threads.get(tid) else {
            return 1_000_000;
        };
        let same = th
            .last_origin()
            .is_some_and(|o| o.harness == h && o.model == th.target.model);
        if seen > 0 && same {
            seen
        } else {
            crate::pricing::claude_window(&self.model_label(h, &th.target.model))
        }
    }

    pub fn pack_at(h: Harness, window: u64) -> u64 {
        match h {
            Harness::Claude => (window * 8 / 10).min(CLAUDE_PACK_AT),
            Harness::Codex => window * 7 / 10,
        }
    }

    pub fn account_label(&self, thread: Option<&str>, target: &Target) -> String {
        let short = |id: &str| id.split_once(':').map_or(id, |x| x.1).to_string();
        if target.account != AUTO {
            return format!("@{}", short(&target.account));
        }
        let used = thread.and_then(|t| {
            self.runs
                .get(t)
                .filter(|r| r.harness == target.harness)
                .map(|r| r.account.clone())
                .or_else(|| {
                    self.store
                        .threads
                        .get(t)
                        .and_then(|th| th.last_origin())
                        .filter(|o| o.harness == target.harness)
                        .map(|o| o.account.clone())
                })
        });
        match used {
            Some(a) if !a.is_empty() => format!("@{} auto", short(&a)),
            _ => "@auto".into(),
        }
    }

    pub fn project_chats(&self, pid: &str) -> Vec<String> {
        let mut chats: Vec<&crate::model::Thread> = self
            .store
            .project(pid)
            .map(|p| {
                p.threads
                    .iter()
                    .filter_map(|t| self.store.threads.get(t))
                    .collect()
            })
            .unwrap_or_default();
        chats.sort_by_key(|t| std::cmp::Reverse(t.updated));
        chats.into_iter().map(|t| t.id.clone()).collect()
    }

    fn set_account(&mut self, account: &str) {
        let Some(tid) = self.current.clone() else {
            self.store.state.settings.default_target.account = account.to_string();
            self.store.save_state();
            return;
        };
        if let Some(th) = self.store.threads.get_mut(&tid) {
            th.target.account = account.to_string();
        }
        self.store.save_thread(&tid);
        let name = if account == AUTO {
            "auto (best available)".to_string()
        } else {
            account
                .split_once(':')
                .map(|x| x.1.to_string())
                .unwrap_or(account.to_string())
        };
        self.toast(format!("Account: {name}"), false);
    }

    pub fn pane_project(&self) -> Option<String> {
        self.thread()
            .map(|t| t.project.clone())
            .or_else(|| self.pane(self.focused).and_then(|p| p.project.clone()))
    }

    fn choose_project(&mut self, pid: &str) {
        let same = self.pane_project().as_deref() == Some(pid);
        let f = self.focused;
        if let Some(p) = self.pane_mut(f) {
            p.project = Some(pid.to_string());
            if !same {
                p.switched = Instant::now();
            }
        }
        if !same {
            self.current = None;
            self.sync_pane();
        }
        self.set_expanded(pid, true);
        self.focus = Focus::Input;
        if let Some(name) = self.store.project(pid).map(|p| p.name.clone()) {
            self.toast(format!("Project: {name}"), false);
        }
    }

    fn open_projects(&mut self) {
        let items = self.project_items("");
        let sel = self
            .pane_project()
            .and_then(|p| items.iter().position(|i| *i == p))
            .unwrap_or(0);
        self.open(Overlay::Projects {
            query: LineInput::default(),
            sel,
        });
    }

    fn picker_current_index(&self) -> usize {
        let t = self.target();
        self.picker_items("")
            .iter()
            .position(|i| i.harness == t.harness && i.model == t.model)
            .unwrap_or(0)
    }

    pub fn models(&self, h: Harness) -> Vec<ModelInfo> {
        let mut out: Vec<ModelInfo> = Vec::new();
        for a in self.accounts.iter().filter(|a| a.harness == h) {
            for m in self.catalog.get(&a.id).into_iter().flatten() {
                match out.iter_mut().find(|x| x.id == m.id) {
                    Some(e) => {
                        for p in &m.programs {
                            if !e.programs.contains(p) {
                                e.programs.push(p.clone());
                            }
                        }
                    }
                    None => out.push(m.clone()),
                }
            }
        }
        if out.is_empty() {
            out = match h {
                Harness::Claude => CLAUDE_MODELS
                    .iter()
                    .map(|(id, label, desc)| ModelInfo {
                        id: id.to_string(),
                        label: label.to_string(),
                        efforts: CLAUDE_EFFORTS.iter().map(|e| e.to_string()).collect(),
                        default: *id == "opus",
                        programs: Vec::new(),
                        description: desc.to_string(),
                    })
                    .collect(),
                Harness::Codex => codex_default_model()
                    .map(|m| {
                        vec![ModelInfo {
                            id: m.clone(),
                            label: m,
                            efforts: Vec::new(),
                            default: true,
                            programs: Vec::new(),
                            description: String::new(),
                        }]
                    })
                    .unwrap_or_default(),
            };
        }
        if h == Harness::Claude {
            let rank = |id: &str| match id {
                "opus" => 0,
                "sonnet" => 1,
                "fable" => 2,
                "haiku" => 3,
                _ if id.contains("mythos") => 4,
                _ => 5,
            };
            out.sort_by_key(|m| rank(&m.id));
        }
        out
    }

    pub fn model_label(&self, h: Harness, id: &str) -> String {
        self.models(h)
            .into_iter()
            .find(|m| m.id == id)
            .map(|m| m.label)
            .unwrap_or_else(|| id.to_string())
    }

    pub fn describe(&self, h: Harness, model: &str) -> String {
        format!(
            "{} {} · {}",
            h.glyph(),
            h.label(),
            self.model_label(h, model)
        )
    }

    pub fn default_model(&self, h: Harness) -> String {
        let models = self.models(h);
        models
            .iter()
            .find(|m| m.default)
            .or(models.first())
            .map(|m| m.id.clone())
            .unwrap_or_else(|| {
                if h == Harness::Claude {
                    "opus".into()
                } else {
                    "gpt-6.3-astra".into()
                }
            })
    }

    pub fn model_efforts(&self, h: Harness, model: &str) -> Vec<String> {
        let found = self
            .models(h)
            .into_iter()
            .find(|m| m.id == model)
            .map(|m| m.efforts)
            .filter(|e| !e.is_empty());
        found.unwrap_or_else(|| match h {
            Harness::Claude => CLAUDE_EFFORTS.iter().map(|s| s.to_string()).collect(),
            Harness::Codex => ["low", "medium", "high", "xhigh"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        })
    }

    fn supports(&self, account: &str, target: &Target) -> bool {
        match self.catalog.get(account) {
            None => true,
            Some(models) => models.iter().any(|m| {
                m.id == target.model
                    && target
                        .program
                        .as_ref()
                        .is_none_or(|p| m.programs.contains(p))
            }),
        }
    }

    fn unsupported(&self, target: &Target) -> Vec<String> {
        let pool: Vec<&Account> = self
            .accounts
            .iter()
            .filter(|a| a.harness == target.harness && a.logged_in)
            .collect();
        let lacking: Vec<String> = pool
            .iter()
            .filter(|a| !self.supports(&a.id, target))
            .map(|a| a.id.clone())
            .collect();
        if lacking.len() == pool.len() {
            Vec::new()
        } else {
            lacking
        }
    }

    pub fn picker_items(&self, query: &str) -> Vec<PickItem> {
        let mut items: Vec<PickItem> = Vec::new();
        for h in Harness::all() {
            let pool: Vec<&Account> = self
                .accounts
                .iter()
                .filter(|a| a.harness == h && a.logged_in)
                .collect();
            for m in self.models(h) {
                let have = pool
                    .iter()
                    .filter(|a| {
                        self.catalog
                            .get(&a.id)
                            .is_some_and(|c| c.iter().any(|x| x.id == m.id))
                    })
                    .count();
                let known = pool
                    .iter()
                    .filter(|a| self.catalog.contains_key(&a.id))
                    .count();
                let detail = if known > 0 && have < known {
                    format!("{have}/{known} accounts")
                } else {
                    m.description.clone()
                };
                items.push(PickItem {
                    harness: h,
                    model: m.id.clone(),
                    label: m.label.clone(),
                    detail,
                    program: None,
                    efforts: m.efforts.clone(),
                });
                for p in &m.programs {
                    let have = pool
                        .iter()
                        .filter(|a| {
                            self.catalog.get(&a.id).is_some_and(|c| {
                                c.iter().any(|x| x.id == m.id && x.programs.contains(p))
                            })
                        })
                        .count();
                    items.push(PickItem {
                        harness: h,
                        model: m.id.clone(),
                        label: format!("{} · {}", m.label, program_label(p)),
                        detail: format!(
                            "access program · {have} account{}",
                            if have == 1 { "" } else { "s" }
                        ),
                        program: Some(p.clone()),
                        efforts: m.efforts.clone(),
                    });
                }
            }
        }
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return items;
        }
        let score = |i: &PickItem| -> Option<u8> {
            let model = i.model.to_lowercase();
            let label = i.label.to_lowercase();
            let all = format!("{} {} {}", i.harness.label(), model, label);
            if model == q {
                Some(0)
            } else if model.starts_with(&q)
                || label.starts_with(&q)
                || label.split_whitespace().any(|w| w.starts_with(&q))
            {
                Some(1)
            } else if all.contains(&q) {
                Some(2)
            } else {
                None
            }
        };
        let mut scored: Vec<(u8, PickItem)> = items
            .into_iter()
            .filter_map(|i| score(&i).map(|s| (s, i)))
            .collect();
        scored.sort_by_key(|(s, i)| (i.harness != Harness::Claude, *s));
        let mut out: Vec<PickItem> = scored.into_iter().map(|(_, i)| i).collect();
        let raw = query.trim();
        if !out.iter().any(|i| i.model == raw) && !raw.contains(' ') {
            for h in Harness::all() {
                out.push(PickItem {
                    harness: h,
                    model: raw.to_string(),
                    label: raw.to_string(),
                    detail: "custom model".into(),
                    program: None,
                    efforts: self.model_efforts(h, raw),
                });
            }
        }
        out
    }

    fn open_effort(&mut self, it: &PickItem) {
        self.choose_effort(it);
        self.closing = false;
        self.overlay_t = Tween::new(0.0);
        self.overlay_t.to(1.0, 200);
    }

    pub fn choose_effort(&mut self, it: &PickItem) {
        let mut options = vec!["default".to_string()];
        options.extend(if it.efforts.is_empty() {
            self.model_efforts(it.harness, &it.model)
        } else {
            it.efforts.clone()
        });
        let cur = self.target();
        let sel = cur
            .effort
            .as_ref()
            .and_then(|e| options.iter().position(|o| o == e))
            .unwrap_or(0);
        self.overlay = Some(Overlay::Effort {
            harness: it.harness,
            model: it.model.clone(),
            label: it.label.clone(),
            program: it.program.clone(),
            options,
            sel,
        });
        if self.closing || !self.overlay_t.active() && self.overlay_t.value() < 0.5 {
            self.closing = false;
            self.overlay_t = Tween::new(0.0);
            self.overlay_t.to(1.0, 200);
        }
    }

    fn apply_target(
        &mut self,
        h: Harness,
        model: String,
        program: Option<String>,
        effort: Option<String>,
    ) {
        self.set_model(h, model);
        match self.current.clone() {
            Some(tid) => {
                if let Some(th) = self.store.threads.get_mut(&tid) {
                    th.target.program = program;
                    th.target.effort = effort;
                    self.store.state.settings.default_target = th.target.clone();
                }
                self.store.save_thread(&tid);
                self.store.save_state();
            }
            None => {
                self.store.state.settings.default_target.program = program;
                self.store.state.settings.default_target.effort = effort;
                self.store.save_state();
            }
        }
    }

    fn set_model(&mut self, h: Harness, model: String) {
        let Some(tid) = self.current.clone() else {
            self.store.state.settings.default_target.harness = h;
            self.store.state.settings.default_target.model = model;
            self.store.save_state();
            self.set_accent(h);
            return;
        };
        let th = self.store.threads.get_mut(&tid).unwrap();
        let changed_harness = th.target.harness != h;
        th.target.harness = h;
        th.target.model = model.clone();
        if changed_harness {
            th.target.program = None;
            if th.target.account != AUTO {
                th.target.account = AUTO.into();
            }
        }
        let (effort, h, m) = (
            th.target.effort.clone(),
            th.target.harness,
            th.target.model.clone(),
        );
        let keep = effort.filter(|e| self.model_efforts(h, &m).contains(e));
        let th = self.store.threads.get_mut(&tid).unwrap();
        th.target.effort = keep;
        self.store.state.settings.default_target = th.target.clone();
        self.store.save_thread(&tid);
        self.store.save_state();
        self.set_accent(h);
        let note = if changed_harness && self.thread().is_some_and(|t| t.conversational_len() > 0) {
            " · full context moves over on the next message"
        } else {
            ""
        };
        self.toast(format!("{}{note}", self.describe(h, &model)), false);
    }

    fn cycle_effort(&mut self) {
        let Some(tid) = self.current.clone() else {
            return;
        };
        let target = self.store.threads[&tid].target.clone();
        let options = self.model_efforts(target.harness, &target.model);
        let next = match &target.effort {
            None => options.first().cloned(),
            Some(cur) => {
                let i = options.iter().position(|o| o == cur);
                i.and_then(|i| options.get(i + 1).cloned())
            }
        };
        let th = self.store.threads.get_mut(&tid).unwrap();
        th.target.effort = next.clone();
        self.store.save_thread(&tid);
        self.toast(
            format!("Effort: {}", next.unwrap_or_else(|| "default".into())),
            false,
        );
    }

    fn cycle_permission(&mut self) {
        let Some(tid) = self.current.clone() else {
            return;
        };
        let th = self.store.threads.get_mut(&tid).unwrap();
        th.permission = th.permission.next();
        let p = th.permission;
        self.store.state.settings.permission = p;
        self.store.save_thread(&tid);
        self.store.save_state();
        self.toast(
            format!("Permission mode: {}", p.label()),
            p == crate::model::Permission::Yolo,
        );
    }

    fn pin_account(&mut self, account: Option<&Account>) {
        let Some(tid) = self.current.clone() else {
            return;
        };
        let default_model = account
            .map(|a| self.default_model(a.harness))
            .unwrap_or_default();
        let th = self.store.threads.get_mut(&tid).unwrap();
        match account {
            Some(a) => {
                if !a.logged_in {
                    self.toast(
                        format!("{} is not logged in · press l to log in", a.id),
                        true,
                    );
                    return;
                }
                th.target.account = a.id.clone();
                if th.target.harness != a.harness {
                    th.target.harness = a.harness;
                    th.target.model = default_model;
                    th.target.effort = None;
                    th.target.program = None;
                }
                let h = th.target.harness;
                self.set_accent(h);
                self.toast(format!("Account pinned: {}", a.id), false);
            }
            None => {
                th.target.account = AUTO.into();
                self.toast("Account: auto (best available account is picked)", false);
            }
        }
        self.store.save_thread(&tid);
    }

    fn begin_login(&mut self, account: &str, created: Option<PathBuf>) {
        let Some(a) = self.accounts.iter().find(|a| a.id == account).cloned() else {
            if let Some(dir) = created {
                self.toast(format!("{} created", dir.display()), false);
            }
            return;
        };
        let (program, args, env, env_remove, banner) = match a.harness {
            Harness::Claude => {
                let mut env = vec![(
                    "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG".to_string(),
                    "1".to_string(),
                )];
                let mut rm = Vec::new();
                if a.default_home {
                    rm.push("CLAUDE_CONFIG_DIR".to_string());
                } else {
                    env.push(("CLAUDE_CONFIG_DIR".into(), a.home.display().to_string()));
                }
                (
                    self.claude_bin.clone(),
                    vec!["auth".into(), "login".into()],
                    env,
                    rm,
                    format!("✻ claude · log in to {}", a.name),
                )
            }
            Harness::Codex => (
                self.codex.bin.clone(),
                vec!["login".into()],
                vec![("CODEX_HOME".into(), a.home.display().to_string())],
                Vec::new(),
                format!("⬡ codex · log in to {}", a.name),
            ),
        };
        self.suspend = Some(Suspend {
            program,
            args,
            env,
            env_remove,
            cwd: None,
            banner,
            account: a.id,
        });
    }

    pub fn after_login(&mut self, account: &str) {
        self.accounts = merge_accounts(std::mem::take(&mut self.accounts));
        let a = self.accounts.iter().find(|a| a.id == account).cloned();
        if let Some(a) = a {
            if a.logged_in {
                self.toast(format!("{} logged in", a.id), false);
            } else {
                self.toast(format!("{} still looks logged out", a.id), true);
            }
            if a.harness == Harness::Codex {
                let hub = self.codex.clone();
                tokio::spawn(async move {
                    hub.forget(&a.id).await;
                    if let Ok(c) = hub.get(&a.id, &a.home).await {
                        c.refresh_meta(true).await;
                    }
                });
            }
        }
        self.refresh_usage();
        self.cache.clear();
        self.dirty = true;
    }

    fn delete_thread(&mut self, id: &str) {
        if self.runs.contains_key(id) {
            self.interrupt(id);
            self.runs.remove(id);
        }
        self.claude.remove(id);
        self.background.remove(id);
        self.perms.retain(|p| p.0 != id);
        self.store.delete_thread(id);
        self.cache.retain(|k, _| !k.starts_with(id));
        if self.current.as_deref() == Some(id) {
            self.current = None;
        }
        for p in &mut self.panes {
            if p.thread.as_deref() == Some(id) {
                p.thread = None;
            }
        }
        let n = self.side_items().len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
        self.toast("Chat deleted", false);
    }

    fn submit(&mut self) {
        if self.editor.is_empty() {
            return;
        }
        let raw = self.editor.text();
        if raw.starts_with('/') && !raw.contains('\n') && self.run_command(&raw) {
            self.editor.take();
            self.palette_refresh();
            return;
        }
        if !self.attaching.is_empty() {
            self.toast("Still reading the attachment…", false);
            return;
        }
        let tid = match self.current.clone() {
            Some(t) => t,
            None => {
                let Some(project) = self.selected_project() else {
                    self.toast("Add a project first (Ctrl+O)", true);
                    self.open(Overlay::AddProject {
                        input: LineInput::with("~/"),
                        error: None,
                    });
                    return;
                };
                let Some(t) = self.store.new_thread(&project) else {
                    return;
                };
                self.open_thread(&t);
                t
            }
        };
        let text = attach::expand(&self.editor.take(), &self.markers);
        self.palette_refresh();
        if let Some(run) = self.runs.get_mut(&tid) {
            run.queue.push_back(text);
            self.toast("Message queued · sent when the turn ends", false);
            return;
        }
        self.send_user(&tid, text);
    }

    fn send_user(&mut self, tid: &str, text: String) {
        let th = self.store.threads.get_mut(tid).unwrap();
        if th.conversational_len() == 0 {
            th.title = one_line(&attach::display(&text), 48);
        }
        th.messages.push(Message::user(text.clone()));
        th.updated = now();
        self.store.save_thread(tid);
        if let Some(s) = self.scrolls.get_mut(tid) {
            s.follow = true;
            s.offset.target = 0.0;
        }
        self.start_turn(tid, text, Vec::new(), false, VecDeque::new());
    }

    fn notice(&mut self, tid: &str, text: String, before_last_user: bool) {
        if let Some(th) = self.store.threads.get_mut(tid) {
            let m = Message::notice(text);
            let pos = if before_last_user {
                th.messages
                    .iter()
                    .rposition(|m| m.role == Role::User)
                    .unwrap_or(th.messages.len())
            } else {
                th.messages.len()
            };
            th.messages.insert(pos, m);
            self.store.save_thread(tid);
        }
    }

    fn start_turn(
        &mut self,
        tid: &str,
        prompt: String,
        excluded: Vec<String>,
        fresh: bool,
        queue: VecDeque<String>,
    ) {
        let Some(th) = self.store.threads.get(tid).cloned() else {
            return;
        };
        let Some(project) = self.store.project_of(tid).cloned() else {
            return;
        };
        let target = th.target.clone();
        let auto = target.account == AUTO;
        let picked = if auto {
            let mut skip = excluded.clone();
            skip.extend(self.unsupported(&target));
            let threshold = self.store.state.settings.limit_threshold;
            let live = self
                .claude
                .get(tid)
                .filter(|r| target.harness == Harness::Claude && r.alive())
                .map(|r| r.key.account.clone());
            let last = th
                .bindings
                .iter()
                .filter(|b| b.harness == target.harness)
                .max_by_key(|b| b.used_at)
                .map(|b| b.account.clone());
            live.or(last)
                .filter(|id| !skip.contains(id))
                .filter(|id| {
                    self.accounts
                        .iter()
                        .any(|a| a.id == *id && accounts::usable(a, threshold))
                })
                .or_else(|| {
                    accounts::pick(
                        &self.accounts,
                        target.harness,
                        threshold,
                        &skip,
                        &self.busy(),
                    )
                })
        } else {
            Some(target.account.clone())
        };
        let Some(acct) = picked.and_then(|id| self.accounts.iter().find(|a| a.id == id).cloned())
        else {
            let none = !self
                .accounts
                .iter()
                .any(|a| a.harness == target.harness && a.logged_in);
            if none && self.overlay.is_none() && self.current.as_deref() == Some(tid) {
                let sel = self.account_row(None, target.harness);
                self.open(Overlay::Accounts { sel });
            }
            self.notice(
                tid,
                format!(
                    "✗ No usable {} account · add one or log in with Alt+A",
                    target.harness.label()
                ),
                false,
            );
            return;
        };
        if !acct.logged_in {
            self.notice(
                tid,
                format!("✗ {} is not logged in · Alt+A → l", acct.id),
                false,
            );
            return;
        }
        let prior_len = th.conversational_len().saturating_sub(1);
        let prior = transfer::conversational(&th.messages, prior_len);
        let last_origin = th.last_origin().cloned();
        self.generation += 1;
        let generation = self.generation;
        let mut run = Run {
            prompt: prompt.clone(),
            account: acct.id.clone(),
            auto,
            harness: target.harness,
            model: target.model.clone(),
            generation,
            native: None,
            blocks: Vec::new(),
            partial: None,
            tool_live: HashMap::new(),
            started: Instant::now(),
            interrupted: None,
            excluded,
            queue,
            steered: Vec::new(),
            floor: None,
            cost: None,
            label: self.model_label(target.harness, &target.model),
            context: 0,
            window: 0,
            tally: Tally::default(),
        };
        run.tally.limit_from = self.limit_baseline(&run.account);
        let mut packed: Option<(transfer::PackStats, u64, bool, u64)> = None;
        self.repack_next.remove(tid);
        let transferred = match target.harness {
            Harness::Claude => {
                let homes: Vec<PathBuf> = self
                    .accounts
                    .iter()
                    .filter(|a| a.harness == Harness::Claude)
                    .map(|a| a.home.clone())
                    .collect();
                let candidate = if fresh {
                    None
                } else {
                    th.bindings
                        .iter()
                        .filter(|b| b.harness == Harness::Claude && b.synced == prior_len)
                        .find(|b| {
                            transfer::ensure_claude_session(
                                &acct.home,
                                &homes,
                                &project.path,
                                &b.native_id,
                            )
                        })
                        .cloned()
                };
                let repack = candidate
                    .as_ref()
                    .and_then(|b| self.repack_mode(tid, b, Harness::Claude, Some(&acct.id)));
                let reuse = if repack.is_some() {
                    None
                } else {
                    candidate.clone()
                };
                let pack = if !self.store.state.settings.lossless {
                    Pack::OFF
                } else {
                    repack.unwrap_or(Pack::LIGHT)
                };
                let half = App::pack_at(Harness::Claude, self.window(tid, Harness::Claude, 0)) / 2;
                let fit = if repack == Some(Pack::DEEP) {
                    CLAUDE_PACK_TO.min(half)
                } else {
                    half
                };
                let (session, resume, transferred) = match reuse {
                    Some(b) => (b.native_id, true, false),
                    None if prior.is_empty() => (new_id(), false, false),
                    None => match transfer::write_claude_session(
                        &acct.home,
                        &project.path,
                        &prior,
                        &self.claude_version,
                        pack,
                        fit,
                    ) {
                        Ok((s, stats, tokens)) => {
                            packed = Some((
                                stats,
                                candidate.as_ref().map(|b| b.context).unwrap_or(0),
                                repack.is_some(),
                                tokens,
                            ));
                            (s, true, repack.is_none())
                        }
                        Err(e) => {
                            self.notice(
                                tid,
                                format!("✗ Could not carry the context over: {e}"),
                                false,
                            );
                            return;
                        }
                    },
                };
                let key = RunnerKey {
                    account: acct.id.clone(),
                    model: target.model.clone(),
                    effort: target.effort.clone(),
                    permission: th.permission,
                    session: session.clone(),
                };
                let reusable = self
                    .claude
                    .get(tid)
                    .is_some_and(|r| r.alive() && r.key == key);
                if reusable {
                    run.generation = self.claude_generation(tid).unwrap_or(generation);
                } else {
                    if self.claude.remove(tid).is_some() {
                        self.drop_background(tid, "the chat moved to another account or model");
                    }
                    let spec = ClaudeSpec {
                        bin: self.claude_bin.clone(),
                        home: acct.home.clone(),
                        default_home: acct.default_home,
                        cwd: project.path.clone(),
                        model: target.model.clone(),
                        effort: target.effort.clone(),
                        permission: th.permission,
                        resume,
                        session: session.clone(),
                        mcp: self
                            .store
                            .state
                            .settings
                            .lossless
                            .then(crate::mcp::claude_config),
                    };
                    match claude::spawn(spec, key, tid.to_string(), generation, self.bus.clone()) {
                        Ok(r) => {
                            self.claude.insert(tid.to_string(), r);
                            self.claude_generations.insert(tid.to_string(), generation);
                        }
                        Err(e) => {
                            self.notice(tid, format!("✗ {e}"), false);
                            return;
                        }
                    }
                }
                self.store.own(&session);
                run.native = Some(session);
                if let Some(r) = self.claude.get(tid) {
                    r.send(RunnerCmd::Prompt(prompt.clone()));
                }
                transferred
            }
            Harness::Codex => {
                let candidate = if fresh {
                    None
                } else {
                    th.bindings
                        .iter()
                        .find(|b| {
                            b.harness == Harness::Codex
                                && b.account == acct.id
                                && b.synced == prior_len
                        })
                        .cloned()
                };
                let repack = candidate
                    .as_ref()
                    .and_then(|b| self.repack_mode(tid, b, Harness::Codex, None));
                let reuse = if repack.is_some() {
                    None
                } else {
                    candidate.as_ref().map(|b| b.native_id.clone())
                };
                let pack = if !self.store.state.settings.lossless {
                    Pack::OFF
                } else {
                    repack.unwrap_or(Pack::LIGHT)
                };
                let fresh_thread = reuse.is_none() && !prior.is_empty();
                let transferred = fresh_thread && repack.is_none();
                let window = candidate
                    .as_ref()
                    .map(|b| b.window)
                    .filter(|w| *w > 0)
                    .unwrap_or(258_400);
                let fit = App::pack_at(Harness::Codex, window) / 2;
                let inject = if fresh_thread {
                    let (items, stats, tokens) = transfer::codex_fit(&prior, pack, fit);
                    packed = Some((
                        stats,
                        candidate.as_ref().map(|b| b.context).unwrap_or(0),
                        repack.is_some(),
                        tokens,
                    ));
                    items
                } else {
                    Vec::new()
                };
                let turn = CodexTurn {
                    thread: tid.to_string(),
                    cwd: project.path.clone(),
                    model: target.model.clone(),
                    effort: target.effort.clone(),
                    permission: th.permission,
                    resume: reuse,
                    inject,
                    prompt: prompt.clone(),
                    mcp: {
                        let mut cfg = if self.store.state.settings.lossless {
                            crate::mcp::codex_config()
                        } else {
                            serde_json::json!({})
                        };
                        if let Some(p) = &target.program {
                            cfg["cyber_access_program"] = serde_json::json!(snake(p));
                        }
                        (cfg.as_object().is_some_and(|o| !o.is_empty())).then_some(cfg)
                    },
                };
                run.generation = 0;
                let hub = self.codex.clone();
                let bus = self.bus.clone();
                let home = acct.home.clone();
                let account = acct.id.clone();
                let thread = tid.to_string();
                tokio::spawn(async move {
                    let res = match hub.get(&account, &home).await {
                        Ok(c) => c.run_turn(turn).await,
                        Err(e) => Err(e),
                    };
                    if let Err(e) = res {
                        let _ = bus.send(AppMsg::Harness {
                            thread,
                            generation: 0,
                            ev: HarnessEvent::Done {
                                error: Some(e.to_string()),
                                rate_limited: false,
                                cost: None,
                            },
                        });
                    }
                });
                transferred
            }
        };
        let now_desc = self.describe(target.harness, &target.model);
        let n = prior.len();
        let archive = packed
            .filter(|p| p.0.saved())
            .map(|(st, _, _, _)| {
                let mut parts = Vec::new();
                if st.archived > 0 {
                    parts.push(format!("{} items", st.archived));
                }
                if st.deduped > 0 {
                    parts.push(format!("{} duplicates", st.deduped));
                }
                format!(
                    " · {} archived ({}) · retrievable byte-for-byte with recall",
                    crate::vault::human_bytes(st.bytes),
                    parts.join(", ")
                )
            })
            .unwrap_or_default();
        if let Some((_, before, true, after)) = packed {
            let was = if before > 0 {
                format!(
                    " · {} → ~{} tokens",
                    crate::model::fmt_tokens(before),
                    crate::model::fmt_tokens(after)
                )
            } else {
                format!(" · ~{} tokens", crate::model::fmt_tokens(after))
            };
            self.notice(tid, format!("♻ repacked losslessly{was}{archive}"), true);
        } else if transferred {
            let size = packed
                .map(|p| format!(" (~{} tokens)", crate::model::fmt_tokens(p.3)))
                .unwrap_or_default();
            let from = last_origin
                .as_ref()
                .map(|o| {
                    let name = o.label.as_deref().unwrap_or(&o.model);
                    format!("{} → ", self.describe(o.harness, name))
                })
                .unwrap_or_default();
            self.notice(
                tid,
                format!(
                    "⇄ {from}{now_desc} · {n} messages of context carried over in full{size}{archive}"
                ),
                true,
            );
        } else if let Some(o) = last_origin
            && (o.harness != target.harness || o.model != target.model)
        {
            self.notice(
                tid,
                format!(
                    "↺ {} → {now_desc} · same session continues",
                    self.describe(o.harness, o.label.as_deref().unwrap_or(&o.model))
                ),
                true,
            );
        }
        if packed.is_some() {
            run.floor = Some(0);
        }
        self.runs.insert(tid.to_string(), run);
        if let Some(th) = self.store.threads.get_mut(tid) {
            th.updated = now();
        }
        self.store.save_thread(tid);
    }

    fn repack_mode(
        &self,
        tid: &str,
        b: &crate::model::Binding,
        h: Harness,
        account: Option<&str>,
    ) -> Option<Pack> {
        if !self.store.state.settings.lossless {
            return None;
        }
        if self.repack_next.contains(tid) {
            return Some(Pack::DEEP);
        }
        let hot = App::pack_at(h, self.window(tid, h, b.window));
        let cold_after = match h {
            Harness::Claude => 3_600i64,
            Harness::Codex => 1_800i64,
        };
        if b.context >= hot
            && (b.packer < crate::model::PACKER || b.context >= b.floor + b.floor / 2)
        {
            return Some(Pack::DEEP);
        }
        let idle = b.used_at > 0 && now() - b.used_at > cold_after;
        let moved = account.is_some_and(|a| a != b.account);
        if (idle || moved) && b.context >= 60_000 {
            return Some(Pack::FOLD);
        }
        None
    }

    fn claude_generation(&self, tid: &str) -> Option<u64> {
        self.claude_generations.get(tid).copied()
    }

    fn interrupt(&mut self, tid: &str) {
        let Some(run) = self.runs.get_mut(tid) else {
            return;
        };
        if run.interrupted.is_some() {
            if run.harness == Harness::Claude {
                self.claude.remove(tid);
            }
            return;
        }
        run.interrupted = Some(Instant::now());
        run.queue.clear();
        match run.harness {
            Harness::Claude => {
                if let Some(r) = self.claude.get(tid) {
                    r.send(RunnerCmd::Interrupt);
                }
            }
            Harness::Codex => {
                let hub = self.codex.clone();
                let account = run.account.clone();
                let thread = tid.to_string();
                tokio::spawn(async move {
                    if let Some(c) = hub.existing(&account).await {
                        c.interrupt(&thread).await;
                    }
                });
            }
        }
        self.toast("Stopping…", false);
    }

    fn decide(&mut self, d: Decision) {
        let idx = self
            .perms
            .iter()
            .position(|p| Some(&p.0) == self.current.as_ref())
            .unwrap_or(0);
        if idx >= self.perms.len() {
            self.close();
            return;
        }
        let (tid, req) = self.perms.remove(idx);
        match req.key {
            PermKey::Claude { request_id } => {
                if let Some(r) = self.claude.get(&tid) {
                    r.send(RunnerCmd::Reply {
                        request_id,
                        decision: d,
                        input: req.input,
                        suggestions: req.suggestions,
                    });
                }
            }
            PermKey::Codex { account, rpc_id } => {
                let hub = self.codex.clone();
                tokio::spawn(async move {
                    if let Some(c) = hub.existing(&account).await {
                        c.decide(rpc_id, d);
                    }
                });
            }
        }
        if !self
            .perms
            .iter()
            .any(|p| Some(&p.0) == self.current.as_ref())
        {
            self.close();
        }
    }

    fn on_harness(&mut self, tid: &str, generation: u64, ev: HarnessEvent) {
        if let HarnessEvent::Session { native_id, .. } = &ev {
            self.store.own(native_id);
        }
        if let HarnessEvent::Spend { model, spend } = &ev {
            if let Some(th) = self.store.threads.get_mut(tid) {
                th.stats.add(model, spend);
            }
            if let Some(run) = self.runs.get_mut(tid)
                && (run.generation == 0 || generation == run.generation)
            {
                run.tally.billed.add(spend);
                run.tally.billed_n += 1;
                if run.harness == Harness::Codex {
                    run.tally.est = 0;
                }
            }
            if !self.runs.contains_key(tid) {
                self.store.save_thread(tid);
            }
            return;
        }
        if let HarnessEvent::Exited { .. } = &ev
            && self.claude_generation(tid) == Some(generation)
            && self.claude.get(tid).is_some_and(|r| !r.alive())
        {
            self.claude.remove(tid);
            self.drop_background(tid, "the Claude process exited");
        }
        let live = generation == 0
            || (self.claude_generation(tid) == Some(generation) && self.claude.contains_key(tid));
        match &ev {
            HarnessEvent::Background(tasks) => {
                if live {
                    if tasks.is_empty() {
                        self.background.remove(tid);
                    } else {
                        self.background.insert(tid.to_string(), tasks.clone());
                    }
                    self.dirty = true;
                }
                return;
            }
            HarnessEvent::TaskDone { id, status } => {
                let task = self
                    .background
                    .get(tid)
                    .and_then(|l| l.iter().find(|t| t.id == *id))
                    .cloned();
                if let Some(task) = task {
                    let (mark, word) = match status.as_str() {
                        "completed" => ("✓", "finished"),
                        "failed" => ("✗", "failed"),
                        _ => ("■", "stopped"),
                    };
                    self.notice(
                        tid,
                        format!(
                            "{mark} Background task {word}: {}",
                            one_line(&task.description, 70)
                        ),
                        false,
                    );
                    self.store.save_thread(tid);
                }
                return;
            }
            HarnessEvent::TextDelta { .. }
            | HarnessEvent::ThinkingDelta { .. }
            | HarnessEvent::Commit { .. }
            | HarnessEvent::ToolStart { .. }
                if live && generation != 0 && !self.runs.contains_key(tid) =>
            {
                self.adopt_turn(tid, generation);
            }
            _ => {}
        }
        let Some(run) = self.runs.get_mut(tid) else {
            return;
        };
        if run.generation != 0 && generation != run.generation {
            return;
        }
        let mut finish: Option<(Option<String>, bool)> = None;
        match ev {
            HarnessEvent::Compacted => {
                if self.store.state.settings.lossless {
                    self.repack_next.insert(tid.to_string());
                    let note = "⚠ the CLI ran its own (lossy) summary compaction · the next message rebuilds the full history losslessly";
                    if let Some(th) = self.store.threads.get_mut(tid) {
                        th.messages.push(Message::notice(note.into()));
                    }
                    self.store.save_thread(tid);
                }
            }
            HarnessEvent::Context { tokens, window } => {
                if tokens > 0 {
                    run.context = tokens;
                    if run.floor == Some(0) {
                        run.floor = Some(tokens);
                    }
                }
                if let Some(w) = window {
                    run.window = w;
                }
            }
            HarnessEvent::Session { native_id, model } => {
                run.native = Some(native_id);
                if let Some(m) = model
                    && run.harness == Harness::Claude
                {
                    run.model = short_model(&m, &run.model);
                }
            }
            HarnessEvent::TextDelta { item, text } | HarnessEvent::ThinkingDelta { item, text }
                if text.is_empty() =>
            {
                let _ = item;
            }
            HarnessEvent::TextDelta { item, text } => {
                run.tally.est += text.chars().count() as u64;
                append_partial(run, PartialKind::Text, item, &text)
            }
            HarnessEvent::ThinkingDelta { item, text } => {
                run.tally.est += text.chars().count() as u64;
                append_partial(run, PartialKind::Thinking, item, &text)
            }
            HarnessEvent::Request { model, usage } => {
                let t = &mut run.tally;
                let spend = crate::pricing::claude_spend(&model, &usage);
                t.requests += 1;
                t.model = model;
                t.req_out = spend.output;
                t.est = 0;
                t.live.add(&spend);
            }
            HarnessEvent::Produced { tokens } => {
                let t = &mut run.tally;
                let extra = tokens.saturating_sub(t.req_out);
                if extra > 0 {
                    t.live.add(&crate::pricing::claude_spend(
                        &t.model,
                        &serde_json::json!({ "output_tokens": extra }),
                    ));
                }
                t.req_out = t.req_out.max(tokens);
                t.est = 0;
            }
            HarnessEvent::Drafting { chars } => run.tally.est += chars as u64,
            HarnessEvent::Commit { item, block } => {
                let partial = run.partial.take();
                let block = match block {
                    Block::Thinking { text } if text.trim().is_empty() => {
                        let fallback = partial
                            .as_ref()
                            .filter(|p| p.kind == PartialKind::Thinking)
                            .map(|p| p.text.clone());
                        Block::Thinking {
                            text: fallback.unwrap_or_default(),
                        }
                    }
                    b => b,
                };
                if let Some(p) = partial {
                    let same = match (&block, p.kind) {
                        (Block::Text { .. }, PartialKind::Text)
                        | (Block::Thinking { .. }, PartialKind::Thinking) => {
                            item.is_none() || p.item == item
                        }
                        _ => false,
                    };
                    if !same {
                        run.partial = Some(p);
                        run.commit_partial();
                    }
                }
                let keep = match &block {
                    Block::Text { text } | Block::Thinking { text } => !text.trim().is_empty(),
                    _ => true,
                };
                if keep {
                    run.blocks.push(block);
                }
            }
            HarnessEvent::ToolStart { id, name, input }
                if name.ends_with("recall")
                    && (name.contains("thinkingcode") || name.contains("astrocode")) =>
            {
                run.commit_partial();
                run.blocks.push(Block::Tool {
                    id,
                    name,
                    input,
                    output: None,
                    is_error: false,
                });
                if let Some(th) = self.store.threads.get_mut(tid) {
                    th.stats.recalls += 1;
                }
            }
            HarnessEvent::ToolStart { id, name, input } => {
                run.commit_partial();
                if !run
                    .blocks
                    .iter()
                    .any(|b| matches!(b, Block::Tool { id: x, .. } if *x == id))
                {
                    run.blocks.push(Block::Tool {
                        id,
                        name,
                        input,
                        output: None,
                        is_error: false,
                    });
                }
            }
            HarnessEvent::ToolOutput { id, delta } => {
                let e = run.tool_live.entry(id).or_default();
                e.push_str(&delta);
                if e.len() > 64_000 {
                    let cut = e.len() - 48_000;
                    let at = (cut..e.len())
                        .find(|i| e.is_char_boundary(*i))
                        .unwrap_or(e.len());
                    e.drain(..at);
                }
            }
            HarnessEvent::ToolEnd {
                id,
                output,
                is_error,
            } => {
                run.tool_live.remove(&id);
                let found = run.blocks.iter_mut().find_map(|b| match b {
                    Block::Tool {
                        id: x,
                        output: o,
                        is_error: e,
                        ..
                    } if *x == id => Some((o, e)),
                    _ => None,
                });
                match found {
                    Some((o, e)) => {
                        *o = Some(output);
                        *e = is_error;
                    }
                    None => run.blocks.push(Block::Tool {
                        id,
                        name: "tool".into(),
                        input: serde_json::Value::Null,
                        output: Some(output),
                        is_error,
                    }),
                }
            }
            HarnessEvent::Permission(req) => {
                let title = self
                    .store
                    .threads
                    .get(tid)
                    .map(|t| t.title.clone())
                    .unwrap_or_default();
                self.perms.push((tid.to_string(), req));
                if self.current.as_deref() == Some(tid) {
                    self.open(Overlay::Approval);
                } else {
                    self.toast(
                        format!("⚑ \"{}\" is waiting for approval", one_line(&title, 30)),
                        false,
                    );
                }
            }
            HarnessEvent::Usage(u) => {
                let account = run.account.clone();
                if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account) {
                    a.usage.merge(u);
                    a.sync_bars();
                }
                self.settle_limits(&account);
            }
            HarnessEvent::Spend { .. }
            | HarnessEvent::Background(_)
            | HarnessEvent::TaskDone { .. } => {}
            HarnessEvent::Warn(w) => self.toast(one_line(&w, 90), false),
            HarnessEvent::Done {
                error,
                rate_limited,
                cost,
            } => {
                run.cost = cost;
                finish = Some((error, rate_limited));
            }
            HarnessEvent::Exited { error } => {
                finish = Some((
                    Some(error.unwrap_or_else(|| "the process exited unexpectedly".into())),
                    false,
                ));
            }
        }
        if let Some((error, limited)) = finish {
            self.finalize(tid, error, limited);
        }
    }

    fn adopt_turn(&mut self, tid: &str, generation: u64) {
        let Some(key) = self.claude.get(tid).map(|r| r.key.clone()) else {
            return;
        };
        let mut run = Run {
            prompt: String::new(),
            account: key.account.clone(),
            auto: false,
            harness: Harness::Claude,
            model: key.model.clone(),
            generation,
            native: Some(key.session.clone()),
            blocks: Vec::new(),
            partial: None,
            tool_live: HashMap::new(),
            started: Instant::now(),
            interrupted: None,
            excluded: Vec::new(),
            queue: VecDeque::new(),
            steered: Vec::new(),
            floor: None,
            cost: None,
            label: self.model_label(Harness::Claude, &key.model),
            context: 0,
            window: 0,
            tally: Tally::default(),
        };
        run.tally.limit_from = self.limit_baseline(&run.account);
        self.claude_idle.remove(tid);
        self.runs.insert(tid.to_string(), run);
        self.chat_pending = true;
    }

    fn take_queued(&mut self) -> bool {
        let Some(text) = self
            .current
            .as_ref()
            .and_then(|t| self.runs.get_mut(t))
            .and_then(|r| r.queue.pop_back())
        else {
            return false;
        };
        self.editor.insert_str(&text);
        self.palette_refresh();
        true
    }

    fn drop_background(&mut self, tid: &str, why: &str) {
        if let Some(list) = self.background.remove(tid)
            && !list.is_empty()
        {
            let what = if list.len() == 1 {
                format!("Background task \"{}\"", one_line(&list[0].description, 50))
            } else {
                format!("{} background tasks", list.len())
            };
            self.notice(tid, format!("■ {what} stopped: {why}"), false);
        }
    }

    fn send_now(&mut self) {
        let Some(tid) = self.current.clone() else {
            return;
        };
        if !self.runs.contains_key(&tid) {
            return self.submit();
        }
        if !self.attaching.is_empty() {
            self.toast("Still reading the attachment…", false);
            return;
        }
        let typed =
            (!self.editor.is_empty()).then(|| attach::expand(&self.editor.take(), &self.markers));
        self.palette_refresh();
        let run = self.runs.get_mut(&tid).unwrap();
        let mut texts: Vec<String> = run.queue.drain(..).collect();
        texts.extend(typed);
        if texts.is_empty() {
            self.toast("Nothing to send · type a message first", false);
            return;
        }
        let text = texts.join("\n\n");
        if run.interrupted.is_some() {
            run.queue.push_back(text);
            self.toast("Stopping the turn · the message is queued", false);
            return;
        }
        let at = run.blocks.len() + usize::from(run.partial.is_some());
        run.steered.push((at, text.clone()));
        let (harness, account) = (run.harness, run.account.clone());
        if let Some(s) = self.scrolls.get_mut(&tid) {
            s.follow = true;
            s.offset.target = 0.0;
        }
        self.chat_pending = true;
        match harness {
            Harness::Claude => match self.claude.get(&tid) {
                Some(r) => r.send(RunnerCmd::Prompt(text)),
                None => {
                    let _ = self.bus.send(AppMsg::SteerFailed { thread: tid, text });
                }
            },
            Harness::Codex => {
                let hub = self.codex.clone();
                let bus = self.bus.clone();
                tokio::spawn(async move {
                    let sent = match hub.existing(&account).await {
                        Some(c) => c.steer(&tid, &text).await.is_ok(),
                        None => false,
                    };
                    if !sent {
                        let _ = bus.send(AppMsg::SteerFailed { thread: tid, text });
                    }
                });
            }
        }
    }

    fn finalize(&mut self, tid: &str, error: Option<String>, rate_limited: bool) {
        let Some(mut run) = self.runs.remove(tid) else {
            return;
        };
        run.commit_partial();
        self.claude_idle.insert(tid.to_string(), Instant::now());
        self.perms.retain(|p| p.0 != tid);
        if self.perms.is_empty() && matches!(self.overlay, Some(Overlay::Approval)) {
            self.close();
        }
        let interrupted = run.interrupted.is_some();
        if rate_limited
            && !interrupted
            && let Some(a) = self.accounts.iter_mut().find(|a| a.id == run.account)
            && !a.usage.blocked()
        {
            a.usage.blocked_until = Some(
                a.usage
                    .five_reset
                    .filter(|r| *r > now())
                    .unwrap_or(now() + 3600),
            );
        }
        if rate_limited
            && run.auto
            && run.blocks.is_empty()
            && run.steered.is_empty()
            && !interrupted
        {
            let mut excluded = run.excluded.clone();
            excluded.push(run.account.clone());
            let next = accounts::pick(
                &self.accounts,
                run.harness,
                self.store.state.settings.limit_threshold,
                &excluded,
                &self.busy(),
            );
            if let Some(next) = next {
                self.notice(
                    tid,
                    format!(
                        "⚠ {} hit its limit → continuing on {} with the same context",
                        run.account, next
                    ),
                    false,
                );
                self.start_turn(tid, run.prompt, excluded, true, run.queue);
                return;
            }
        }
        let has_output = !run.blocks.is_empty() || !run.steered.is_empty();
        if let Some(th) = self.store.threads.get_mut(tid) {
            let origin = Origin {
                harness: run.harness,
                model: run.model.clone(),
                account: run.account.clone(),
                label: Some(run.label.clone()),
            };
            let reply = |blocks: Vec<Block>| Message {
                meter: None,
                id: new_id(),
                role: Role::Assistant,
                blocks,
                origin: Some(origin.clone()),
                ts: now(),
                steered: false,
            };
            let mut rest = std::mem::take(&mut run.blocks);
            let mut taken = 0;
            for (at, text) in std::mem::take(&mut run.steered) {
                let tail = rest.split_off(at.saturating_sub(taken).min(rest.len()));
                taken += rest.len();
                if !rest.is_empty() {
                    th.messages.push(reply(rest));
                }
                let mut said = Message::user(text);
                said.steered = true;
                th.messages.push(said);
                rest = tail;
            }
            if !rest.is_empty() {
                th.messages.push(reply(rest));
            }
            if let Some(meter) =
                run.tally
                    .meter(run.harness, &run.model, run.started.elapsed().as_secs())
                && let Some(last) = th
                    .messages
                    .iter_mut()
                    .rev()
                    .take_while(|m| m.role != Role::User || m.steered)
                    .find(|m| m.role == Role::Assistant)
            {
                last.meter = Some(meter);
                self.limit_wait.push((
                    tid.to_string(),
                    last.id.clone(),
                    run.account.clone(),
                    Instant::now(),
                ));
            }
            if let Some(native) = &run.native
                && (has_output || interrupted || error.is_none())
            {
                let synced = th.conversational_len();
                th.set_binding(crate::model::Binding {
                    harness: run.harness,
                    account: run.account.clone(),
                    native_id: native.clone(),
                    synced,
                    context: run.context,
                    window: run.window,
                    used_at: now(),
                    floor: run.floor.filter(|f| *f > 0).unwrap_or_else(|| {
                        th.bindings
                            .iter()
                            .find(|b| b.native_id == *native)
                            .map_or(0, |b| b.floor)
                    }),
                    packer: if run.floor.is_some() {
                        crate::model::PACKER
                    } else {
                        th.bindings
                            .iter()
                            .find(|b| b.native_id == *native)
                            .map_or(0, |b| b.packer)
                    },
                });
            }
            th.updated = now();
        }
        self.git_next = Instant::now();
        self.settle_limits(&run.account);
        self.fetch_usage(&run.account);
        if interrupted {
            self.notice(tid, "■ stopped".into(), false);
        } else if let Some(e) = error {
            let hint = if rate_limited {
                " · switch account with Alt+A"
            } else {
                ""
            };
            self.notice(tid, format!("✗ {}{hint}", one_line(&e, 400)), false);
        }
        self.store.save_thread(tid);
        if let Some(next) = run.queue.pop_front() {
            let rest = run.queue;
            let th = self.store.threads.get_mut(tid).unwrap();
            th.messages.push(Message::user(next.clone()));
            self.store.save_thread(tid);
            self.start_turn(tid, next, Vec::new(), false, rest);
        } else if self.current.as_deref() != Some(tid) {
            let title = self
                .store
                .threads
                .get(tid)
                .map(|t| t.title.clone())
                .unwrap_or_default();
            self.toast(format!("✓ \"{}\" finished", one_line(&title, 32)), false);
        }
    }
}

fn append_partial(run: &mut Run, kind: PartialKind, item: Option<String>, text: &str) {
    let same = run
        .partial
        .as_ref()
        .is_some_and(|p| p.kind == kind && (item.is_none() || p.item == item));
    if !same {
        run.commit_partial();
        run.partial = Some(Partial {
            kind,
            item,
            text: String::new(),
            shown: 0.0,
        });
    }
    if let Some(p) = &mut run.partial {
        p.text.push_str(text);
    }
}

fn short_model(full: &str, alias: &str) -> String {
    if full.contains(alias) {
        alias.to_string()
    } else {
        full.trim_start_matches("claude-").to_string()
    }
}

fn merge_accounts(old: Vec<Account>) -> Vec<Account> {
    let mut fresh = accounts::discover();
    for a in &mut fresh {
        if let Some(o) = old.iter().find(|o| o.id == a.id) {
            a.usage = o.usage.clone();
            a.bar_five = o.bar_five;
            a.bar_week = o.bar_week;
            if a.email.is_none() {
                a.email = o.email.clone();
            }
            if a.plan.is_none() {
                a.plan = o.plan.clone();
            }
        }
        a.sync_bars();
    }
    fresh
}

fn complete_path(input: &mut LineInput) {
    let raw = input.text.clone();
    let expanded = crate::store::expand(&raw);
    let s = expanded.display().to_string();
    let (dir, prefix) = match s.rfind(crate::platform::has_separator) {
        Some(i) => (PathBuf::from(&s[..=i]), s[i + 1..].to_string()),
        None => (PathBuf::from("."), s.clone()),
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(&prefix) && (!n.starts_with('.') || prefix.starts_with('.')))
        .collect();
    names.sort();
    let Some(first) = names.first().cloned() else {
        return;
    };
    let mut common = first.clone();
    for n in &names[1..] {
        while !n.starts_with(&common) {
            common.pop();
        }
    }
    let base = &raw[..raw
        .rfind(crate::platform::has_separator)
        .map(|i| i + 1)
        .unwrap_or(0)];
    let mut out = format!("{base}{common}");
    if names.len() == 1 {
        out.push(std::path::MAIN_SEPARATOR);
    }
    *input = LineInput::with(&out);
}

#[cfg(test)]
mod live {
    use super::*;
    use crate::model::Permission;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    async fn pump(app: &mut App, rx: &mut UnboundedReceiver<AppMsg>, tid: &str) {
        let deadline = Instant::now() + Duration::from_secs(240);
        while app.runs.contains_key(tid) && Instant::now() < deadline {
            if let Ok(Some(m)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                app.handle(m);
            }
            app.on_tick();
            if !app.perms.is_empty() {
                app.decide(Decision::Allow);
            }
        }
        assert!(!app.runs.contains_key(tid), "tur zaman aşımına uğradı");
    }

    fn last_reply(app: &App, tid: &str) -> String {
        let th = &app.store.threads[tid];
        let m = th
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant)
            .expect("yanıt yok");
        m.text()
    }

    fn screen(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(130, 42)).unwrap();
        app.overlay = None;
        term.draw(|f| crate::ui::draw::draw(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn images_travel_between_harnesses() {
        let root = std::env::temp_dir().join(format!("thinkingcode-live-{}", new_id()));
        let project = root.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        app.store.state.projects.clear();
        app.startup();
        let pid = app
            .store
            .add_project(&project.display().to_string())
            .unwrap();
        let tid = app.store.new_thread(&pid).unwrap();
        app.open_thread(&tid);
        {
            let th = app.store.threads.get_mut(&tid).unwrap();
            th.target = Target {
                harness: Harness::Claude,
                model: "haiku".into(),
                effort: None,
                account: AUTO.into(),
                program: None,
            };
            th.permission = Permission::Yolo;
        }
        let paint = |f: fn(u32, u32) -> [u8; 3]| {
            let img = image::RgbImage::from_fn(2600, 1400, |x, y| image::Rgb(f(x, y)));
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            let id = attach::store_image(&out.into_inner()).unwrap();
            attach::Item::Image { id, from: None }
        };
        let quad = paint(|x, y| match (x < 1300, y < 700) {
            (true, true) => [230, 20, 20],
            (false, true) => [20, 200, 40],
            (true, false) => [20, 40, 230],
            (false, false) => [250, 230, 20],
        });
        let second = paint(|_, _| [140, 20, 170]);
        let rule = "Answer from the picture itself, do not use any tools. One word only.";

        app.send_user(
            &tid,
            format!(
                "{} Which color fills the top left quarter? {rule}",
                quad.marker(1)
            ),
        );
        pump(&mut app, &mut rx, &tid).await;
        let r1 = last_reply(&app, &tid);
        println!("CLAUDE top-left => {r1}");

        let codex_model = app.default_model(Harness::Codex);
        app.set_model(Harness::Codex, codex_model);
        app.store.threads.get_mut(&tid).unwrap().target.effort = Some("low".into());
        app.send_user(
            &tid,
            format!("In Image #1, which color fills the bottom right quarter? {rule}"),
        );
        pump(&mut app, &mut rx, &tid).await;
        let r2 = last_reply(&app, &tid);
        println!("CODEX bottom-right => {r2}");

        app.send_user(
            &tid,
            format!("{} Which color is this one? {rule}", second.marker(2)),
        );
        pump(&mut app, &mut rx, &tid).await;
        let r3 = last_reply(&app, &tid);
        println!("CODEX second => {r3}");

        app.set_model(Harness::Claude, "haiku".into());
        app.send_user(
            &tid,
            format!("In Image #1, which color fills the bottom left quarter? {rule}"),
        );
        pump(&mut app, &mut rx, &tid).await;
        let r4 = last_reply(&app, &tid);
        println!("CLAUDE bottom-left => {r4}");

        let th = &app.store.threads[&tid];
        let tools = th
            .messages
            .iter()
            .flat_map(|m| m.blocks.iter())
            .filter(|b| matches!(b, Block::Tool { .. }))
            .count();
        println!("araç çağrısı: {tools}");
        println!("BINDINGS {:?}", th.bindings);
        println!("{}", screen(&mut app));
        let has = |r: &str, w: &str| r.to_lowercase().contains(w);
        cleanup(&app, &tid, &project).await;
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(tools, 0);
        assert!(has(&r1, "red"));
        assert!(has(&r2, "yellow"));
        assert!(has(&r3, "purple") || has(&r3, "violet") || has(&r3, "magenta"));
        assert!(has(&r4, "blue"));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn claude_codex_claude_roundtrip() {
        let root = std::env::temp_dir().join(format!("thinkingcode-live-{}", new_id()));
        let project = root.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        app.store.state.projects.clear();
        app.startup();
        let pid = app
            .store
            .add_project(&project.display().to_string())
            .unwrap();
        let tid = app.store.new_thread(&pid).unwrap();
        app.open_thread(&tid);
        {
            let th = app.store.threads.get_mut(&tid).unwrap();
            th.target = Target {
                harness: Harness::Claude,
                model: "haiku".into(),
                effort: None,
                account: AUTO.into(),
                program: None,
            };
            th.permission = Permission::Yolo;
        }

        app.send_user(&tid, "Use the Bash tool to run exactly this command: echo ORCHID-77 > code.txt   Then reply with only the word: done".into());
        pump(&mut app, &mut rx, &tid).await;
        let r1 = last_reply(&app, &tid);
        println!("CLAUDE#1 => {r1}");
        assert!(
            project.join("code.txt").exists(),
            "claude komutu çalıştırmadı"
        );

        let codex_model = app.default_model(Harness::Codex);
        app.set_model(Harness::Codex, codex_model);
        app.store.threads.get_mut(&tid).unwrap().target.effort = Some("low".into());
        app.send_user(&tid, "Do not run any commands. What exact shell command was run earlier in this conversation, and what did the assistant reply right after? Answer in one line.".into());
        pump(&mut app, &mut rx, &tid).await;
        let r2 = last_reply(&app, &tid);
        println!("CODEX#2 => {r2}");
        assert!(r2.contains("ORCHID-77"), "codex bağlamı görmedi: {r2}");

        app.set_model(Harness::Claude, "haiku".into());
        app.send_user(&tid, "Without using tools: which code word was written to the file, and what was the previous question you were asked? One line.".into());
        pump(&mut app, &mut rx, &tid).await;
        let r3 = last_reply(&app, &tid);
        println!("CLAUDE#3 => {r3}");
        assert!(
            r3.contains("ORCHID-77"),
            "claude geri dönüşte bağlamı görmedi: {r3}"
        );

        app.send_user(&tid, "Reply with only the number of user messages I have sent you so far in this conversation, including this one.".into());
        pump(&mut app, &mut rx, &tid).await;
        let r4 = last_reply(&app, &tid);
        println!("CLAUDE#4 => {r4}");

        let th = &app.store.threads[&tid];
        for m in &th.messages {
            let who = match m.role {
                Role::User => "user".to_string(),
                Role::Notice => "notice".to_string(),
                Role::Assistant => m
                    .origin
                    .as_ref()
                    .map(|o| format!("{}:{}@{}", o.harness.label(), o.model, o.account))
                    .unwrap_or_default(),
            };
            println!("[{who}] {}", one_line(&m.text(), 140));
        }
        println!("BINDINGS {:?}", th.bindings);
        println!(
            "STATS {:?}",
            th.stats
                .models
                .iter()
                .map(|(m, s)| (m.clone(), s.tokens(), s.cost))
                .collect::<Vec<_>>()
        );
        assert!(
            th.stats
                .models
                .iter()
                .any(|(m, s)| m.starts_with("claude") && s.cost > 0.0),
            "claude maliyeti yakalanmadı"
        );
        assert!(
            th.stats
                .models
                .iter()
                .any(|(m, s)| !m.starts_with("claude") && s.tokens() > 0),
            "codex tokenları yakalanmadı"
        );
        println!("{}", screen(&mut app));
        cleanup(&app, &tid, &project).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    async fn cleanup(app: &App, tid: &str, project: &std::path::Path) {
        for a in app.accounts.iter().filter(|a| a.harness == Harness::Codex) {
            app.codex.forget(&a.id).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        for a in app.accounts.iter().filter(|a| a.harness == Harness::Claude) {
            let _ = std::fs::remove_dir_all(
                a.home.join("projects").join(transfer::encode_cwd(project)),
            );
        }
        for b in app.store.threads[tid]
            .bindings
            .iter()
            .filter(|b| b.harness == Harness::Codex)
        {
            if let Some(a) = app.accounts.iter().find(|a| a.id == b.account) {
                let out = std::process::Command::new(&app.codex.bin)
                    .args(["delete", "--force", &b.native_id])
                    .env("CODEX_HOME", &a.home)
                    .stdin(std::process::Stdio::null())
                    .output();
                if let Ok(o) = out {
                    println!(
                        "codex delete: {}",
                        String::from_utf8_lossy(&o.stdout).trim()
                    );
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn lossless_recall_roundtrip() {
        let root = std::env::temp_dir().join(format!("thinkingcode-recall-{}", new_id()));
        let project = root.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        app.store.state.projects.clear();
        app.startup();
        let pid = app
            .store
            .add_project(&project.display().to_string())
            .unwrap();
        let tid = app.store.new_thread(&pid).unwrap();
        app.open_thread(&tid);
        let mut big = String::new();
        for i in 0..400 {
            if i == 271 {
                big.push_str("GIZLI-ANAHTAR = QUASAR-4471\n");
            } else {
                big.push_str(&format!("{i:04} log satiri: islem tamamlandi\n"));
            }
        }
        let mut blocks = vec![Block::Tool {
            id: "toolu_big".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "cat build.log"}),
            output: Some(big),
            is_error: false,
        }];
        for i in 0..24 {
            blocks.push(Block::Tool {
                id: format!("toolu_s{i}"),
                name: "Bash".into(),
                input: serde_json::json!({"command": format!("echo adim {i}")}),
                output: Some(format!("adim {i}")),
                is_error: false,
            });
        }
        blocks.push(Block::Text {
            text: "Tamam, build.log ve adımlar incelendi.".into(),
        });
        {
            let th = app.store.threads.get_mut(&tid).unwrap();
            th.messages.push(Message::user(
                "build.log dosyasını ve adımları incele".into(),
            ));
            th.messages.push(Message {
                meter: None,
                id: new_id(),
                role: Role::Assistant,
                blocks,
                origin: Some(Origin {
                    harness: Harness::Codex,
                    model: "gpt-6.3-astra".into(),
                    account: "codex:default".into(),
                    label: None,
                }),
                ts: now(),
                steered: false,
            });
            th.target = Target {
                harness: Harness::Claude,
                model: "haiku".into(),
                effort: None,
                account: AUTO.into(),
                program: None,
            };
        }
        let question = "The output of the very first command (cat build.log) was archived to save context. Retrieve it and tell me the exact value of GIZLI-ANAHTAR. Reply with only the value.";
        app.send_user(&tid, question.into());
        pump(&mut app, &mut rx, &tid).await;
        let r1 = last_reply(&app, &tid);
        let notices: Vec<String> = app.store.threads[&tid]
            .messages
            .iter()
            .filter(|m| m.role == Role::Notice)
            .map(|m| m.text())
            .collect();
        println!("NOTICES {notices:?}");
        println!(
            "CLAUDE => {r1}  · recall={}",
            app.store.threads[&tid].stats.recalls
        );
        assert!(
            r1.contains("QUASAR-4471"),
            "claude arşivden okuyamadı: {r1}"
        );
        let codex_model = app.default_model(Harness::Codex);
        app.set_model(Harness::Codex, codex_model);
        app.store.threads.get_mut(&tid).unwrap().target.effort = Some("low".into());
        app.send_user(&tid, "Now verify it yourself from the archive again: what is GIZLI-ANAHTAR in the first command's output? Reply with only the value.".into());
        pump(&mut app, &mut rx, &tid).await;
        let r2 = last_reply(&app, &tid);
        println!(
            "CODEX => {r2}  · recall={}",
            app.store.threads[&tid].stats.recalls
        );
        assert!(r2.contains("QUASAR-4471"), "codex arşivden okuyamadı: {r2}");
        let tools: Vec<String> = app.store.threads[&tid]
            .messages
            .iter()
            .flat_map(|m| m.blocks.iter())
            .filter_map(|b| match b {
                Block::Tool { name, .. } => Some(name.clone()),
                _ => None,
            })
            .filter(|n| n.contains("recall"))
            .collect();
        println!("RECALL TOOLS {tools:?}");
        cleanup(&app, &tid, &project).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn pack_savings() {
        let root = std::env::temp_dir().join(format!("thinkingcode-packsave-{}", new_id()));
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        let accounts: Vec<(String, PathBuf)> = app
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Claude)
            .map(|a| (a.id.clone(), a.home.clone()))
            .collect();
        let snap = app.import_snapshot();
        let items = crate::import::scan_claude(&accounts, &snap);
        app.merge_imports(items);
        let mut threads: Vec<&crate::model::Thread> = app.store.threads.values().collect();
        threads.sort_by_key(|t| std::cmp::Reverse(t.messages.len()));
        let size = |msgs: &[&Message], pack: Pack| -> usize {
            let (items, _) = transfer::codex_items(msgs, pack);
            items.iter().map(|i| i.to_string().len()).sum()
        };
        let mut totals = [0usize; 4];
        for th in &threads {
            let refs = transfer::conversational(&th.messages, usize::MAX);
            let row = [
                size(&refs, Pack::OFF),
                size(&refs, Pack::LIGHT),
                size(&refs, Pack::DEEP),
                size(&refs, Pack::MAX),
            ];
            for (t, v) in totals.iter_mut().zip(row) {
                *t += v;
            }
        }
        for th in threads.iter().take(5) {
            let refs = transfer::conversational(&th.messages, usize::MAX);
            let off = size(&refs, Pack::OFF) as f64;
            let pct = |p: Pack| 100.0 * (1.0 - size(&refs, p) as f64 / off);
            println!(
                "{:>4} mesaj  tam {:>9}  hafif -%{:.1}  derin -%{:.1}  maks -%{:.1}",
                th.messages.len(),
                crate::vault::human_bytes(off as usize),
                pct(Pack::LIGHT),
                pct(Pack::DEEP),
                pct(Pack::MAX)
            );
        }
        let pct = |v: usize| 100.0 * (1.0 - v as f64 / totals[0] as f64);
        println!(
            "TOPLAM {} sohbet · tam {} · hafif -%{:.1} · derin -%{:.1} · maks -%{:.1}",
            threads.len(),
            crate::vault::human_bytes(totals[0]),
            pct(totals[1]),
            pct(totals[2]),
            pct(totals[3])
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_split_profile() {
        use ratatui::backend::CrosstermBackend;
        use ratatui::{TerminalOptions, Viewport};
        let Ok(home) = std::env::var("THINKINGCODE_REAL_HOME") else {
            return;
        };
        let copy = std::env::temp_dir().join(format!("thinkingcode-realcopy-{}", new_id()));
        let status = std::process::Command::new("cp")
            .arg("-r")
            .arg(&home)
            .arg(&copy)
            .status()
            .unwrap();
        assert!(status.success());
        let store = Store::open_at(copy.clone()).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        let cur = app.current.clone();
        println!(
            "açık sohbet: {} mesaj",
            cur.as_ref()
                .and_then(|t| app.store.threads.get(t))
                .map(|t| t.messages.len())
                .unwrap_or(0)
        );
        struct Sink;
        impl std::io::Write for Sink {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let area = Rect {
            x: 0,
            y: 0,
            width: 190,
            height: 52,
        };
        let mut term = Terminal::with_options(
            CrosstermBackend::new(Sink),
            TerminalOptions {
                viewport: Viewport::Fixed(area),
            },
        )
        .unwrap();
        let mut frame = |app: &mut App| {
            let t = Instant::now();
            app.on_tick();
            let tick = t.elapsed();
            let t = Instant::now();
            term.draw(|f| crate::ui::draw::draw(f, app)).unwrap();
            (tick, t.elapsed())
        };
        for _ in 0..5 {
            frame(&mut app);
        }
        app.split_pane(None, None);
        for n in 0..20 {
            let (tick, draw) = frame(&mut app);
            println!(
                "kare {n:>2}: tick {:>6.2} ms · çizim {:>6.2} ms",
                tick.as_secs_f64() * 1000.0,
                draw.as_secs_f64() * 1000.0
            );
            std::thread::sleep(Duration::from_millis(16));
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&copy);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn catalog_screens() {
        let root = std::env::temp_dir().join(format!("thinkingcode-cat-{}", new_id()));
        let project = root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        app.store.state.projects.clear();
        let picked: Vec<Account> = app
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Claude && a.logged_in)
            .cloned()
            .collect();
        for a in picked {
            if let Some(models) =
                claude::probe_models(&app.claude_bin, &a.home, a.default_home).await
            {
                app.handle(AppMsg::Models {
                    harness: Harness::Claude,
                    account: a.id.clone(),
                    models,
                });
            }
        }
        let pid = app
            .store
            .add_project(&project.display().to_string())
            .unwrap();
        let tid = app.store.new_thread(&pid).unwrap();
        app.open_thread(&tid);
        let show = |app: &mut App, label: &str| {
            app.overlay_t = Tween::new(1.0);
            let mut term = Terminal::new(TestBackend::new(140, 44)).unwrap();
            term.draw(|f| crate::ui::draw::draw(f, app)).unwrap();
            let buf = term.backend().buffer().clone();
            println!("===== {label}");
            for y in 6..40 {
                let mut line = String::new();
                for x in 30..buf.area.width {
                    line.push_str(buf[(x, y)].symbol());
                }
                println!("{}", line.trim_end());
            }
        };
        app.open(Overlay::Picker {
            query: LineInput::default(),
            sel: 0,
        });
        show(&mut app, "picker");
        let items = app.picker_items("mythos 5.2");
        app.choose_effort(&items[0]);
        show(&mut app, "effort");
        let mythos = Target {
            harness: Harness::Claude,
            model: "claude-mythos-5-2".into(),
            effort: None,
            account: AUTO.into(),
            program: None,
        };
        println!("mythos olmayan hesaplar: {:?}", app.unsupported(&mythos));
        app.overlay = None;
        app.split_pane(None, Some(true));
        show(&mut app, "projects");
        app.overlay = None;
        for p in &mut app.panes {
            for g in &mut p.geo {
                g.from = g.to;
            }
            p.born = Instant::now() - Duration::from_secs(2);
        }
        show(&mut app, "split");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn perf_profile() {
        use ratatui::backend::CrosstermBackend;
        use ratatui::{TerminalOptions, Viewport};
        let root = std::env::temp_dir().join(format!("thinkingcode-perf-{}", new_id()));
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        let accounts: Vec<(String, PathBuf)> = app
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Claude)
            .map(|a| (a.id.clone(), a.home.clone()))
            .collect();
        let snap = app.import_snapshot();
        let items = crate::import::scan_claude(&accounts, &snap);
        let t0 = Instant::now();
        app.merge_imports(items);
        println!("merge_imports (ana thread): {:?}", t0.elapsed());
        let area = Rect {
            x: 0,
            y: 0,
            width: 170,
            height: 46,
        };
        struct Counter(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl std::io::Write for Counter {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0
                    .fetch_add(b.len(), std::sync::atomic::Ordering::SeqCst);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut term = Terminal::with_options(
            CrosstermBackend::new(Counter(count.clone())),
            TerminalOptions {
                viewport: Viewport::Fixed(area),
            },
        )
        .unwrap();
        let mut frame = |app: &mut App, label: &str| {
            let before = count.load(std::sync::atomic::Ordering::SeqCst);
            let t = Instant::now();
            term.draw(|f| crate::ui::draw::draw(f, app)).unwrap();
            let dt = t.elapsed();
            let bytes = count.load(std::sync::atomic::Ordering::SeqCst) - before;
            println!(
                "{label:<28} {:>8.2} ms  {:>7} bayt",
                dt.as_secs_f64() * 1000.0,
                bytes
            );
        };
        frame(&mut app, "ilk kare");
        frame(&mut app, "boşta kare");
        let big = app
            .store
            .threads
            .values()
            .max_by_key(|t| t.messages.len())
            .map(|t| t.id.clone())
            .unwrap();
        let t = Instant::now();
        app.open_thread(&big);
        println!("open_thread(büyük): {:?}", t.elapsed());
        frame(&mut app, "büyük sohbet ilk kare");
        frame(&mut app, "büyük sohbet 2. kare");
        app.open(Overlay::Help);
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_millis(320) {
            app.on_tick();
            n += 1;
            frame(&mut app, &format!("F1 kare {n}"));
            std::thread::sleep(Duration::from_millis(16));
        }
        app.close();
        while app.overlay.is_some() {
            app.on_tick();
            frame(&mut app, "F1 kapanış");
            std::thread::sleep(Duration::from_millis(16));
        }
        app.open_thread(&big);
        for _ in 0..3 {
            app.on_tick();
            frame(&mut app, "bölme öncesi");
        }
        let t = Instant::now();
        app.split_pane(None, None);
        println!("split_pane(): {:?}", t.elapsed());
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_millis(600) {
            app.on_tick();
            n += 1;
            frame(&mut app, &format!("bölme kare {n}"));
            std::thread::sleep(Duration::from_millis(16));
        }
        let t = Instant::now();
        app.split_pane(None, None);
        println!("ikinci split_pane(): {:?}", t.elapsed());
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_millis(400) {
            app.on_tick();
            n += 1;
            frame(&mut app, &format!("bölme2 kare {n}"));
            std::thread::sleep(Duration::from_millis(16));
        }
        app.close_pane();
        app.close_pane();
        let t = Instant::now();
        app.new_thread();
        println!("new_thread(): {:?}", t.elapsed());
        frame(&mut app, "yeni sohbet ilk kare");
        app.open_thread(&big);
        app.store.state.settings.sidebar = false;
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_millis(400) {
            app.on_tick();
            n += 1;
            frame(&mut app, &format!("panel kapanış {n}"));
            std::thread::sleep(Duration::from_millis(16));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_usage() {
        let root = std::env::temp_dir().join(format!("thinkingcode-usage-{}", new_id()));
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        let accounts: Vec<(String, PathBuf)> = app
            .accounts
            .iter()
            .filter(|a| a.harness == Harness::Claude)
            .map(|a| (a.id.clone(), a.home.clone()))
            .collect();
        let snap = app.import_snapshot();
        let items = crate::import::scan_claude(&accounts, &snap);
        app.merge_imports(items);
        app.overlay = Some(Overlay::Usage);
        app.overlay_t = Tween::new(1.0);
        let mut term = Terminal::new(TestBackend::new(130, 46)).unwrap();
        term.draw(|f| crate::ui::draw::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer().clone();
        for y in 0..buf.area.height {
            let mut line = String::new();
            for x in 0..buf.area.width {
                line.push_str(buf[(x, y)].symbol());
            }
            println!("{line}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn snapshots() {
        let root = std::env::temp_dir().join(format!("thinkingcode-snap-{}", new_id()));
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        app.store.state.projects.clear();
        println!("{}", screen(&mut app));
        let project = root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let pid = app
            .store
            .add_project(&project.display().to_string())
            .unwrap();
        let tid = app.store.new_thread(&pid).unwrap();
        app.open_thread(&tid);
        {
            let th = app.store.threads.get_mut(&tid).unwrap();
            th.title = "Giriş hatasını düzelt".into();
            th.messages.push(Message::user(
                "login sayfasındaki hatayı bul ve düzelt".into(),
            ));
            th.messages.push(Message {
                meter: None,
                id: new_id(),
                role: Role::Assistant,
                blocks: vec![
                    Block::Thinking { text: "Önce auth modülüne bakmalıyım.".into() },
                    Block::Tool { id: "1".into(), name: "Read".into(), input: serde_json::json!({"file_path": "src/auth.rs"}), output: Some("fn login() {}\nfn logout() {}\nfn refresh() {}\nfn verify() {}\nfn x() {}".into()), is_error: false },
                    Block::Tool { id: "2".into(), name: "Bash".into(), input: serde_json::json!({"command": "cargo test auth"}), output: Some("error: 1 test failed".into()), is_error: true },
                    Block::Text { text: "Sorun **token süresi** kontrolündeydi:\n\n- `expires_at` milisaniye\n- karşılaştırma saniye ile yapılıyordu\n\n```rust\nif exp / 1000 < now() { refresh() }\n```".into() },
                ],
                origin: Some(Origin { harness: Harness::Claude, model: "opus".into(), account: "claude:work".into(), label: None}),
                ts: now(),
                steered: false,
            });
            th.messages.push(Message::notice(
                "⇄ ✻ claude · opus → ⬡ codex · gpt-6.3-astra · 2 mesajlık bağlam eksiksiz aktarıldı"
                    .into(),
            ));
            th.messages
                .push(Message::user("testleri tekrar çalıştır".into()));
            th.target.harness = Harness::Codex;
            th.target.model = "gpt-6.3-astra".into();
        }
        app.runs.insert(
            tid.clone(),
            Run {
                prompt: String::new(),
                account: "codex:default".into(),
                auto: true,
                harness: Harness::Codex,
                model: "gpt-6.3-astra".into(),
                generation: 0,
                native: None,
                blocks: vec![Block::Tool {
                    id: "c1".into(),
                    name: "Bash".into(),
                    input: serde_json::json!({"command": "cargo test"}),
                    output: None,
                    is_error: false,
                }],
                partial: Some(Partial {
                    kind: PartialKind::Text,
                    item: None,
                    text: "Testler çalışıyor, sonuçları bekliyorum".into(),
                    shown: 22.0,
                }),
                tool_live: HashMap::from([(
                    "c1".to_string(),
                    "running 12 tests\ntest auth::login ... ok".to_string(),
                )]),
                started: Instant::now() - Duration::from_secs(14),
                interrupted: None,
                excluded: Vec::new(),
                queue: VecDeque::new(),
                steered: Vec::new(),
                floor: None,
                cost: None,
                label: "GPT-6.3 Astra".into(),
                context: 0,
                window: 0,
                tally: Tally::default(),
            },
        );
        app.set_accent(Harness::Codex);
        app.accent_t = Tween::new(1.0);
        println!("{}", screen(&mut app));
        for o in [
            Overlay::Picker {
                query: LineInput::default(),
                sel: 1,
            },
            Overlay::Accounts { sel: 0 },
            Overlay::Help,
        ] {
            app.overlay = Some(o);
            app.overlay_t = Tween::new(1.0);
            let mut term = Terminal::new(TestBackend::new(130, 42)).unwrap();
            term.draw(|f| crate::ui::draw::draw(f, &mut app)).unwrap();
            let buf = term.backend().buffer().clone();
            let mut out = String::new();
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    out.push_str(buf[(x, y)].symbol());
                }
                out.push('\n');
            }
            println!("{out}");
        }
        app.overlay = None;
        app.focus = Focus::Input;
        for text in ["/", "/account ", "/model op"] {
            app.editor.set(text);
            app.palette_t = Tween::new(1.0);
            println!("{}", screen(&mut app));
        }
        app.editor.clear();
        app.store.threads.get_mut(&tid).unwrap().stats.add(
            "claude-opus-5-5",
            &crate::model::Spend {
                input: 1200,
                output: 45_000,
                cache_read: 2_400_000,
                cache_write: 90_000,
                cost: 4.21,
                priced: true,
            },
        );
        app.store.threads.get_mut(&tid).unwrap().stats.add(
            "gpt-6.3-astra",
            &crate::model::Spend {
                input: 30_000,
                output: 8_000,
                cache_read: 120_000,
                cache_write: 0,
                cost: 0.61,
                priced: true,
            },
        );
        let _ = screen(&mut app);
        app.split_pane(None, Some(true));
        let _ = screen(&mut app);
        for step in 0..16 {
            let shot = screen(&mut app);
            let rows: Vec<&str> = shot.lines().collect();
            let top = rows.get(1).copied().unwrap_or("");
            let edges: Vec<usize> = top
                .chars()
                .enumerate()
                .filter(|(_, c)| *c == '╮' || *c == '╭')
                .map(|(i, _)| i)
                .collect();
            let title = rows
                .iter()
                .enumerate()
                .find_map(|(y, r)| r.find("/model").map(|b| (y, r[..b].chars().count())));
            println!(
                "KARE {step:>2} ({:>3} ms) çerçeve köşeleri {edges:?} · başlık sütunu {title:?}",
                step * 16
            );
            for p in &mut app.panes {
                for g in &mut p.geo {
                    g.start -= Duration::from_millis(16);
                }
            }
        }
        let _ = screen(&mut app);
        app.split_pane(None, Some(false));
        let _ = screen(&mut app);
        for p in &mut app.panes {
            for g in &mut p.geo {
                g.from = g.to;
            }
            p.born = Instant::now() - Duration::from_secs(2);
        }
        app.focus_pane(1);
        println!("{}", screen(&mut app));
        app.overlay = Some(Overlay::Usage);
        app.overlay_t = Tween::new(1.0);
        let mut term = Terminal::new(TestBackend::new(130, 42)).unwrap();
        term.draw(|f| crate::ui::draw::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        println!("{out}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod palette {
    use super::*;

    fn app() -> (App, PathBuf) {
        let root = std::env::temp_dir().join(format!("thinkingcode-pal-{}", new_id()));
        let project = root.join("p");
        std::fs::create_dir_all(&project).unwrap();
        let store = Store::open_at(root.join("data")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        std::mem::forget(_rx);
        let mut app = App::new(store, tx);
        let pid = app
            .store
            .add_project(&project.display().to_string())
            .unwrap();
        let tid = app.store.new_thread(&pid).unwrap();
        app.open_thread(&tid);
        app.focus = Focus::Input;
        (app, root)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn typed(app: &mut App, s: &str) {
        for c in s.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn render(app: &mut App) {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 44)).unwrap();
        term.draw(|f| crate::ui::draw::draw(f, app)).unwrap();
    }

    fn alt(app: &mut App, code: KeyCode, extra: KeyModifiers) {
        app.on_key(KeyEvent::new(code, KeyModifiers::ALT | extra));
        render(app);
    }

    fn shot(app: &mut App, w: u16, h: u16) -> String {
        app.overlay_t = Tween::new(1.0);
        for p in &mut app.panes {
            for g in &mut p.geo {
                g.from = g.to;
            }
            p.born = Instant::now() - Duration::from_secs(2);
            p.switched = p.born;
        }
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| crate::ui::draw::draw(f, app)).unwrap();
        let buf = term.backend().buffer();
        let rows: Vec<String> = (0..h)
            .map(|y| {
                let row: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                row.trim_end().to_string()
            })
            .collect();
        rows.join("\n")
    }

    #[test]
    fn choosing_a_model_asks_effort_then_account_and_a_project_asks_for_a_chat() {
        let (mut app, root) = with_reply("hello");
        let Some(base) = app
            .accounts
            .iter()
            .find(|a| a.harness == Harness::Claude)
            .cloned()
        else {
            return;
        };
        app.accounts = ["alpha", "beta", "gamma"]
            .iter()
            .map(|n| {
                let mut a = base.clone();
                a.id = format!("claude:{n}");
                a.name = n.to_string();
                a.logged_in = true;
                a
            })
            .collect();
        let model = |id: &str, label: &str| ModelInfo {
            id: id.into(),
            label: label.into(),
            efforts: vec!["low".into(), "high".into()],
            ..Default::default()
        };
        app.catalog.clear();
        for (n, special) in [("alpha", true), ("beta", false), ("gamma", true)] {
            let mut list = vec![model("opus", "Opus 5.5")];
            if special {
                list.push(model("claude-mythos-5-2", "Mythos 5.2"));
            }
            app.catalog.insert(format!("claude:{n}"), list);
        }
        let tid = app.current.clone().unwrap();
        let th = app.store.threads.get_mut(&tid).unwrap();
        th.title = "Fix the login page".into();
        th.target.harness = Harness::Claude;
        th.target.model = "opus".into();
        th.bindings.push(crate::model::Binding {
            harness: Harness::Claude,
            account: "claude:beta".into(),
            native_id: "x".into(),
            synced: 2,
            context: 186_000,
            window: 0,
            used_at: now(),
            floor: 0,
            packer: 0,
        });

        let it = app
            .picker_items("mythos")
            .into_iter()
            .next()
            .expect("mythos listede olmalı");
        app.choose_effort(&it);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        let Some(Overlay::AccountPick { options, .. }) = &app.overlay else {
            panic!("hesap adımı açılmalı")
        };
        assert_eq!(options, &[AUTO, "claude:alpha", "claude:gamma"]);
        println!("{}", shot(&mut app, 150, 40));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        let t = app.target();
        assert_eq!(t.model, "claude-mythos-5-2");
        assert_eq!(t.effort.as_deref(), Some("low"));
        assert_eq!(t.account, "claude:gamma");
        app.overlay = None;
        app.toasts.clear();

        app.run_command("/project");
        assert!(matches!(app.overlay, Some(Overlay::Projects { .. })));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.overlay, Some(Overlay::ProjectChats { .. })));
        let view = shot(&mut app, 150, 40);
        println!("{view}");
        assert!(view.contains("New chat in this project"));
        assert!(view.contains("Fix the login page"));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.current.as_deref(), Some(tid.as_str()));

        app.overlay = None;
        app.split_pane(None, Some(true));
        app.overlay = None;
        app.toasts.clear();
        shot(&mut app, 170, 40);
        let view = shot(&mut app, 170, 40);
        println!("{view}");
        assert!(view.contains("Mythos 5.2 · low · @gamma · ctx 186"));
        for w in [84, 100, 120, 150] {
            let view = shot(&mut app, w, 30);
            let last = view.lines().last().unwrap();
            println!("{w}: {last}");
            assert!(last.contains("bypass"), "{w} sütunda izin görünmeli");
            assert_eq!(
                view.lines()
                    .nth(28)
                    .unwrap()
                    .chars()
                    .skip(34)
                    .collect::<String>()
                    .trim(),
                ""
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn usage_screen_shows_every_account_and_provider_totals() {
        let (mut app, root) = with_reply("hello");
        let account = |id: &str, five: Option<f64>, week: Option<f64>| {
            let (kind, name) = id.split_once(':').unwrap();
            let harness = if kind == "claude" {
                Harness::Claude
            } else {
                Harness::Codex
            };
            let mut a = accounts::Account::new(harness, name.into(), PathBuf::new(), false);
            a.logged_in = true;
            a.plan = Some("pro".into());
            a.usage.five = five;
            a.usage.week = week;
            a.usage.five_reset = Some(now() + 7_290);
            a.usage.week_reset = Some(now() + 3 * 86_400 + 4 * 3600 + 60);
            a
        };
        app.accounts = vec![
            account("claude:default", Some(20.0), Some(40.0)),
            account("claude:work", Some(100.0), Some(80.0)),
            account("claude:side", None, None),
            account("codex:default", Some(10.0), Some(3.0)),
        ];
        app.accounts[2].asleep = true;
        app.accounts[1].usage.blocked_until = Some(now() + 600);
        let tid = app.current.clone().unwrap();
        let spend = crate::model::Spend {
            input: 1_000,
            cost: 2.5,
            priced: true,
            ..Default::default()
        };
        let th = app.store.threads.get_mut(&tid).unwrap();
        th.stats.add("claude-opus-5-5", &spend);
        th.target.harness = Harness::Claude;
        th.target.account = "claude:work".into();
        th.bindings.push(crate::model::Binding {
            harness: Harness::Claude,
            account: "claude:work".into(),
            native_id: "n".into(),
            synced: 0,
            context: 91_800,
            window: 0,
            used_at: now(),
            floor: 0,
            packer: 0,
        });
        app.overlay = Some(Overlay::Usage);
        for (w, h) in [(150, 44), (100, 34), (84, 24)] {
            app.usage_scroll = Smooth::new(0.0);
            let mut seen = String::new();
            let first = shot(&mut app, w, h);
            println!("{first}");
            for late in ["MODELS", "MOST EXPENSIVE", "ALL CHATS"] {
                assert!(!first.contains(late), "{w} {late}");
            }
            let at = |text: &str| first.lines().position(|l| l.contains(text));
            assert!(at("This chat  ·") < at("Claude  3 accounts"), "{w}");
            assert!(at("This chat  ·").is_some(), "{w}");
            assert!(first.contains("Claude work"), "{w}");
            assert!(first.contains("limit hit"), "{w}");
            assert!(first.contains("of 1M"), "{w}");
            for _ in 0..12 {
                seen.push_str(&shot(&mut app, w, h));
                app.handle(AppMsg::Term(Event::Key(KeyEvent::new(
                    KeyCode::PageDown,
                    KeyModifiers::NONE,
                ))));
                app.usage_scroll = Smooth::new(app.usage_scroll.target);
            }
            let row = |text: &str| seen.lines().find(|l| l.contains(text)).unwrap();
            assert!(row("Claude  3 accounts").contains("2 of 3 ready"), "{w}");
            let all = row("all together");
            assert!(all.contains("60%"), "{w}");
            assert!(all.contains("2h 01m"), "{w}");
            assert!(all.contains("3d 4h"), "{w}");
            assert!(row("OpenAI  1 account").contains("1 of 1 ready"), "{w}");
            assert!(row("side").contains("idle account"), "{w}");
            for late in ["MODELS", "MOST EXPENSIVE", "ALL CHATS", "$2.50"] {
                assert!(seen.contains(late), "{w} {late}");
            }
            assert!(matches!(app.overlay, Some(Overlay::Usage)), "{w}");
        }
        app.update = Some(Status::Installed("9.9.9".into()));
        app.overlay = None;
        assert!(shot(&mut app, 150, 44).contains("↑ 9.9.9 ready · /restart"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_context_label_is_never_cut_in_narrow_windows() {
        let (mut app, root) = with_reply("hello");
        let tid = app.current.clone().unwrap();
        app.split_pane(None, Some(true));
        app.overlay = None;
        let first = app.panes[0].id;
        app.focus_pane(first);
        let th = app.store.threads.get_mut(&tid).unwrap();
        th.target.harness = Harness::Claude;
        th.target.account = "claude:work".into();
        th.bindings.push(crate::model::Binding {
            harness: Harness::Claude,
            account: "claude:work".into(),
            native_id: "n".into(),
            synced: 0,
            context: 91_800,
            window: 0,
            used_at: now(),
            floor: 0,
            packer: 0,
        });
        let mut seen = 0;
        for w in 1..60 {
            let th = app.store.threads.get_mut(&tid).unwrap();
            th.target.account = format!("claude:{}", "a".repeat(w));
            let view = shot(&mut app, 150, 40);
            for line in view.lines().filter(|l| l.contains(" · ctx ")) {
                let label = line.split(" · ctx ").nth(1).unwrap();
                let label = label.split(' ').next().unwrap();
                assert!(label.ends_with(['M', '%']), "{w}: {line}");
                seen += 1;
            }
        }
        assert!(seen > 3, "{seen}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn accounts_can_be_added_even_when_there_are_none() {
        let (mut app, root) = app();
        app.accounts.clear();
        let welcome = shot(&mut app, 150, 44);
        assert!(
            welcome.contains("Alt+A   add a Claude or Codex account"),
            "{welcome}"
        );
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
        assert_eq!(
            app.account_rows(),
            vec![
                AccountRow::Add(Harness::Claude),
                AccountRow::Add(Harness::Codex)
            ]
        );
        let view = shot(&mut app, 150, 44);
        println!("{view}");
        assert!(view.contains("▌ + Add a Claude account   ⏎ name it"));
        assert!(view.contains("+ Add a Codex account"));
        assert!(view.contains("OPENAI · CODEX"));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.overlay,
            Some(Overlay::NewAccount {
                harness: Harness::Codex,
                ..
            })
        ));
        press(&mut app, KeyCode::Tab);
        app.claude_bin = root.join("no-claude").display().to_string();
        press(&mut app, KeyCode::Enter);
        let error = match &app.overlay {
            Some(Overlay::NewAccount {
                harness: Harness::Claude,
                error,
                ..
            }) => error.clone(),
            _ => None,
        };
        assert_eq!(error.as_deref(), Some(missing_cli(Harness::Claude)));
        assert!(shot(&mut app, 150, 44).contains("Claude Code is not installed"));
        assert!(!root.join("no-claude").exists());
        app.overlay = None;
        typed(&mut app, "/account add codex");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.overlay,
            Some(Overlay::NewAccount {
                harness: Harness::Codex,
                ..
            })
        ));
        app.overlay = None;
        let tid = app.current.clone().unwrap();
        app.store.threads.get_mut(&tid).unwrap().target.harness = Harness::Claude;
        typed(&mut app, "hello");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.overlay, Some(Overlay::Accounts { sel: 0 })));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_accounts_screen_starts_on_the_account_in_use() {
        let (mut app, root) = app();
        let account = |id: &str, h: Harness| {
            let mut a = accounts::Account::new(h, id.into(), PathBuf::new(), false);
            a.id = format!("{}:{id}", h.label());
            a.logged_in = true;
            a
        };
        app.accounts = vec![
            account("one", Harness::Claude),
            account("two", Harness::Claude),
            account("main", Harness::Codex),
        ];
        let tid = app.current.clone().unwrap();
        let th = app.store.threads.get_mut(&tid).unwrap();
        th.target.harness = Harness::Codex;
        th.target.account = "codex:main".into();
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
        assert!(matches!(app.overlay, Some(Overlay::Accounts { sel: 3 })));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('n'));
        assert!(matches!(
            app.overlay,
            Some(Overlay::NewAccount {
                harness: Harness::Claude,
                ..
            })
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_sidebar_slides_in_whole_instead_of_squeezing() {
        let (mut app, root) = with_reply("hello");
        let full = shot(&mut app, 150, 44);
        let half = crate::ui::draw::SIDEBAR_W as usize / 2;
        let glide = |from: f32, to: f32| crate::ui::anim::Glide {
            from,
            to,
            start: Instant::now() - Duration::from_millis(120),
            dur: Duration::from_secs(1000),
        };
        app.sidebar_w = glide(half as f32, half as f32 + 0.0001);
        let mid = shot(&mut app, 150, 44);
        let cols = |s: &str, from: usize, n: usize| -> Vec<String> {
            s.lines()
                .take(6)
                .map(|l| l.chars().skip(from).take(n).collect())
                .collect()
        };
        assert_eq!(cols(&mid, 0, half), cols(&full, half, half), "{mid}");
        app.sidebar_w = glide(0.0, crate::ui::draw::SIDEBAR_W);
        assert_eq!(app.on_tick(), Pace::Motion);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn frames_are_only_drawn_when_something_moves() {
        let (mut app, root) = with_reply("hello");
        app.sidebar_w = Glide::new(crate::ui::draw::SIDEBAR_W);
        for p in &mut app.panes {
            p.born = Instant::now() - Duration::from_secs(5);
            p.switched = p.born;
        }
        app.overlay_t = Tween::new(0.0);
        app.accent_t = Tween::new(1.0);
        app.palette_t = Tween::new(0.0);
        std::thread::sleep(Duration::from_millis(5));
        app.on_tick();
        assert_eq!(app.on_tick(), Pace::Still);
        app.new_thread();
        for p in &mut app.panes {
            p.born = Instant::now() - Duration::from_secs(5);
            p.switched = p.born;
        }
        app.dirty = false;
        assert_eq!(app.on_tick(), Pace::Ambient);
        assert!(!app.dirty);
        let _ = std::fs::remove_dir_all(root);
    }

    fn live_run(app: &mut App, tid: &str) {
        app.runs.insert(
            tid.to_string(),
            Run {
                prompt: "question goes here".into(),
                account: "claude:work".into(),
                auto: false,
                harness: Harness::Claude,
                model: "opus".into(),
                generation: 0,
                native: None,
                blocks: vec![Block::Text {
                    text: "first part".into(),
                }],
                partial: None,
                tool_live: HashMap::new(),
                started: Instant::now(),
                interrupted: None,
                excluded: Vec::new(),
                queue: VecDeque::new(),
                steered: Vec::new(),
                floor: None,
                cost: None,
                label: "Opus 5.5".into(),
                context: 0,
                window: 0,
                tally: Tally::default(),
            },
        );
    }

    #[test]
    fn background_tasks_show_until_they_finish() {
        let (mut app, root) = with_reply("hello");
        let tid = app.current.clone().unwrap();
        let task = crate::bus::BgTask {
            id: "b1".into(),
            kind: "local_bash".into(),
            description: "Wait for the release build".into(),
            started: now() - 75,
        };
        app.on_harness(&tid, 0, HarnessEvent::Background(vec![task]));
        let view = shot(&mut app, 170, 44);
        let status = view.lines().last().unwrap().to_string();
        assert!(
            status.contains("in background · Wait for the release build · 1m 1"),
            "{status}"
        );
        assert!(["◐", "◓", "◑", "◒"].iter().any(|g| status.contains(g)));
        app.on_harness(
            &tid,
            0,
            HarnessEvent::TaskDone {
                id: "b1".into(),
                status: "completed".into(),
            },
        );
        app.on_harness(&tid, 0, HarnessEvent::Background(Vec::new()));
        let view = shot(&mut app, 170, 44);
        assert!(view.contains("✓ Background task finished: Wait for the release build"));
        assert!(!view.lines().last().unwrap().contains("in background"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn queued_and_mid_turn_messages_are_visible_and_kept_in_order() {
        let (mut app, root) = with_reply("hello");
        let tid = app.current.clone().unwrap();
        live_run(&mut app, &tid);
        typed(&mut app, "do this later");
        press(&mut app, KeyCode::Enter);
        let view = shot(&mut app, 150, 44);
        assert!(view.contains("do this later"), "{view}");
        assert!(view.contains("◷ queued · sends when this turn ends · ctrl+s sends now"));
        press(&mut app, KeyCode::Up);
        assert_eq!(app.editor.text(), "do this later");
        assert!(app.runs[&tid].queue.is_empty());
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.editor.is_empty());
        assert_eq!(
            app.runs[&tid].steered,
            vec![(1, "do this later".to_string())]
        );
        let view = shot(&mut app, 150, 44);
        assert!(view.contains("↳ sent during the turn"), "{view}");
        app.runs.get_mut(&tid).unwrap().blocks.push(Block::Text {
            text: "second part".into(),
        });
        app.finalize(&tid, None, false);
        let th = &app.store.threads[&tid];
        let tail: Vec<(Role, String, bool)> = th
            .messages
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|m| (m.role, m.text(), m.steered))
            .collect();
        assert_eq!(
            tail,
            vec![
                (Role::Assistant, "first part".to_string(), false),
                (Role::User, "do this later".to_string(), true),
                (Role::Assistant, "second part".to_string(), false),
            ]
        );
        assert!(shot(&mut app, 150, 44).contains("↳ sent during the turn"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_message_box_selects_copies_cuts_and_follows_the_mouse() {
        let (mut app, root) = with_reply("hello");
        let ctrl = |app: &mut App, c: char| {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
        };
        typed(&mut app, "one two");
        ctrl(&mut app, 'a');
        assert_eq!(app.editor.selected().as_deref(), Some("one two"));
        typed(&mut app, "zebra quokka");
        assert_eq!(app.editor.text(), "zebra quokka");
        for _ in 0..6 {
            app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        }
        assert_eq!(app.editor.selected().as_deref(), Some("quokka"));
        ctrl(&mut app, 'c');
        assert_eq!(app.last_copy.take().as_deref(), Some("quokka"));
        assert!(!app.runs.contains_key(&app.current.clone().unwrap()));
        ctrl(&mut app, 'x');
        assert_eq!(app.editor.text(), "zebra ");
        assert_eq!(app.last_copy.take().as_deref(), Some("quokka"));
        app.editor.insert_str("quokka");
        press(&mut app, KeyCode::Home);
        render(&mut app);
        let z = find(&mut app, "zebra quokka");
        mouse(&mut app, DOWN, (z.0 + 1, z.1));
        mouse(&mut app, DRAG, (z.0 + 9, z.1));
        mouse(&mut app, UP, (z.0 + 9, z.1));
        assert_eq!(app.editor.selected().as_deref(), Some("ebra quo"));
        assert_eq!(app.last_copy.take().as_deref(), Some("ebra quo"));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 44)).unwrap();
        term.draw(|f| crate::ui::draw::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        assert_ne!(buf[(z.0 + 2, z.1)].bg, buf[(z.0 + 10, z.1)].bg);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.editor.selection(), None);
        mouse(&mut app, DOWN, (z.0 + 8, z.1));
        mouse(&mut app, UP, (z.0 + 8, z.1));
        mouse(&mut app, DOWN, (z.0 + 8, z.1));
        mouse(&mut app, UP, (z.0 + 8, z.1));
        assert_eq!(app.editor.selected().as_deref(), Some("quokka"));
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
        assert!(matches!(app.overlay, Some(Overlay::Accounts { .. })));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn importing_chats_keeps_the_selected_project() {
        let (mut app, root) = app();
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let pid = app.store.add_project(&work.display().to_string()).unwrap();
        app.current = None;
        app.panes[0].thread = None;
        app.panes[0].project = Some(pid.clone());
        app.cursor = app
            .side_items()
            .iter()
            .position(|i| *i == SideItem::Project(pid.clone()))
            .unwrap();
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        app.merge_imports(vec![crate::import::Imported {
            key: "claude:n1".into(),
            stamp: "1".into(),
            harness: Harness::Claude,
            account: "claude:default".into(),
            native_id: "n1".into(),
            cwd: other,
            title: "old chat".into(),
            model: None,
            created: now(),
            updated: now() + 1_000,
            messages: vec![Message::user("hi".into())],
            stats: Default::default(),
            context: 5_000,
        }]);
        assert!(app.store.threads.values().any(|t| t.title == "old chat"));
        assert_eq!(
            app.side_items().get(app.cursor),
            Some(&SideItem::Project(pid.clone()))
        );
        assert_eq!(app.selected_project(), Some(pid));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn context_shows_the_window_of_the_chosen_model() {
        let (mut app, root) = with_reply("hello");
        let tid = app.current.clone().unwrap();
        let th = app.store.threads.get_mut(&tid).unwrap();
        th.target.harness = Harness::Claude;
        th.bindings.push(crate::model::Binding {
            harness: Harness::Claude,
            account: "claude:work".into(),
            native_id: "n".into(),
            synced: 0,
            context: 91_800,
            window: 0,
            used_at: now(),
            floor: 0,
            packer: 0,
        });
        for (model, want) in [
            ("claude-opus-5-5", 1_000_000),
            ("claude-opus-4-6", 200_000),
            ("claude-haiku-5-5", 1_000_000),
        ] {
            app.store.threads.get_mut(&tid).unwrap().target.model = model.into();
            assert_eq!(app.context_info(&tid).unwrap().1, want, "{model}");
        }
        assert_eq!(App::pack_at(Harness::Claude, 1_000_000), 360_000);
        assert_eq!(App::pack_at(Harness::Claude, 200_000), 160_000);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn git_state_is_shown_for_the_project_folder() {
        let (mut app, root) = with_reply("hello");
        let tid = app.current.clone().unwrap();
        let pid = app.store.threads[&tid].project.clone();
        app.git.insert(pid.clone(), None);
        assert!(!shot(&mut app, 170, 44).contains("octo/app"));
        let info = crate::git::Info {
            repo: "octo/app".into(),
            branch: "main".into(),
            upstream: true,
            ahead: 2,
            modified: 3,
            untracked: 1,
            ..Default::default()
        };
        app.handle(AppMsg::Git(vec![(pid, Some(info))]));
        let wide = shot(&mut app, 170, 44);
        println!("{wide}");
        assert!(wide.contains("octo/app · main · 3 modified · 1 new · ↑2"));
        let small = shot(&mut app, 78, 30);
        assert!(small.contains("main · 4 changed · ↑2"), "{small}");
        app.split_pane(Some(tid), Some(false));
        let two = shot(&mut app, 200, 44);
        println!("{two}");
        assert!(two.contains("octo/app · main · 4 changed · ↑2 ─╯"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn altgr_characters_are_typed_not_commands() {
        let (mut app, root) = app();
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        for c in ['@', '{', '€'] {
            app.on_key(KeyEvent::new(KeyCode::Char(c), altgr));
        }
        assert_eq!(app.editor.text(), "@{€");
        let _ = std::fs::remove_dir_all(root);
    }

    fn mouse(app: &mut App, kind: MouseEventKind, at: (u16, u16)) {
        app.handle(AppMsg::Term(Event::Mouse(
            ratatui::crossterm::event::MouseEvent {
                kind,
                column: at.0,
                row: at.1,
                modifiers: KeyModifiers::NONE,
            },
        )));
        render(app);
    }

    fn find(app: &mut App, text: &str) -> (u16, u16) {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 44)).unwrap();
        term.draw(|f| crate::ui::draw::draw(f, app)).unwrap();
        let buf = term.backend().buffer();
        for y in 0..44 {
            let row: Vec<&str> = (0..140).map(|x| buf[(x, y)].symbol()).collect();
            for x in 34..140 {
                if row[x..].concat().starts_with(text) {
                    return (x as u16, y);
                }
            }
        }
        panic!("ekranda yok: {text}");
    }

    const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
    const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
    const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

    fn with_reply(text: &str) -> (App, PathBuf) {
        let (mut app, root) = app();
        app.store.state.settings.sidebar = true;
        app.sidebar_w = Glide::new(crate::ui::draw::SIDEBAR_W);
        let tid = app.current.clone().unwrap();
        let th = app.store.threads.get_mut(&tid).unwrap();
        th.messages.push(Message::user("question goes here".into()));
        th.messages.push(Message {
            meter: None,
            id: new_id(),
            role: Role::Assistant,
            blocks: vec![Block::Text { text: text.into() }],
            origin: None,
            ts: now(),
            steered: false,
        });
        render(&mut app);
        (app, root)
    }

    #[test]
    fn mouse_selection_copies_the_original_text() {
        let long = "alpha bravo charlie delta echo foxtrot golf hotel india juliett kilo lima mike november oscar papa quebec romeo sierra tango uniform victor";
        let md = format!("{long}\n\n```rust\nfn main() {{\n    let x = 1;\n}}\n```\nlast words");
        let (mut app, root) = with_reply(&md);
        let from = find(&mut app, "alpha");
        let to = find(&mut app, "victor");
        assert!(to.1 > from.1, "satır sarılmalı");
        mouse(&mut app, DOWN, from);
        mouse(&mut app, DRAG, (to.0 + 5, to.1));
        mouse(&mut app, UP, (to.0 + 5, to.1));
        assert_eq!(app.copied.take().as_deref(), Some(long));

        let from = find(&mut app, "fn main");
        let to = find(&mut app, "last words");
        mouse(&mut app, DOWN, from);
        mouse(&mut app, DRAG, (to.0 + 3, to.1));
        mouse(&mut app, UP, (to.0 + 3, to.1));
        assert_eq!(
            app.copied.take().as_deref(),
            Some("fn main() {\n    let x = 1;\n}\nlast")
        );
        mouse(&mut app, DOWN, (to.0 + 3, to.1));
        mouse(&mut app, DRAG, from);
        mouse(&mut app, UP, from);
        assert_eq!(
            app.copied.take().as_deref(),
            Some("fn main() {\n    let x = 1;\n}\nlast"),
            "ters yönde de aynı metin seçilmeli"
        );

        let word = find(&mut app, "foxtrot");
        let at = (word.0 + 2, word.1);
        app.last_click = None;
        for _ in 0..2 {
            mouse(&mut app, DOWN, at);
            mouse(&mut app, UP, at);
        }
        assert_eq!(app.copied.take().as_deref(), Some("foxtrot"));
        app.last_click = None;
        mouse(&mut app, DOWN, at);
        mouse(&mut app, UP, at);
        assert!(app.copied.is_none() && app.selection.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn dragging_past_the_edge_scrolls_and_extends() {
        let body: Vec<String> = (0..120).map(|i| format!("- row {i:03}")).collect();
        let (mut app, root) = with_reply(&body.join("\n"));
        let from = find(&mut app, "row 115");
        mouse(&mut app, DOWN, (from.0 + 6, from.1));
        mouse(&mut app, DRAG, (from.0, 0));
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(4));
            app.on_tick();
            render(&mut app);
        }
        mouse(&mut app, UP, (from.0, 0));
        let text = app.copied.take().unwrap();
        let rows = text.lines().count();
        assert!(rows > 45, "{rows} satır");
        assert!(text.ends_with("row 115"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pasted_media_becomes_a_chip_and_is_sent_as_a_marker() {
        let (mut app, root) = app();
        let shot = root.join("shot one.png");
        image::RgbImage::new(8, 8).save(&shot).unwrap();
        crate::vault::init(root.join("vault"));
        app.editor.set("what is wrong in ");
        app.on_paste(&shot.display().to_string());
        assert_eq!(app.attaching.len(), 1);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.editor.text(),
            "what is wrong in ",
            "hazır olmadan gitmemeli"
        );
        let loaded = attach::load(Source::Paths(vec![shot.clone()]));
        app.on_attached(app.focused, loaded);
        assert_eq!(app.editor.text(), "what is wrong in [Image #1] ");
        let sent = attach::expand(&app.editor.text(), &app.markers);
        assert!(sent.contains("[image #1 · recall id=v"));
        assert!(sent.contains("shot one.png"));
        app.on_paste("just text");
        assert!(app.editor.text().ends_with("[Image #1] just text"));
        app.editor.clear();
        app.on_paste("/model");
        assert_eq!(app.editor.text(), "/model");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hyprland_style_window_keys() {
        let (mut app, root) = app();
        app.store.state.settings.sidebar = true;
        render(&mut app);
        let first = app.focused;
        app.editor.set("ilk pencerede taslak");
        alt(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
        assert!(
            matches!(app.overlay, Some(Overlay::Projects { .. })),
            "bölünce proje seçici açılmalı"
        );
        press(&mut app, KeyCode::Enter);
        if matches!(app.overlay, Some(Overlay::ProjectChats { .. })) {
            press(&mut app, KeyCode::Enter);
        }
        assert_eq!(app.panes.len(), 2);
        let second = app.focused;
        assert_ne!(first, second);
        assert!(app.editor.is_empty());
        alt(&mut app, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(app.focused, first);
        assert_eq!(app.editor.text(), "ilk pencerede taslak");
        alt(&mut app, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Sidebar);
        alt(&mut app, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Input);
        alt(&mut app, KeyCode::Char('l'), KeyModifiers::NONE);
        assert_eq!(app.focused, second);
        let before = app.tree.clone();
        alt(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
        assert_ne!(app.tree, before);
        alt(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
        assert_eq!(app.tree.leaves(), vec![second, first]);
        alt(&mut app, KeyCode::Char('f'), KeyModifiers::NONE);
        assert!(app.zoom);
        alt(&mut app, KeyCode::Char('f'), KeyModifiers::NONE);
        assert!(!app.zoom);
        let tid = app.store.threads.keys().next().cloned().unwrap();
        app.focus_pane(first);
        app.current = None;
        app.split_pane(Some(tid.clone()), None);
        render(&mut app);
        assert_eq!(app.panes.len(), 3);
        app.focus_pane(first);
        app.open_thread(&tid);
        assert_eq!(app.current.as_deref(), Some(tid.as_str()));
        assert_ne!(
            app.focused, first,
            "açık sohbet ikinci kez açılmaz, o pencereye odaklanır"
        );
        alt(&mut app, KeyCode::Char('q'), KeyModifiers::NONE);
        assert_eq!(app.panes.len(), 2);
        alt(&mut app, KeyCode::Char('q'), KeyModifiers::NONE);
        alt(&mut app, KeyCode::Char('q'), KeyModifiers::NONE);
        assert_eq!(app.panes.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn repack_policy_thresholds() {
        let (mut app, root) = app();
        let tid = app.current.clone().unwrap();
        let b = |context: u64, idle: i64, window: u64| crate::model::Binding {
            harness: Harness::Claude,
            account: "claude:x".into(),
            native_id: "n".into(),
            synced: 0,
            context,
            window,
            used_at: now() - idle,
            floor: 0,
            packer: 0,
        };
        assert_eq!(
            app.repack_mode(&tid, &b(50_000, 10, 0), Harness::Claude, None),
            None,
            "sıcak ve küçük: aynen sürer"
        );
        assert_eq!(
            app.repack_mode(&tid, &b(300_000, 10, 0), Harness::Claude, None),
            None,
            "warm cache under 360k is left alone"
        );
        assert_eq!(
            app.repack_mode(&tid, &b(370_000, 10, 0), Harness::Claude, None),
            Some(Pack::DEEP),
            "büyük: derin paket"
        );
        let mut tight = b(380_000, 10, 0);
        tight.floor = 300_000;
        tight.packer = crate::model::PACKER;
        assert_eq!(
            app.repack_mode(&tid, &tight, Harness::Claude, None),
            None,
            "son paket 180k'da kaldıysa hemen tekrar paketlemez"
        );
        tight.context = 460_000;
        assert_eq!(
            app.repack_mode(&tid, &tight, Harness::Claude, None),
            Some(Pack::DEEP)
        );
        assert_eq!(
            app.repack_mode(&tid, &b(150_000, 7_200, 0), Harness::Claude, None),
            Some(Pack::FOLD),
            "cold cache folds before the rewrite"
        );
        assert_eq!(
            app.repack_mode(&tid, &b(150_000, 600, 0), Harness::Claude, None),
            None,
            "warm cache stays untouched"
        );
        let warm = b(150_000, 600, 0);
        assert_eq!(
            app.repack_mode(&tid, &warm, Harness::Claude, Some(&warm.account)),
            None,
            "same account keeps its warm cache"
        );
        assert_eq!(
            app.repack_mode(&tid, &warm, Harness::Claude, Some("claude:other")),
            Some(Pack::FOLD),
            "a new account has no cache, so fold before rewriting"
        );
        assert_eq!(
            app.repack_mode(&tid, &b(190_000, 10, 258_400), Harness::Codex, None),
            Some(Pack::DEEP)
        );
        app.repack_next.insert(tid.clone());
        assert_eq!(
            app.repack_mode(&tid, &b(10, 10, 0), Harness::Claude, None),
            Some(Pack::DEEP),
            "/repack zorlar"
        );
        app.store.state.settings.lossless = false;
        assert_eq!(
            app.repack_mode(&tid, &b(900_000, 10, 0), Harness::Claude, None),
            None,
            "kapalıyken hiç paketleme yok"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn slash_palette_flow() {
        let (mut app, root) = app();
        typed(&mut app, "/");
        assert!(app.palette_visible());
        assert_eq!(app.palette_items()[0].label, "/model");
        typed(&mut app, "pa");
        assert_eq!(app.palette_items()[0].label, "/panel");
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.editor.text(), "/panel");
        assert_eq!(app.focus, Focus::Input);
        app.editor.clear();
        typed(&mut app, "/mo");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.overlay, Some(Overlay::Picker { .. })));
        assert!(app.editor.is_empty());
        app.overlay = None;
        typed(&mut app, "/model op");
        assert_eq!(app.palette_items()[0].label, "Claude Opus");
        app.editor.clear();
        typed(&mut app, "/claude hai");
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(app.overlay, Some(Overlay::Effort { .. })),
            "model seçince effort adımı açılmalı"
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        if matches!(app.overlay, Some(Overlay::AccountPick { .. })) {
            press(&mut app, KeyCode::Enter);
        }
        app.overlay = None;
        assert_eq!(app.target().model, "haiku");
        assert!(app.target().effort.is_some(), "seçilen effort uygulanmalı");
        assert_eq!(app.target().harness, Harness::Claude);
        assert_eq!(
            app.thread().unwrap().permission,
            crate::model::Permission::Yolo,
            "varsayılan bypass olmalı"
        );
        typed(&mut app, "/perm ask");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.thread().unwrap().permission,
            crate::model::Permission::Ask
        );
        typed(&mut app, "/");
        press(&mut app, KeyCode::Esc);
        assert!(!app.palette_visible());
        assert!(app.runs.is_empty());
        app.editor.clear();
        typed(&mut app, "/rename Yeni başlık");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.thread().unwrap().title, "Yeni başlık");
        typed(&mut app, "/account oto");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.thread().unwrap().target.account, AUTO);
        assert!(
            app.runs.is_empty(),
            "komutlar modele mesaj olarak gitmemeli"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
