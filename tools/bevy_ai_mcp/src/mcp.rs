//! Concurrent newline-delimited JSON-RPC 2.0 MCP stdio server.
//!
//! Architecture:
//! - Dedicated stdin reader loop (never blocked by slow builds or BRP calls)
//! - Worker thread per incoming request
//! - Serialized stdout writer thread via `mpsc` channel (non-interleaved UTF-8 JSON lines)
//! - Automatic cleanup of all managed Bevy child processes on EOF/shutdown

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;

use crate::session::SessionManager;
use crate::tools::{AI_GUIDE_TEXT, ToolContent, dispatch_tool, tool_definitions};

/// Runs the MCP stdio server until stdin reaches EOF.
pub fn run_stdio_server() -> anyhow::Result<()> {
    let sessions = SessionManager::new();
    let (tx, rx) = mpsc::channel::<String>();

    let writer_handle = std::thread::Builder::new()
        .name("mcp-stdout-writer".into())
        .spawn(move || {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            for line in rx {
                if writeln!(lock, "{line}").is_err() {
                    break;
                }
                if lock.flush().is_err() {
                    break;
                }
            }
        })?;

    let stdin = std::io::stdin();
    let reader = BufReader::new(stdin.lock());

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                });
                let _ = tx.send(resp.to_string());
                continue;
            }
        };

        // Notifications have no `id` and must not produce a JSON-RPC response.
        let Some(id) = msg.get("id").cloned() else {
            continue;
        };

        let tx_clone = tx.clone();
        let sessions_clone = sessions.clone();
        let _ = std::thread::Builder::new()
            .name("mcp-worker".into())
            .spawn(move || {
                let response = handle_rpc_request(&sessions_clone, id, &msg);
                let _ = tx_clone.send(response.to_string());
            });
    }

    // EOF reached: clean up all managed child processes immediately!
    sessions.stop_all_managed();
    drop(tx);
    let _ = writer_handle.join();
    Ok(())
}

/// Handles a single MCP JSON-RPC 2.0 request (also directly unit-testable!).
pub fn handle_rpc_request(sessions: &SessionManager, id: Value, msg: &Value) -> Value {
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": client_ver,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "resources": { "subscribe": false, "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "bevy-ai-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            })
        }

        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),

        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": tool_definitions()
            }
        }),

        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let output = dispatch_tool(sessions, tool_name, tool_args);
            let content: Vec<Value> = output
                .content
                .into_iter()
                .map(|c| match c {
                    ToolContent::Text(text) => json!({ "type": "text", "text": text }),
                    ToolContent::ImagePng { base64_data } => json!({
                        "type": "image",
                        "data": base64_data,
                        "mimeType": "image/png"
                    }),
                })
                .collect();

            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": content,
                    "isError": output.is_error
                }
            })
        }

        "resources/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "resources": [
                    {
                        "uri": "bevy://ai-guide",
                        "name": "Bevy 0.20 + AI Harness Quick Guide",
                        "description": "Curated Bevy 0.20.0-dev API notes and autonomous MCP workflow guide.",
                        "mimeType": "text/markdown"
                    }
                ]
            }
        }),

        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            if uri == "bevy://ai-guide" {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "contents": [
                            {
                                "uri": "bevy://ai-guide",
                                "mimeType": "text/markdown",
                                "text": AI_GUIDE_TEXT
                            }
                        ]
                    }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": format!("Unknown resource URI `{uri}`") }
                })
            }
        }

        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: `{other}`") }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ai_harness::{AiHarnessConfig, AiHarnessPlugin};
    use bevy_app::{App, TaskPoolPlugin};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn mcp_initialize_and_tools_list_have_16_tools() {
        let sessions = SessionManager::new();
        let init = handle_rpc_request(
            &sessions,
            json!(1),
            &json!({ "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "bevy-ai-mcp");

        let list = handle_rpc_request(&sessions, json!(2), &json!({ "method": "tools/list" }));
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 16);
    }

    #[test]
    fn mcp_round_trip_against_live_ai_harness_http_server() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        let server = std::thread::spawn(move || {
            let mut app = App::new();
            let mut cfg = AiHarnessConfig::default();
            cfg.managed = false;
            cfg.enable_http = true;
            cfg.exit_on_stdin_eof = false;
            cfg.port = port;
            cfg.launch_nonce = Some("roundtrip-nonce".into());

            app.add_plugins((TaskPoolPlugin::default(), AiHarnessPlugin::new(cfg)));
            app.finish();
            app.cleanup();
            while !stop_bg.load(Ordering::Relaxed) {
                app.update();
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        // Retry attach briefly until HTTP server binds.
        let sessions = SessionManager::new();
        let mut attached = false;
        for _ in 0..80 {
            if sessions
                .attach("127.0.0.1".into(), port, Some("live-test".into()))
                .is_ok()
            {
                attached = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(attached, "Failed to attach to live AiHarnessPlugin HTTP server");

        let hello_resp = handle_rpc_request(
            &sessions,
            json!(3),
            &json!({
                "method": "tools/call",
                "params": {
                    "name": "bevy_brp",
                    "arguments": { "session_id": "live-test", "method": "ai.hello" }
                }
            }),
        );
        assert_eq!(hello_resp["result"]["isError"], json!(false));
        let text = hello_resp["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["launch_nonce"], json!("roundtrip-nonce"));

        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
    }
}
