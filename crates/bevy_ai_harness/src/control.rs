//! Lifecycle, synchronization, and asset control BRP methods (`ai.wait_frames`, `ai.app_exit`,
//! `ai.asset_status`, `ai.spawn_gltf`).

extern crate alloc;

use alloc::format;
#[cfg(feature = "asset")]
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use bevy_app::AppExit;
use bevy_diagnostic::FrameCount;
use bevy_ecs::message::MessageWriter;
use bevy_ecs::resource::Resource;
use bevy_ecs::system::{In, Res, ResMut};
use bevy_ecs::world::World;
use bevy_remote::{BrpError, BrpResponder, BrpResult, error_codes};
use bevy_time::Time;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "asset")]
use bevy_asset::{AssetServer, LoadState, UntypedAssetLoadFailedEvent};
#[cfg(feature = "asset")]
use bevy_ecs::entity::Entity;
#[cfg(feature = "asset")]
use bevy_ecs::message::MessageReader;
#[cfg(feature = "asset")]
use bevy_ecs::name::Name;
#[cfg(feature = "asset")]
use bevy_ecs::observer::On;
#[cfg(feature = "asset")]
use bevy_gltf::GltfAssetLabel;
#[cfg(feature = "asset")]
use bevy_platform::collections::{HashMap, HashSet};
#[cfg(feature = "asset")]
use bevy_world_serialization::{WorldAsset, WorldAssetRoot, WorldInstanceReady};
#[cfg(all(feature = "asset", feature = "render"))]
use {
    bevy_asset::Assets,
    bevy_camera::primitives::Aabb,
    bevy_ecs::hierarchy::Children,
    bevy_math::{Vec3, Vec3A},
    bevy_mesh::{Mesh, Mesh3d},
    bevy_transform::components::{GlobalTransform, Transform},
};

/// BRP method name for waiting `N` frames (`ai.wait_frames`).
pub const BRP_AI_WAIT_FRAMES_METHOD: &str = "ai.wait_frames";

/// BRP method name for graceful application shutdown (`ai.app_exit`).
pub const BRP_AI_APP_EXIT_METHOD: &str = "ai.app_exit";

/// BRP method name for checking asset and spawned glTF readiness (`ai.asset_status`).
pub const BRP_AI_ASSET_STATUS_METHOD: &str = "ai.asset_status";

/// BRP method name for spawning a glTF scene via `WorldAssetRoot` (`ai.spawn_gltf`).
pub const BRP_AI_SPAWN_GLTF_METHOD: &str = "ai.spawn_gltf";

const MAX_WAIT_FRAMES: u32 = 10_000;

/// Parameters for `ai.wait_frames`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiWaitFramesParams {
    /// Number of frames to wait (`1..=10_000`).
    #[serde(default = "default_one")]
    pub frames: u32,
}

fn default_one() -> u32 {
    1
}

/// Response for `ai.wait_frames`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiWaitFramesResponse {
    /// Frame count when the wait completed.
    pub frame: u32,
    /// Elapsed app time in seconds.
    pub elapsed_secs: f64,
}

struct PendingFrameWait {
    target_frame: u32,
    responder: BrpResponder,
}

/// Queue of deferred `ai.wait_frames` requests.
#[derive(Resource, Default)]
pub(crate) struct PendingFrameWaits(Vec<PendingFrameWait>);

/// Handles `ai.wait_frames` deferred BRP requests.
pub fn process_ai_wait_frames_request(
    In((params, responder)): In<(Option<Value>, BrpResponder)>,
    world: &mut World,
) {
    let parsed: AiWaitFramesParams = match params {
        None | Some(Value::Null) => AiWaitFramesParams { frames: 1 },
        Some(value) => match serde_json::from_value(value) {
            Ok(p) => p,
            Err(err) => {
                responder.respond(Err(BrpError {
                    code: error_codes::INVALID_PARAMS,
                    message: format!("Invalid ai.wait_frames params: {err}"),
                    data: None,
                }));
                return;
            }
        },
    };

    if parsed.frames == 0 || parsed.frames > MAX_WAIT_FRAMES {
        responder.respond(Err(BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("`frames` must be between 1 and {MAX_WAIT_FRAMES}"),
            data: None,
        }));
        return;
    }

    let current = world
        .get_resource::<FrameCount>()
        .map(|f| f.0)
        .unwrap_or(0);
    let target_frame = current.saturating_add(parsed.frames);
    world
        .get_resource_or_init::<PendingFrameWaits>()
        .0
        .push(PendingFrameWait {
            target_frame,
            responder,
        });
}

/// System run in `RemoteLast` to complete due `ai.wait_frames` requests.
pub(crate) fn resolve_pending_frame_waits(
    frame_count: Option<Res<FrameCount>>,
    time: Option<Res<Time>>,
    mut pending: ResMut<PendingFrameWaits>,
) {
    let current = frame_count.map(|f| f.0).unwrap_or(0);
    let elapsed_secs = time.map(|t| t.elapsed_secs_f64()).unwrap_or(0.0);

    for wait in pending
        .0
        .extract_if(.., |w| w.responder.is_closed() || current >= w.target_frame)
    {
        if !wait.responder.is_closed() {
            let payload = serde_json::to_value(AiWaitFramesResponse {
                frame: current,
                elapsed_secs,
            })
            .map_err(BrpError::internal);
            wait.responder.respond(payload);
        }
    }
}

/// Handles `ai.app_exit` BRP requests by writing [`AppExit::Success`].
pub fn process_ai_app_exit_request(
    In(_params): In<Option<Value>>,
    mut exit: MessageWriter<AppExit>,
) -> BrpResult {
    exit.write(AppExit::Success);
    Ok(Value::Null)
}

/// Tracks asset load failures and `WorldInstanceReady` completions for `ai.asset_status`.
#[cfg(feature = "asset")]
#[derive(Resource, Default)]
pub(crate) struct AssetTracker {
    /// Most recent failure message per asset path string.
    pub failed: HashMap<String, String>,
    /// Entities spawned via `ai.spawn_gltf` whose `WorldInstanceReady` event has fired.
    pub ready_instances: HashSet<Entity>,
    /// Strong handles retained for entities spawned via `ai.spawn_gltf`.
    pub spawned_handles: HashMap<Entity, (String, bevy_asset::Handle<WorldAsset>)>,
}

#[cfg(feature = "asset")]
pub(crate) fn record_asset_load_failures(
    mut reader: MessageReader<UntypedAssetLoadFailedEvent>,
    mut tracker: ResMut<AssetTracker>,
) {
    for event in reader.read() {
        tracker
            .failed
            .insert(event.path.to_string(), format!("{}", event.error));
    }
}

/// Parameters for `ai.asset_status`.
#[cfg(feature = "asset")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AiAssetStatusParams {
    /// Specific asset paths (relative to the app's asset root) to query.
    pub paths: Vec<String>,
    /// Optional entity spawned via `ai.spawn_gltf` to inspect for `WorldInstanceReady` + mesh stats.
    pub entity: Option<Entity>,
}

/// Load status for a single asset path.
#[cfg(feature = "asset")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiAssetPathStatus {
    /// Requested asset path.
    pub path: String,
    /// Load state (`NotLoaded`, `Loading`, `Loaded`, `Failed`).
    pub state: String,
    /// Whether the asset and all recursive dependencies have finished loading.
    pub loaded_with_dependencies: bool,
    /// Error message if loading failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summary of a spawned glTF world instance.
#[cfg(feature = "asset")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiGltfInstanceStatus {
    /// Root entity of the spawned glTF scene.
    pub entity: Entity,
    /// Asset path loaded into this root entity.
    pub asset_path: String,
    /// Load state of the root scene handle.
    pub state: String,
    /// Whether the asset and all recursive dependencies are loaded.
    pub loaded_with_dependencies: bool,
    /// Whether `WorldInstanceReady` has fired for this entity.
    pub instance_ready: bool,
    /// Number of descendant entities with a `Mesh3d`.
    pub mesh_count: usize,
    /// Total triangle count across loaded descendant meshes.
    pub triangle_count: usize,
    /// Combined world-space AABB `[min, max]` of descendant meshes, if computed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world_aabb: Option<([f32; 3], [f32; 3])>,
    /// Error message if loading failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response for `ai.asset_status`.
#[cfg(feature = "asset")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiAssetStatusResponse {
    /// Per-path statuses requested in `paths`.
    pub assets: Vec<AiAssetPathStatus>,
    /// Recorded asset load failures observed so far.
    pub recent_failures: Vec<AiAssetPathStatus>,
    /// Detailed status of the queried spawned glTF root entity, if requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<AiGltfInstanceStatus>,
}

#[cfg(feature = "asset")]
fn load_state_str(state: &LoadState) -> (&'static str, Option<String>) {
    match state {
        LoadState::NotLoaded => ("NotLoaded", None),
        LoadState::Loading => ("Loading", None),
        LoadState::Loaded => ("Loaded", None),
        LoadState::Failed(err) => ("Failed", Some(format!("{err}"))),
    }
}

#[cfg(all(feature = "asset", feature = "render"))]
fn collect_descendant_mesh_stats(
    world: &World,
    root: Entity,
) -> (usize, usize, Option<([f32; 3], [f32; 3])>) {
    let mut stack = alloc::vec![root];
    let mut mesh_count = 0usize;
    let mut triangle_count = 0usize;
    let mut min_pt = Vec3::splat(f32::INFINITY);
    let mut max_pt = Vec3::splat(f32::NEG_INFINITY);
    let mut has_bounds = false;

    let meshes = world.get_resource::<Assets<Mesh>>();

    while let Some(entity) = stack.pop() {
        let Ok(entity_ref) = world.get_entity(entity) else {
            continue;
        };
        if let Some(mesh3d) = entity_ref.get::<Mesh3d>() {
            mesh_count += 1;
            if let Some(assets) = meshes
                && let Some(mesh) = assets.get(&mesh3d.0)
            {
                let tris = match mesh.indices() {
                    Some(indices) => indices.len() / 3,
                    None => mesh.count_vertices() / 3,
                };
                triangle_count += tris;
            }
        }
        if let (Some(aabb), Some(gt)) = (
            entity_ref.get::<Aabb>(),
            entity_ref.get::<GlobalTransform>(),
        ) {
            let affine = gt.affine();
            let c = aabb.center;
            let h = aabb.half_extents;
            for sx in [-1.0_f32, 1.0] {
                for sy in [-1.0_f32, 1.0] {
                    for sz in [-1.0_f32, 1.0] {
                        let corner = c + Vec3A::new(h.x * sx, h.y * sy, h.z * sz);
                        let world_pt: Vec3 = affine.transform_point3a(corner).into();
                        if world_pt.is_finite() {
                            min_pt = min_pt.min(world_pt);
                            max_pt = max_pt.max(world_pt);
                            has_bounds = true;
                        }
                    }
                }
            }
        }
        if let Some(children) = entity_ref.get::<Children>() {
            for child in children.iter() {
                stack.push(*child);
            }
        }
    }

    let bounds = has_bounds.then_some((min_pt.to_array(), max_pt.to_array()));
    (mesh_count, triangle_count, bounds)
}

#[cfg(all(feature = "asset", not(feature = "render")))]
fn collect_descendant_mesh_stats(
    _world: &World,
    _root: Entity,
) -> (usize, usize, Option<([f32; 3], [f32; 3])>) {
    (0, 0, None)
}

/// Handles `ai.asset_status` BRP requests.
#[cfg(feature = "asset")]
pub fn process_ai_asset_status_request(In(params): In<Option<Value>>, world: &World) -> BrpResult {
    let parsed: AiAssetStatusParams = match params {
        None | Some(Value::Null) => AiAssetStatusParams::default(),
        Some(value) => serde_json::from_value(value).map_err(|err| BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("Invalid ai.asset_status params: {err}"),
            data: None,
        })?,
    };

    let Some(asset_server) = world.get_resource::<AssetServer>() else {
        return Err(BrpError::resource_not_present("bevy_asset::AssetServer"));
    };
    let tracker = world.get_resource::<AssetTracker>();

    let mut assets = Vec::with_capacity(parsed.paths.len());
    for path in &parsed.paths {
        let ids = asset_server.get_path_ids(bevy_asset::AssetPath::from(path.clone()));
        if let Some(&id) = ids.first() {
            let state = asset_server.load_state(id);
            let (state_str, err) = load_state_str(&state);
            let deps_loaded = asset_server.is_loaded_with_dependencies(id);
            assets.push(AiAssetPathStatus {
                path: path.clone(),
                state: state_str.to_string(),
                loaded_with_dependencies: deps_loaded,
                error: err.or_else(|| tracker.and_then(|t| t.failed.get(path).cloned())),
            });
        } else {
            let failed_err = tracker.and_then(|t| t.failed.get(path).cloned());
            assets.push(AiAssetPathStatus {
                path: path.clone(),
                state: if failed_err.is_some() {
                    "Failed".to_string()
                } else {
                    "NotLoaded".to_string()
                },
                loaded_with_dependencies: false,
                error: failed_err,
            });
        }
    }

    let recent_failures = tracker
        .map(|t| {
            t.failed
                .iter()
                .map(|(path, err)| AiAssetPathStatus {
                    path: path.clone(),
                    state: "Failed".to_string(),
                    loaded_with_dependencies: false,
                    error: Some(err.clone()),
                })
                .collect()
        })
        .unwrap_or_default();

    let instance = parsed.entity.and_then(|entity| {
        let tracker = tracker?;
        let (asset_path, handle) = tracker.spawned_handles.get(&entity)?;
        let id = handle.id();
        let state = asset_server.load_state(id);
        let (state_str, err) = load_state_str(&state);
        let deps_loaded = asset_server.is_loaded_with_dependencies(id);
        let instance_ready = tracker.ready_instances.contains(&entity);
        let (mesh_count, triangle_count, world_aabb) = collect_descendant_mesh_stats(world, entity);
        Some(AiGltfInstanceStatus {
            entity,
            asset_path: asset_path.clone(),
            state: state_str.to_string(),
            loaded_with_dependencies: deps_loaded,
            instance_ready,
            mesh_count,
            triangle_count,
            world_aabb,
            error: err.or_else(|| tracker.failed.get(asset_path).cloned()),
        })
    });

    serde_json::to_value(AiAssetStatusResponse {
        assets,
        recent_failures,
        instance,
    })
    .map_err(BrpError::internal)
}

/// Parameters for `ai.spawn_gltf`.
#[cfg(feature = "asset")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSpawnGltfParams {
    /// Asset path relative to the app's asset root (e.g., `"inspection/model.glb"`).
    pub path: String,
    /// glTF scene index to load (default `0`).
    #[serde(default)]
    pub scene_index: usize,
    /// Optional entity [`Name`].
    #[serde(default)]
    pub name: Option<String>,
    /// Optional initial world translation `[x, y, z]`.
    #[serde(default)]
    pub translation: Option<[f32; 3]>,
    /// Optional uniform scale (default `1.0`).
    #[serde(default)]
    pub scale: Option<f32>,
}

/// Response for `ai.spawn_gltf`.
#[cfg(feature = "asset")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSpawnGltfResponse {
    /// Spawned root entity ID.
    pub entity: Entity,
    /// Asset path requested.
    pub asset_path: String,
}

/// Handles `ai.spawn_gltf` BRP requests using Bevy 0.20's [`WorldAssetRoot`] and [`WorldInstanceReady`].
#[cfg(feature = "asset")]
pub fn process_ai_spawn_gltf_request(
    In(params): In<Option<Value>>,
    world: &mut World,
) -> BrpResult {
    let parsed: AiSpawnGltfParams = match params {
        Some(value) => serde_json::from_value(value).map_err(|err| BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("Invalid ai.spawn_gltf params: {err}"),
            data: None,
        })?,
        None => {
            return Err(BrpError {
                code: error_codes::INVALID_PARAMS,
                message: "Missing params for ai.spawn_gltf".into(),
                data: None,
            });
        }
    };

    let Some(asset_server) = world.get_resource::<AssetServer>() else {
        return Err(BrpError::resource_not_present("bevy_asset::AssetServer"));
    };

    let asset_path = GltfAssetLabel::Scene(parsed.scene_index).from_asset(parsed.path.clone());
    let handle: bevy_asset::Handle<WorldAsset> = asset_server.load(asset_path);
    let tracked_handle = handle.clone();

    let mut entity_mut = world.spawn(WorldAssetRoot(handle));
    if let Some(name) = parsed.name {
        entity_mut.insert(Name::new(name));
    }
    #[cfg(feature = "render")]
    {
        let mut transform = Transform::IDENTITY;
        if let Some(t) = parsed.translation {
            transform.translation = Vec3::from_array(t);
        }
        if let Some(s) = parsed.scale {
            transform.scale = Vec3::splat(s);
        }
        entity_mut.insert(transform);
    }

    entity_mut.observe(
        |trigger: On<WorldInstanceReady>, mut tracker: ResMut<AssetTracker>| {
            tracker.ready_instances.insert(trigger.entity);
        },
    );

    let entity = entity_mut.id();
    world
        .get_resource_or_init::<AssetTracker>()
        .spawned_handles
        .insert(entity, (parsed.path.clone(), tracked_handle));

    serde_json::to_value(AiSpawnGltfResponse {
        entity,
        asset_path: parsed.path,
    })
    .map_err(BrpError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_channel::bounded;

    #[test]
    fn wait_frames_resolves_on_exact_target_frame() {
        let mut world = World::new();
        world.insert_resource(FrameCount(10));
        world.init_resource::<Time>();
        world.init_resource::<PendingFrameWaits>();

        let (tx, rx) = bounded(1);
        process_ai_wait_frames_request(
            In((Some(serde_json::json!({ "frames": 3 })), BrpResponder::new(tx))),
            &mut world,
        );

        for frame in 11..=13 {
            world.resource_mut::<FrameCount>().0 = frame;
            world.run_system_cached(resolve_pending_frame_waits).unwrap();
            if frame < 13 {
                assert!(rx.try_recv().is_err());
            }
        }

        let response = rx.try_recv().unwrap().unwrap();
        assert_eq!(response["frame"], serde_json::json!(13));
    }

    #[test]
    fn app_exit_writes_success_message() {
        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<AppExit>>();
        let res = world
            .run_system_cached_with(process_ai_app_exit_request, None)
            .unwrap();
        assert!(res.is_ok());

        let mut cursor = bevy_ecs::message::MessageCursor::default();
        let msgs = world.resource::<bevy_ecs::message::Messages<AppExit>>();
        let collected: Vec<_> = cursor.read(msgs).collect();
        assert_eq!(collected.len(), 1);
    }
}
