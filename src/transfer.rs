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
    pub detail: usize,
    pub fold: bool,
    pub keep_turns: usize,
    pub text_cap: usize,
    pub span: usize,
}

impl Pack {
    pub const OFF: Pack = Pack {
        min_output: usize::MAX,
        min_input: usize::MAX,
        keep_recent: usize::MAX,
        detail: usize::MAX,
        fold: false,
        keep_turns: usize::MAX,
        text_cap: usize::MAX,
        span: usize::MAX,
    };
    pub const LIGHT: Pack = Pack {
        min_output: 2048,
        min_input: 4096,
        keep_recent: 20,
        detail: 60,
        fold: false,
        keep_turns: usize::MAX,
        text_cap: usize::MAX,
        span: usize::MAX,
    };
    pub const DEEP: Pack = Pack {
        min_output: 1024,
        min_input: 2048,
        keep_recent: 10,
        detail: 30,
        fold: false,
        keep_turns: usize::MAX,
        text_cap: usize::MAX,
        span: usize::MAX,
    };
    pub const MAX: Pack = Pack {
        min_output: 256,
        min_input: 512,
        keep_recent: 10,
        detail: 20,
        fold: false,
        keep_turns: usize::MAX,
        text_cap: usize::MAX,
        span: usize::MAX,
    };
    pub const FOLD: Pack = Pack {
        min_output: 256,
        min_input: 512,
        keep_recent: 8,
        detail: 16,
        fold: true,
        keep_turns: usize::MAX,
        text_cap: usize::MAX,
        span: usize::MAX,
    };
    pub const TRIM: Pack = Pack {
        min_output: 256,
        min_input: 512,
        keep_recent: 8,
        detail: 16,
        fold: true,
        keep_turns: 6,
        text_cap: 1024,
        span: usize::MAX,
    };
    pub const INDEX: Pack = Pack {
        min_output: 256,
        min_input: 512,
        keep_recent: 8,
        detail: 16,
        fold: true,
        keep_turns: 6,
        text_cap: 1024,
        span: 6,
    };
    const LADDER: [Pack; 6] = [
        Pack::LIGHT,
        Pack::DEEP,
        Pack::MAX,
        Pack::FOLD,
        Pack::TRIM,
        Pack::INDEX,
    ];

    fn stronger(self) -> impl Iterator<Item = Pack> {
        let start = Pack::LADDER.iter().position(|p| *p == self).unwrap_or(0);
        Pack::LADDER.into_iter().skip(start)
    }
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
    turns: usize,
    turn: usize,
    detailed: bool,
    seen: HashMap<String, String>,
    stats: PackStats,
}

struct FoldCall {
    id: String,
    name: String,
    input: Value,
    output: String,
    error: bool,
}

fn one_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max || text.trim().lines().count() > 1 {
        out.push('…');
    }
    out
}

pub fn stub_compact(kind: &str, about: &str, content: &str) -> String {
    let id = vault::put_text(content);
    let size = vault::human_bytes(content.len());
    let about = one_line(about, 72);
    if about.is_empty() {
        format!("[thinkingcode vault id={id} · {kind} · {size}]")
    } else {
        format!("[thinkingcode vault id={id} · {kind} · {size} · {about}]")
    }
}

fn fold_stub(calls: &[FoldCall]) -> String {
    let mut text = String::new();
    let mut names: Vec<(String, usize)> = Vec::new();
    let mut failed = 0usize;
    for (i, c) in calls.iter().enumerate() {
        text.push_str(&format!(
            "### tool call {} of {} · {} · {}{}\ninput:\n{}\noutput:\n{}\n\n",
            i + 1,
            calls.len(),
            c.name,
            c.id,
            if c.error { " · failed" } else { "" },
            serde_json::to_string_pretty(&c.input).unwrap_or_default(),
            c.output
        ));
        if c.error {
            failed += 1;
        }
        match names.iter_mut().find(|(n, _)| *n == c.name) {
            Some((_, k)) => *k += 1,
            None => names.push((c.name.clone(), 1)),
        }
    }
    let id = vault::put_text(&text);
    let mix = names
        .iter()
        .map(|(n, k)| {
            if *k > 1 {
                format!("{n} ×{k}")
            } else {
                n.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let count = if calls.len() == 1 {
        "1 earlier tool call".to_string()
    } else {
        format!("{} earlier tool calls", calls.len())
    };
    let failed = if failed > 0 {
        format!(" · {failed} failed")
    } else {
        String::new()
    };
    format!(
        "[thinkingcode vault id={id} · {count} folded: {mix}{failed} · {}]",
        vault::human_bytes(text.len())
    )
}

fn tokens_of(v: &Value) -> u64 {
    match v {
        Value::String(s) => (s.chars().count() as u64).div_ceil(3),
        Value::Array(a) => a.iter().map(tokens_of).sum::<u64>() + 1,
        Value::Object(o) => match o.get("type").and_then(Value::as_str) {
            Some("image") | Some("input_image") => 1600,
            _ => o.values().map(tokens_of).sum::<u64>() + 3,
        },
        _ => 1,
    }
}

pub fn estimate<'a>(values: impl Iterator<Item = &'a Value>) -> u64 {
    values.map(tokens_of).sum()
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
            turns: msgs.iter().filter(|m| m.role == Role::User).count(),
            turn: 0,
            detailed: true,
            seen: HashMap::new(),
            stats: PackStats::default(),
        }
    }

    fn advance(&mut self) -> bool {
        self.index += 1;
        let left = self.total.saturating_sub(self.index);
        self.detailed = left < self.pack.detail;
        left >= self.pack.keep_recent
    }

    fn folds(&self, old: bool) -> bool {
        old && self.pack.fold
    }

    fn next_turn(&mut self) {
        self.turn += 1;
    }

    fn text(&mut self, kind: &str, text: &str) -> Option<String> {
        let old = self.turns.saturating_sub(self.turn) >= self.pack.keep_turns;
        if !old || text.len() <= self.pack.text_cap {
            return None;
        }
        self.stats.archived += 1;
        self.stats.bytes += text.len();
        let head: String = text.chars().take(self.pack.text_cap / 2).collect();
        Some(format!(
            "{}…\n{}",
            head.trim_end(),
            stub_compact(kind, "", text)
        ))
    }

    fn trim_blocks(&mut self, content: &mut [Value]) {
        for block in content {
            if let Some(Value::String(text)) = block.get_mut("text")
                && let Some(short) = self.text("earlier message", text)
            {
                *text = short;
            }
        }
    }

    fn fold(&mut self, calls: &mut Vec<FoldCall>) -> Option<String> {
        if calls.is_empty() {
            return None;
        }
        self.stats.archived += calls.len();
        self.stats.bytes += calls
            .iter()
            .map(|c| c.output.len() + c.input.to_string().len())
            .sum::<usize>();
        let stub = fold_stub(calls);
        calls.clear();
        Some(stub)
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
            if !self.detailed {
                return stub_compact(&format!("{name} output"), "", &output);
            }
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
                    let placeholder = if self.detailed {
                        stub(
                            &format!("tool input field `{k}`"),
                            &format!("tool: {name}"),
                            &text,
                        )
                    } else {
                        stub_compact(&format!("{name} {k}"), &text, &text)
                    };
                    out.insert(k.clone(), Value::String(placeholder));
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

fn turn_text(group: &[&Message]) -> String {
    let mut text = String::new();
    for m in group {
        match m.role {
            Role::User => text.push_str(&format!("## user\n{}\n\n", m.text())),
            Role::Assistant => {
                for b in &m.blocks {
                    match b {
                        Block::Text { text: t } if !t.trim().is_empty() => {
                            text.push_str(&format!("## assistant\n{t}\n\n"))
                        }
                        Block::Tool {
                            id,
                            name,
                            input,
                            output,
                            is_error,
                        } => text.push_str(&format!(
                            "### tool call · {name} · {id}{}\ninput:\n{}\noutput:\n{}\n\n",
                            if *is_error { " · failed" } else { "" },
                            serde_json::to_string_pretty(input).unwrap_or_default(),
                            output_of(output)
                        )),
                        _ => {}
                    }
                }
            }
            Role::Notice => {}
        }
    }
    text
}

fn span<'a, 'b>(
    msgs: &'b [&'a Message],
    pack: Pack,
) -> (Option<String>, &'b [&'a Message], PackStats) {
    let mut stats = PackStats::default();
    let turns = msgs.iter().filter(|m| m.role == Role::User).count();
    if turns <= pack.span {
        return (None, msgs, stats);
    }
    let first_kept = turns - pack.span + 1;
    let mut seen = 0;
    let cut = msgs
        .iter()
        .position(|m| {
            if m.role == Role::User {
                seen += 1;
            }
            seen == first_kept
        })
        .unwrap_or(msgs.len());
    let mut groups: Vec<Vec<&Message>> = Vec::new();
    for m in &msgs[..cut] {
        if m.role == Role::User || groups.is_empty() {
            groups.push(Vec::new());
        }
        if let Some(g) = groups.last_mut() {
            g.push(*m);
        }
    }
    let mut lines = Vec::new();
    for (k, group) in groups.iter().enumerate() {
        let text = turn_text(group);
        if text.trim().is_empty() {
            continue;
        }
        let id = vault::put_text(&text);
        stats.archived += 1;
        stats.bytes += text.len();
        let asked = group
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| one_line(&m.text(), 110))
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| "(continued)".into());
        lines.push(format!("{} · {asked} · id={id}", k + 1));
    }
    if lines.is_empty() {
        return (None, &msgs[cut..], stats);
    }
    let index = format!(
        "[thinkingcode: the {} earlier turns of this chat are archived losslessly, one line per turn showing the user's request. Call the `recall` tool with a turn's id to read that turn byte-for-byte: messages, replies, tool calls and outputs.]\n{}",
        lines.len(),
        lines.join("\n")
    );
    (Some(index), &msgs[cut..], stats)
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
    let (index, msgs, spanned) = span(msgs, pack);
    let mut packer = Packer::new(pack, msgs);
    packer.stats = spanned;
    let mut budget = image_budget(msgs);
    let mut out: Vec<ApiMsg> = Vec::new();
    if let Some(text) = index {
        push(&mut out, "user", json!({"type": "text", "text": text}), None);
    }
    let mut n = 0usize;
    for m in msgs {
        match m.role {
            Role::User => {
                packer.next_turn();
                let text = m.text();
                if !text.is_empty() {
                    let mut content = attach::claude_content(&text, budget.skip(&text));
                    packer.stats.images += attach::image_bytes(&content);
                    packer.trim_blocks(&mut content);
                    for block in content {
                        push(&mut out, "user", block, None);
                    }
                }
            }
            Role::Assistant => {
                let model = m.origin.as_ref().map(|o| o.model.clone());
                let mut produced = false;
                let mut folding: Vec<FoldCall> = Vec::new();
                for b in &m.blocks {
                    match b {
                        Block::Text { text } if !text.trim().is_empty() => {
                            if let Some(stub) = packer.fold(&mut folding) {
                                push(
                                    &mut out,
                                    "assistant",
                                    json!({"type": "text", "text": stub}),
                                    model.clone(),
                                );
                            }
                            let text = packer
                                .text("earlier reply", text)
                                .unwrap_or_else(|| text.clone());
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
                            if packer.folds(old) {
                                folding.push(FoldCall {
                                    id: tid,
                                    name: name.clone(),
                                    input: input.clone(),
                                    output: output_of(output),
                                    error: *is_error,
                                });
                                continue;
                            }
                            if let Some(stub) = packer.fold(&mut folding) {
                                push(
                                    &mut out,
                                    "assistant",
                                    json!({"type": "text", "text": stub}),
                                    model.clone(),
                                );
                            }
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
                if let Some(stub) = packer.fold(&mut folding) {
                    push(
                        &mut out,
                        "assistant",
                        json!({"type": "text", "text": stub}),
                        model.clone(),
                    );
                    produced = true;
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

fn fit<T>(
    msgs: &[&Message],
    pack: Pack,
    target: u64,
    build: impl Fn(&[&Message], Pack) -> (T, PackStats, u64),
) -> (T, PackStats, u64) {
    if pack == Pack::OFF {
        return build(msgs, pack);
    }
    let mut best = None;
    for p in pack.stronger() {
        let built = build(msgs, p);
        let fits = built.2 <= target;
        best = Some((built, p));
        if fits {
            break;
        }
    }
    let (mut chosen, p) = best.expect("the ladder is never empty");
    if p.span == usize::MAX || chosen.2 > target {
        return chosen;
    }
    let turns = msgs.iter().filter(|m| m.role == Role::User).count();
    let (mut lo, mut hi) = (p.span, turns);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let built = build(msgs, Pack { span: mid, ..p });
        if built.2 <= target {
            lo = mid;
            chosen = built;
        } else {
            hi = mid - 1;
        }
    }
    chosen
}

fn claude_fit(msgs: &[&Message], pack: Pack, target: u64) -> (Vec<ApiMsg>, PackStats, u64) {
    fit(msgs, pack, target, |m, p| {
        let (api, stats) = claude_messages(m, p);
        let tokens = estimate(api.iter().flat_map(|a| a.content.iter()));
        (api, stats, tokens)
    })
}

pub fn codex_fit(msgs: &[&Message], pack: Pack, target: u64) -> (Vec<Value>, PackStats, u64) {
    fit(msgs, pack, target, |m, p| {
        let (items, stats) = codex_items(m, p);
        let tokens = estimate(items.iter());
        (items, stats, tokens)
    })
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
    target: u64,
) -> Result<(String, PackStats, u64)> {
    let session = new_id();
    let path = claude_session_path(home, cwd, &session);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let cwd_s = cwd.display().to_string();
    let mut parent: Option<String> = None;
    let mut lines = String::new();
    let base = chrono::Utc::now() - chrono::Duration::seconds(5);
    let (api, stats, tokens) = claude_fit(msgs, pack, target);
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
    Ok((session, stats, tokens))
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
    let (index, msgs, spanned) = span(msgs, pack);
    let mut packer = Packer::new(pack, msgs);
    packer.stats = spanned;
    let mut budget = image_budget(msgs);
    let mut items = Vec::new();
    if let Some(text) = index {
        items.push(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}));
    }
    let mut n = 0usize;
    for m in msgs {
        match m.role {
            Role::User => {
                packer.next_turn();
                let text = m.text();
                if !text.is_empty() {
                    let mut content = attach::codex_content(&text, budget.skip(&text));
                    packer.stats.images += attach::image_bytes(&content);
                    packer.trim_blocks(&mut content);
                    items.push(json!({"type": "message", "role": "user", "content": content}));
                }
            }
            Role::Assistant => {
                let mut folding: Vec<FoldCall> = Vec::new();
                for b in &m.blocks {
                    match b {
                        Block::Text { text } if !text.trim().is_empty() => {
                            if let Some(stub) = packer.fold(&mut folding) {
                                items.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": stub}]}));
                            }
                            let text = packer
                                .text("earlier reply", text)
                                .unwrap_or_else(|| text.clone());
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
                            if packer.folds(old) {
                                folding.push(FoldCall {
                                    id: call_id,
                                    name: name.clone(),
                                    input: input.clone(),
                                    output: output_of(output),
                                    error: *is_error,
                                });
                                continue;
                            }
                            if let Some(stub) = packer.fold(&mut folding) {
                                items.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": stub}]}));
                            }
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
                if let Some(stub) = packer.fold(&mut folding) {
                    items.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": stub}]}));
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
            meter: None,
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
        let sid = write_claude_session(
            &dir,
            Path::new("/tmp/x y"),
            &refs,
            "2.1.0",
            Pack::OFF,
            u64::MAX,
        )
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

    #[test]
    fn old_tool_calls_fold_losslessly_and_reach_the_target() {
        let dir = std::env::temp_dir().join(format!("tc-fold-{}", new_id()));
        crate::vault::init(dir.join("vault"));
        let mut msgs = vec![Message::user("start".into())];
        for turn in 0..20 {
            let mut blocks = vec![Block::Text {
                text: format!("step {turn}"),
            }];
            for c in 0..6 {
                blocks.push(Block::Tool {
                    id: format!("toolu_{turn}_{c}"),
                    name: if c % 2 == 0 { "Bash".into() } else { "Read".into() },
                    input: json!({"command": format!("echo {turn} {c} && cat big-file-{turn}-{c}.txt")}),
                    output: Some(format!("line {turn} {c}\n").repeat(300)),
                    is_error: c == 5,
                });
            }
            msgs.push(assistant(blocks));
            msgs.push(Message::user(format!("next {turn}")));
        }
        let refs: Vec<&Message> = msgs.iter().collect();
        let size = |p: Pack| {
            let (api, _) = claude_messages(&refs, p);
            estimate(api.iter().flat_map(|m| m.content.iter()))
        };
        let (light, deep, max, fold) = (
            size(Pack::LIGHT),
            size(Pack::DEEP),
            size(Pack::MAX),
            size(Pack::FOLD),
        );
        assert!(
            light > deep && deep >= max && max > fold,
            "{light} {deep} {max} {fold}"
        );
        let (api, stats) = claude_messages(&refs, Pack::FOLD);
        let mut uses = Vec::new();
        let mut results = Vec::new();
        let mut folds = Vec::new();
        for m in &api {
            for b in &m.content {
                match b["type"].as_str() {
                    Some("tool_use") => uses.push(b["id"].as_str().unwrap().to_string()),
                    Some("tool_result") => {
                        results.push(b["tool_use_id"].as_str().unwrap().to_string())
                    }
                    Some("text") if b["text"].as_str().unwrap().contains("folded:") => {
                        folds.push(b["text"].as_str().unwrap().to_string())
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(uses, results, "every kept call still has its result");
        assert_eq!(uses.len(), 8, "the last 8 calls stay as real calls");
        assert!(stats.archived >= 110);
        let first = &folds[0];
        assert!(
            first.contains("6 earlier tool calls folded: Bash ×3, Read ×3 · 1 failed"),
            "{first}"
        );
        let id = first
            .split("id=")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        match crate::vault::get(id) {
            Some(crate::vault::Item::Text(t)) => {
                assert!(t.contains("toolu_0_0") && t.contains(&"line 0 0\n".repeat(300)));
                assert!(t.contains("cat big-file-0-5.txt"));
            }
            _ => panic!("fold not in the vault"),
        }
        let (_, _, tokens) = claude_fit(&refs, Pack::LIGHT, fold + 10);
        assert!(tokens <= fold + 10, "the ladder climbs until the chat fits");
        let (_, _, again) = claude_fit(&refs, Pack::LIGHT, fold + 10);
        assert_eq!(tokens, again);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn long_chats_index_old_turns_losslessly_and_fill_the_target() {
        let dir = std::env::temp_dir().join(format!("tc-index-{}", new_id()));
        crate::vault::init(dir.join("vault"));
        let mut msgs = Vec::new();
        for turn in 0..40 {
            msgs.push(Message::user(format!(
                "ask {turn}: {}",
                "please look at this ".repeat(100)
            )));
            msgs.push(assistant(vec![
                Block::Text {
                    text: format!("answer {turn}: {}", "here is what I found ".repeat(150)),
                },
                Block::Tool {
                    id: format!("toolu_{turn}"),
                    name: "Bash".into(),
                    input: json!({"command": format!("ls dir-{turn}")}),
                    output: Some(format!("file-{turn}\n").repeat(200)),
                    is_error: false,
                },
            ]));
        }
        let refs: Vec<&Message> = msgs.iter().collect();
        let size = |p: Pack| {
            let (api, _) = claude_messages(&refs, p);
            estimate(api.iter().flat_map(|m| m.content.iter()))
        };
        let (fold, trim, index) = (size(Pack::FOLD), size(Pack::TRIM), size(Pack::INDEX));
        assert!(fold > trim && trim > index, "{fold} {trim} {index}");
        let (api, stats) = claude_messages(&refs, Pack::INDEX);
        assert_eq!(api[0].role, "user");
        let head = api[0].content[0]["text"].as_str().unwrap();
        assert!(head.contains("the 34 earlier turns"), "{head}");
        assert!(stats.archived >= 34);
        let line = head.lines().find(|l| l.starts_with("1 · ask 0:")).unwrap();
        let id = line.split("id=").nth(1).unwrap();
        match crate::vault::get(id) {
            Some(crate::vault::Item::Text(t)) => {
                assert!(t.contains(&"please look at this ".repeat(100)));
                assert!(t.contains(&"here is what I found ".repeat(150)));
                assert!(t.contains(&"file-0\n".repeat(200)));
            }
            _ => panic!("turn not in the vault"),
        }
        let kept: String = api
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert!(kept.contains(&format!("answer 39: {}", "here is what I found ".repeat(150))));
        let target = (index + trim) / 2;
        let (api, _, tokens) = claude_fit(&refs, Pack::DEEP, target);
        assert!(tokens <= target && tokens > index, "{index} < {tokens} <= {target}");
        let uses = api
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| b["type"] == "tool_use")
            .count();
        let results = api
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| b["type"] == "tool_result")
            .count();
        assert_eq!(uses, results);
        assert!(api.windows(2).all(|w| w[0].role != w[1].role));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn real_thread_fit() {
        let path = std::env::var("TC_THREAD").unwrap();
        let th: crate::model::Thread =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let refs = conversational(&th.messages, usize::MAX);
        for (name, p) in [
            ("light", Pack::LIGHT),
            ("deep", Pack::DEEP),
            ("max", Pack::MAX),
            ("fold", Pack::FOLD),
        ] {
            let (api, st) = claude_messages(&refs, p);
            println!(
                "{name:6} ~{} tokens · {} archived",
                estimate(api.iter().flat_map(|m| m.content.iter())),
                st.archived
            );
        }
        let (_, _, t) = claude_fit(&refs, Pack::DEEP, 100_000);
        println!("fit   ~{t} tokens");
    }
}


