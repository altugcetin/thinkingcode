use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::accounts::Usage;
use crate::bus::{AppMsg, Bus, Decision, HarnessEvent, ModelInfo, PermKey, PermissionRequest};
use crate::model::{Block, Harness, Permission};

type Pending = HashMap<u64, oneshot::Sender<Result<Value, String>>>;

pub struct CodexClient {
    pub account: String,
    out: mpsc::UnboundedSender<String>,
    pending: Mutex<Pending>,
    next: AtomicU64,
    routes: Mutex<HashMap<String, String>>,
    turns: Mutex<HashMap<String, (String, String)>>,
    loaded: Mutex<HashSet<String>>,
    models: Mutex<HashMap<String, String>>,
    totals: Mutex<HashMap<String, u64>>,
    seen: Mutex<HashSet<String>>,
    errors: Mutex<HashMap<String, (String, bool)>>,
    alive: AtomicBool,
    bus: Bus,
}

pub struct CodexTurn {
    pub thread: String,
    pub cwd: PathBuf,
    pub model: String,
    pub effort: Option<String>,
    pub permission: Permission,
    pub resume: Option<String>,
    pub inject: Vec<Value>,
    pub prompt: String,
    pub mcp: Option<Value>,
}

fn policy(p: Permission) -> (&'static str, &'static str) {
    match p {
        Permission::Ask => ("untrusted", "workspace-write"),
        Permission::Edits => ("on-request", "workspace-write"),
        Permission::Yolo => ("never", "danger-full-access"),
    }
}

impl CodexClient {
    pub async fn start(
        bin: &str,
        home: &Path,
        account: String,
        bus: Bus,
    ) -> Result<Arc<CodexClient>> {
        let mut child = Command::new(bin)
            .arg("app-server")
            .env("CODEX_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("could not start {bin} app-server"))?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let client = Arc::new(CodexClient {
            account,
            out: out_tx,
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            routes: Mutex::new(HashMap::new()),
            turns: Mutex::new(HashMap::new()),
            loaded: Mutex::new(HashSet::new()),
            models: Mutex::new(HashMap::new()),
            totals: Mutex::new(HashMap::new()),
            seen: Mutex::new(HashSet::new()),
            errors: Mutex::new(HashMap::new()),
            alive: AtomicBool::new(true),
            bus,
        });

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    line = out_rx.recv() => match line {
                        Some(mut l) => {
                            l.push('\n');
                            if stdin.write_all(l.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                                break;
                            }
                        }
                        None => {
                            let _ = child.kill().await;
                            break;
                        }
                    },
                    _ = child.wait() => break,
                }
            }
        });

        let weak: Weak<CodexClient> = Arc::downgrade(&client);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(c) = weak.upgrade() else { return };
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    c.dispatch(v);
                }
            }
            if let Some(c) = weak.upgrade() {
                c.on_exit();
            }
        });

        client
            .request("initialize", json!({"clientInfo": {"name": "thinkingcode", "title": "ThinkingCode", "version": env!("CARGO_PKG_VERSION")}}))
            .await?;
        client.notify("initialized", None);
        Ok(client)
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| anyhow!("lock poisoned"))?
            .insert(id, tx);
        let msg = json!({"id": id, "method": method, "params": params});
        self.out
            .send(msg.to_string())
            .map_err(|_| anyhow!("codex app-server is not running"))?;
        match tokio::time::timeout(std::time::Duration::from_secs(120), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(anyhow!("{method}: {e}")),
            Ok(Err(_)) => Err(anyhow!("codex app-server exited")),
            Err(_) => Err(anyhow!("{method}: timed out")),
        }
    }

    pub fn notify(&self, method: &str, params: Option<Value>) {
        let msg = match params {
            Some(p) => json!({"method": method, "params": p}),
            None => json!({"method": method}),
        };
        let _ = self.out.send(msg.to_string());
    }

    fn respond(&self, id: Value, result: Value) {
        let _ = self
            .out
            .send(json!({"id": id, "result": result}).to_string());
    }

    fn respond_error(&self, id: Value, message: &str) {
        let _ = self
            .out
            .send(json!({"id": id, "error": {"code": -32601, "message": message}}).to_string());
    }

    pub fn decide(&self, rpc_id: Value, decision: Decision) {
        let d = match decision {
            Decision::Allow => "accept",
            Decision::AllowAlways => "acceptForSession",
            Decision::Deny => "decline",
        };
        self.respond(rpc_id, json!({"decision": d}));
    }

    pub async fn steer(&self, thread: &str, prompt: &str) -> Result<()> {
        let entry = self.turns.lock().ok().and_then(|t| t.get(thread).cloned());
        let Some((tid, turn)) = entry else {
            anyhow::bail!("no active turn");
        };
        self.request(
            "turn/steer",
            json!({"threadId": tid, "expectedTurnId": turn, "input": crate::attach::codex_input(prompt)}),
        )
        .await?;
        Ok(())
    }

    pub async fn interrupt(&self, thread: &str) {
        let entry = self.turns.lock().ok().and_then(|t| t.get(thread).cloned());
        if let Some((tid, turn)) = entry {
            let _ = self
                .request("turn/interrupt", json!({"threadId": tid, "turnId": turn}))
                .await;
        }
    }

    pub async fn refresh_meta(&self, with_models: bool) {
        if let Ok(v) = self.request("account/read", json!({})).await {
            let acc = v.get("account").cloned().unwrap_or(Value::Null);
            let email = acc.get("email").and_then(Value::as_str).map(str::to_string);
            let plan = acc
                .get("planType")
                .and_then(Value::as_str)
                .map(str::to_string);
            let _ = self.bus.send(AppMsg::AccountMeta {
                account: self.account.clone(),
                email,
                plan,
            });
        }
        if let Ok(v) = self.request("account/rateLimits/read", Value::Null).await
            && let Some(u) = main_rate(&v).map(parse_rate)
        {
            let _ = self.bus.send(AppMsg::Usage {
                account: self.account.clone(),
                usage: u,
            });
        }
        if with_models && let Ok(v) = self.request("model/list", json!({})).await {
            let models = v
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|m| !m.get("hidden").and_then(Value::as_bool).unwrap_or(false))
                .filter_map(|m| {
                    let id = m
                        .get("model")
                        .or_else(|| m.get("id"))
                        .and_then(Value::as_str)?
                        .to_string();
                    let label = m
                        .get("displayName")
                        .and_then(Value::as_str)
                        .unwrap_or(&id)
                        .to_string();
                    let efforts = m
                        .get("supportedReasoningEfforts")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|e| {
                            e.as_str()
                                .or_else(|| e.get("reasoningEffort").and_then(Value::as_str))
                                .or_else(|| e.get("effort").and_then(Value::as_str))
                                .map(str::to_string)
                        })
                        .collect();
                    let default = m.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
                    let programs = m
                        .pointer("/availableAccessPrograms/cyber")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .filter(|p| *p != "standard")
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let description = m
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    Some(ModelInfo {
                        id,
                        label,
                        efforts,
                        default,
                        programs,
                        description,
                    })
                })
                .collect::<Vec<_>>();
            if !models.is_empty() {
                let _ = self.bus.send(AppMsg::Models {
                    harness: Harness::Codex,
                    account: self.account.clone(),
                    models,
                });
            }
        }
    }

    pub async fn run_turn(&self, turn: CodexTurn) -> Result<()> {
        let (approval, sandbox) = policy(turn.permission);
        let cwd = turn.cwd.display().to_string();
        let codex_thread = match turn.resume {
            Some(id) => {
                let loaded = self.loaded.lock().map(|l| l.contains(&id)).unwrap_or(false);
                if !loaded {
                    self.request(
                        "thread/resume",
                        json!({"threadId": id, "cwd": cwd, "model": turn.model, "approvalPolicy": approval, "sandbox": sandbox, "config": turn.mcp}),
                    )
                    .await?;
                    if let Ok(mut l) = self.loaded.lock() {
                        l.insert(id.clone());
                    }
                }
                id
            }
            None => {
                let r = self
                    .request(
                        "thread/start",
                        json!({"cwd": cwd, "model": turn.model, "approvalPolicy": approval, "sandbox": sandbox, "config": turn.mcp}),
                    )
                    .await?;
                let id = r
                    .pointer("/thread/id")
                    .and_then(Value::as_str)
                    .context("thread/start returned no id")?
                    .to_string();
                if let Ok(mut l) = self.loaded.lock() {
                    l.insert(id.clone());
                }
                if !turn.inject.is_empty() {
                    self.request(
                        "thread/inject_items",
                        json!({"threadId": id, "items": turn.inject}),
                    )
                    .await?;
                }
                id
            }
        };
        if let Ok(mut r) = self.routes.lock() {
            r.insert(codex_thread.clone(), turn.thread.clone());
        }
        if let Ok(mut m) = self.models.lock() {
            m.insert(codex_thread.clone(), turn.model.clone());
        }
        let _ = self.bus.send(AppMsg::Harness {
            thread: turn.thread.clone(),
            generation: 0,
            ev: HarnessEvent::Session {
                native_id: codex_thread.clone(),
                model: Some(turn.model.clone()),
            },
        });
        let mut params = json!({
            "threadId": codex_thread,
            "input": crate::attach::codex_input(&turn.prompt),
            "model": turn.model,
            "approvalPolicy": approval,
        });
        if let Some(e) = &turn.effort {
            params["effort"] = json!(e);
        }
        let r = self.request("turn/start", params).await?;
        if let Some(turn_id) = r.pointer("/turn/id").and_then(Value::as_str)
            && let Ok(mut t) = self.turns.lock()
        {
            t.insert(turn.thread.clone(), (codex_thread, turn_id.to_string()));
        }
        Ok(())
    }

    fn emit(&self, thread: &str, ev: HarnessEvent) {
        let _ = self.bus.send(AppMsg::Harness {
            thread: thread.to_string(),
            generation: 0,
            ev,
        });
    }

    fn route(&self, params: &Value) -> Option<String> {
        let tid = params.get("threadId").and_then(Value::as_str)?;
        self.routes.lock().ok()?.get(tid).cloned()
    }

    fn dispatch(&self, v: Value) {
        let method = v.get("method").and_then(Value::as_str).map(str::to_string);
        let id = v.get("id").cloned();
        match (method, id) {
            (None, Some(id)) => {
                let Some(n) = id.as_u64() else { return };
                let tx = self.pending.lock().ok().and_then(|mut p| p.remove(&n));
                if let Some(tx) = tx {
                    let res = match v.get("error") {
                        Some(e) => Err(e
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("error")
                            .to_string()),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(res);
                }
            }
            (Some(m), Some(id)) => {
                self.on_request(&m, id, v.get("params").cloned().unwrap_or(Value::Null))
            }
            (Some(m), None) => {
                self.on_notification(&m, v.get("params").cloned().unwrap_or(Value::Null))
            }
            _ => {}
        }
    }

    fn on_request(&self, method: &str, id: Value, params: Value) {
        let Some(thread) = self.route(&params) else {
            self.respond_error(id, "unknown thread");
            return;
        };
        let (tool, detail) = match method {
            "item/commandExecution/requestApproval" => {
                let cmd = params
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let reason = params.get("reason").and_then(Value::as_str).unwrap_or("");
                (
                    "Bash".to_string(),
                    if reason.is_empty() {
                        cmd
                    } else {
                        format!("{cmd}\n{reason}")
                    },
                )
            }
            "item/fileChange/requestApproval" => {
                let reason = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("file change");
                ("apply_patch".to_string(), reason.to_string())
            }
            _ => {
                self.respond_error(id, "thinkingcode does not support this request");
                return;
            }
        };
        self.emit(
            &thread,
            HarnessEvent::Permission(PermissionRequest {
                key: PermKey::Codex {
                    account: self.account.clone(),
                    rpc_id: id,
                },
                tool,
                detail,
                input: params,
                suggestions: Value::Null,
            }),
        );
    }

    fn on_notification(&self, method: &str, p: Value) {
        if method == "account/rateLimits/updated" {
            if let Some(u) = main_rate(&p).map(parse_rate) {
                let _ = self.bus.send(AppMsg::Usage {
                    account: self.account.clone(),
                    usage: u,
                });
            }
            return;
        }
        let Some(thread) = self.route(&p) else { return };
        let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match method {
            "item/agentMessage/delta" => self.emit(
                &thread,
                HarnessEvent::TextDelta {
                    item: Some(s("itemId")),
                    text: s("delta"),
                },
            ),
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => self.emit(
                &thread,
                HarnessEvent::ThinkingDelta {
                    item: Some(s("itemId")),
                    text: s("delta"),
                },
            ),
            "item/commandExecution/outputDelta" => self.emit(
                &thread,
                HarnessEvent::ToolOutput {
                    id: s("itemId"),
                    delta: s("delta"),
                },
            ),
            "item/started" => {
                if p.pointer("/item/type").and_then(Value::as_str) == Some("contextCompaction") {
                    self.emit(&thread, HarnessEvent::Compacted);
                }
                if let Some(item) = p.get("item")
                    && let Some(ev) = tool_start(item)
                {
                    if let Some(id) = item.get("id").and_then(Value::as_str)
                        && let Ok(mut seen) = self.seen.lock()
                    {
                        seen.insert(id.to_string());
                    }
                    self.emit(&thread, ev);
                }
            }
            "item/completed" => {
                if let Some(item) = p.get("item") {
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let seen = self.seen.lock().map(|mut s| s.remove(&id)).unwrap_or(false);
                    if !seen && let Some(ev) = tool_start(item) {
                        self.emit(&thread, ev);
                    }
                    if let Some(ev) = item_done(item) {
                        self.emit(&thread, ev);
                    }
                }
            }
            "thread/tokenUsage/updated" => {
                let tid = s("threadId");
                let total = p
                    .pointer("/tokenUsage/total/totalTokens")
                    .and_then(Value::as_u64);
                let fresh = self
                    .totals
                    .lock()
                    .map(|mut t| {
                        let seen = total.is_some() && t.get(&tid) == total.as_ref();
                        if let Some(v) = total {
                            t.insert(tid.clone(), v);
                        }
                        !seen
                    })
                    .unwrap_or(false);
                let current = match p.get("turnId").and_then(Value::as_str) {
                    Some(turn) => self
                        .turns
                        .lock()
                        .map(|t| t.get(&thread).is_some_and(|(_, active)| active == turn))
                        .unwrap_or(false),
                    None => true,
                };
                if let Some(tokens) = p
                    .pointer("/tokenUsage/last/totalTokens")
                    .or_else(|| p.pointer("/tokenUsage/last/inputTokens"))
                    .and_then(Value::as_u64)
                {
                    let window = p
                        .pointer("/tokenUsage/modelContextWindow")
                        .and_then(Value::as_u64);
                    self.emit(&thread, HarnessEvent::Context { tokens, window });
                }
                if fresh
                    && current
                    && let Some(last) = p.pointer("/tokenUsage/last")
                {
                    let n = |k: &str| last.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let model = self
                        .models
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&tid).cloned())
                        .unwrap_or_else(|| "codex".into());
                    let spend = crate::pricing::codex_spend(
                        &model,
                        n("inputTokens"),
                        n("cachedInputTokens"),
                        n("outputTokens"),
                        n("cacheWriteInputTokens"),
                    );
                    self.emit(&thread, HarnessEvent::Spend { model, spend });
                }
            }
            "thread/compacted" => self.emit(&thread, HarnessEvent::Compacted),
            "turn/started" => {
                if let Some(turn) = p.pointer("/turn/id").and_then(Value::as_str)
                    && let Ok(mut t) = self.turns.lock()
                {
                    t.insert(thread.clone(), (s("threadId"), turn.to_string()));
                }
            }
            "error" => {
                let msg = p
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("error")
                    .to_string();
                let info = p
                    .pointer("/error/codexErrorInfo")
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let limited = info.contains("usageLimitExceeded")
                    || info.contains("rateLimitExceeded")
                    || msg.to_lowercase().contains("usage limit");
                if p.get("willRetry").and_then(Value::as_bool).unwrap_or(false) {
                    self.emit(&thread, HarnessEvent::Warn(msg));
                } else if let Ok(mut e) = self.errors.lock() {
                    e.insert(thread.clone(), (msg, limited));
                }
            }
            "turn/completed" => {
                let status = p
                    .pointer("/turn/status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                let stored = self.errors.lock().ok().and_then(|mut e| e.remove(&thread));
                let turn_err = p
                    .pointer("/turn/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let info = p
                    .pointer("/turn/error/codexErrorInfo")
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let (error, mut limited) = match status {
                    "failed" => (
                        Some(
                            turn_err
                                .or_else(|| stored.as_ref().map(|s| s.0.clone()))
                                .unwrap_or_else(|| "turn failed".into()),
                        ),
                        stored.as_ref().is_some_and(|s| s.1),
                    ),
                    _ => (None, false),
                };
                limited |=
                    info.contains("usageLimitExceeded") || info.contains("rateLimitExceeded");
                if let Ok(mut t) = self.turns.lock() {
                    t.remove(&thread);
                }
                self.emit(
                    &thread,
                    HarnessEvent::Done {
                        error,
                        rate_limited: limited,
                        cost: None,
                    },
                );
            }
            _ => {}
        }
    }

    fn on_exit(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Ok(mut p) = self.pending.lock() {
            p.clear();
        }
        let active: Vec<String> = self
            .turns
            .lock()
            .map(|t| t.keys().cloned().collect())
            .unwrap_or_default();
        for thread in active {
            self.emit(
                &thread,
                HarnessEvent::Exited {
                    error: Some("codex app-server exited".into()),
                },
            );
        }
    }
}

fn main_rate(v: &Value) -> Option<&Value> {
    let snapshot = v
        .pointer("/rateLimitsByLimitId/codex")
        .filter(|s| s.is_object())
        .or_else(|| v.get("rateLimits"))?;
    match snapshot.get("limitId").and_then(Value::as_str) {
        Some(id) if id != "codex" => None,
        _ => Some(snapshot),
    }
}

fn parse_rate(snapshot: &Value) -> Usage {
    let mut u = Usage::default();
    let monthly = matches!(
        snapshot.get("planType").and_then(Value::as_str),
        Some("free") | Some("go")
    );
    for key in ["primary", "secondary"] {
        let Some(w) = snapshot.get(key).filter(|w| !w.is_null()) else {
            continue;
        };
        let used = w.get("usedPercent").and_then(Value::as_f64);
        let reset = w.get("resetsAt").and_then(Value::as_i64);
        let fallback = match (key, monthly) {
            ("primary", false) => 300,
            ("primary", true) => 43_200,
            _ => 10_080,
        };
        let mins = w
            .get("windowDurationMins")
            .and_then(Value::as_i64)
            .unwrap_or(fallback);
        if mins <= 1440 {
            u.five = used;
            u.five_reset = reset;
        } else {
            u.week = used;
            u.week_reset = reset;
        }
    }
    if snapshot
        .get("rateLimitReachedType")
        .is_some_and(|v| !v.is_null())
    {
        u.blocked_until = u.five_reset.or(u.week_reset);
    }
    u
}

pub fn tool_start(item: &Value) -> Option<HarnessEvent> {
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    let s = |k: &str| {
        item.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let (name, input) = match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => ("Bash".to_string(), json!({"command": s("command")})),
        "fileChange" => (
            "apply_patch".to_string(),
            json!({"changes": item.get("changes").cloned().unwrap_or(json!([]))}),
        ),
        "mcpToolCall" => (
            format!("mcp__{}__{}", s("server"), s("tool")),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        "dynamicToolCall" => (
            s("tool"),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        "webSearch" => ("web_search".to_string(), json!({"query": s("query")})),
        "imageView" => ("view_image".to_string(), json!({"path": s("path")})),
        _ => return None,
    };
    Some(HarnessEvent::ToolStart { id, name, input })
}

pub fn item_done(item: &Value) -> Option<HarnessEvent> {
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    let s = |k: &str| {
        item.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let status = s("status");
    let failed = status == "failed" || status == "declined";
    let ev = match item.get("type").and_then(Value::as_str)? {
        "agentMessage" => HarnessEvent::Commit {
            item: Some(id),
            block: Block::Text { text: s("text") },
        },
        "reasoning" => {
            let parts = |k: &str| {
                item.get(k)
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            };
            let text = parts("summary");
            HarnessEvent::Commit {
                item: Some(id),
                block: Block::Thinking {
                    text: if text.is_empty() {
                        parts("content")
                    } else {
                        text
                    },
                },
            }
        }
        "commandExecution" => {
            let code = item.get("exitCode").and_then(Value::as_i64);
            let mut output = s("aggregatedOutput");
            if status == "declined" && output.is_empty() {
                output = "denied by the user".into();
            }
            HarnessEvent::ToolEnd {
                id,
                output,
                is_error: failed || code.is_some_and(|c| c != 0),
            }
        }
        "fileChange" => {
            let paths = item
                .get("changes")
                .and_then(Value::as_array)
                .map(|c| {
                    c.iter()
                        .map(|x| {
                            let kind = x
                                .get("kind")
                                .map(|k| {
                                    k.get("type")
                                        .and_then(Value::as_str)
                                        .or(k.as_str())
                                        .unwrap_or("")
                                        .to_string()
                                })
                                .unwrap_or_default();
                            format!(
                                "{} {}",
                                kind,
                                x.get("path").and_then(Value::as_str).unwrap_or("")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            HarnessEvent::ToolEnd {
                id,
                output: format!("{status}\n{paths}").trim().to_string(),
                is_error: failed,
            }
        }
        "mcpToolCall" | "dynamicToolCall" => {
            let output = match item.get("error").filter(|e| !e.is_null()) {
                Some(e) => e.to_string(),
                None => item
                    .pointer("/result/content")
                    .and_then(Value::as_array)
                    .map(|c| {
                        c.iter()
                            .filter_map(|x| x.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_else(|| {
                        item.get("result")
                            .map(|r| r.to_string())
                            .unwrap_or_default()
                    }),
            };
            HarnessEvent::ToolEnd {
                id,
                output,
                is_error: failed,
            }
        }
        "webSearch" => HarnessEvent::ToolEnd {
            id,
            output: item
                .get("results")
                .map(|r| r.to_string())
                .unwrap_or_else(|| s("query")),
            is_error: false,
        },
        "imageView" => HarnessEvent::ToolEnd {
            id,
            output: s("path"),
            is_error: false,
        },
        _ => return None,
    };
    Some(ev)
}

pub struct CodexHub {
    pub bin: String,
    bus: Bus,
    clients: tokio::sync::Mutex<HashMap<String, Arc<CodexClient>>>,
}

impl CodexHub {
    pub fn new(bin: String, bus: Bus) -> CodexHub {
        CodexHub {
            bin,
            bus,
            clients: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    pub async fn get(&self, account: &str, home: &Path) -> Result<Arc<CodexClient>> {
        let mut map = self.clients.lock().await;
        if let Some(c) = map.get(account)
            && c.alive()
        {
            return Ok(c.clone());
        }
        let c = CodexClient::start(&self.bin, home, account.to_string(), self.bus.clone()).await?;
        map.insert(account.to_string(), c.clone());
        Ok(c)
    }

    pub async fn existing(&self, account: &str) -> Option<Arc<CodexClient>> {
        self.clients.lock().await.get(account).cloned()
    }

    pub async fn forget(&self, account: &str) {
        self.clients.lock().await.remove(account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limits_keep_the_main_codex_allowance() {
        let read = json!({
            "rateLimits": {"limitId": "codex", "primary": {"usedPercent": 1.0}},
            "rateLimitsByLimitId": {"codex": {"limitId": "codex", "primary": {"usedPercent": 7.0, "windowDurationMins": 300}, "secondary": {"usedPercent": 14.0, "windowDurationMins": 10080}}}
        });
        let u = parse_rate(main_rate(&read).unwrap());
        assert_eq!((u.five, u.week), (Some(7.0), Some(14.0)));
        let other = json!({"rateLimits": {"limitId": "codex_spark", "primary": {"usedPercent": 99.0}}});
        assert!(main_rate(&other).is_none());
        let free = json!({"rateLimits": {"planType": "free", "primary": {"usedPercent": 40.0}}});
        let u = parse_rate(main_rate(&free).unwrap());
        assert_eq!((u.five, u.week), (None, Some(40.0)));
    }
}
