//! AI-first development, inspection, visual verification, and deterministic testing harness
//! for Bevy `0.20.0-dev`.
//!
//! Built directly on top of [`bevy_remote`], [`AiHarnessPlugin`] adds custom `ai.*` BRP methods
//! (`ai.hello`, `ai.screenshot`, `ai.spatial_snapshot`, `ai.camera_*`, `ai.wait_frames`,
//! `ai.asset_status`, `ai.spawn_gltf`, `ai.logs`, `ai.app_exit`), hidden-window background mode
//! for silent AI runs, audio muting, and zero-`unsafe` parent stdin-pipe lifetime tracking.

extern crate alloc;

#[cfg(feature = "remote")]
use alloc::string::{String, ToString};
#[cfg(feature = "remote")]
use alloc::sync::Arc;
#[cfg(feature = "remote")]
use bevy_app::{App, AppExit, First, Plugin};
#[cfg(feature = "remote")]
use bevy_ecs::message::MessageWriter;
#[cfg(feature = "remote")]
use bevy_ecs::resource::Resource;
#[cfg(feature = "remote")]
use bevy_ecs::schedule::IntoScheduleConfigs;
#[cfg(feature = "remote")]
use bevy_ecs::system::{In, Res};
#[cfg(feature = "remote")]
use bevy_ecs::world::World;
#[cfg(feature = "remote")]
use bevy_remote::{
    BrpError, BrpResult, RemoteLast, RemoteMethodHandler, RemoteMethods, RemotePlugin,
    RemoteSystems,
};
#[cfg(feature = "remote")]
use bevy_time::TimeUpdateStrategy;
#[cfg(feature = "remote")]
use bevy_window::{PrimaryWindow, Window};
#[cfg(feature = "remote")]
use core::net::{IpAddr, Ipv4Addr};
#[cfg(feature = "remote")]
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "remote")]
use core::time::Duration;
#[cfg(feature = "remote")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "remote")]
use serde_json::Value;
#[cfg(feature = "remote")]
use std::path::PathBuf;

#[cfg(all(feature = "remote", not(target_family = "wasm")))]
use bevy_remote::http::RemoteHttpPlugin;

#[cfg(feature = "render")]
pub mod camera;
#[cfg(feature = "remote")]
pub mod control;
#[cfg(feature = "remote")]
pub mod logs;
#[cfg(feature = "render")]
pub mod screenshot;
#[cfg(feature = "render")]
pub mod spatial;
pub mod test_app;

/// BRP method name for the harness identity & capability handshake (`ai.hello`).
pub const BRP_AI_HELLO_METHOD: &str = "ai.hello";

/// Harness protocol version reported by `ai.hello`.
pub const AI_HARNESS_PROTOCOL_VERSION: u32 = 1;

/// Default BRP HTTP port used when `BEVY_AI_PORT` is not set.
pub const DEFAULT_AI_PORT: u16 = 15702;

/// Curated Bevy `0.20.0-dev` + AI Harness quick reference embedded at compile time.
pub const AI_GUIDE_MARKDOWN: &str = include_str!("../AI_GUIDE.md");

#[cfg(feature = "remote")]
mod runtime {
    use super::*;

/// Runtime configuration for [`AiHarnessPlugin`].
#[derive(Debug, Clone, Resource)]
pub struct AiHarnessConfig {
    /// Whether this process was launched by `bevy-ai-mcp` (`BEVY_AI_MANAGED=1`).
    pub managed: bool,
    /// Explicitly enable the BRP HTTP server even outside managed mode (`BEVY_AI_ENABLE_HTTP=1`).
    pub enable_http: bool,
    /// Bind address for the BRP HTTP server (`BEVY_AI_ADDR`, default `127.0.0.1`).
    pub address: IpAddr,
    /// Bind port for the BRP HTTP server (`BEVY_AI_PORT`, default `15702`).
    pub port: u16,
    /// Optional session identifier passed by `bevy-ai-mcp` (`BEVY_AI_SESSION_ID`).
    pub session_id: Option<String>,
    /// Per-launch verification nonce passed by `bevy-ai-mcp` (`BEVY_AI_NONCE`).
    pub launch_nonce: Option<String>,
    /// Whether the OS window should be visible in managed mode (`BEVY_AI_VISIBLE=1`).
    /// Defaults to `false` in managed mode (hidden, unfocused, skipped from taskbar).
    pub visible: bool,
    /// Mute global audio in managed silent mode (`BEVY_AI_MUTE_AUDIO`, default `true` when hidden).
    pub mute_audio: bool,
    /// Exit cleanly when parent stdin pipe closes (`BEVY_AI_EXIT_ON_STDIN_EOF`, default `true` in managed mode).
    pub exit_on_stdin_eof: bool,
    /// Directory where auto-named screenshots are written (`BEVY_AI_SCREENSHOT_DIR`).
    pub screenshot_dir: PathBuf,
    /// Optional fixed frame duration in seconds (`BEVY_AI_FIXED_DT`).
    pub fixed_dt: Option<f32>,
}

impl Default for AiHarnessConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AiHarnessConfig {
    /// Constructs configuration from `BEVY_AI_*` environment variables.
    pub fn from_env() -> Self {
        let managed = env_bool("BEVY_AI_MANAGED").unwrap_or(false);
        let enable_http = env_bool("BEVY_AI_ENABLE_HTTP").unwrap_or(false);
        let address = std::env::var("BEVY_AI_ADDR")
            .ok()
            .and_then(|s| s.parse::<IpAddr>().ok())
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let port = std::env::var("BEVY_AI_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(DEFAULT_AI_PORT);
        let session_id = std::env::var("BEVY_AI_SESSION_ID")
            .ok()
            .filter(|s| !s.is_empty());
        let launch_nonce = std::env::var("BEVY_AI_NONCE")
            .ok()
            .filter(|s| !s.is_empty());
        let visible = env_bool("BEVY_AI_VISIBLE").unwrap_or(!managed);
        let mute_audio = env_bool("BEVY_AI_MUTE_AUDIO").unwrap_or(managed && !visible);
        let exit_on_stdin_eof = env_bool("BEVY_AI_EXIT_ON_STDIN_EOF").unwrap_or(managed);
        let screenshot_dir = std::env::var("BEVY_AI_SCREENSHOT_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("bevy_ai_screenshots"));
        let fixed_dt = std::env::var("BEVY_AI_FIXED_DT")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|dt| dt.is_finite() && *dt > 0.0);

        Self {
            managed,
            enable_http,
            address,
            port,
            session_id,
            launch_nonce,
            visible,
            mute_audio,
            exit_on_stdin_eof,
            screenshot_dir,
            fixed_dt,
        }
    }

    /// Returns `true` if the BRP HTTP transport should be started.
    pub fn should_start_http(&self) -> bool {
        self.managed || self.enable_http
    }
}

fn env_bool(key: &str) -> Option<bool> {
    let val = std::env::var(key).ok()?;
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Capabilities reported by `ai.hello`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiCapabilities {
    /// Screenshot capture (`ai.screenshot`) is available.
    pub screenshot: bool,
    /// Spatial snapshot (`ai.spatial_snapshot`) and camera tools are available.
    pub spatial: bool,
    /// UI layout rects and `input.click` are available.
    pub ui_click: bool,
    /// Asset tracking and `ai.spawn_gltf` are available.
    pub gltf: bool,
    /// Debug system stepping (`stepping.*`) is enabled.
    pub stepping: bool,
    /// In-process tracing log capture (`ai_log_layer`) was installed.
    pub log_capture: bool,
}

/// Response payload for `ai.hello`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiHelloResponse {
    /// Harness wire protocol version.
    pub protocol_version: u32,
    /// Bevy crate version.
    pub bevy_version: String,
    /// Optional managed session ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Per-launch verification nonce.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_nonce: Option<String>,
    /// OS process ID of the running Bevy app.
    pub pid: u32,
    /// Window presentation mode (`"visible"`, `"hidden"`, or `"windowless"`).
    pub mode: String,
    /// Feature/runtime capability flags.
    pub capabilities: AiCapabilities,
}

#[derive(Resource)]
struct StdinClosedFlag(Arc<AtomicBool>);

fn check_stdin_eof(flag: Res<StdinClosedFlag>, mut exit: MessageWriter<AppExit>) {
    if flag.0.load(Ordering::Relaxed) {
        exit.write(AppExit::Success);
    }
}

/// Handles `ai.hello` BRP requests.
pub fn process_ai_hello_request(In(_params): In<Option<Value>>, world: &World) -> BrpResult {
    let cfg = world
        .get_resource::<AiHarnessConfig>()
        .cloned()
        .unwrap_or_default();

    let has_window = {
        let mut found = false;
        for archetype in world.archetypes().iter() {
            for entity_ref in archetype.entities() {
                if world
                    .get_entity(entity_ref.id())
                    .ok()
                    .is_some_and(|e| e.contains::<Window>())
                {
                    found = true;
                    break;
                }
            }
            if found {
                break;
            }
        }
        found
    };

    let mode = if !has_window {
        "windowless"
    } else if cfg.visible {
        "visible"
    } else {
        "hidden"
    };

    let response = AiHelloResponse {
        protocol_version: AI_HARNESS_PROTOCOL_VERSION,
        bevy_version: env!("CARGO_PKG_VERSION").to_string(),
        session_id: cfg.session_id,
        launch_nonce: cfg.launch_nonce,
        pid: std::process::id(),
        mode: mode.to_string(),
        capabilities: AiCapabilities {
            screenshot: cfg!(feature = "render"),
            spatial: cfg!(feature = "render"),
            ui_click: cfg!(feature = "ui") && has_window,
            gltf: cfg!(feature = "asset"),
            stepping: cfg!(feature = "stepping"),
            log_capture: logs::is_log_capture_installed(),
        },
    };

    serde_json::to_value(response).map_err(BrpError::internal)
}

/// Drop-in Bevy plugin providing AI-first inspection, screenshot, spatial, camera, asset,
/// and process-lifetime support over the Bevy Remote Protocol.
#[derive(Debug, Clone)]
pub struct AiHarnessPlugin {
    /// Configuration for this harness instance.
    pub config: AiHarnessConfig,
}

impl Default for AiHarnessPlugin {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AiHarnessPlugin {
    /// Creates an [`AiHarnessPlugin`] configured from `BEVY_AI_*` environment variables.
    pub fn from_env() -> Self {
        Self {
            config: AiHarnessConfig::from_env(),
        }
    }

    /// Creates an [`AiHarnessPlugin`] with an explicit [`AiHarnessConfig`].
    pub fn new(config: AiHarnessConfig) -> Self {
        Self { config }
    }

    /// Overrides the BRP HTTP port and enables the HTTP server.
    #[must_use]
    pub fn with_port(mut self, port: u16) -> Self {
        self.config.port = port;
        self.config.enable_http = true;
        self
    }

    /// Overrides the screenshot output directory.
    #[must_use]
    pub fn with_screenshot_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config.screenshot_dir = dir.into();
        self
    }
}

impl Plugin for AiHarnessPlugin {
    fn build(&self, app: &mut App) {
        let cfg = self.config.clone();
        app.insert_resource(cfg.clone());

        // Configure primary window before winit creates the native OS window.
        if cfg.managed && !cfg.visible {
            let mut q = app
                .world_mut()
                .query_filtered::<&mut Window, bevy_ecs::query::With<PrimaryWindow>>();
            for mut window in q.iter_mut(app.world_mut()) {
                window.visible = false;
                window.focused = false;
                window.skip_taskbar = true;
            }
        }

        // Mute audio during silent managed runs so AI testing never blasts sound.
        #[cfg(feature = "audio")]
        if cfg.managed && cfg.mute_audio {
            app.insert_resource(bevy_audio::GlobalVolume::new(bevy_audio::Volume::SILENT));
        }

        // Optional deterministic manual frame delta.
        if let Some(dt) = cfg.fixed_dt {
            app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f32(
                dt,
            )));
        }

        // Zero-unsafe parent-EOF watchdog: terminates cleanly if `bevy-ai-mcp` exits or is killed.
        #[cfg(not(target_family = "wasm"))]
        if cfg.exit_on_stdin_eof {
            let closed = Arc::new(AtomicBool::new(false));
            let thread_flag = closed.clone();
            let _ = std::thread::Builder::new()
                .name("bevy-ai-stdin-watchdog".into())
                .spawn(move || {
                    use std::io::Read;
                    let mut stdin = std::io::stdin().lock();
                    let mut buf = [0u8; 64];
                    loop {
                        match stdin.read(&mut buf) {
                            Ok(0) | Err(_) => {
                                thread_flag.store(true, Ordering::Relaxed);
                                // Give Bevy a brief grace window to exit cleanly via AppExit.
                                std::thread::sleep(Duration::from_secs(2));
                                std::process::exit(0);
                            }
                            Ok(_) => {}
                        }
                    }
                });
            app.insert_resource(StdinClosedFlag(closed));
            app.add_systems(First, check_stdin_eof);
        }

        // Ensure `RemotePlugin` is present.
        if !app.is_plugin_added::<RemotePlugin>() {
            app.add_plugins(RemotePlugin::default());
        }

        // Register all `ai.*` BRP methods directly into `RemoteMethods` so this works whether
        // `AiHarnessPlugin` added `RemotePlugin` or the game added `RemotePlugin` earlier.
        register_ai_methods(app.world_mut());

        // Start HTTP transport only when managed or explicitly enabled, and disable the render
        // sub-app HTTP listener by default so multiple sessions never collide on port 15703.
        #[cfg(all(feature = "remote", not(target_family = "wasm")))]
        if cfg.should_start_http() && !app.is_plugin_added::<RemoteHttpPlugin>() {
            app.add_plugins(
                RemoteHttpPlugin::default()
                    .with_address(cfg.address)
                    .with_port(cfg.port)
                    .with_render_server_enabled(false),
            );
        }

        // Register `Stepping` resource for `Update` and `FixedUpdate` (disabled until enabled via BRP).
        #[cfg(feature = "stepping")]
        if !app.world().contains_resource::<bevy_ecs::schedule::Stepping>() {
            let mut stepping = bevy_ecs::schedule::Stepping::new();
            stepping
                .add_schedule(bevy_app::Update)
                .add_schedule(bevy_app::FixedUpdate);
            app.insert_resource(stepping);
        }

        // Register runtime systems for deferred waits, screenshot queue, and asset tracking.
        app.init_resource::<control::PendingFrameWaits>()
            .add_systems(
                RemoteLast,
                control::resolve_pending_frame_waits.after(RemoteSystems::ProcessRequests),
            );

        #[cfg(feature = "render")]
        app.init_resource::<screenshot::ScreenshotCoordinator>()
            .init_resource::<camera::SavedGameCameras>()
            .add_systems(
                RemoteLast,
                screenshot::drive_screenshot_queue.after(RemoteSystems::ProcessRequests),
            );

        #[cfg(feature = "asset")]
        app.init_resource::<control::AssetTracker>().add_systems(
            bevy_app::PostUpdate,
            control::record_asset_load_failures
                .run_if(bevy_ecs::schedule::common_conditions::resource_exists::<
                    bevy_ecs::message::Messages<bevy_asset::UntypedAssetLoadFailedEvent>,
                >),
        );
    }
}

/// Registers all `ai.*` BRP methods on an already-initialized [`World`] that has [`RemoteMethods`].
pub fn register_ai_methods(world: &mut World) {
    let hello = RemoteMethodHandler::Instant(Box::new(
        bevy_ecs::system::IntoSystem::into_system(process_ai_hello_request),
    ))
    .register(world);
    let wait_frames = RemoteMethodHandler::Deferred(Box::new(
        bevy_ecs::system::IntoSystem::into_system(control::process_ai_wait_frames_request),
    ))
    .register(world);
    let app_exit = RemoteMethodHandler::Instant(Box::new(
        bevy_ecs::system::IntoSystem::into_system(control::process_ai_app_exit_request),
    ))
    .register(world);
    let ai_logs = RemoteMethodHandler::Instant(Box::new(
        bevy_ecs::system::IntoSystem::into_system(logs::process_ai_logs_request),
    ))
    .register(world);

    #[cfg(feature = "render")]
    let (shot, spatial, cam_set, cam_orbit, cam_frame, cam_restore) = (
        RemoteMethodHandler::Deferred(Box::new(
            bevy_ecs::system::IntoSystem::into_system(screenshot::process_ai_screenshot_request),
        ))
        .register(world),
        RemoteMethodHandler::Instant(Box::new(
            bevy_ecs::system::IntoSystem::into_system(spatial::process_ai_spatial_snapshot_request),
        ))
        .register(world),
        RemoteMethodHandler::Instant(Box::new(
            bevy_ecs::system::IntoSystem::into_system(camera::process_ai_camera_set_request),
        ))
        .register(world),
        RemoteMethodHandler::Instant(Box::new(
            bevy_ecs::system::IntoSystem::into_system(camera::process_ai_camera_orbit_request),
        ))
        .register(world),
        RemoteMethodHandler::Instant(Box::new(
            bevy_ecs::system::IntoSystem::into_system(
                camera::process_ai_camera_frame_entity_request,
            ),
        ))
        .register(world),
        RemoteMethodHandler::Instant(Box::new(
            bevy_ecs::system::IntoSystem::into_system(camera::process_ai_camera_restore_request),
        ))
        .register(world),
    );

    #[cfg(feature = "asset")]
    let (asset_status, spawn_gltf) = (
        RemoteMethodHandler::Instant(Box::new(
            bevy_ecs::system::IntoSystem::into_system(control::process_ai_asset_status_request),
        ))
        .register(world),
        RemoteMethodHandler::Instant(Box::new(
            bevy_ecs::system::IntoSystem::into_system(control::process_ai_spawn_gltf_request),
        ))
        .register(world),
    );

    let mut methods = world.resource_mut::<RemoteMethods>();
    methods.insert(BRP_AI_HELLO_METHOD, hello);
    methods.insert(control::BRP_AI_WAIT_FRAMES_METHOD, wait_frames);
    methods.insert(control::BRP_AI_APP_EXIT_METHOD, app_exit);
    methods.insert(logs::BRP_AI_LOGS_METHOD, ai_logs);

    #[cfg(feature = "render")]
    {
        methods.insert(screenshot::BRP_AI_SCREENSHOT_METHOD, shot);
        methods.insert(spatial::BRP_AI_SPATIAL_SNAPSHOT_METHOD, spatial);
        methods.insert(camera::BRP_AI_CAMERA_SET_METHOD, cam_set);
        methods.insert(camera::BRP_AI_CAMERA_ORBIT_METHOD, cam_orbit);
        methods.insert(camera::BRP_AI_CAMERA_FRAME_ENTITY_METHOD, cam_frame);
        methods.insert(camera::BRP_AI_CAMERA_RESTORE_METHOD, cam_restore);
    }

    #[cfg(feature = "asset")]
    {
        methods.insert(control::BRP_AI_ASSET_STATUS_METHOD, asset_status);
        methods.insert(control::BRP_AI_SPAWN_GLTF_METHOD, spawn_gltf);
    }
}
}

#[cfg(feature = "remote")]
pub use runtime::{
    AiCapabilities, AiHarnessConfig, AiHarnessPlugin, AiHelloResponse, process_ai_hello_request,
    register_ai_methods,
};

#[cfg(all(test, feature = "remote"))]
mod tests {
    use super::*;

    #[test]
    fn hello_reports_nonce_and_capabilities() {
        let mut app = App::new();
        let mut cfg = AiHarnessConfig::default();
        cfg.managed = false;
        cfg.enable_http = false;
        cfg.exit_on_stdin_eof = false;
        cfg.launch_nonce = Some("test-nonce-123".into());
        cfg.session_id = Some("sess-1".into());
        app.add_plugins(AiHarnessPlugin::new(cfg));

        let res = process_ai_hello_request(In(None), app.world()).unwrap();
        assert_eq!(res["protocol_version"], serde_json::json!(1));
        assert_eq!(res["launch_nonce"], serde_json::json!("test-nonce-123"));
        assert_eq!(res["session_id"], serde_json::json!("sess-1"));
        assert_eq!(res["mode"], serde_json::json!("windowless"));
    }

    #[test]
    fn ai_methods_registered_on_remote_methods() {
        let mut app = App::new();
        let mut cfg = AiHarnessConfig::default();
        cfg.managed = false;
        cfg.enable_http = false;
        cfg.exit_on_stdin_eof = false;
        app.add_plugins(AiHarnessPlugin::new(cfg));

        let methods = app.world().resource::<RemoteMethods>();
        assert!(methods.contains(BRP_AI_HELLO_METHOD));
        assert!(methods.contains(control::BRP_AI_WAIT_FRAMES_METHOD));
        assert!(methods.contains(control::BRP_AI_APP_EXIT_METHOD));
        assert!(methods.contains(logs::BRP_AI_LOGS_METHOD));
    }
}
