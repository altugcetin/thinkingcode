use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::accounts::Usage;
use crate::bus::{AppMsg, Bus, Decision, HarnessEvent, PermKey, PermissionRequest};
use crate::model::{Block, Permission, tool_summary};

pub struct ClaudeSpec {
    pub bin: String,
    pub home: PathBuf,
    pub default_home: bool,
    pub cwd: PathBuf,
    pub model: String,
    pub effort: Option<String>,
    pub permission: Permission,
    pub resume: bool,
    pub session: String,
    pub mcp: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerKey {
    pub account: String,
    pub model: String,
    pub effort: Option<String>,
    pub permission: Permission,
    pub session: String,
}

pub enum RunnerCmd {
    Prompt(String),
    Reply {
        request_id: String,
        decision: Decision,
        input: Value,
        suggestions: Value,
    },
    Interrupt,
    Stop,
}

pub struct ClaudeRunner {
    pub key: RunnerKey,
    tx: mpsc::UnboundedSender<RunnerCmd>,
    alive: Arc<AtomicBool>,
}

impl ClaudeRunner {
    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn send(&self, cmd: RunnerCmd) {
        let _ = self.tx.send(cmd);
    }
}

impl Drop for ClaudeRunner {
    fn drop(&mut self) {
        let _ = self.tx.send(RunnerCmd::Stop);
    }
}

pub fn version(bin: &str) -> String {
    std::process::Command::new(bin)
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.split_whitespace().next().map(str::to_string))
        .unwrap_or_else(|| "2.1.0".into())
}

pub async fn probe_models(
    bin: &str,
    home: &std::path::Path,
    default_home: bool,
) -> Option<Vec<crate::bus::ModelInfo>> {
    let mut cmd = Command::new(bin);
    cmd.arg("-p")
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if default_home {
        cmd.env_remove("CLAUDE_CONFIG_DIR");
    } else {
        cmd.env("CLAUDE_CONFIG_DIR", home);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let req = json!({"type": "control_request", "request_id": "thinkingcode-models", "request": {"subtype": "initialize"}});
    stdin.write_all(format!("{req}\n").as_bytes()).await.ok()?;
    stdin.flush().await.ok()?;
    let mut lines = BufReader::new(stdout).lines();
    let read = async {
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v.get("type").and_then(Value::as_str) != Some("control_response") {
                continue;
            }
            let models = v
                .pointer("/response/response/models")
                .and_then(Value::as_array)?;
            return Some(
                models
                    .iter()
                    .filter_map(|m| {
                        let id = m.get("value").and_then(Value::as_str)?.to_string();
                        if id == "default" {
                            return None;
                        }
                        Some(crate::bus::ModelInfo {
                            label: m
                                .get("displayName")
                                .and_then(Value::as_str)
                                .unwrap_or(&id)
                                .to_string(),
                            efforts: m
                                .get("supportedEffortLevels")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default(),
                            default: id == "opus",
                            programs: Vec::new(),
                            description: m
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            id,
                        })
                    })
                    .collect(),
            );
        }
        None
    };
    let out = tokio::time::timeout(std::time::Duration::from_secs(40), read)
        .await
        .ok()
        .flatten();
    let _ = child.kill().await;
    out
}

pub fn spawn(
    spec: ClaudeSpec,
    key: RunnerKey,
    thread: String,
    generation: u64,
    bus: Bus,
) -> Result<ClaudeRunner> {
    let mut cmd = Command::new(&spec.bin);
    cmd.arg("-p")
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ])
        .args(["--verbose", "--include-partial-messages"])
        .args([
            "--permission-prompt-tool",
            "stdio",
            "--allow-account-switch",
        ])
        .args(["--model", &spec.model]);
    if let Some(e) = &spec.effort {
        cmd.args(["--effort", e]);
    }
    match spec.permission {
        Permission::Ask => cmd.args(["--permission-mode", "default"]),
        Permission::Edits => cmd.args(["--permission-mode", "acceptEdits"]),
        Permission::Yolo => cmd.arg("--dangerously-skip-permissions"),
    };
    if let Some(cfg) = &spec.mcp {
        cmd.args(["--mcp-config", cfg])
            .args(["--allowedTools", "mcp__thinkingcode__recall"]);
    }
    cmd.args(["--settings", &crate::mcp::claude_settings()])
        .args(["--autocompact", "1M"]);
    if spec.resume {
        cmd.args(["--resume", &spec.session]);
    } else {
        cmd.args(["--session-id", &spec.session]);
    }
    if spec.default_home {
        cmd.env_remove("CLAUDE_CONFIG_DIR");
    } else {
        cmd.env("CLAUDE_CONFIG_DIR", &spec.home);
    }
    cmd.env("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "1")
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("could not start {}", spec.bin))?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    let stderr = child.stderr.take().context("no stderr")?;
    let alive = Arc::new(AtomicBool::new(true));
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

    let tail_w = tail.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(mut t) = tail_w.lock() {
                t.push_back(line);
                while t.len() > 12 {
                    t.pop_front();
                }
            }
        }
    });

    let bus_out = bus.clone();
    let thread_out = thread.clone();
    tokio::spawn(async move {
        let mut st = ParseState::default();
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            for ev in translate(&v, &mut st) {
                let _ = bus_out.send(AppMsg::Harness {
                    thread: thread_out.clone(),
                    generation,
                    ev,
                });
            }
        }
    });

    let (tx, mut rx) = mpsc::unbounded_channel::<RunnerCmd>();
    let alive_c = alive.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                cmd = rx.recv() => {
                    let line = match cmd {
                        Some(RunnerCmd::Prompt(text)) => json!({
                            "type": "user",
                            "message": {"role": "user", "content": crate::attach::claude_content(&text, 0)},
                            "parent_tool_use_id": null,
                            "session_id": "default"
                        }),
                        Some(RunnerCmd::Reply { request_id, decision, input, suggestions }) => {
                            let response = match decision {
                                Decision::Allow => json!({"behavior": "allow", "updatedInput": input}),
                                Decision::AllowAlways => json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": suggestions}),
                                Decision::Deny => json!({"behavior": "deny", "message": "The user denied this action."}),
                            };
                            json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": response}})
                        }
                        Some(RunnerCmd::Interrupt) => json!({
                            "type": "control_request",
                            "request_id": crate::model::new_id(),
                            "request": {"subtype": "interrupt"}
                        }),
                        Some(RunnerCmd::Stop) | None => {
                            let _ = child.kill().await;
                            break;
                        }
                    };
                    let mut bytes = line.to_string().into_bytes();
                    bytes.push(b'\n');
                    if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                        let _ = child.kill().await;
                        break;
                    }
                }
                status = child.wait() => {
                    alive_c.store(false, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                    let detail = tail.lock().map(|t| t.iter().cloned().collect::<Vec<_>>().join(" ")).unwrap_or_default();
                    let error = match status {
                        Ok(s) if s.success() => None,
                        Ok(s) => Some(format!("claude process exited ({s}) {}", crate::model::one_line(&detail, 300))),
                        Err(e) => Some(e.to_string()),
                    };
                    let _ = bus.send(AppMsg::Harness { thread: thread.clone(), generation, ev: HarnessEvent::Exited { error } });
                    break;
                }
            }
        }
        alive_c.store(false, Ordering::SeqCst);
    });

    Ok(ClaudeRunner { key, tx, alive })
}

#[derive(Default)]
struct ParseState {
    rejected: bool,
}

fn flatten_content(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|i| match i.get("type").and_then(Value::as_str) {
                Some("text") => i
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                Some("image") => crate::vault::image_placeholder(i),
                _ => i.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn translate(v: &Value, st: &mut ParseState) -> Vec<HarnessEvent> {
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    let nested = v.get("parent_tool_use_id").is_some_and(|p| !p.is_null());
    let s = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_string);
    let mut out = Vec::new();
    match kind {
        "system" if s("/subtype").as_deref() == Some("init") => {
            if let Some(id) = s("/session_id") {
                out.push(HarnessEvent::Session {
                    native_id: id,
                    model: s("/model"),
                });
            }
        }
        "system" if !nested && s("/subtype").as_deref() == Some("background_tasks_changed") => {
            let tasks = v
                .get("tasks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|t| {
                    let f = |k: &str| t.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                    crate::bus::BgTask {
                        id: f("task_id"),
                        kind: f("task_type"),
                        description: f("description"),
                        started: t.get("start_time").and_then(Value::as_i64).unwrap_or(0) / 1000,
                    }
                })
                .collect();
            out.push(HarnessEvent::Background(tasks));
        }
        "system" if !nested && s("/subtype").as_deref() == Some("task_notification") => {
            out.push(HarnessEvent::TaskDone {
                id: s("/task_id").unwrap_or_default(),
                status: s("/status").unwrap_or_default(),
            });
        }
        "system" if !nested && s("/subtype").as_deref() == Some("compact_boundary") => {
            out.push(HarnessEvent::Compacted);
        }
        "stream_event" if !nested => match s("/event/type").as_deref() {
            Some("content_block_delta") => match s("/event/delta/type").as_deref() {
                Some("text_delta") => out.push(HarnessEvent::TextDelta {
                    item: None,
                    text: s("/event/delta/text").unwrap_or_default(),
                }),
                Some("thinking_delta") => out.push(HarnessEvent::ThinkingDelta {
                    item: None,
                    text: s("/event/delta/thinking").unwrap_or_default(),
                }),
                Some("input_json_delta") => out.push(HarnessEvent::Drafting {
                    chars: s("/event/delta/partial_json")
                        .map(|j| j.chars().count())
                        .unwrap_or(0),
                }),
                _ => {}
            },
            Some("message_start") => {
                if let Some(u) = v.pointer("/event/message/usage") {
                    out.push(HarnessEvent::Request {
                        model: s("/event/message/model").unwrap_or_default(),
                        usage: u.clone(),
                    });
                }
            }
            Some("message_delta") => {
                if let Some(n) = v
                    .pointer("/event/usage/output_tokens")
                    .and_then(Value::as_u64)
                {
                    out.push(HarnessEvent::Produced { tokens: n });
                }
            }
            _ => {}
        },
        "assistant"
            if !nested
                && s("/message/model").as_deref() != Some("<synthetic>")
                && v.get("error").is_none_or(Value::is_null) =>
        {
            if let Some(u) = v.pointer("/message/usage") {
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                let tokens = n("input_tokens")
                    + n("cache_read_input_tokens")
                    + n("cache_creation_input_tokens");
                if tokens > 0 {
                    out.push(HarnessEvent::Context {
                        tokens,
                        window: None,
                    });
                }
            }
            for b in v
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let field = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => out.push(HarnessEvent::Commit {
                        item: None,
                        block: Block::Text {
                            text: field("text"),
                        },
                    }),
                    Some("thinking") => out.push(HarnessEvent::Commit {
                        item: None,
                        block: Block::Thinking {
                            text: field("thinking"),
                        },
                    }),
                    Some("tool_use") | Some("server_tool_use") => {
                        out.push(HarnessEvent::ToolStart {
                            id: field("id"),
                            name: field("name"),
                            input: b.get("input").cloned().unwrap_or(Value::Null),
                        })
                    }
                    Some(t) if t.ends_with("_tool_result") => out.push(HarnessEvent::ToolEnd {
                        id: field("tool_use_id"),
                        output: flatten_content(b.get("content").unwrap_or(&Value::Null)),
                        is_error: false,
                    }),
                    _ => {}
                }
            }
        }
        "user" if !nested => {
            for b in v
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                    out.push(HarnessEvent::ToolEnd {
                        id: b
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        output: flatten_content(b.get("content").unwrap_or(&Value::Null)),
                        is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                    });
                }
            }
        }
        "control_request" if s("/request/subtype").as_deref() == Some("can_use_tool") => {
            let input = v.pointer("/request/input").cloned().unwrap_or(Value::Null);
            let tool = s("/request/tool_name").unwrap_or_else(|| "tool".into());
            let detail = match tool.as_str() {
                "Bash" | "Write" | "Edit" | "MultiEdit" | "Read" => tool_summary(&tool, &input),
                _ => s("/request/description").unwrap_or_else(|| tool_summary(&tool, &input)),
            };
            out.push(HarnessEvent::Permission(PermissionRequest {
                key: PermKey::Claude {
                    request_id: s("/request_id").unwrap_or_default(),
                },
                tool: s("/request/display_name").unwrap_or(tool),
                detail,
                input,
                suggestions: v
                    .pointer("/request/permission_suggestions")
                    .cloned()
                    .unwrap_or(json!([])),
            }));
        }
        "rate_limit_event" => {
            let info = v.get("rate_limit_info").cloned().unwrap_or(Value::Null);
            let win = |k: &str| {
                let w = info.pointer(&format!("/unifiedWindows/{k}"));
                (
                    w.and_then(|w| w.get("utilization"))
                        .and_then(Value::as_f64)
                        .map(|u| u * 100.0),
                    w.and_then(|w| w.get("resetsAt")).and_then(Value::as_i64),
                )
            };
            let (five, five_reset) = win("five_hour");
            let (week, week_reset) = win("seven_day");
            let rejected = info.get("status").and_then(Value::as_str) == Some("rejected");
            if rejected {
                st.rejected = true;
            }
            out.push(HarnessEvent::Usage(Usage {
                five,
                week,
                five_reset,
                week_reset,
                blocked_until: if rejected {
                    info.get("resetsAt").and_then(Value::as_i64)
                } else {
                    None
                },
                fetched: None,
            }));
        }
        "result" => {
            let usage = v
                .get("model_usage_since_last_result")
                .filter(|u| u.is_object())
                .or_else(|| v.get("modelUsage"))
                .and_then(Value::as_object);
            for (model, u) in usage.into_iter().flatten() {
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                out.push(HarnessEvent::Spend {
                    model: model.clone(),
                    spend: crate::model::Spend {
                        input: n("inputTokens"),
                        output: n("outputTokens"),
                        cache_read: n("cacheReadInputTokens"),
                        cache_write: n("cacheCreationInputTokens"),
                        cost: u.get("costUSD").and_then(Value::as_f64).unwrap_or(0.0),
                        priced: u.get("costUSD").is_some(),
                    },
                });
            }
            let window = usage
                .into_iter()
                .flatten()
                .max_by_key(|(_, u)| {
                    [
                        "inputTokens",
                        "cacheReadInputTokens",
                        "cacheCreationInputTokens",
                    ]
                    .iter()
                    .filter_map(|k| u.get(*k).and_then(Value::as_u64))
                    .sum::<u64>()
                })
                .and_then(|(model, u)| {
                    u.get("contextWindow")
                        .or_else(|| v.get("modelUsage")?.get(model)?.get("contextWindow"))
                })
                .and_then(Value::as_u64)
                .filter(|w| *w > 0);
            if window.is_some() {
                out.push(HarnessEvent::Context { tokens: 0, window });
            }
            let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let error = if is_error {
                Some(
                    s("/result")
                        .filter(|r| !r.is_empty())
                        .or_else(|| v.get("errors").map(|e| e.to_string()))
                        .or_else(|| s("/subtype"))
                        .unwrap_or_else(|| "unknown error".into()),
                )
            } else {
                None
            };
            let status = v.get("api_error_status").and_then(Value::as_i64);
            let text = error.clone().unwrap_or_default().to_lowercase();
            let rate_limited = is_error
                && (st.rejected
                    || status == Some(429)
                    || text.contains("usage limit")
                    || text.contains("rate limit")
                    || text.contains("limit reached"));
            out.push(HarnessEvent::Done {
                error,
                rate_limited,
                cost: v.get("total_cost_usd").and_then(Value::as_f64),
            });
            st.rejected = false;
        }
        _ => {}
    }
    out
}
