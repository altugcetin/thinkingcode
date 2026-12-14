use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use crate::attach;
use crate::model::{Block, Message, Role, new_id, tool_summary};
use crate::vault;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pack {
    pub min_output: usize,
    pub min_input: usize,
    pub keep_recent: usize,
}

impl Pack {
    pub const OFF: Pack = Pack {
        min_output: usize::MAX,
        min_input: usize::MAX,
        keep_recent: usize::MAX,
    };
    pub const LIGHT: Pack = Pack {
        min_output: 2048,
        min_input: 4096,
        keep_recent: 20,
    };
    pub const DEEP: Pack = Pack {
        min_output: 1024,
        min_input: 2048,
        keep_recent: 10,
    };
    pub const MAX: Pack = Pack {
        min_output: 256,
        min_input: 512,
        keep_recent: 10,
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PackStats {
    pub archived: usize,
    pub deduped: usize,
    pub bytes: usize,
    pub images: usize,
}

impl PackStats {
    pub fn saved(&self) -> bool {
        self.archived + self.deduped > 0
    }
}

struct Packer {
    pack: Pack,
    total: usize,
    index: usize,
    seen: HashMap<String, String>,
    stats: PackStats,
}

fn preview(content: &str) -> String {
    let mut out = String::new();
    for (i, line) in content.lines().take(6).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.extend(line.chars().take(160));
    }
    if out.chars().count() > 420 {
        out = out.chars().take(420).collect();
    }
    out
}

pub fn stub(kind: &str, about: &str, content: &str) -> String {
    let id = vault::put_text(content);
    let lines = content.lines().count();
    let path = vault::root().join(format!("{id}.txt"));
    format!(
        "[thinkingcode vault · archived {kind} · {} · {lines} lines · id={id}]\n{about}\nPreview:\n{}\n[… exact original kept losslessly: call the `recall` tool with id=\"{id}\", or read the file {}]",
        vault::human_bytes(content.len()),
        preview(content),
        path.display()
    )
}

impl Packer {
    fn new(pack: Pack, msgs: &[&Message]) -> Packer {
        let total = msgs
            .iter()
            .flat_map(|m| m.blocks.iter())
            .filter(|b| matches!(b, Block::Tool { .. }))
            .count();
        Packer {
            pack,
            total,
            index: 0,
            seen: HashMap::new(),
            stats: PackStats::default(),
        }
    }

    fn advance(&mut self) -> bool {
        self.index += 1;
        self.total.saturating_sub(self.index) >= self.pack.keep_recent
    }

    fn output(
        &mut self,
        call: &str,
        name: &str,
        input: &Value,
        output: String,
        old: bool,
        error: bool,
    ) -> String {
        if old && !error && output.len() > self.pack.min_output {
            self.stats.archived += 1;
            self.stats.bytes += output.len();
            let about = format!("tool: {name} · {}", tool_summary(name, input));
            return stub("tool output", &about, &output);
        }
        if self.pack != Pack::OFF && output.len() > 512 {
            let key = vault::hash(output.as_bytes());
            if let Some(first) = self.seen.get(&key) {
                self.stats.deduped += 1;
                self.stats.bytes += output.len();
                return format!(
                    "[thinkingcode: byte-for-byte identical to the output of tool call {first} above ({})]",
                    vault::human_bytes(output.len())
                );
            }
            self.seen.insert(key, call.to_string());
        }
        output
    }

    fn input(&mut self, name: &str, input: Value, old: bool) -> Value {
        if !old || input.to_string().len() <= self.pack.min_input {
            return input;
        }
        let Value::Object(map) = input else {
            return input;
        };
        let mut out = serde_json::Map::new();
        for (k, v) in map {
            match v {
                Value::String(text) if text.len() > 512 => {
                    self.stats.archived += 1;
                    self.stats.bytes += text.len();
                    out.insert(
                        k.clone(),
                        Value::String(stub(
                            &format!("tool input field `{k}`"),
                            &format!("tool: {name}"),
                            &text,
                        )),
                    );
                }
                other => {
                    out.insert(k, other);
                }
            }
        }
        Value::Object(out)
    }
}

pub fn conversational(messages: &[Message], limit: usize) -> Vec<&Message> {
    messages
        .iter()
        .filter(|m| m.conversational())
        .take(limit)
        .collect()
}

fn safe_id(raw: &str, n: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(60)
        .collect();
    if cleaned.is_empty() {
        format!("call_astro_{n}")
    } else {
        cleaned
    }
}

fn output_of(output: &Option<String>) -> String {
    match output {
        Some(o) if !o.is_empty() => o.clone(),
        Some(_) => "(no output)".into(),
        None => "(no tool result: the turn was interrupted)".into(),
    }
}

struct ApiMsg {
    role: &'static str,
    content: Vec<Value>,
    model: Option<String>,
}

fn push(out: &mut Vec<ApiMsg>, role: &'static str, block: Value, model: Option<String>) {
    if let Some(last) = out.last_mut()
        && last.role == role
    {
        last.content.push(block);
        return;
    }
    out.push(ApiMsg {
        role,
        content: vec![block],
        model,
    });
}

fn image_budget(msgs: &[&Message]) -> attach::Budget {
    let texts: Vec<String> = msgs
        .iter()
        .filter(|m| m.role == Role::User)
        .map(|m| m.text())
        .collect();
    attach::Budget::new(&texts)
}

fn claude_messages(msgs: &[&Message], pack: Pack) -> (Vec<ApiMsg>, PackStats) {
    let mut packer = Packer::new(pack, msgs);
    let mut budget = image_budget(msgs);
    let mut out: Vec<ApiMsg> = Vec::new();
    let mut n = 0usize;
    for m in msgs {
        match m.role {
            Role::User => {
                let text = m.text();
                if !text.is_empty() {
                    let content = attach::claude_content(&text, budget.skip(&text));
                    packer.stats.images += attach::image_bytes(&content);
                    for block in content {
                        push(&mut out, "user", block, None);
                    }
                }
            }
            Role::Assistant => {
                let model = m.origin.as_ref().map(|o| o.model.clone());
                let mut produced = false;
                for b in &m.blocks {
                    match b {
                        Block::Text { text } if !text.trim().is_empty() => {
                            push(
                                &mut out,
                                "assistant",
                                json!({"type": "text", "text": text}),
                                model.clone(),
                            );
                            produced = true;
                        }
                        Block::Tool {
                            id,
                            name,
                            input,
                            output,
                            is_error,
                        } => {
                            n += 1;
                            let tid = safe_id(id, n);
                            let old = packer.advance();
                            let input = if input.is_object() {
                                input.clone()
                            } else {
                                json!({"value": input})
                            };
                            let input = packer.input(name, input, old);
                            let result = packer.output(
                                &tid,
                                name,
                                &input,
                                output_of(output),
                                old,
                                *is_error,
                            );
                            push(
                                &mut out,
                                "assistant",
                                json!({"type": "tool_use", "id": tid, "name": safe_tool(name), "input": input}),
                                model.clone(),
                            );
                            push(
                                &mut out,
                                "user",
                                json!({"type": "tool_result", "tool_use_id": tid, "content": result, "is_error": *is_error}),
                                None,
                            );
                            produced = true;
                        }
                        _ => {}
                    }
                }
                if !produced {
                    push(
                        &mut out,
                        "assistant",
                        json!({"type": "text", "text": "(no reply)"}),
                        model,
                    );
                }
            }
            Role::Notice => {}
        }
    }
    if out.first().is_some_and(|m| m.role == "assistant") {
        out.insert(
            0,
            ApiMsg {
                role: "user",
                content: vec![json!({"type": "text", "text": "(continued)"})],
                model: None,
            },
        );
    }
    if out.last().is_some_and(|m| m.role == "user") {
        out.push(ApiMsg {
            role: "assistant",
            content: vec![
                json!({"type": "text", "text": "(the previous turn ended without a reply)"}),
            ],
            model: None,
        });
    }
    (out, packer.stats)
}

fn safe_tool(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "tool".into()
    } else {
        cleaned
    }
}

pub fn encode_cwd(cwd: &Path) -> String {
    cwd.display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

pub fn claude_session_path(home: &Path, cwd: &Path, session: &str) -> PathBuf {
    home.join("projects")
        .join(encode_cwd(cwd))
        .join(format!("{session}.jsonl"))
}

pub fn write_claude_session(
    home: &Path,
    cwd: &Path,
    msgs: &[&Message],
    version: &str,
    pack: Pack,
) -> Result<(String, PackStats)> {
    let session = new_id();
    let path = claude_session_path(home, cwd, &session);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let cwd_s = cwd.display().to_string();
    let mut parent: Option<String> = None;
    let mut lines = String::new();
    let base = chrono::Utc::now() - chrono::Duration::seconds(5);
    let (api, stats) = claude_messages(msgs, pack);
    for (i, m) in api.into_iter().enumerate() {
        let uuid = new_id();
        let ts = (base + chrono::Duration::milliseconds(i as i64))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let message = if m.role == "assistant" {
            let stop = if m
                .content
                .last()
                .and_then(|b| b.get("type"))
                .and_then(Value::as_str)
                == Some("tool_use")
            {
                "tool_use"
            } else {
                "end_turn"
            };
            json!({
                "id": format!("msg_astro_{}", uuid.replace('-', "")),
                "type": "message",
                "role": "assistant",
                "model": m.model.unwrap_or_else(|| "thinkingcode-transfer".into()),
                "content": m.content,
                "stop_reason": stop,
                "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0}
            })
        } else {
            json!({"role": "user", "content": m.content})
        };
        let entry = json!({
            "type": m.role,
            "uuid": uuid,
            "parentUuid": parent,
            "sessionId": session,
            "timestamp": ts,
            "cwd": cwd_s,
            "isSidechain": false,
            "userType": "external",
            "version": version,
            "message": message
        });
        lines.push_str(&entry.to_string());
        lines.push('\n');
        parent = Some(uuid);
    }
    fs::write(&path, lines)?;
    Ok((session, stats))
}

pub fn ensure_claude_session(
    target_home: &Path,
    all_homes: &[PathBuf],
    cwd: &Path,
    session: &str,
) -> bool {
    let dest = claude_session_path(target_home, cwd, session);
    if dest.is_file() {
        return true;
    }
    for h in all_homes {
        let src = claude_session_path(h, cwd, session);
        if src.is_file() {
            if let Some(parent) = dest.parent() {
                let _ = fs::create_dir_all(parent);
            }
            return fs::copy(&src, &dest).is_ok();
        }
    }
    false
}

pub fn codex_items(msgs: &[&Message], pack: Pack) -> (Vec<Value>, PackStats) {
    let mut packer = Packer::new(pack, msgs);
    let mut budget = image_budget(msgs);
    let mut items = Vec::new();
    let mut n = 0usize;
    for m in msgs {
        match m.role {
            Role::User => {
                let text = m.text();
                if !text.is_empty() {
                    let content = attach::codex_content(&text, budget.skip(&text));
                    packer.stats.images += attach::image_bytes(&content);
                    items.push(json!({"type": "message", "role": "user", "content": content}));
                }
            }
            Role::Assistant => {
                for b in &m.blocks {
                    match b {
                        Block::Text { text } if !text.trim().is_empty() => {
                            items.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}));
                        }
                        Block::Tool {
                            id,
                            name,
                            input,
                            output,
                            is_error,
                        } => {
                            n += 1;
                            let call_id = safe_id(id, n);
                            let old = packer.advance();
                            let input = &packer.input(name, input.clone(), old);
                            let result = packer.output(
                                &call_id,
                                name,
                                input,
                                output_of(output),
                                old,
                                *is_error,
                            );
                            let (fname, args) = if name == "Bash" {
                                let cmd =
                                    input.get("command").and_then(Value::as_str).unwrap_or("");
                                (
                                    "shell".to_string(),
                                    json!({"command": ["bash", "-lc", cmd]}),
                                )
                            } else {
                                (safe_tool(name), input.clone())
                            };
                            items.push(json!({"type": "function_call", "name": fname, "arguments": args.to_string(), "call_id": call_id}));
                            items.push(json!({"type": "function_call_output", "call_id": call_id, "output": result}));
                        }
                        _ => {}
                    }
                }
            }
            Role::Notice => {}
        }
    }
    (items, packer.stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Harness, Origin};

    fn assistant(blocks: Vec<Block>) -> Message {
        Message {
            id: new_id(),
            role: Role::Assistant,
            blocks,
            origin: Some(Origin {
                harness: Harness::Codex,
                model: "gpt".into(),
                account: "codex:default".into(),
                label: None,
            }),
            ts: 0,
            steered: false,
        }
    }

    fn sample() -> Vec<Message> {
        vec![
            Message::user("hello".into()),
            assistant(vec![
                Block::Thinking { text: "hmm".into() },
                Block::Text {
                    text: "checking".into(),
                },
                Block::Tool {
                    id: "call 1!".into(),
                    name: "Bash".into(),
                    input: json!({"command": "ls"}),
                    output: Some("a.txt".into()),
                    is_error: false,
                },
                Block::Tool {
                    id: "call_2".into(),
                    name: "apply_patch".into(),
                    input: json!({"changes": []}),
                    output: None,
                    is_error: false,
                },
                Block::Text {
                    text: "done".into(),
                },
            ]),
            Message::notice("ignored".into()),
            Message::user("next".into()),
        ]
    }

    #[test]
    fn claude_messages_alternate_and_pair_tools() {
        let msgs = sample();
        let refs = conversational(&msgs, usize::MAX);
        let (out, _) = claude_messages(&refs, Pack::OFF);
        let roles: Vec<&str> = out.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            [
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "assistant"
            ]
        );
        assert_eq!(out[1].content[1]["type"], "tool_use");
        assert_eq!(out[1].content[1]["id"], "call1");
        assert_eq!(out[2].content[0]["tool_use_id"], "call1");
        assert_eq!(
            out[4].content[0]["content"],
            "(no tool result: the turn was interrupted)"
        );
        assert_eq!(out[6].content.len(), 1);
        assert_eq!(out[6].content[0]["text"], "next");
        assert!(
            out.iter()
                .all(|m| m.content.iter().all(|b| b["type"] != "thinking"))
        );
    }

    #[test]
    fn codex_items_map_shell_and_keep_order() {
        let msgs = sample();
        let refs = conversational(&msgs, usize::MAX);
        let (items, _) = codex_items(&refs, Pack::OFF);
        let kinds: Vec<String> = items
            .iter()
            .map(|i| i["type"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            kinds,
            [
                "message",
                "message",
                "function_call",
                "function_call_output",
                "function_call",
                "function_call_output",
                "message",
                "message"
            ]
        );
        assert_eq!(items[2]["name"], "shell");
        let args: Value = serde_json::from_str(items[2]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["command"][2], "ls");
        assert_eq!(items[3]["call_id"], items[2]["call_id"]);
    }

    #[test]
    fn session_file_is_a_linked_chain() {
        let dir = std::env::temp_dir().join(format!("thinkingcode-t-{}", new_id()));
        let msgs = sample();
        let refs = conversational(&msgs, 2);
        let sid = write_claude_session(&dir, Path::new("/tmp/x y"), &refs, "2.1.0", Pack::OFF)
            .unwrap()
            .0;
        let path = claude_session_path(&dir, Path::new("/tmp/x y"), &sid);
        assert!(path.to_string_lossy().contains("-tmp-x-y"));
        let lines: Vec<Value> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(lines[0]["parentUuid"].is_null());
        for w in lines.windows(2) {
            assert_eq!(w[1]["parentUuid"], w[0]["uuid"]);
        }
        assert_eq!(lines.last().unwrap()["type"], "assistant");
        let _ = fs::remove_dir_all(dir);
    }

    fn tool(id: &str, output: &str, error: bool) -> Block {
        Block::Tool {
            id: id.into(),
            name: "Bash".into(),
            input: json!({"command": format!("cat {id}")}),
            output: Some(output.into()),
            is_error: error,
        }
    }

    #[test]
    fn lossless_pack_archives_old_keeps_recent_and_errors() {
        let dir = std::env::temp_dir().join(format!("thinkingcode-pack-{}", new_id()));
        crate::vault::init(dir.join("vault"));
        let big = "satır\n".repeat(800);
        let other = "başka\n".repeat(800);
        let mut blocks = vec![
            tool("t0", &big, false),
            tool("t1", &other, true),
            tool("t2", &other, false),
        ];
        for i in 3..30 {
            blocks.push(tool(&format!("t{i}"), "kısa", false));
        }
        blocks.push(tool("t30", &big, false));
        let msgs = vec![Message::user("başla".into()), assistant(blocks)];
        let refs = conversational(&msgs, usize::MAX);
        let (out, stats) = claude_messages(&refs, Pack::LIGHT);
        let results: Vec<String> = out
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| b["type"] == "tool_result")
            .map(|b| b["content"].as_str().unwrap().to_string())
            .collect();
        assert!(results[0].starts_with("[thinkingcode vault · archived tool output"));
        assert_eq!(results[1], other, "hata çıktısı arşivlenmemeli");
        assert!(results[2].starts_with("[thinkingcode vault"));
        assert_eq!(results[30], big, "son çağrılar olduğu gibi kalmalı");
        assert_eq!(stats.archived, 2);
        let id = results[0]
            .split("id=")
            .nth(1)
            .unwrap()
            .split(']')
            .next()
            .unwrap()
            .to_string();
        match crate::vault::get(&id) {
            Some(crate::vault::Item::Text(t)) => {
                assert_eq!(t, big, "arşivden bayt bayt aynı geri gelmeli")
            }
            _ => panic!("arşivde yok"),
        }
        let (again, _) = claude_messages(&refs, Pack::LIGHT);
        assert_eq!(
            out.iter()
                .map(|m| serde_json::to_string(&m.content).unwrap())
                .collect::<Vec<_>>(),
            again
                .iter()
                .map(|m| serde_json::to_string(&m.content).unwrap())
                .collect::<Vec<_>>(),
            "aynı geçmiş her seferinde aynı paketlenmeli (önbellek dostu)"
        );
        let dup = vec![
            Message::user("x".into()),
            assistant(vec![tool("a", &big, false), tool("b", &big, false)]),
        ];
        let refs = conversational(&dup, usize::MAX);
        let (items, st) = codex_items(&refs, Pack::LIGHT);
        assert_eq!(st.deduped, 1);
        assert!(
            items[4]["output"]
                .as_str()
                .unwrap()
                .contains("byte-for-byte identical")
        );
        let (plain, none) = codex_items(&refs, Pack::OFF);
        assert_eq!(plain[4]["output"].as_str().unwrap(), big);
        assert!(!none.saved());
    }
}
