//! Compact 16-tool MCP surface for Bevy 0.20 AI game development.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::blender::{BlenderExportParams, run_blender_export};
use crate::scaffold::{NewGameParams, default_bevy_root, scaffold_new_game};
use crate::scenario::{
    ScenarioStep, diff_images, execute_scenario, resolve_entity_by_name, stitch_contact_sheet_2x2,
};
use crate::session::{LaunchParams, SessionManager, SessionState, run_build_check};

/// Embedded Bevy 0.20 + AI Harness quick guide.
pub const AI_GUIDE_TEXT: &str = include_str!("../../../crates/bevy_ai_harness/AI_GUIDE.md");

/// A single MCP content block returned by `tools/call`.
#[derive(Debug, Clone)]
pub enum ToolContent {
    Text(String),
    ImagePng { base64_data: String },
}

/// Output of executing an MCP tool.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content: Vec<ToolContent>,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn json(value: Value) -> Self {
        Self {
            content: vec![ToolContent::Text(
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
            )],
            is_error: false,
        }
    }

    pub fn json_with_png(value: Value, png_path: &Path) -> Self {
        let mut content = vec![ToolContent::Text(
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
        )];
        if let Ok(bytes) = std::fs::read(png_path) {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            content.push(ToolContent::ImagePng {
                base64_data: encoded,
            });
        }
        Self {
            content,
            is_error: false,
        }
    }

    pub fn text(s: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text(s.into())],
            is_error: false,
        }
    }

    pub fn error(msg: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text(msg.into())],
            is_error: true,
        }
    }
}

/// Returns the JSON Schema definitions for all 16 MCP tools.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "bevy_guide",
            "description": "Returns the curated Bevy 0.20.0-dev API & AI harness reference (WorldAssetRoot, Message vs Event, UI widgets, MCP workflow). Call once when starting work on a Bevy game.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "bevy_new_game",
            "description": "Scaffolds a new standalone Bevy 0.20 game repo from templates/ai_game (pre-configured with E:/Coding/Bevy, dev-gated ai_harness + file_watcher, headless AiTestApp dev-dep, rust-lld fast linker, src/lib.rs GamePlugin, and smoke test).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Rust crate name (snake_case)" },
                    "target_dir": { "type": "string", "description": "Destination directory for the new repo" },
                    "bevy_path": { "type": "string", "description": "Optional override path to Bevy fork" },
                    "shared_target_dir": { "type": "string", "description": "Optional shared CARGO_TARGET_DIR to reuse Bevy build cache across games" },
                    "git_init": { "type": "boolean", "default": true }
                },
                "required": ["name", "target_dir"]
            }
        },
        {
            "name": "bevy_build_check",
            "description": "Runs `cargo check`, `cargo test`, or `cargo clippy` with structured JSON diagnostics (file, line, error code, message).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": { "type": "string", "description": "Directory containing Cargo.toml" },
                    "mode": { "type": "string", "enum": ["check", "test", "clippy"], "default": "check" },
                    "package": { "type": "string" },
                    "example": { "type": "string" },
                    "features": { "type": "array", "items": { "type": "string" } },
                    "limit": { "type": "integer", "default": 20 }
                },
                "required": ["project_dir"]
            }
        },
        {
            "name": "bevy_launch",
            "description": "Builds via `cargo build --message-format=json` and launches a Bevy game executable directly in silent/hidden background mode by default (muted audio, zero focus theft, stdin-EOF auto-cleanup, nonce-verified ai.hello). Returns immediately if still building after wait_secs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": { "type": "string" },
                    "manifest_path": { "type": "string" },
                    "bin": { "type": "string" },
                    "example": { "type": "string" },
                    "features": { "type": "array", "items": { "type": "string" } },
                    "release": { "type": "boolean", "default": false },
                    "visible": { "type": "boolean", "default": false, "description": "Set true to show a normal desktop window for live watching/playtesting" },
                    "mute_audio": { "type": "boolean" },
                    "fixed_dt": { "type": "number", "description": "Optional fixed frame delta in seconds" },
                    "port": { "type": "integer" },
                    "asset_root": { "type": "string" },
                    "extra_args": { "type": "array", "items": { "type": "string" } },
                    "session_id": { "type": "string" },
                    "wait_secs": { "type": "integer", "default": 30 }
                }
            }
        },
        {
            "name": "bevy_session",
            "description": "Manages Bevy sessions: list active sessions, check build/start status, stop cleanly, rebuild+restart, or attach to an external running BRP port.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "status", "stop", "restart", "attach"] },
                    "session_id": { "type": "string" },
                    "host": { "type": "string", "default": "127.0.0.1" },
                    "port": { "type": "integer" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "bevy_observe",
            "description": "All-in-one perception tool: captures a downscaled PNG screenshot (returned as an MCP image block + file path), a compact spatial & UI layout summary (logical + physical coords), and recent errors/warnings in one call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "max_width": { "type": "integer", "default": 960 },
                    "include_image": { "type": "boolean", "default": true },
                    "entity_limit": { "type": "integer", "default": 25 },
                    "ui_limit": { "type": "integer", "default": 30 },
                    "name_filter": { "type": "string" },
                    "path": { "type": "string" }
                }
            }
        },
        {
            "name": "bevy_screenshot",
            "description": "Captures a PNG screenshot from the primary window or a specific camera/window target, with frame health stats and optional baseline diffing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "path": { "type": "string" },
                    "camera": {},
                    "window": {},
                    "max_width": { "type": "integer", "default": 1024 },
                    "max_height": { "type": "integer" },
                    "include_image": { "type": "boolean", "default": true },
                    "baseline_path": { "type": "string" }
                }
            }
        },
        {
            "name": "bevy_snapshot",
            "description": "Returns detailed DPI-aware 3D/2D entity transforms, world AABBs, camera frustum/viewport projections, and UI node bounding rects.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "camera": {},
                    "include_entities": { "type": "boolean", "default": true },
                    "include_ui": { "type": "boolean", "default": true },
                    "named_only": { "type": "boolean", "default": false },
                    "visible_only": { "type": "boolean", "default": false },
                    "name_filter": { "type": "string" },
                    "limit": { "type": "integer", "default": 30 },
                    "ui_limit": { "type": "integer", "default": 50 }
                }
            }
        },
        {
            "name": "bevy_camera",
            "description": "Controls camera viewpoint using a non-destructive harness inspection camera (or explicit camera entity): set position/look_at, orbit a target/entity, auto-frame an entity's AABB, or restore the game camera.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["set", "orbit", "frame_entity", "restore"] },
                    "session_id": { "type": "string" },
                    "camera": {},
                    "position": { "type": "array", "items": { "type": "number" } },
                    "look_at": { "type": "array", "items": { "type": "number" } },
                    "target": { "type": "array", "items": { "type": "number" } },
                    "target_entity": {},
                    "target_name": { "type": "string" },
                    "entity": {},
                    "entity_name": { "type": "string" },
                    "yaw_deg": { "type": "number" },
                    "pitch_deg": { "type": "number" },
                    "distance": { "type": "number" },
                    "padding": { "type": "number" },
                    "use_inspect_camera": { "type": "boolean", "default": true }
                },
                "required": ["action"]
            }
        },
        {
            "name": "bevy_input",
            "description": "Executes one or more input actions in sequence: click (by UI Name, entity ID, or window+physical position), key (KeyCode), type (string), or wait_frames.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "actions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "enum": ["click", "key", "type", "wait_frames"] },
                                "name": { "type": "string" },
                                "entity": {},
                                "window": {},
                                "position": { "type": "array", "items": { "type": "number" } },
                                "key_code": { "type": "string" },
                                "state": { "type": "string", "enum": ["Pressed", "Released"] },
                                "hold": { "type": "integer" },
                                "text": { "type": "string" },
                                "frames": { "type": "integer" }
                            },
                            "required": ["type"]
                        }
                    }
                },
                "required": ["actions"]
            }
        },
        {
            "name": "bevy_run_scenario",
            "description": "Runs a declarative multi-step interaction & verification scenario (wait_frames, wait_until, click, key, type, camera_*, screenshot with blank/baseline checks, assert_entity, assert_text, assert_no_errors, brp).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "steps": { "type": "array", "items": { "type": "object" } },
                    "stop_on_failure": { "type": "boolean", "default": true }
                },
                "required": ["steps"]
            }
        },
        {
            "name": "bevy_image_diff",
            "description": "Compares two PNG screenshots pixel-by-pixel and optionally writes a highlighted diff PNG.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "baseline_path": { "type": "string" },
                    "actual_path": { "type": "string" },
                    "pixel_threshold": { "type": "integer", "default": 8 },
                    "save_diff_path": { "type": "string" }
                },
                "required": ["baseline_path", "actual_path"]
            }
        },
        {
            "name": "bevy_logs",
            "description": "Reads captured child process stdout/stderr logs and optional in-app structured `ai.logs` entries.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "stream": { "type": "string", "enum": ["both", "stdout", "stderr"], "default": "both" },
                    "contains": { "type": "string" },
                    "min_level": { "type": "string" },
                    "limit": { "type": "integer", "default": 50 }
                }
            }
        },
        {
            "name": "bevy_asset",
            "description": "Inspects asset load status, spawns a .glb via WorldAssetRoot, or runs `action: \"inspect\"` to load a .glb into the 3-point-lit studio viewer and render a 2x2 multi-angle contact sheet + mesh/triangle/AABB stats.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "spawn_gltf", "inspect"] },
                    "session_id": { "type": "string" },
                    "path": { "type": "string", "description": "Asset path (or absolute .glb path for action=inspect)" },
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "entity": {},
                    "name": { "type": "string" },
                    "translation": { "type": "array", "items": { "type": "number" } },
                    "scale": { "type": "number" },
                    "output_sheet": { "type": "string", "description": "Optional output path for the 2x2 contact sheet PNG" },
                    "include_image": { "type": "boolean", "default": true }
                },
                "required": ["action"]
            }
        },
        {
            "name": "bevy_blender_export",
            "description": "Runs Blender headlessly (--background --factory-startup --python-exit-code 1, Draco disabled) to convert a .blend file or run a Python modeling script and export a verified Bevy-ready .glb.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "output_glb": { "type": "string" },
                    "blend_file": { "type": "string" },
                    "python_script": { "type": "string" },
                    "script_path": { "type": "string" },
                    "preset": { "type": "string", "enum": ["static_prop", "rigged_character", "morph_target", "environment"], "default": "static_prop" },
                    "clear_default_scene": { "type": "boolean" },
                    "blender_path": { "type": "string" },
                    "timeout_secs": { "type": "integer", "default": 120 }
                },
                "required": ["output_glb"]
            }
        },
        {
            "name": "bevy_brp",
            "description": "Calls any Bevy Remote Protocol method directly (all 41 built-in methods like world.query, world.summarize, world.inspect, world.spawn_entity, world.mutate_components, diagnostics.get, stepping.*, registry.schema, plus custom game methods). Rejects +watch streams.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "method": { "type": "string" },
                    "params": {},
                    "timeout_secs": { "type": "integer", "default": 15 }
                },
                "required": ["method"]
            }
        }
    ])
}

/// Dispatches a single MCP tool call.
pub fn dispatch_tool(sessions: &SessionManager, name: &str, args: Value) -> ToolOutput {
    match dispatch_tool_inner(sessions, name, args) {
        Ok(out) => out,
        Err(err) => ToolOutput::error(format!("{err:#}")),
    }
}

fn dispatch_tool_inner(sessions: &SessionManager, name: &str, args: Value) -> Result<ToolOutput> {
    let sid_owned = args
        .get("session_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let sid = sid_owned.as_deref();

    match name {
        "bevy_guide" => Ok(ToolOutput::text(AI_GUIDE_TEXT)),

        "bevy_new_game" => {
            let params: NewGameParams = serde_json::from_value(args)?;
            let res = scaffold_new_game(&params)?;
            Ok(ToolOutput::json(serde_json::to_value(res)?))
        }

        "bevy_build_check" => {
            let project_dir = PathBuf::from(
                args.get("project_dir")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("Missing `project_dir`"))?,
            );
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("check");
            let package = args.get("package").and_then(Value::as_str);
            let example = args.get("example").and_then(Value::as_str);
            let features: Vec<String> = args
                .get("features")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let res = run_build_check(&project_dir, mode, package, example, &features, limit)?;
            Ok(ToolOutput::json(serde_json::to_value(res)?))
        }

        "bevy_launch" => {
            let params: LaunchParams = serde_json::from_value(args)?;
            let summary = sessions.launch(params)?;
            Ok(ToolOutput::json(serde_json::to_value(summary)?))
        }

        "bevy_session" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing `action`"))?;
            let val = match action {
                "list" => serde_json::to_value(sessions.list())?,
                "status" => serde_json::to_value(sessions.status(sid)?)?,
                "stop" => serde_json::to_value(sessions.stop(sid)?)?,
                "restart" => serde_json::to_value(sessions.restart(sid)?)?,
                "attach" => {
                    let host = args
                        .get("host")
                        .and_then(Value::as_str)
                        .unwrap_or("127.0.0.1")
                        .to_string();
                    let port = args
                        .get("port")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| anyhow!("`attach` requires `port`"))?
                        as u16;
                    serde_json::to_value(sessions.attach(host, port, sid.map(ToString::to_string))?)?
                }
                other => bail!("Unknown bevy_session action `{other}`"),
            };
            Ok(ToolOutput::json(val))
        }

        "bevy_observe" => {
            let max_width = args.get("max_width").and_then(Value::as_u64).unwrap_or(960) as u32;
            let include_image = args
                .get("include_image")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let entity_limit = args
                .get("entity_limit")
                .and_then(Value::as_u64)
                .unwrap_or(25) as usize;
            let ui_limit = args.get("ui_limit").and_then(Value::as_u64).unwrap_or(30) as usize;
            let name_filter = args.get("name_filter").and_then(Value::as_str);
            let path = args.get("path").and_then(Value::as_str);

            let shot = sessions.call_session_brp(
                sid,
                "ai.screenshot",
                Some(json!({ "path": path, "max_width": max_width })),
                Duration::from_secs(20),
            )?;
            let snap = sessions.call_session_brp(
                sid,
                "ai.spatial_snapshot",
                Some(json!({
                    "limit": entity_limit,
                    "ui_limit": ui_limit,
                    "name_filter": name_filter
                })),
                Duration::from_secs(10),
            )?;
            let stderr_errors = sessions
                .process_logs(sid, "stderr", 15, Some("ERROR"))
                .unwrap_or_default();
            let stderr_warnings = sessions
                .process_logs(sid, "stderr", 10, Some("WARN"))
                .unwrap_or_default();

            let payload = json!({
                "screenshot": shot,
                "spatial": snap,
                "recent_errors": stderr_errors,
                "recent_warnings": stderr_warnings
            });

            if include_image
                && let Some(p) = payload
                    .pointer("/screenshot/path")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
            {
                return Ok(ToolOutput::json_with_png(payload, &p));
            }
            Ok(ToolOutput::json(payload))
        }

        "bevy_screenshot" => {
            let include_image = args
                .get("include_image")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let baseline = args.get("baseline_path").and_then(Value::as_str);
            let shot = sessions.call_session_brp(
                sid,
                "ai.screenshot",
                Some(json!({
                    "path": args.get("path"),
                    "camera": args.get("camera"),
                    "window": args.get("window"),
                    "max_width": args.get("max_width").and_then(Value::as_u64).unwrap_or(1024),
                    "max_height": args.get("max_height")
                })),
                Duration::from_secs(20),
            )?;

            let shot_path = shot
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Screenshot response missing path"))?;

            let payload = if let Some(base) = baseline {
                let diff = diff_images(Path::new(base), Path::new(shot_path), 8, None)?;
                json!({ "screenshot": shot, "diff": diff })
            } else {
                shot.clone()
            };

            if include_image {
                Ok(ToolOutput::json_with_png(payload, Path::new(shot_path)))
            } else {
                Ok(ToolOutput::json(payload))
            }
        }

        "bevy_snapshot" => {
            let snap = sessions.call_session_brp(
                sid,
                "ai.spatial_snapshot",
                Some(args),
                Duration::from_secs(10),
            )?;
            Ok(ToolOutput::json(snap))
        }

        "bevy_camera" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing `action`"))?;
            let timeout = Duration::from_secs(10);
            let res = match action {
                "set" => sessions.call_session_brp(sid, "ai.camera_set", Some(args), timeout)?,
                "orbit" => {
                    let mut p = args.clone();
                    if let Some(tn) = args.get("target_name").and_then(Value::as_str) {
                        let ent = resolve_entity_by_name(sessions, sid, tn, false)?;
                        p["target_entity"] = ent;
                    }
                    sessions.call_session_brp(sid, "ai.camera_orbit", Some(p), timeout)?
                }
                "frame_entity" => {
                    let mut p = args.clone();
                    if let Some(en) = args.get("entity_name").and_then(Value::as_str) {
                        let ent = resolve_entity_by_name(sessions, sid, en, false)?;
                        p["entity"] = ent;
                    }
                    sessions.call_session_brp(sid, "ai.camera_frame_entity", Some(p), timeout)?
                }
                "restore" => sessions.call_session_brp(sid, "ai.camera_restore", None, timeout)?,
                other => bail!("Unknown bevy_camera action `{other}`"),
            };
            Ok(ToolOutput::json(res))
        }

        "bevy_input" => {
            let actions_val = args
                .get("actions")
                .cloned()
                .ok_or_else(|| anyhow!("Missing `actions` array"))?;
            let steps: Vec<ScenarioStep> = serde_json::from_value(actions_val)
                .context("Invalid `actions` entries for bevy_input")?;
            let report = execute_scenario(sessions, sid, &steps, true);
            Ok(ToolOutput::json(serde_json::to_value(report)?))
        }

        "bevy_run_scenario" => {
            let steps_val = args
                .get("steps")
                .cloned()
                .ok_or_else(|| anyhow!("Missing `steps` array"))?;
            let stop_on_failure = args
                .get("stop_on_failure")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let steps: Vec<ScenarioStep> = serde_json::from_value(steps_val)?;
            let report = execute_scenario(sessions, sid, &steps, stop_on_failure);
            Ok(ToolOutput::json(serde_json::to_value(report)?))
        }

        "bevy_image_diff" => {
            let base = PathBuf::from(
                args.get("baseline_path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("Missing `baseline_path`"))?,
            );
            let act = PathBuf::from(
                args.get("actual_path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("Missing `actual_path`"))?,
            );
            let threshold = args
                .get("pixel_threshold")
                .and_then(Value::as_u64)
                .unwrap_or(8) as u8;
            let save_diff = args
                .get("save_diff_path")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let res = diff_images(&base, &act, threshold, save_diff.as_deref())?;
            Ok(ToolOutput::json(serde_json::to_value(res)?))
        }

        "bevy_logs" => {
            let stream = args.get("stream").and_then(Value::as_str).unwrap_or("both");
            let contains = args.get("contains").and_then(Value::as_str);
            let min_level = args.get("min_level").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;

            let process_lines = sessions.process_logs(sid, stream, limit, contains)?;
            let in_app = sessions
                .call_session_brp(
                    sid,
                    "ai.logs",
                    Some(json!({ "min_level": min_level, "limit": limit })),
                    Duration::from_secs(5),
                )
                .ok();
            Ok(ToolOutput::json(json!({
                "process_logs": process_lines,
                "in_app_logs": in_app
            })))
        }

        "bevy_asset" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing `action`"))?;
            match action {
                "status" => {
                    let res = sessions.call_session_brp(
                        sid,
                        "ai.asset_status",
                        Some(args),
                        Duration::from_secs(10),
                    )?;
                    Ok(ToolOutput::json(res))
                }
                "spawn_gltf" => {
                    let res = sessions.call_session_brp(
                        sid,
                        "ai.spawn_gltf",
                        Some(args),
                        Duration::from_secs(10),
                    )?;
                    Ok(ToolOutput::json(res))
                }
                "inspect" => run_inspect_asset(sessions, &args),
                other => bail!("Unknown bevy_asset action `{other}`"),
            }
        }

        "bevy_blender_export" => {
            let params: BlenderExportParams = serde_json::from_value(args)?;
            let res = run_blender_export(&params)?;
            Ok(ToolOutput::json(serde_json::to_value(res)?))
        }

        "bevy_brp" => {
            let method = args
                .get("method")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing `method`"))?;
            let params = args.get("params").cloned();
            let timeout = Duration::from_secs(
                args.get("timeout_secs").and_then(Value::as_u64).unwrap_or(15),
            );
            let res = sessions.call_session_brp(sid, method, params, timeout)?;
            Ok(ToolOutput::json(res))
        }

        unknown => bail!("Unknown MCP tool `{unknown}`"),
    }
}

/// Stages an external `.glb` into a temporary asset root, launches `ai_asset_viewer`,
/// waits for `WorldInstanceReady` + recursive dependencies, auto-frames the AABB from 4 angles,
/// stitches a single 2x2 contact sheet PNG, and cleans up the temporary viewer session.
fn run_inspect_asset(sessions: &SessionManager, args: &Value) -> Result<ToolOutput> {
    let source_glb = PathBuf::from(
        args.get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("`inspect` requires `path` to a .glb file"))?,
    );
    if !source_glb.exists() {
        bail!("GLB file does not exist: {}", source_glb.display());
    }
    let include_image = args
        .get("include_image")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let run_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let stage_root = std::env::temp_dir()
        .join("bevy_ai_asset_inspect")
        .join(format!("run-{run_id}"));
    let inspect_dir = stage_root.join("assets").join("inspection");
    std::fs::create_dir_all(&inspect_dir)?;

    let file_name = source_glb
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model.glb");
    let staged_glb = inspect_dir.join(file_name);
    std::fs::copy(&source_glb, &staged_glb)?;

    let rel_asset_path = format!("inspection/{file_name}");
    let viewer_sid = format!("asset-viewer-{run_id}");
    let bevy_root = default_bevy_root();

    let summary = sessions.launch(LaunchParams {
        project_dir: Some(bevy_root),
        manifest_path: None,
        bin: None,
        example: Some("ai_asset_viewer".into()),
        features: vec!["ai_harness".into()],
        release: false,
        visible: false,
        mute_audio: Some(true),
        fixed_dt: None,
        port: None,
        asset_root: Some(stage_root.clone()),
        extra_args: vec![],
        session_id: Some(viewer_sid.clone()),
        wait_secs: 180,
    })?;

    if summary.state != SessionState::Ready {
        let _ = sessions.stop(Some(&viewer_sid));
        bail!(
            "ai_asset_viewer failed to reach Ready state ({:?}): {:?}",
            summary.state,
            summary.error
        );
    }

    let inspect_result = (|| -> Result<(Value, PathBuf)> {
        let spawned = sessions.call_session_brp(
            Some(&viewer_sid),
            "ai.spawn_gltf",
            Some(json!({ "path": rel_asset_path, "name": "InspectedAsset" })),
            Duration::from_secs(10),
        )?;
        let root_entity = spawned
            .get("entity")
            .cloned()
            .ok_or_else(|| anyhow!("ai.spawn_gltf did not return entity"))?;

        // Wait until dependencies + WorldInstanceReady + meshes are ready.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut final_status;
        loop {
            let status = sessions.call_session_brp(
                Some(&viewer_sid),
                "ai.asset_status",
                Some(json!({ "entity": root_entity })),
                Duration::from_secs(5),
            )?;
            let state = status
                .pointer("/instance/state")
                .and_then(Value::as_str)
                .unwrap_or("");
            if state == "Failed" {
                bail!("Failed to load GLB asset: {status}");
            }
            let ready = status
                .pointer("/instance/instance_ready")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let deps = status
                .pointer("/instance/loaded_with_dependencies")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if ready && deps {
                final_status = status;
                break;
            }
            if Instant::now() >= deadline {
                bail!("Timed out waiting for GLB WorldInstanceReady: {status}");
            }
            std::thread::sleep(Duration::from_millis(80));
        }

        // Let transforms and AABBs settle, then wait briefly for Bevy's async PBR shader
        // pipelines to finish compiling before capturing angle #1.
        let _ = sessions.call_session_brp(
            Some(&viewer_sid),
            "ai.wait_frames",
            Some(json!({ "frames": 3 })),
            Duration::from_secs(10),
        )?;

        // Refresh instance stats now that bounds are computed.
        if let Ok(updated) = sessions.call_session_brp(
            Some(&viewer_sid),
            "ai.asset_status",
            Some(json!({ "entity": root_entity })),
            Duration::from_secs(5),
        ) {
            final_status = updated;
        }

        let _ = sessions.call_session_brp(
            Some(&viewer_sid),
            "ai.camera_frame_entity",
            Some(json!({
                "entity": root_entity,
                "yaw_deg": 0.0,
                "pitch_deg": 15.0,
                "padding": 1.35,
                "use_inspect_camera": true
            })),
            Duration::from_secs(10),
        )?;

        let warmup_path = stage_root.join("warmup.png");
        let warmup_deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < warmup_deadline {
            let _ = sessions.call_session_brp(
                Some(&viewer_sid),
                "ai.wait_frames",
                Some(json!({ "frames": 4 })),
                Duration::from_secs(10),
            );
            if let Ok(shot) = sessions.call_session_brp(
                Some(&viewer_sid),
                "ai.screenshot",
                Some(json!({ "path": warmup_path, "max_width": 240 })),
                Duration::from_secs(15),
            ) && shot
                .pointer("/stats/is_uniform")
                .and_then(Value::as_bool)
                == Some(false)
            {
                break;
            }
        }
        let _ = std::fs::remove_file(&warmup_path);

        let angles = [
            ("front", 0.0_f32, 15.0_f32),
            ("right", 90.0_f32, 15.0_f32),
            ("back", 180.0_f32, 15.0_f32),
            ("top_iso", 40.0_f32, 48.0_f32),
        ];

        let mut tiles = Vec::new();
        for (label, yaw, pitch) in angles {
            let _ = sessions.call_session_brp(
                Some(&viewer_sid),
                "ai.camera_frame_entity",
                Some(json!({
                    "entity": root_entity,
                    "yaw_deg": yaw,
                    "pitch_deg": pitch,
                    "padding": 1.35,
                    "use_inspect_camera": true
                })),
                Duration::from_secs(10),
            )?;
            let _ = sessions.call_session_brp(
                Some(&viewer_sid),
                "ai.wait_frames",
                Some(json!({ "frames": 2 })),
                Duration::from_secs(10),
            )?;
            let tile_path = stage_root.join(format!("angle_{label}.png"));
            let shot = sessions.call_session_brp(
                Some(&viewer_sid),
                "ai.screenshot",
                Some(json!({ "path": tile_path, "max_width": 480 })),
                Duration::from_secs(20),
            )?;
            let saved = shot
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing screenshot path for {label}"))?;
            tiles.push(PathBuf::from(saved));
        }

        let sheet_path = args
            .get("output_sheet")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| stage_root.join("contact_sheet_2x2.png"));
        let (w, h) = stitch_contact_sheet_2x2(&tiles, &sheet_path)?;

        let payload = json!({
            "source_glb": source_glb.to_string_lossy(),
            "contact_sheet_path": sheet_path.to_string_lossy(),
            "layout": ["top_left: front (0,15)", "top_right: right (90,15)", "bottom_left: back (180,15)", "bottom_right: top_iso (40,48)"],
            "sheet_dimensions": [w, h],
            "asset_metadata": final_status.get("instance")
        });
        Ok((payload, sheet_path))
    })();

    let _ = sessions.stop(Some(&viewer_sid));
    let (payload, sheet_path) = inspect_result?;
    if include_image {
        Ok(ToolOutput::json_with_png(payload, &sheet_path))
    } else {
        Ok(ToolOutput::json(payload))
    }
}
