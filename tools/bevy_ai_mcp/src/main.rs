//! Entrypoint for `bevy-ai-mcp`: MCP stdio server (`serve`) and self-contained CLI (`tools`, `call`, `scenario`).

mod blender;
mod brp;
mod mcp;
mod scaffold;
mod scenario;
mod session;
mod tools;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::path::PathBuf;

use crate::scenario::{ScenarioStep, execute_scenario};
use crate::session::{LaunchParams, SessionManager, SessionState};
use crate::tools::{ToolContent, dispatch_tool, tool_definitions};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") => mcp::run_stdio_server(),
        Some("tools") => {
            println!("{}", serde_json::to_string_pretty(&tool_definitions())?);
            Ok(())
        }
        Some("call") => {
            let tool = args
                .get(1)
                .ok_or_else(|| anyhow!("Usage: bevy-ai-mcp call <tool_name> '<json_args>'"))?;
            let raw_args = args.get(2).map(String::as_str).unwrap_or("{}");
            let parsed: Value = serde_json::from_str(raw_args)
                .with_context(|| format!("Invalid JSON args: {raw_args}"))?;
            let sessions = SessionManager::new();
            let output = dispatch_tool(&sessions, tool, parsed);
            for item in output.content {
                match item {
                    ToolContent::Text(t) => println!("{t}"),
                    ToolContent::ImagePng { base64_data } => {
                        println!("[image/png base64: {} bytes]", base64_data.len());
                    }
                }
            }
            sessions.stop_all_managed();
            if output.is_error {
                std::process::exit(1);
            }
            Ok(())
        }
        Some("scenario") => run_cli_scenario(&args[1..]),
        Some(other) => bail!(
            "Unknown subcommand `{other}`. Expected: serve | tools | call <tool> '<json>' | scenario --project <dir> --file <scenario.json> [--example <name>] [--features <a,b>] [--visible]"
        ),
    }
}

/// Self-contained CLI scenario runner: builds, launches, executes scenario JSON, prints report,
/// and stops the managed game cleanly within one process lifetime.
fn run_cli_scenario(args: &[String]) -> Result<()> {
    let mut project_dir: Option<PathBuf> = None;
    let mut scenario_file: Option<PathBuf> = None;
    let mut example: Option<String> = None;
    let mut bin: Option<String> = None;
    let mut features: Vec<String> = Vec::new();
    let mut visible = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--project" => {
                i += 1;
                project_dir = args.get(i).map(PathBuf::from);
            }
            "--file" => {
                i += 1;
                scenario_file = args.get(i).map(PathBuf::from);
            }
            "--example" => {
                i += 1;
                example = args.get(i).cloned();
            }
            "--bin" => {
                i += 1;
                bin = args.get(i).cloned();
            }
            "--features" => {
                i += 1;
                if let Some(f) = args.get(i) {
                    features = f
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect();
                }
            }
            "--visible" => visible = true,
            flag => bail!("Unknown scenario flag `{flag}`"),
        }
        i += 1;
    }

    let file = scenario_file.ok_or_else(|| anyhow!("Missing `--file <scenario.json>`"))?;
    let raw = std::fs::read_to_string(&file)
        .with_context(|| format!("Failed to read scenario file {}", file.display()))?;
    let steps: Vec<ScenarioStep> = serde_json::from_str(&raw)?;

    let sessions = SessionManager::new();
    let mut summary = sessions.launch(LaunchParams {
        project_dir,
        manifest_path: None,
        bin,
        example,
        features,
        release: false,
        visible,
        mute_audio: Some(!visible),
        fixed_dt: None,
        port: None,
        asset_root: None,
        extra_args: vec![],
        session_id: Some("cli-scenario".into()),
        wait_secs: 600,
    })?;

    while matches!(summary.state, SessionState::Building | SessionState::Starting) {
        std::thread::sleep(std::time::Duration::from_millis(500));
        summary = sessions.status(Some("cli-scenario"))?;
    }

    if summary.state != SessionState::Ready {
        let _ = sessions.stop(Some("cli-scenario"));
        bail!(
            "Failed to launch game for scenario ({:?}): {:?}",
            summary.state,
            summary.error
        );
    }

    let report = execute_scenario(&sessions, Some("cli-scenario"), &steps, true);
    let _ = sessions.stop(Some("cli-scenario"));
    println!("{}", serde_json::to_string_pretty(&report)?);
    if !report.passed {
        std::process::exit(1);
    }
    Ok(())
}
