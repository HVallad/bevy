# Bevy 0.20.0-dev + AI Harness Quick Guide

This guide covers the exact Bevy `0.20.0-dev` APIs in `E:\Coding\Bevy` and how to drive games autonomously with the `bevy-ai` MCP server.

## 1. Critical Bevy `0.20.0-dev` API Differences (Do NOT Use Legacy 0.14/0.15 Patterns!)

- **glTF Scenes use `WorldAssetRoot` (NOT `SceneRoot`):**
  ```rust
  use bevy::prelude::*;
  // Load scene 0 from a .glb file:
  commands.spawn((
      Name::new("MyModel"),
      WorldAssetRoot(asset_server.load(GltfAssetLabel::Scene(0).from_asset("models/prop.glb"))),
      Transform::from_xyz(0.0, 0.0, 0.0),
  ))
  .observe(|_ready: On<WorldInstanceReady>| {
      // Descendant meshes and materials are now spawned in the world.
  });
  ```
- **Buffered Messages vs. Observer Events:**
  - Buffered frame queues use `#[derive(Message)]`, `MessageReader<T>`, and `MessageWriter<T>` (e.g., `AppExit`, `UntypedAssetLoadFailedEvent`).
  - Immediate observer events use `#[derive(Event)]` or `#[derive(EntityEvent)]` with `On<T>` observers (e.g., `ScreenshotCaptured`, `WorldInstanceReady`).
- **3D Rendering & Lighting:**
  - Spawn meshes with `(Mesh3d(meshes.add(...)), MeshMaterial3d(materials.add(StandardMaterial { ..default() })), Transform::default())`.
  - Cameras use `Camera3d::default()` or `Camera2d`.
  - `DirectionalLight` uses `shadow_maps_enabled: true` (not `shadows_enabled`).
- **UI & Naming for AI Automation:**
  - `TextFont` uses `font_size: FontSize::Px(20.0)` (not a raw `f32`).
  - Interactive UI buttons use `bevy::ui_widgets::{Button, Activate, observe}` with `observe(|_: On<Activate>, ...| { ... })`.
  - Always give interactive UI buttons, readouts, and key 3D entities a unique `Name::new("...")` so `bevy_observe`, `bevy_input`, and `bevy_run_scenario` can target them deterministically by name!
  - Derive `Reflect` + `#[reflect(Component)]` (and call `app.register_type::<MyComp>()`) on important game state components/resources so `bevy_brp` can inspect and mutate them live.
- **Keep Game Logic Testable (`src/lib.rs` + `GamePlugin`):**
  - Put gameplay systems in `pub struct GamePlugin` inside `src/lib.rs` and keep `src/main.rs` thin (`DefaultPlugins` + `GamePlugin`).
  - Write deterministic headless tests using `bevy::ai_harness::test_app::AiTestApp` (never pulls in `winit`), and put `bevy = { ..., default-features = false, features = ["bevy_ai_harness_headless"] }` in `[dev-dependencies]` so `cargo test` shares the exact same Bevy feature fingerprint as default builds.
- **Keep Harness Out of Shipped Releases & Fast Windows Builds:**
  - Gate `bevy/ai_harness` and `bevy/file_watcher` behind a `dev` feature (`default = []`) in `Cargo.toml`.
  - On Windows MSVC, avoid `bevy/dynamic_linking` (exceeds the 65,535 PE DLL export limit in Bevy 0.20); use `rust-lld.exe` with `[profile.dev] opt-level = 1` and `[profile.dev.package."*"] opt-level = 3, debug = 0`.

## 2. Recommended Autonomous AI Development Loop (`bevy-ai` MCP)

1. **Scaffold or check:** Use `bevy_new_game` for a new repo, or `bevy_build_check` to catch compile/test errors fast.
2. **Launch silently:** Call `bevy_launch` (defaults to hidden background window + muted audio; pass `visible: true` only when the human wants to watch). If building takes longer than `wait_secs`, poll `bevy_session` (`action: "status"`) until `ready`.
3. **Observe in one call:** Call `bevy_observe` to get a downscaled screenshot (MCP image block), compact spatial + UI layout summary (with both logical and physical coords), and recent errors/warnings in a single round-trip.
4. **Interact & verify:** Use `bevy_input` (supports clicking by UI `name` selector, entity ID, or physical pixel coordinates, plus keys/text/wait) or `bevy_run_scenario` (scripted steps + `wait_until` conditions + baseline PNG diffing + error checks).
5. **Inspect 3D angles cleanly:** Use `bevy_camera` (`orbit`, `frame_entity`, `set`, `restore`). By default it uses a dedicated `AiInspectCamera` so game camera controllers never fight it; call `restore` when done.
6. **3D Assets via Blender 3.6:** Use `bevy_blender_export` (`.blend` or Python modeling script -> `.glb`) followed by `bevy_asset` (`action: "inspect"`) to render a **2×2 labeled contact sheet** + mesh/triangle/AABB stats before integrating the model into the game.
7. **Stop cleanly:** Call `bevy_session` (`action: "stop"`) when done (managed games also auto-exit on stdin EOF if the MCP server stops).
