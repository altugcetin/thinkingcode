use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bus::HarnessEvent;
use crate::harness::codex::{CodexClient, item_done, tool_start};
use crate::model::{Block, Harness, Message, Origin, Role, Spend, Stats, new_id, one_line};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct IndexEntry {
    pub thread: String,
    pub stamp: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ImportIndex {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub entries: HashMap<String, IndexEntry>,
    #[serde(default)]
    pub owned: HashSet<String>,
}

#[derive(Clone, Debug)]
pub struct Imported {
    pub key: String,
    pub stamp: String,
    pub harness: Harness,
    pub account: String,
    pub native_id: String,
    pub cwd: PathBuf,
    pub title: String,
    pub model: Option<String>,
    pub created: i64,
    pub updated: i64,
    pub messages: Vec<Message>,
    pub stats: Stats,
    pub context: u64,
}

pub const IMPORT_VERSION: u32 = 3;

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub stamps: HashMap<String, String>,
    pub skip: HashSet<String>,
}

impl Snapshot {
    fn wants(&self, key: &str, native: &str, stamp: &str) -> bool {
        !self.skip.contains(native) && self.stamps.get(key).is_none_or(|s| s != stamp)
    }
}

fn ts(v: &Value) -> Option<i64> {
    v.get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp())
}

fn tool_output(c: &Value) -> String {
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

fn noise(text: &str) -> bool {
    let t = text.trim_start();
    t.is_empty()
        || t.starts_with("<system-reminder>")
        || t.starts_with("<local-command")
        || t.starts_with("<command-")
        || t.starts_with("Caveat: The messages below were generated")
}

enum Payload {
    User {
        texts: Vec<String>,
        results: Vec<(String, String, bool)>,
    },
    Assistant {
        model: String,
        blocks: Vec<Block>,
    },
    Skip,
}

struct Entry {
    parent: Option<String>,
    logical: Option<String>,
    chat: bool,
    ts: Option<i64>,
    payload: Payload,
}

fn short_model(m: &str) -> String {
    m.trim_start_matches("claude-").to_string()
}

pub fn parse_claude(
    path: &Path,
    session: &str,
    owners: &HashMap<String, String>,
    stamp: String,
) -> Option<Imported> {
    let reader = BufReader::with_capacity(1 << 20, File::open(path).ok()?);
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;
    let mut owner: Option<String> = None;
    let mut cost_state: Option<Stats> = None;
    let mut last_context: u64 = 0;
    let mut usages: HashMap<String, (String, Spend)> = HashMap::new();
    for line in reader.split(b'\n') {
        let Ok(line) = line else { break };
        if let Some(rest) = line.strip_prefix(b"{\"type\":\"") {
            let wanted: [&[u8]; 7] = [
                b"cost-state\"",
                b"user\"",
                b"assistant\"",
                b"system\"",
                b"attachment\"",
                b"custom-title\"",
                b"session-owner\"",
            ];
            if !wanted.iter().any(|w| rest.starts_with(w)) {
                continue;
            }
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("session-owner") => {
                owner = v
                    .get("accountUuid")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                continue;
            }
            Some("cost-state") => {
                let mut stats = Stats::default();
                for (model, u) in v
                    .get("modelUsage")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    stats.add(
                        model,
                        &Spend {
                            input: n("inputTokens"),
                            output: n("outputTokens"),
                            cache_read: n("cacheReadInputTokens"),
                            cache_write: n("cacheCreationInputTokens"),
                            cost: u.get("costUSD").and_then(Value::as_f64).unwrap_or(0.0),
                            priced: u.get("costUSD").is_some(),
                        },
                    );
                }
                cost_state = Some(stats);
                continue;
            }
            Some("custom-title") => {
                if let Some(t) = v
                    .get("customTitle")
                    .and_then(Value::as_str)
                    .filter(|t| !t.trim().is_empty())
                {
                    title = Some(t.to_string());
                }
                continue;
            }
            _ => {}
        }
        let Some(uuid) = v.get("uuid").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        if cwd.is_none() {
            cwd = v.get("cwd").and_then(Value::as_str).map(str::to_string);
        }
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let sidechain = v
            .get("isSidechain")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        let content = v
            .pointer("/message/content")
            .cloned()
            .unwrap_or(Value::Null);
        let payload = match kind {
            "user"
                if !flag("isMeta")
                    && !flag("isCompactSummary")
                    && !flag("isVisibleInTranscriptOnly") =>
            {
                let mut texts = Vec::new();
                let mut results = Vec::new();
                match &content {
                    Value::String(s) if !noise(s) => texts.push(s.clone()),
                    Value::Array(items) => {
                        for b in items {
                            match b.get("type").and_then(Value::as_str) {
                                Some("text") => {
                                    let t = b.get("text").and_then(Value::as_str).unwrap_or("");
                                    if !noise(t) {
                                        texts.push(t.to_string());
                                    }
                                }
                                Some("image") => texts.push(crate::vault::image_placeholder(b)),
                                Some("tool_result") => results.push((
                                    b.get("tool_use_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string(),
                                    tool_output(b.get("content").unwrap_or(&Value::Null)),
                                    b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                                )),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                Payload::User { texts, results }
            }
            "assistant" => {
                let model = v
                    .pointer("/message/model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !sidechain && let Some(u) = v.pointer("/message/usage") {
                    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let total = n("input_tokens")
                        + n("cache_read_input_tokens")
                        + n("cache_creation_input_tokens");
                    if total > 0 {
                        last_context = total;
                    }
                }
                let copied = v.get("forkedFrom").is_some_and(|f| !f.is_null());
                if !copied
                    && let (Some(mid), Some(u)) = (
                        v.pointer("/message/id").and_then(Value::as_str),
                        v.pointer("/message/usage"),
                    )
                {
                    let spend = crate::pricing::claude_spend(&model, u);
                    usages.insert(mid.to_string(), (model.clone(), spend));
                }
                if model == "<synthetic>" || v.get("error").is_some_and(|e| !e.is_null()) {
                    Payload::Skip
                } else {
                    let mut blocks = Vec::new();
                    for b in content.as_array().into_iter().flatten() {
                        let field =
                            |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") if !field("text").trim().is_empty() => {
                                blocks.push(Block::Text {
                                    text: field("text"),
                                })
                            }
                            Some("thinking") if !field("thinking").trim().is_empty() => blocks
                                .push(Block::Thinking {
                                    text: field("thinking"),
                                }),
                            Some("tool_use") | Some("server_tool_use") => {
                                blocks.push(Block::Tool {
                                    id: field("id"),
                                    name: field("name"),
                                    input: b.get("input").cloned().unwrap_or(Value::Null),
                                    output: None,
                                    is_error: false,
                                })
                            }
                            _ => {}
                        }
                    }
                    Payload::Assistant { model, blocks }
                }
            }
            _ => Payload::Skip,
        };
        let chat = !sidechain && matches!(kind, "user" | "assistant");
        entries.insert(
            uuid.clone(),
            Entry {
                parent: v
                    .get("parentUuid")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                logical: v
                    .get("logicalParentUuid")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                chat,
                ts: ts(&v),
                payload,
            },
        );
        order.push(uuid);
    }
    let account = owner
        .and_then(|o| owners.get(&o).cloned())
        .unwrap_or_else(|| "claude".to_string());
    let account = account.as_str();
    let leaf = order
        .iter()
        .rev()
        .find(|u| entries.get(*u).is_some_and(|e| e.chat))?
        .clone();
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(leaf);
    while let Some(u) = cur {
        if !seen.insert(u.clone()) {
            break;
        }
        let Some(e) = entries.get(&u) else { break };
        chain.push(u.clone());
        cur = e.parent.clone().or_else(|| e.logical.clone());
    }
    chain.reverse();
    let mut messages: Vec<Message> = Vec::new();
    let mut created = None;
    let mut updated = 0;
    let mut last_model = None;
    for u in chain {
        let Some(e) = entries.remove(&u) else {
            continue;
        };
        let at = e.ts.unwrap_or(0);
        match e.payload {
            Payload::User { texts, results } => {
                for (id, output, is_error) in results {
                    attach(&mut messages, &id, output, is_error);
                }
                if !texts.is_empty() {
                    let mut m = Message::user(texts.join("\n\n"));
                    m.ts = at;
                    created.get_or_insert(at);
                    updated = updated.max(at);
                    messages.push(m);
                }
            }
            Payload::Assistant { model, blocks } => {
                if blocks.is_empty() {
                    continue;
                }
                updated = updated.max(at);
                last_model = Some(short_model(&model));
                let open = messages.last().is_some_and(|m| m.role == Role::Assistant);
                if !open {
                    messages.push(Message {
                        meter: None,
                        id: new_id(),
                        role: Role::Assistant,
                        blocks: Vec::new(),
                        origin: Some(Origin {
                            harness: Harness::Claude,
                            model: short_model(&model),
                            account: account.to_string(),
                            label: None,
                        }),
                        ts: at,
                        steered: false,
                    });
                }
                if let Some(m) = messages.last_mut() {
                    m.blocks.extend(blocks);
                }
            }
            Payload::Skip => {}
        }
    }
    if !messages.iter().any(|m| m.role == Role::User) {
        return None;
    }
    let first_user = messages
        .iter()
        .find(|m| m.role == Role::User)
        .map(|m| m.text())
        .unwrap_or_default();
    let mut stats = Stats::default();
    for (model, spend) in usages.values().filter(|(m, _)| m != "<synthetic>") {
        stats.add(model, spend);
    }
    if let Some(recorded) = cost_state {
        stats.raise(&recorded);
    }
    Some(Imported {
        stats,
        context: last_context,
        key: format!("claude:{session}"),
        stamp,
        harness: Harness::Claude,
        account: account.to_string(),
        native_id: session.to_string(),
        cwd: PathBuf::from(cwd?),
        title: one_line(&title.unwrap_or(first_user), 60),
        model: last_model,
        created: created.unwrap_or(updated),
        updated,
        messages,
    })
}

fn attach(messages: &mut [Message], id: &str, output: String, error: bool) {
    for m in messages
        .iter_mut()
        .rev()
        .filter(|m| m.role == Role::Assistant)
        .take(3)
    {
        for b in &mut m.blocks {
            if let Block::Tool {
                id: x,
                output: o,
                is_error,
                ..
            } = b
                && x == id
            {
                *o = Some(output);
                *is_error = error;
                return;
            }
        }
    }
}

fn stamp_of(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!("{}:{}", meta.len(), mtime))
}

pub fn scan_claude(accounts: &[(String, PathBuf)], snap: &Snapshot) -> Vec<Imported> {
    let owners: HashMap<String, String> = accounts
        .iter()
        .filter_map(|(id, home)| {
            let raw = std::fs::read_to_string(home.join(".credentials.json")).ok()?;
            let v: Value = serde_json::from_str(&raw).ok()?;
            let uuid = v
                .pointer("/claudeAiOauth/accountUuid")
                .and_then(Value::as_str)?;
            Some((uuid.to_string(), id.clone()))
        })
        .collect();
    let mut seen_dirs = HashSet::new();
    let mut seen_sessions = HashSet::new();
    let mut out = Vec::new();
    for (_, home) in accounts {
        let Ok(root) = crate::platform::real_path(&home.join("projects")) else {
            continue;
        };
        if !seen_dirs.insert(root.clone()) {
            continue;
        }
        let Ok(dirs) = std::fs::read_dir(&root) else {
            continue;
        };
        for d in dirs.flatten() {
            let Ok(files) = std::fs::read_dir(d.path()) else {
                continue;
            };
            for f in files.flatten() {
                let p = f.path();
                if p.extension().and_then(|e| e.to_str()) != Some("jsonl") || !p.is_file() {
                    continue;
                }
                let Some(session) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
                else {
                    continue;
                };
                if session.starts_with("agent-") || !seen_sessions.insert(session.clone()) {
                    continue;
                }
                let Some(stamp) = stamp_of(&p) else { continue };
                let key = format!("claude:{session}");
                if !snap.wants(&key, &session, &stamp) {
                    continue;
                }
                match parse_claude(&p, &session, &owners, stamp.clone()) {
                    Some(imp) => out.push(imp),
                    None => out.push(Imported {
                        key,
                        stamp,
                        harness: Harness::Claude,
                        account: "claude".into(),
                        native_id: session,
                        cwd: PathBuf::new(),
                        title: String::new(),
                        model: None,
                        created: 0,
                        updated: 0,
                        messages: Vec::new(),
                        stats: Stats::default(),
                        context: 0,
                    }),
                }
            }
        }
    }
    out
}

pub async fn scan_codex(client: &CodexClient, account: &str, snap: &Snapshot) -> Vec<Imported> {
    let mut threads = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let mut params = json!({"limit": 100});
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        }
        let Ok(r) = client.request("thread/list", params).await else {
            break;
        };
        threads.extend(
            r.get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        cursor = r
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    let mut out = Vec::new();
    for t in threads {
        let s = |k: &str| t.get(k).and_then(Value::as_str).map(str::to_string);
        let Some(id) = s("id") else { continue };
        if t.get("parentThreadId").is_some_and(|p| !p.is_null())
            || t.get("ephemeral").and_then(Value::as_bool).unwrap_or(false)
        {
            continue;
        }
        let updated = t.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
        let stamp = updated.to_string();
        let key = format!("codex:{id}");
        if !snap.wants(&key, &id, &stamp) {
            continue;
        }
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..200 {
            let mut params = json!({"threadId": id, "limit": 500});
            if let Some(c) = &cursor {
                params["cursor"] = json!(c);
            }
            let Ok(r) = client.request("thread/items/list", params).await else {
                break;
            };
            items.extend(
                r.get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            );
            cursor = r
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        let model = s("model");
        let messages = codex_messages(&items, model.as_deref().unwrap_or("codex"), account);
        let (stats, context) = s("path")
            .map(|p| codex_rollout_stats(Path::new(&p), model.as_deref().unwrap_or("codex")))
            .unwrap_or_default();
        let first_user = messages
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| m.text())
            .unwrap_or_default();
        out.push(Imported {
            stats,
            context,
            key,
            stamp,
            harness: Harness::Codex,
            account: account.to_string(),
            native_id: id,
            cwd: PathBuf::from(s("cwd").unwrap_or_default()),
            title: one_line(&s("name").or(s("preview")).unwrap_or(first_user), 60),
            model,
            created: t
                .get("createdAt")
                .and_then(Value::as_i64)
                .unwrap_or(updated),
            updated,
            messages,
        });
    }
    out
}

pub fn codex_rollout_stats(path: &Path, default_model: &str) -> (Stats, u64) {
    let mut stats = Stats::default();
    let mut context = 0u64;
    let Ok(file) = File::open(path) else {
        return (stats, context);
    };
    let mut model = default_model.to_string();
    let mut last_total: Option<u64> = None;
    for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
        if line.windows(14).any(|w| w == b"\"turn_context\"") {
            if let Ok(v) = serde_json::from_slice::<Value>(&line)
                && let Some(m) = v.pointer("/payload/model").and_then(Value::as_str)
            {
                model = m.to_string();
            }
            continue;
        }
        if !line.windows(13).any(|w| w == b"\"token_count\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let Some(info) = v.pointer("/payload/info").filter(|i| !i.is_null()) else {
            continue;
        };
        let total = info
            .pointer("/total_token_usage/total_tokens")
            .and_then(Value::as_u64);
        if total.is_none() || total == last_total {
            continue;
        }
        last_total = total;
        let Some(last) = info.get("last_token_usage") else {
            continue;
        };
        let n = |k: &str| last.get(k).and_then(Value::as_u64).unwrap_or(0);
        context = n("total_tokens").max(n("input_tokens"));
        let spend = crate::pricing::codex_spend(
            &model,
            n("input_tokens"),
            n("cached_input_tokens"),
            n("output_tokens"),
            n("cache_write_input_tokens"),
        );
        stats.add(&model, &spend);
    }
    (stats, context)
}

fn codex_image(item: &Value) -> String {
    let inline = item
        .get("url")
        .and_then(Value::as_str)
        .and_then(|u| u.strip_prefix("data:"))
        .and_then(|u| u.split_once(";base64,"))
        .map(|(media, data)| serde_json::json!({"source": {"media_type": media, "data": data}}));
    if let Some(block) = inline {
        return crate::vault::image_placeholder(&block);
    }
    item.get("path")
        .and_then(Value::as_str)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| crate::attach::store_image(&b))
        .map(|id| crate::attach::Item::Image { id, from: None }.archived())
        .unwrap_or_else(|| "[image]".into())
}

pub fn codex_messages(items: &[Value], model: &str, account: &str) -> Vec<Message> {
    let mut messages: Vec<Message> = Vec::new();
    for entry in items {
        let item = entry.get("item").unwrap_or(entry);
        match item.get("type").and_then(Value::as_str) {
            Some("userMessage") => {
                let text = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|c| {
                        c.iter()
                            .map(|i| match i.get("type").and_then(Value::as_str) {
                                Some("text") => i
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                Some("image") | Some("localImage") => codex_image(i),
                                _ => String::new(),
                            })
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n\n")
                    })
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    messages.push(Message::user(text));
                }
            }
            Some(_) => {
                let mut blocks = Vec::new();
                if let Some(HarnessEvent::ToolStart { id, name, input }) = tool_start(item) {
                    let (output, is_error) = match item_done(item) {
                        Some(HarnessEvent::ToolEnd {
                            output, is_error, ..
                        }) => (Some(output), is_error),
                        _ => (None, false),
                    };
                    blocks.push(Block::Tool {
                        id,
                        name,
                        input,
                        output,
                        is_error,
                    });
                } else if let Some(HarnessEvent::Commit { block, .. }) = item_done(item) {
                    let keep = match &block {
                        Block::Text { text } | Block::Thinking { text } => !text.trim().is_empty(),
                        _ => true,
                    };
                    if keep {
                        blocks.push(block);
                    }
                }
                if blocks.is_empty() {
                    continue;
                }
                if !messages.last().is_some_and(|m| m.role == Role::Assistant) {
                    messages.push(Message {
                        meter: None,
                        id: new_id(),
                        role: Role::Assistant,
                        blocks: Vec::new(),
                        origin: Some(Origin {
                            harness: Harness::Codex,
                            model: model.to_string(),
                            account: account.to_string(),
                            label: None,
                        }),
                        ts: 0,
                        steered: false,
                    });
                }
                if let Some(m) = messages.last_mut() {
                    m.blocks.extend(blocks);
                }
            }
            None => {}
        }
    }
    messages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_chain_follows_active_branch_and_compaction() {
        let dir = std::env::temp_dir().join(format!("thinkingcode-imp-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.jsonl");
        let lines = [
            json!({"type":"custom-title","customTitle":"Başlık","sessionId":"s"}),
            json!({"parentUuid":null,"type":"user","uuid":"u1","cwd":"/tmp","isSidechain":false,"timestamp":"2026-12-01T10:00:00Z","message":{"role":"user","content":"ilk soru"}}),
            json!({"parentUuid":"u1","type":"assistant","uuid":"a1","isSidechain":false,"timestamp":"2026-12-01T10:00:01Z","message":{"model":"claude-opus-5-5","content":[{"type":"text","text":"bakıyorum"}]}}),
            json!({"parentUuid":"a1","type":"assistant","uuid":"a2","isSidechain":false,"message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}),
            json!({"parentUuid":"a2","type":"user","uuid":"r1","isSidechain":false,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"a.txt"},{"type":"image","source":{"data":"AAAA"}}]}]}}),
            json!({"parentUuid":"r1","type":"user","uuid":"dead","isSidechain":false,"message":{"role":"user","content":"terk edilmiş dal"}}),
            json!({"parentUuid":null,"logicalParentUuid":"r1","type":"system","subtype":"compact_boundary","uuid":"cb","isSidechain":false}),
            json!({"parentUuid":"cb","type":"user","uuid":"cs","isSidechain":false,"isCompactSummary":true,"message":{"role":"user","content":"özet"}}),
            json!({"parentUuid":"cs","type":"user","uuid":"u2","isSidechain":false,"timestamp":"2026-12-01T11:00:00Z","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>x</system-reminder>"},{"type":"text","text":"ikinci soru"}]}}),
            json!({"parentUuid":"u2","type":"assistant","uuid":"a3","isSidechain":false,"message":{"model":"<synthetic>","content":[{"type":"text","text":"limit"}]}}),
            json!({"parentUuid":"u2","type":"assistant","uuid":"a4","isSidechain":false,"message":{"model":"claude-opus-5-5","content":[{"type":"thinking","thinking":""},{"type":"text","text":"tamam"}]}}),
            json!({"parentUuid":"a4","type":"assistant","uuid":"side","isSidechain":true,"message":{"model":"x","content":[{"type":"text","text":"yan"}]}}),
        ];
        std::fs::write(
            &p,
            lines
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let imp = parse_claude(&p, "s", &HashMap::new(), "1".into()).unwrap();
        let texts: Vec<(Role, String)> = imp.messages.iter().map(|m| (m.role, m.text())).collect();
        assert_eq!(imp.title, "Başlık");
        assert_eq!(imp.cwd, PathBuf::from("/tmp"));
        assert_eq!(texts.len(), 4);
        assert_eq!(texts[0], (Role::User, "ilk soru".into()));
        assert_eq!(texts[1].1, "bakıyorum");
        assert_eq!(texts[2], (Role::User, "ikinci soru".into()));
        assert_eq!(texts[3].1, "tamam");
        match &imp.messages[1].blocks[1] {
            Block::Tool { output, .. } => assert!(
                output
                    .as_deref()
                    .is_some_and(|o| o.starts_with("a.txt\n[image · recall id=v"))
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(imp.model.as_deref(), Some("opus-5-5"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn messages_copied_from_another_chat_are_not_billed_twice() {
        let dir = std::env::temp_dir().join(format!("thinkingcode-fork-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.jsonl");
        let reply = |uuid: &str, parent: &str, forked: bool| {
            let mut v = json!({"parentUuid":parent,"type":"assistant","uuid":uuid,"isSidechain":false,"message":{"id":uuid,"model":"claude-opus-5-5","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":0,"output_tokens":1_000_000}}});
            if forked {
                v["forkedFrom"] = json!({"sessionId":"x","messageUuid":"y"});
            }
            v
        };
        let lines = [
            json!({"parentUuid":null,"type":"user","uuid":"u1","cwd":"/tmp","isSidechain":false,"message":{"role":"user","content":"hi"}}),
            reply("a1", "u1", true),
            reply("a2", "a1", false),
        ];
        std::fs::write(&p, lines.map(|l| l.to_string()).join("\n")).unwrap();
        let imp = parse_claude(&p, "s", &HashMap::new(), "1".into()).unwrap();
        assert_eq!(imp.stats.total().output, 1_000_000);
        assert!((imp.stats.total().cost - 20.0).abs() < 1e-9);

        let spend = |output: u64, cost: f64| Spend {
            output,
            cost,
            priced: cost > 0.0,
            ..Default::default()
        };
        let mut old = Stats::default();
        old.add("claude-opus-5-5", &spend(2_000_000, 0.0));
        old.add("claude-fable-5-2", &spend(5, 9.0));
        assert!(old.raise(&imp.stats));
        assert_eq!(old.models["claude-opus-5-5"].output, 1_000_000);
        assert!((old.total().cost - 29.0).abs() < 1e-9);
        assert!(!old.raise(&imp.stats));
        assert!(!old.reprice());
        old.models.get_mut("claude-opus-5-5").unwrap().cost = 0.8;
        assert!(old.reprice() && !old.reprice());
        assert!((old.total().cost - 29.0).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn codex_items_become_messages() {
        let items = vec![
            json!({"turnId":"t","item":{"type":"userMessage","id":"1","content":[{"type":"text","text":"selam"}]}}),
            json!({"turnId":"t","item":{"type":"reasoning","id":"2","summary":["düşün"],"content":[]}}),
            json!({"turnId":"t","item":{"type":"commandExecution","id":"3","command":"ls","aggregatedOutput":"a","exitCode":0,"status":"completed","cwd":"/","commandActions":[]}}),
            json!({"turnId":"t","item":{"type":"agentMessage","id":"4","text":"bitti"}}),
        ];
        let m = codex_messages(&items, "gpt", "codex:default");
        assert_eq!(m.len(), 2);
        assert_eq!(m[1].blocks.len(), 3);
        assert!(
            matches!(&m[1].blocks[1], Block::Tool { name, output: Some(o), .. } if name == "Bash" && o == "a")
        );
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use crate::ui::chat::message_lines;

    #[test]
    #[ignore]
    fn real_history_timing() {
        let accounts: Vec<(String, PathBuf)> = crate::accounts::discover()
            .into_iter()
            .filter(|a| a.harness == Harness::Claude)
            .map(|a| (a.id, a.home))
            .collect();
        let snap = Snapshot {
            stamps: HashMap::new(),
            skip: HashSet::new(),
        };
        let t = std::time::Instant::now();
        let items = scan_claude(&accounts, &snap);
        println!("scan: {} sessions in {:?}", items.len(), t.elapsed());
        let biggest = items.iter().max_by_key(|i| i.messages.len()).unwrap();
        let owners: HashSet<&str> = items
            .iter()
            .flat_map(|i| {
                i.messages
                    .iter()
                    .filter_map(|m| m.origin.as_ref().map(|o| o.account.as_str()))
            })
            .collect();
        println!("accounts seen: {owners:?}");
        let t = std::time::Instant::now();
        let lines: usize = biggest
            .messages
            .iter()
            .map(|m| message_lines(m, 100, false).len())
            .sum();
        println!(
            "render biggest ({} messages, {lines} lines) in {:?}",
            biggest.messages.len(),
            t.elapsed()
        );
        if let Ok(home) = std::env::var("THINKINGCODE_BENCH_HOME") {
            let t = std::time::Instant::now();
            let store = crate::store::Store::open_at(PathBuf::from(home)).unwrap();
            println!(
                "store open: {} threads in {:?}",
                store.threads.len(),
                t.elapsed()
            );
        }
    }
}
