use ratatui::crossterm::event::Event;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::accounts::Usage;
use crate::model::{Block, Harness};

#[derive(Clone, Debug)]
pub enum PermKey {
    Claude { request_id: String },
    Codex { account: String, rpc_id: Value },
}

#[derive(Clone, Debug)]
pub struct PermissionRequest {
    pub key: PermKey,
    pub tool: String,
    pub detail: String,
    pub input: Value,
    pub suggestions: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    AllowAlways,
    Deny,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BgTask {
    pub id: String,
    pub kind: String,
    pub description: String,
    pub started: i64,
}

#[derive(Clone, Debug)]
pub enum HarnessEvent {
    Background(Vec<BgTask>),
    TaskDone {
        id: String,
        status: String,
    },
    Session {
        native_id: String,
        model: Option<String>,
    },
    TextDelta {
        item: Option<String>,
        text: String,
    },
    ThinkingDelta {
        item: Option<String>,
        text: String,
    },
    Commit {
        item: Option<String>,
        block: Block,
    },
    ToolStart {
        id: String,
        name: String,
        input: Value,
    },
    ToolOutput {
        id: String,
        delta: String,
    },
    ToolEnd {
        id: String,
        output: String,
        is_error: bool,
    },
    Permission(PermissionRequest),
    Usage(Usage),
    Compacted,
    Context {
        tokens: u64,
        window: Option<u64>,
    },
    Request {
        model: String,
        usage: Value,
    },
    Produced {
        tokens: u64,
    },
    Drafting {
        chars: usize,
    },
    Spend {
        model: String,
        spend: crate::model::Spend,
    },
    Warn(String),
    Done {
        error: Option<String>,
        rate_limited: bool,
        cost: Option<f64>,
    },
    Exited {
        error: Option<String>,
    },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Default)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
    pub default: bool,
    #[serde(default)]
    pub programs: Vec<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug)]
pub enum AppMsg {
    Term(Event),
    Harness {
        thread: String,
        generation: u64,
        ev: HarnessEvent,
    },
    Usage {
        account: String,
        usage: Usage,
    },
    AccountMeta {
        account: String,
        email: Option<String>,
        plan: Option<String>,
    },
    Models {
        harness: Harness,
        account: String,
        models: Vec<ModelInfo>,
    },
    Toast {
        text: String,
        error: bool,
    },
    Imported(Vec<crate::import::Imported>),
    Attached {
        pane: u64,
        loaded: crate::attach::Loaded,
    },
    CopyFailed(String),
    Git(Vec<(String, Option<crate::git::Info>)>),
    SteerFailed {
        thread: String,
        text: String,
    },
    Update {
        status: crate::update::Status,
        asked: bool,
    },
}

pub type Bus = UnboundedSender<AppMsg>;
