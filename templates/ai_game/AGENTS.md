# AI Agent Instructions (`{{GAME_NAME}}`)

This game is built on the local Bevy `0.20.0-dev` fork at `{{BEVY_PATH}}` with the global **`bevy-ai`** MCP server available in T3 Code.

## Key Rules
1. **Call `bevy_guide`** if you need a refresher on Bevy `0.20.0-dev` APIs (`WorldAssetRoot` instead of `SceneRoot`, `Message` vs `Event`, `DirectionalLight::shadow_maps_enabled`, `bevy::ui_widgets::Button` + `On<Activate>`).
2. **Always build/launch with `features: ["dev"]`** during development (enables `ai_harness` + `file_watcher` hot-reload, while keeping shipping release builds completely clean; on Windows MSVC use static linking + `rust-lld`, not `bevy/dynamic_linking`).
3. **Name important entities & UI controls** (`Name::new("...")`) and derive `Reflect` + `#[reflect(Component)]` / `#[reflect(Resource)]` on gameplay state so `bevy_observe`, `bevy_input`, and `bevy_run_scenario` can verify everything reliably.
4. **Keep gameplay in `gameplay/src/lib.rs` (`GameplayPlugin`)** and visuals in `src/lib.rs` (`GamePlugin`). Run `cargo test -p {{GAME_NAME}}_gameplay --features dev` for renderer-free logic tests. Run `cargo test --workspace --features dev` to test integration with the game. Launch with `cargo run -p {{GAME_NAME}} --features dev`.
5. **Visual verification loop:**
   - `bevy_build_check` (`mode: "check"` / `"test"`)
   - `bevy_launch` (`project_dir: "."`, `features: ["dev"]`) — runs silently in background without stealing focus
   - `bevy_observe` — screenshot + spatial/UI summary + errors in one call
   - `bevy_run_scenario` — scripted interactions, `wait_until` checks, blank-frame & baseline PNG diffs
   - `bevy_blender_export` + `bevy_asset` (`action: "inspect"`) — generate `.glb` models in Blender 3.6 and inspect a 2×2 contact sheet
   - `bevy_session` (`action: "stop"`) when done
