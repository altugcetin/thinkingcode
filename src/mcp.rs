use std::io::{BufRead, Write};

use serde_json::{Value, json};

use crate::vault::{self, Item};

const PAGE: usize = 60_000;

pub const TOOL_NOTE: &str = "thinkingcode moved some older content out of this conversation to save context without losing it. Every bracketed placeholder that contains \"recall id=\" or starts with \"[thinkingcode vault\" or \"[astrocode vault\" carries an id; call the `recall` tool with that id to get the exact original back, byte for byte.";

fn tool() -> Value {
    json!({
        "name": "recall",
        "description": "Return the exact original of content that thinkingcode archived to keep the context small: old tool outputs, large tool inputs or images. Use it whenever you need the full text behind an `[thinkingcode vault … id=…]` or `[image … recall id=…]` placeholder. Long text is paged; pass offset to continue.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "id": {"type": "string", "description": "The id shown in the placeholder, for example v1a2b3c4d5e6f7a8b"},
                "offset": {"type": "integer", "minimum": 0, "description": "Character offset for paging long text (default 0)"},
                "limit": {"type": "integer", "minimum": 1000, "description": "Maximum characters to return (default 60000)"}
            },
            "required": ["id"]
        }
    })
}

fn call(args: &Value) -> Value {
    let id = args
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .trim_start_matches("id=");
    match vault::get(id) {
        Some(Item::Text(text)) => {
            let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|l| l as usize)
                .unwrap_or(PAGE)
                .max(1000);
            let total = text.chars().count();
            let slice: String = text.chars().skip(offset).take(limit).collect();
            let end = offset + slice.chars().count();
            let mut out = slice;
            if end < total {
                out.push_str(&format!("\n\n[thinkingcode recall · showing {end}/{total} characters · call again with offset={end} for the rest]"));
            }
            json!({"content": [{"type": "text", "text": out}], "isError": false})
        }
        Some(Item::Image { media, data }) => {
            json!({"content": [{"type": "image", "data": data, "mimeType": media}], "isError": false})
        }
        None => {
            json!({"content": [{"type": "text", "text": format!("thinkingcode vault: '{id}' not found")}], "isError": true})
        }
    }
}

pub fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-06-18"),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "thinkingcode", "version": env!("CARGO_PKG_VERSION")},
            "instructions": TOOL_NOTE
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": [tool()]}),
        "tools/call" => {
            if params.get("name").and_then(Value::as_str) == Some("recall") {
                call(params.get("arguments").unwrap_or(&Value::Null))
            } else {
                return Some(
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "unknown tool"}}),
                );
            }
        }
        "resources/list" => json!({"resources": []}),
        "prompts/list" => json!({"prompts": []}),
        _ => {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}),
            );
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub fn serve() -> anyhow::Result<()> {
    vault::init(vault::data_root().join("vault"));
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = handle(&msg) {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn exe() -> String {
    std::env::var("THINKINGCODE_EXE")
        .unwrap_or_else(|_| crate::platform::exe().display().to_string())
}

fn home() -> String {
    vault::root()
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| vault::data_root().display().to_string())
}

fn config_file(name: &str, body: &Value) -> String {
    let path = std::path::Path::new(&home()).join(name);
    let text = body.to_string();
    if std::fs::read_to_string(&path).is_ok_and(|t| t == text) {
        return path.display().to_string();
    }
    match crate::store::write_atomic(&path, text.as_bytes()) {
        Ok(()) => path.display().to_string(),
        Err(_) => text,
    }
}

pub fn claude_settings() -> String {
    config_file("claude-settings.json", &json!({"idleCompaction": false}))
}

pub fn claude_config() -> String {
    let exe = exe();
    let body = json!({
        "mcpServers": {
            "thinkingcode": {
                "type": "stdio",
                "command": exe,
                "args": ["mcp"],
                "env": {"THINKINGCODE_HOME": home()},
                "alwaysLoad": true
            }
        }
    });
    config_file("claude-mcp.json", &body)
}

pub fn codex_config() -> Value {
    let exe = exe();
    json!({
        "mcp_servers": {
            "thinkingcode": {
                "command": exe,
                "args": ["mcp"],
                "env": {"THINKINGCODE_HOME": home()},
                "default_tools_approval_mode": "approve"
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_handshake_and_paging() {
        let dir = std::env::temp_dir().join(format!("thinkingcode-mcp-{}", crate::model::new_id()));
        vault::init(dir.clone());
        let init = handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "thinkingcode");
        let list = handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "recall");
        assert!(
            handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).is_none()
        );
        let text = "x".repeat(70_000);
        let id = vault::put_text(&text);
        let first = handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "recall", "arguments": {"id": id}}})).unwrap();
        let body = first["result"]["content"][0]["text"].as_str().unwrap();
        assert!(body.starts_with(&"x".repeat(60_000)));
        assert!(body.contains("offset=60000"));
        let rest = handle(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "recall", "arguments": {"id": id, "offset": 60000}}})).unwrap();
        assert_eq!(
            rest["result"]["content"][0]["text"].as_str().unwrap().len(),
            10_000
        );
        let missing = handle(&json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "recall", "arguments": {"id": "v0000000000000000"}}})).unwrap();
        assert_eq!(missing["result"]["isError"], true);
        let _ = dir;
    }
}
