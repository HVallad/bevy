//! Async-friendly Bevy session & process lifecycle manager with `cargo build --message-format=json`,
//! direct executable spawning, `launch_nonce` verification, DLL `PATH` setup, and stdin-pipe cleanup.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::brp::call_brp;

const MAX_LOG_LINES: usize = 2000;
static NEXT_SESSION_NUM: AtomicU64 = AtomicU64::new(1);

/// Lifecycle state of a Bevy session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Building,
    Starting,
    Ready,
    Stopped,
    Failed,
}

/// Parameters for `bevy_launch`.
#[derive(Debug, Clone, Deserialize)]
pub struct LaunchParams {
    /// Directory containing `Cargo.toml` (or pass `manifest_path`). Defaults to `E:\Coding\Bevy` if `example` is set.
    #[serde(default)]
    pub project_dir: Option<PathBuf>,
    /// Explicit path to `Cargo.toml`.
    #[serde(default)]
    pub manifest_path: Option<PathBuf>,
    /// Cargo `--bin` target name.
    #[serde(default)]
    pub bin: Option<String>,
    /// Cargo `--example` target name.
    #[serde(default)]
    pub example: Option<String>,
    /// Cargo features to enable (e.g. `["dev"]` or `["ai_harness"]`).
    #[serde(default)]
    pub features: Vec<String>,
    /// Build in release mode (default `false`).
    #[serde(default)]
    pub release: bool,
    /// Show a normal visible window (default `false`: silent hidden background window).
    #[serde(default)]
    pub visible: bool,
    /// Mute audio (defaults to `!visible`).
    #[serde(default)]
    pub mute_audio: Option<bool>,
    /// Optional fixed frame duration in seconds (`BEVY_AI_FIXED_DT`).
    #[serde(default)]
    pub fixed_dt: Option<f32>,
    /// Explicit BRP port (auto-selects a free localhost port immediately before launch if omitted).
    #[serde(default)]
    pub port: Option<u16>,
    /// Override `BEVY_ASSET_ROOT` (defaults to project directory).
    #[serde(default)]
    pub asset_root: Option<PathBuf>,
    /// Extra CLI arguments passed to the game binary.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Optional friendly session ID (auto-generated if omitted).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Seconds to wait in `bevy_launch` before returning current async state (`building`/`starting`/`ready`/`failed`). Default `30`.
    #[serde(default = "default_wait_secs")]
    pub wait_secs: u64,
}

fn default_wait_secs() -> u64 {
    30
}

/// Snapshot of a session's status returned to MCP callers.
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub state: SessionState,
    pub kind: String,
    pub host: String,
    pub port: Option<u16>,
    pub pid: Option<u32>,
    pub project_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hello: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_stderr: Vec<String>,
}

struct SessionRuntime {
    session_id: String,
    kind: String,
    state: SessionState,
    host: String,
    port: Option<u16>,
    pid: Option<u32>,
    project_dir: Option<PathBuf>,
    launch_params: Option<LaunchParams>,
    hello: Option<Value>,
    error: Option<String>,
    child: Option<Child>,
    /// Kept open for the lifetime of the session; closing triggers Bevy's zero-unsafe stdin-EOF exit.
    stdin_guard: Option<ChildStdin>,
    stdout_lines: Arc<Mutex<VecDeque<String>>>,
    stderr_lines: Arc<Mutex<VecDeque<String>>>,
}

impl SessionRuntime {
    fn summary(&self) -> SessionSummary {
        let recent_stderr = self
            .stderr_lines
            .lock()
            .map(|q| q.iter().rev().take(20).cloned().collect::<Vec<_>>())
            .map(|mut v| {
                v.reverse();
                v
            })
            .unwrap_or_default();

        SessionSummary {
            session_id: self.session_id.clone(),
            state: self.state.clone(),
            kind: self.kind.clone(),
            host: self.host.clone(),
            port: self.port,
            pid: self.pid,
            project_dir: self
                .project_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            hello: self.hello.clone(),
            error: self.error.clone(),
            recent_stderr,
        }
    }
}

/// Thread-safe registry of active Bevy game & viewer sessions.
#[derive(Clone, Default)]
pub struct SessionManager {
    sessions: Arc<Mutex<HashMap<String, Arc<Mutex<SessionRuntime>>>>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Launches a Bevy game asynchronously (building via `cargo build --message-format=json` and
    /// spawning the executable directly), waiting up to `params.wait_secs` for readiness.
    pub fn launch(&self, params: LaunchParams) -> Result<SessionSummary> {
        let project_dir = resolve_project_dir(&params)?;
        let manifest_path = params
            .manifest_path
            .clone()
            .unwrap_or_else(|| project_dir.join("Cargo.toml"));
        if !manifest_path.exists() {
            bail!("Cargo.toml not found at {}", manifest_path.display());
        }

        let seq = NEXT_SESSION_NUM.fetch_add(1, Ordering::Relaxed);
        let session_id = params
            .session_id
            .clone()
            .unwrap_or_else(|| format!("bevy-{seq}"));
        let nonce = format!(
            "{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let screenshot_dir = std::env::temp_dir()
            .join("bevy_ai_sessions")
            .join(&session_id)
            .join("screenshots");
        let _ = std::fs::create_dir_all(&screenshot_dir);

        let runtime = Arc::new(Mutex::new(SessionRuntime {
            session_id: session_id.clone(),
            kind: "managed".into(),
            state: SessionState::Building,
            host: "127.0.0.1".into(),
            port: params.port,
            pid: None,
            project_dir: Some(project_dir.clone()),
            launch_params: Some(params.clone()),
            hello: None,
            error: None,
            child: None,
            stdin_guard: None,
            stdout_lines: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES))),
            stderr_lines: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES))),
        }));

        {
            let mut map = self.sessions.lock().unwrap();
            if map.contains_key(&session_id) {
                bail!("Session `{session_id}` already exists; stop it first or pick another session_id");
            }
            map.insert(session_id.clone(), runtime.clone());
        }

        let bg_runtime = runtime.clone();
        let bg_params = params.clone();
        std::thread::Builder::new()
            .name(format!("launch-{session_id}"))
            .spawn(move || {
                run_build_and_start(
                    bg_runtime,
                    project_dir,
                    manifest_path,
                    bg_params,
                    nonce,
                    screenshot_dir,
                );
            })
            .context("Failed to spawn background launch thread")?;

        let deadline = Instant::now() + Duration::from_secs(params.wait_secs);
        loop {
            let summary = runtime.lock().unwrap().summary();
            if matches!(
                summary.state,
                SessionState::Ready | SessionState::Failed | SessionState::Stopped
            ) || Instant::now() >= deadline
            {
                return Ok(summary);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    /// Attaches to an already-running external Bevy BRP endpoint (never killed on shutdown).
    pub fn attach(
        &self,
        host: String,
        port: u16,
        session_id: Option<String>,
    ) -> Result<SessionSummary> {
        let hello = call_brp(&host, port, "ai.hello", None, Duration::from_secs(5))
            .or_else(|_| call_brp(&host, port, "app.info", None, Duration::from_secs(5)))
            .with_context(|| format!("No Bevy BRP server responded at {host}:{port}"))?;

        let seq = NEXT_SESSION_NUM.fetch_add(1, Ordering::Relaxed);
        let id = session_id.unwrap_or_else(|| format!("attached-{seq}"));
        let runtime = Arc::new(Mutex::new(SessionRuntime {
            session_id: id.clone(),
            kind: "attached".into(),
            state: SessionState::Ready,
            host,
            port: Some(port),
            pid: hello.get("pid").and_then(Value::as_u64).map(|p| p as u32),
            project_dir: None,
            launch_params: None,
            hello: Some(hello),
            error: None,
            child: None,
            stdin_guard: None,
            stdout_lines: Arc::new(Mutex::new(VecDeque::new())),
            stderr_lines: Arc::new(Mutex::new(VecDeque::new())),
        }));

        let summary = runtime.lock().unwrap().summary();
        self.sessions.lock().unwrap().insert(id, runtime);
        Ok(summary)
    }

    /// Lists all tracked sessions.
    pub fn list(&self) -> Vec<SessionSummary> {
        let map = self.sessions.lock().unwrap();
        let mut out: Vec<SessionSummary> = map
            .values()
            .map(|r| {
                let mut rt = r.lock().unwrap();
                refresh_child_state(&mut rt);
                rt.summary()
            })
            .collect();
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        out
    }

    /// Resolves a session unambiguously:
    /// 1. Explicit `session_id`
    /// 2. Unique session matching `project_dir`
    /// 3. The sole active session
    /// 4. Ambiguity error listing available IDs
    fn resolve(
        &self,
        session_id: Option<&str>,
        project_dir: Option<&Path>,
    ) -> Result<Arc<Mutex<SessionRuntime>>> {
        let map = self.sessions.lock().unwrap();
        if let Some(id) = session_id {
            return map
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow!("Unknown session_id `{id}`"));
        }

        if let Some(dir) = project_dir {
            let norm = normalize_path(dir);
            let matches: Vec<_> = map
                .values()
                .filter(|r| {
                    r.lock()
                        .ok()
                        .and_then(|rt| rt.project_dir.as_ref().map(|p| normalize_path(p) == norm))
                        .unwrap_or(false)
                })
                .cloned()
                .collect();
            if matches.len() == 1 {
                return Ok(matches[0].clone());
            }
        }

        let live: Vec<_> = map
            .values()
            .filter(|r| {
                r.lock()
                    .ok()
                    .is_some_and(|rt| {
                        !matches!(rt.state, SessionState::Stopped | SessionState::Failed)
                    })
            })
            .cloned()
            .collect();

        if live.len() == 1 {
            return Ok(live[0].clone());
        }
        if map.len() == 1 {
            return Ok(map.values().next().unwrap().clone());
        }
        if map.is_empty() {
            bail!("No active Bevy sessions. Call `bevy_launch` first.");
        }

        let ids: Vec<String> = map.keys().cloned().collect();
        bail!(
            "Multiple Bevy sessions are active ({}). Specify `session_id` explicitly.",
            ids.join(", ")
        )
    }

    /// Returns endpoint `(host, port)` for a ready session.
    pub fn endpoint(
        &self,
        session_id: Option<&str>,
        project_dir: Option<&Path>,
    ) -> Result<(String, String, u16)> {
        let rt_arc = self.resolve(session_id, project_dir)?;
        let mut rt = rt_arc.lock().unwrap();
        refresh_child_state(&mut rt);
        if rt.state != SessionState::Ready {
            bail!(
                "Session `{}` is not ready (state: {:?}{})",
                rt.session_id,
                rt.state,
                rt.error
                    .as_deref()
                    .map(|e| format!(", error: {e}"))
                    .unwrap_or_default()
            );
        }
        let port = rt
            .port
            .ok_or_else(|| anyhow!("Session `{}` has no bound port", rt.session_id))?;
        Ok((rt.session_id.clone(), rt.host.clone(), port))
    }

    /// Calls a BRP method on the resolved ready session with a timeout.
    pub fn call_session_brp(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let (_, host, port) = self.endpoint(session_id, None)?;
        call_brp(&host, port, method, params, timeout)
    }

    /// Returns current summary for one session.
    pub fn status(&self, session_id: Option<&str>) -> Result<SessionSummary> {
        let rt_arc = self.resolve(session_id, None)?;
        let mut rt = rt_arc.lock().unwrap();
        refresh_child_state(&mut rt);
        Ok(rt.summary())
    }

    /// Reads captured stdout/stderr lines from a session.
    pub fn process_logs(
        &self,
        session_id: Option<&str>,
        stream: &str,
        limit: usize,
        contains: Option<&str>,
    ) -> Result<Vec<String>> {
        let rt_arc = self.resolve(session_id, None)?;
        let (stdout_arc, stderr_arc) = {
            let rt = rt_arc.lock().unwrap();
            (rt.stdout_lines.clone(), rt.stderr_lines.clone())
        };
        let needle = contains.map(str::to_ascii_lowercase);
        let mut lines = Vec::new();
        if stream == "stdout" || stream == "both" {
            if let Ok(q) = stdout_arc.lock() {
                for l in q.iter() {
                    lines.push(format!("[stdout] {l}"));
                }
            }
        }
        if stream == "stderr" || stream == "both" {
            if let Ok(q) = stderr_arc.lock() {
                for l in q.iter() {
                    lines.push(format!("[stderr] {l}"));
                }
            }
        }
        if let Some(ref n) = needle {
            lines.retain(|l| l.to_ascii_lowercase().contains(n));
        }
        let start = lines.len().saturating_sub(limit);
        Ok(lines[start..].to_vec())
    }

    /// Stops a session gracefully (`ai.app_exit` + close stdin pipe + fallback kill) and removes it.
    pub fn stop(&self, session_id: Option<&str>) -> Result<SessionSummary> {
        let rt_arc = self.resolve(session_id, None)?;
        let id = rt_arc.lock().unwrap().session_id.clone();
        stop_runtime(&rt_arc);
        let summary = rt_arc.lock().unwrap().summary();
        self.sessions.lock().unwrap().remove(&id);
        Ok(summary)
    }

    /// Rebuilds and restarts a managed session with its original launch parameters.
    pub fn restart(&self, session_id: Option<&str>) -> Result<SessionSummary> {
        let rt_arc = self.resolve(session_id, None)?;
        let (id, params) = {
            let rt = rt_arc.lock().unwrap();
            let p = rt
                .launch_params
                .clone()
                .ok_or_else(|| anyhow!("Cannot restart attached session `{}`", rt.session_id))?;
            (rt.session_id.clone(), p)
        };
        self.stop(Some(&id))?;
        let mut next_params = params;
        next_params.session_id = Some(id);
        self.launch(next_params)
    }

    /// Stops all managed sessions cleanly (called on MCP server shutdown).
    pub fn stop_all_managed(&self) {
        let arcs: Vec<_> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        for arc in arcs {
            let is_managed = arc.lock().ok().is_some_and(|rt| rt.kind == "managed");
            if is_managed {
                stop_runtime(&arc);
            }
        }
        self.sessions.lock().unwrap().clear();
    }
}

fn stop_runtime(rt_arc: &Arc<Mutex<SessionRuntime>>) {
    let (kind, host, port) = {
        let rt = rt_arc.lock().unwrap();
        (rt.kind.clone(), rt.host.clone(), rt.port)
    };

    if kind == "managed" {
        if let Some(p) = port {
            let _ = call_brp(&host, p, "ai.app_exit", None, Duration::from_secs(2));
        }

        // Drop stdin pipe immediately so the child's stdin-EOF watchdog also triggers exit.
        {
            let mut rt = rt_arc.lock().unwrap();
            rt.stdin_guard = None;
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let exited = {
                let mut rt = rt_arc.lock().unwrap();
                match rt.child.as_mut() {
                    Some(child) => child.try_wait().ok().flatten().is_some(),
                    None => true,
                }
            };
            if exited || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let mut rt = rt_arc.lock().unwrap();
        if let Some(mut child) = rt.child.take() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        rt.state = SessionState::Stopped;
    } else {
        let mut rt = rt_arc.lock().unwrap();
        rt.state = SessionState::Stopped;
    }
}

fn refresh_child_state(rt: &mut SessionRuntime) {
    if let Some(child) = rt.child.as_mut()
        && let Ok(Some(status)) = child.try_wait()
    {
        if rt.state == SessionState::Ready || rt.state == SessionState::Starting {
            rt.state = if status.success() {
                SessionState::Stopped
            } else {
                rt.error = Some(format!("Process exited unexpectedly with status {status}"));
                SessionState::Failed
            };
        }
    }
}

fn resolve_project_dir(params: &LaunchParams) -> Result<PathBuf> {
    if let Some(ref dir) = params.project_dir {
        return Ok(dir.clone());
    }
    if let Some(ref manifest) = params.manifest_path {
        return manifest
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| anyhow!("Invalid manifest_path: {}", manifest.display()));
    }
    if params.example.is_some() {
        return Ok(crate::scaffold::default_bevy_root());
    }
    Ok(std::env::current_dir()?)
}

fn normalize_path(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn run_build_and_start(
    rt_arc: Arc<Mutex<SessionRuntime>>,
    project_dir: PathBuf,
    manifest_path: PathBuf,
    params: LaunchParams,
    nonce: String,
    screenshot_dir: PathBuf,
) {
    let stdout_buf = rt_arc.lock().unwrap().stdout_lines.clone();
    let stderr_buf = rt_arc.lock().unwrap().stderr_lines.clone();

    let build_res = build_target_executable(&project_dir, &manifest_path, &params, &stderr_buf);
    let (exe_path, extra_lib_dirs) = match build_res {
        Ok(res) => res,
        Err(err) => {
            let mut rt = rt_arc.lock().unwrap();
            rt.state = SessionState::Failed;
            rt.error = Some(err.to_string());
            return;
        }
    };

    // Reserve a free port immediately before launching (not before compilation!).
    let port = match params.port {
        Some(p) => p,
        None => match pick_free_port() {
            Ok(p) => p,
            Err(err) => {
                let mut rt = rt_arc.lock().unwrap();
                rt.state = SessionState::Failed;
                rt.error = Some(format!("Failed to pick free port: {err}"));
                return;
            }
        },
    };

    let session_id = {
        let mut rt = rt_arc.lock().unwrap();
        rt.state = SessionState::Starting;
        rt.port = Some(port);
        rt.session_id.clone()
    };

    let asset_root = params
        .asset_root
        .clone()
        .unwrap_or_else(|| project_dir.clone());
    let mute_audio = params.mute_audio.unwrap_or(!params.visible);

    let mut cmd = Command::new(&exe_path);
    cmd.current_dir(&project_dir)
        .args(&params.extra_args)
        .env("BEVY_AI_MANAGED", "1")
        .env("BEVY_AI_PORT", port.to_string())
        .env("BEVY_AI_SESSION_ID", &session_id)
        .env("BEVY_AI_NONCE", &nonce)
        .env("BEVY_AI_VISIBLE", if params.visible { "1" } else { "0" })
        .env("BEVY_AI_MUTE_AUDIO", if mute_audio { "1" } else { "0" })
        .env("BEVY_AI_EXIT_ON_STDIN_EOF", "1")
        .env("BEVY_AI_SCREENSHOT_DIR", &screenshot_dir)
        .env("BEVY_ASSET_ROOT", &asset_root)
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(dt) = params.fixed_dt {
        cmd.env("BEVY_AI_FIXED_DT", dt.to_string());
    }

    if let Some(augmented_path) = build_dll_search_path(&exe_path, &extra_lib_dirs) {
        cmd.env("PATH", augmented_path);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let mut rt = rt_arc.lock().unwrap();
            rt.state = SessionState::Failed;
            rt.error = Some(format!(
                "Failed to spawn executable {}: {err}",
                exe_path.display()
            ));
            return;
        }
    };

    let pid = child.id();
    let stdin_guard = child.stdin.take();
    if let Some(out) = child.stdout.take() {
        spawn_pipe_reader(out, stdout_buf);
    }
    if let Some(err_pipe) = child.stderr.take() {
        spawn_pipe_reader(err_pipe, stderr_buf.clone());
    }

    {
        let mut rt = rt_arc.lock().unwrap();
        rt.pid = Some(pid);
        rt.child = Some(child);
        rt.stdin_guard = stdin_guard;
    }

    // Poll `ai.hello` and verify `launch_nonce` matches our launched process!
    let startup_deadline = Instant::now() + Duration::from_secs(45);
    loop {
        // Check if child exited early (crash/panic).
        {
            let mut rt = rt_arc.lock().unwrap();
            if let Some(child) = rt.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                rt.state = SessionState::Failed;
                rt.error = Some(format!(
                    "Game exited during startup with status {status}. Check stderr logs."
                ));
                return;
            }
        }

        if let Ok(hello) = call_brp("127.0.0.1", port, "ai.hello", None, Duration::from_secs(2)) {
            let got_nonce = hello.get("launch_nonce").and_then(Value::as_str);
            if got_nonce == Some(nonce.as_str()) {
                let mut rt = rt_arc.lock().unwrap();
                rt.hello = Some(hello);
                rt.state = SessionState::Ready;
                return;
            }
            let mut rt = rt_arc.lock().unwrap();
            rt.state = SessionState::Failed;
            rt.error = Some(format!(
                "Port {port} responded with mismatched launch_nonce (stale process on port)"
            ));
            return;
        }

        if Instant::now() >= startup_deadline {
            let mut rt = rt_arc.lock().unwrap();
            rt.state = SessionState::Failed;
            rt.error = Some(format!(
                "Timed out waiting for ai.hello on 127.0.0.1:{port}. Ensure the game enables the `ai_harness` feature or adds `AiHarnessPlugin`."
            ));
            return;
        }

        std::thread::sleep(Duration::from_millis(120));
    }
}

fn build_target_executable(
    project_dir: &Path,
    manifest_path: &Path,
    params: &LaunchParams,
    stderr_buf: &Arc<Mutex<VecDeque<String>>>,
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(project_dir)
        .arg("build")
        .arg("--manifest-path")
        .arg(manifest_path)
        .arg("--message-format=json-render-diagnostics")
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if params.release {
        cmd.arg("--release");
    }
    if let Some(ref bin) = params.bin {
        cmd.arg("--bin").arg(bin);
    }
    if let Some(ref example) = params.example {
        cmd.arg("--example").arg(example);
    }
    if !params.features.is_empty() {
        cmd.arg("--features").arg(params.features.join(","));
    }

    let mut child = cmd.spawn().context("Failed to spawn `cargo build`")?;
    let stdout = child.stdout.take().unwrap();
    if let Some(err_pipe) = child.stderr.take() {
        spawn_pipe_reader(err_pipe, stderr_buf.clone());
    }

    let mut exe_path: Option<PathBuf> = None;
    let mut extra_lib_dirs: Vec<PathBuf> = Vec::new();
    let mut compiler_errors: Vec<String> = Vec::new();

    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match val.get("reason").and_then(Value::as_str) {
            Some("compiler-artifact") => {
                if let Some(filenames) = val.get("filenames").and_then(Value::as_array) {
                    for filename in filenames.iter().filter_map(Value::as_str) {
                        let p = Path::new(filename);
                        let is_shared_lib = p
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|ext| {
                                ext.eq_ignore_ascii_case("dll")
                                    || ext.eq_ignore_ascii_case("so")
                                    || ext.eq_ignore_ascii_case("dylib")
                            });
                        if is_shared_lib
                            && let Some(parent) = p.parent()
                            && !extra_lib_dirs.iter().any(|d| d == parent)
                        {
                            extra_lib_dirs.push(parent.to_path_buf());
                        }
                    }
                }
                if let Some(exec) = val.get("executable").and_then(Value::as_str) {
                    let is_match = match (&params.example, &params.bin) {
                        (Some(ex), _) => {
                            val.pointer("/target/name").and_then(Value::as_str) == Some(ex.as_str())
                        }
                        (_, Some(b)) => {
                            val.pointer("/target/name").and_then(Value::as_str) == Some(b.as_str())
                        }
                        _ => true,
                    };
                    if is_match {
                        exe_path = Some(PathBuf::from(exec));
                    }
                }
            }
            Some("compiler-message") => {
                let level = val
                    .pointer("/message/level")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if level == "error"
                    && let Some(rendered) = val.pointer("/message/rendered").and_then(Value::as_str)
                {
                    compiler_errors.push(rendered.trim().to_string());
                }
            }
            _ => {}
        }
    }

    let status = child.wait()?;
    if !status.success() {
        if !compiler_errors.is_empty() {
            bail!(
                "cargo build failed with {} error(s):\n{}",
                compiler_errors.len(),
                compiler_errors
                    .into_iter()
                    .take(8)
                    .collect::<Vec<_>>()
                    .join("\n---\n")
            );
        }
        bail!("cargo build failed with status {status}");
    }

    let exe_path = exe_path.ok_or_else(|| {
        anyhow!("cargo build succeeded but produced no executable artifact (specify `bin` or `example`)")
    })?;
    Ok((exe_path, extra_lib_dirs))
}

fn build_dll_search_path(
    exe_path: &Path,
    extra_lib_dirs: &[PathBuf],
) -> Option<std::ffi::OsString> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in extra_lib_dirs {
        if dir.is_dir() && !dirs.iter().any(|d| d == dir) {
            dirs.push(dir.clone());
        }
    }
    if let Some(exe_dir) = exe_path.parent() {
        dirs.push(exe_dir.to_path_buf());
        let deps = exe_dir.join("deps");
        if deps.is_dir() {
            dirs.push(deps);
        }
        // Examples live in `<profile>/examples/foo.exe`, while `bevy_dylib.dll` lives in `<profile>/deps`!
        if let Some(profile_dir) = exe_dir.parent() {
            dirs.push(profile_dir.to_path_buf());
            let profile_deps = profile_dir.join("deps");
            if profile_deps.is_dir() {
                dirs.push(profile_deps);
            }
        }
    }

    if let Ok(output) = Command::new("rustc").args(["--print", "sysroot"]).output()
        && output.status.success()
    {
        let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let bin_dir = sysroot.join("bin");
        if bin_dir.is_dir() {
            dirs.push(bin_dir);
        }
    }

    if let Some(existing) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(dirs).ok()
}

fn pick_free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    buf: Arc<Mutex<VecDeque<String>>>,
) {
    let _ = std::thread::Builder::new()
        .name("bevy-pipe-reader".into())
        .spawn(move || {
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                if let Ok(mut q) = buf.lock() {
                    if q.len() >= MAX_LOG_LINES {
                        q.pop_front();
                    }
                    q.push_back(line);
                }
            }
        });
}

/// Structured compiler diagnostic returned by `bevy_build_check`.
#[derive(Debug, Clone, Serialize)]
pub struct BuildDiagnostic {
    pub level: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

/// Result of `bevy_build_check`.
#[derive(Debug, Clone, Serialize)]
pub struct BuildCheckResult {
    pub success: bool,
    pub command: String,
    pub error_count: usize,
    pub warning_count: usize,
    pub diagnostics: Vec<BuildDiagnostic>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub test_output: String,
}

/// Runs `cargo check` or `cargo test` with `--message-format=json` and returns structured diagnostics.
pub fn run_build_check(
    project_dir: &Path,
    mode: &str,
    package: Option<&str>,
    example: Option<&str>,
    features: &[String],
    limit: usize,
) -> Result<BuildCheckResult> {
    let subcmd = match mode {
        "test" => "test",
        "clippy" => "clippy",
        _ => "check",
    };

    let mut cmd = Command::new("cargo");
    cmd.current_dir(project_dir)
        .arg(subcmd)
        .arg("--message-format=json")
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(pkg) = package {
        cmd.arg("-p").arg(pkg);
    }
    if let Some(ex) = example {
        cmd.arg("--example").arg(ex);
    }
    if !features.is_empty() {
        cmd.arg("--features").arg(features.join(","));
    }

    let output = cmd
        .output()
        .with_context(|| format!("Failed to execute `cargo {subcmd}`"))?;

    let stdout_str = String::from_utf8_lossy(&output.stdout);
    let parsed = parse_cargo_json_diagnostics(&stdout_str, limit);
    let stderr_str = String::from_utf8_lossy(&output.stderr);

    let test_output = if subcmd == "test" {
        let non_json: Vec<&str> = stdout_str
            .lines()
            .filter(|l| !l.trim_start().starts_with('{'))
            .collect();
        if non_json.is_empty() {
            stderr_str.lines().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
        } else {
            non_json.join("\n")
        }
    } else {
        String::new()
    };

    Ok(BuildCheckResult {
        success: output.status.success(),
        command: format!("cargo {subcmd}"),
        error_count: parsed.0,
        warning_count: parsed.1,
        diagnostics: parsed.2,
        test_output,
    })
}

/// Parses `cargo --message-format=json` stdout into `(errors, warnings, diagnostics)`.
pub fn parse_cargo_json_diagnostics(
    stdout: &str,
    limit: usize,
) -> (usize, usize, Vec<BuildDiagnostic>) {
    let mut errors = 0usize;
    let mut warnings = 0usize;
    let mut diagnostics = Vec::new();

    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = val.get("message") else {
            continue;
        };
        let level = msg
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or("note")
            .to_string();
        if level == "error" {
            errors += 1;
        } else if level == "warning" {
            warnings += 1;
        } else {
            continue;
        }

        let primary_span = msg
            .get("spans")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| arr.first())
            });

        if diagnostics.len() < limit {
            diagnostics.push(BuildDiagnostic {
                level,
                code: msg
                    .pointer("/code/code")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                message: msg
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                file: primary_span
                    .and_then(|s| s.get("file_name"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                line: primary_span
                    .and_then(|s| s.get("line_start"))
                    .and_then(Value::as_u64),
                rendered: msg
                    .get("rendered")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string()),
            });
        }
    }

    (errors, warnings, diagnostics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_json_errors_and_warnings() {
        let sample = r#"
{"reason":"compiler-message","message":{"level":"error","code":{"code":"E0425"},"message":"cannot find value `foo`","spans":[{"file_name":"src/main.rs","line_start":12,"is_primary":true}],"rendered":"error[E0425]: cannot find value `foo`"}}
{"reason":"compiler-message","message":{"level":"warning","message":"unused variable `x`","spans":[{"file_name":"src/lib.rs","line_start":4,"is_primary":true}],"rendered":"warning: unused variable `x`"}}
"#;
        let (errs, warns, diags) = parse_cargo_json_diagnostics(sample, 10);
        assert_eq!(errs, 1);
        assert_eq!(warns, 1);
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].code.as_deref(), Some("E0425"));
        assert_eq!(diags[0].file.as_deref(), Some("src/main.rs"));
        assert_eq!(diags[0].line, Some(12));
    }
}
