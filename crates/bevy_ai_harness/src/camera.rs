//! Camera positioning, orbiting, AABB auto-framing, and non-destructive inspection camera
//! BRP methods (`ai.camera_set`, `ai.camera_orbit`, `ai.camera_frame_entity`, `ai.camera_restore`).

extern crate alloc;

use alloc::format;
use alloc::vec;
use bevy_camera::primitives::Aabb;
use bevy_camera::{Camera, Camera3d, Projection, RenderTarget};
use bevy_ecs::component::Component;
use bevy_ecs::entity::Entity;
use bevy_ecs::hierarchy::Children;
use bevy_ecs::name::Name;
use bevy_ecs::resource::Resource;
use bevy_ecs::system::In;
use bevy_ecs::world::World;
use bevy_math::{Quat, Vec3, Vec3A};
use bevy_remote::{BrpError, BrpResult, error_codes};
use bevy_transform::components::{GlobalTransform, Transform};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// BRP method name for setting camera position & orientation (`ai.camera_set`).
pub const BRP_AI_CAMERA_SET_METHOD: &str = "ai.camera_set";

/// BRP method name for orbiting a camera around a target (`ai.camera_orbit`).
pub const BRP_AI_CAMERA_ORBIT_METHOD: &str = "ai.camera_orbit";

/// BRP method name for framing an entity's combined world AABB (`ai.camera_frame_entity`).
pub const BRP_AI_CAMERA_FRAME_ENTITY_METHOD: &str = "ai.camera_frame_entity";

/// BRP method name for restoring the original game camera (`ai.camera_restore`).
pub const BRP_AI_CAMERA_RESTORE_METHOD: &str = "ai.camera_restore";

/// Marker component for the harness's non-destructive inspection camera.
#[derive(Component, Debug)]
pub struct AiInspectCamera;

/// Tracks game cameras temporarily deactivated while [`AiInspectCamera`] is active.
#[derive(Resource, Default)]
pub(crate) struct SavedGameCameras {
    inspect_camera: Option<Entity>,
    deactivated_cameras: Vec<Entity>,
}

/// Parameters for `ai.camera_set`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiCameraSetParams {
    /// Target camera entity (if omitted, uses or spawns the harness inspection camera when
    /// `use_inspect_camera` is true, or mutates the primary active camera).
    #[serde(default)]
    pub camera: Option<Entity>,
    /// World-space camera position `[x, y, z]`.
    pub position: [f32; 3],
    /// World-space point to look at `[x, y, z]`.
    #[serde(default)]
    pub look_at: Option<[f32; 3]>,
    /// Explicit up vector for `look_at` (defaults to `[0, 1, 0]`, automatically adjusted for top-down views).
    #[serde(default)]
    pub up: Option<[f32; 3]>,
    /// Explicit rotation quaternion `[x, y, z, w]` (used when `look_at` is omitted).
    #[serde(default)]
    pub rotation: Option<[f32; 4]>,
    /// When `true` (default), uses a dedicated harness inspection camera so game camera controllers
    /// do not overwrite the pose on the next frame.
    #[serde(default = "default_true")]
    pub use_inspect_camera: bool,
}

/// Parameters for `ai.camera_orbit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiCameraOrbitParams {
    /// Target camera entity (optional).
    #[serde(default)]
    pub camera: Option<Entity>,
    /// World-space orbit center `[x, y, z]`.
    #[serde(default)]
    pub target: Option<[f32; 3]>,
    /// Entity whose world position / AABB center is used as the orbit target.
    #[serde(default)]
    pub target_entity: Option<Entity>,
    /// Horizontal yaw angle in degrees (`0` = +Z, `90` = +X).
    #[serde(default)]
    pub yaw_deg: f32,
    /// Elevation pitch angle in degrees (`-89..=89`; positive = looking down from above).
    #[serde(default = "default_pitch")]
    pub pitch_deg: f32,
    /// Distance from target in world units.
    pub distance: f32,
    /// Use the dedicated inspection camera (default `true`).
    #[serde(default = "default_true")]
    pub use_inspect_camera: bool,
}

/// Parameters for `ai.camera_frame_entity`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiCameraFrameEntityParams {
    /// Entity (and all its descendant meshes) to frame.
    pub entity: Entity,
    /// Optional camera entity.
    #[serde(default)]
    pub camera: Option<Entity>,
    /// Yaw angle in degrees (default `35.0`).
    #[serde(default = "default_frame_yaw")]
    pub yaw_deg: f32,
    /// Pitch angle in degrees (default `25.0`).
    #[serde(default = "default_pitch")]
    pub pitch_deg: f32,
    /// Padding multiplier applied to the fitted distance (default `1.35`).
    #[serde(default = "default_padding")]
    pub padding: f32,
    /// Use the dedicated inspection camera (default `true`).
    #[serde(default = "default_true")]
    pub use_inspect_camera: bool,
}

/// Response returned by camera control methods.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiCameraResponse {
    /// Camera entity whose transform was updated.
    pub camera: Entity,
    /// Whether this is the dedicated harness inspection camera.
    pub is_inspect_camera: bool,
    /// Resulting camera position `[x, y, z]`.
    pub position: [f32; 3],
    /// Resulting camera rotation quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Target point focused on, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<[f32; 3]>,
    /// Computed distance from target, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
}

fn default_true() -> bool {
    true
}
fn default_pitch() -> f32 {
    25.0
}
fn default_frame_yaw() -> f32 {
    35.0
}
fn default_padding() -> f32 {
    1.35
}

fn safe_looking_at(position: Vec3, target: Vec3, up: Option<Vec3>) -> Transform {
    let dir = (target - position).normalize_or_zero();
    let default_up = up.unwrap_or(Vec3::Y);
    let safe_up = if dir.dot(default_up).abs() > 0.995 {
        Vec3::NEG_Z
    } else {
        default_up
    };
    Transform::from_translation(position).looking_at(target, safe_up)
}

fn orbit_offset(yaw_deg: f32, pitch_deg: f32, distance: f32) -> Vec3 {
    let yaw = yaw_deg.to_radians();
    let pitch = pitch_deg.clamp(-89.0, 89.0).to_radians();
    let horiz = distance * pitch.cos();
    Vec3::new(horiz * yaw.sin(), distance * pitch.sin(), horiz * yaw.cos())
}

fn resolve_or_spawn_camera(
    world: &mut World,
    explicit: Option<Entity>,
    use_inspect_camera: bool,
) -> Result<(Entity, bool), BrpError> {
    if let Some(cam) = explicit {
        if world
            .get_entity(cam)
            .ok()
            .is_some_and(|e| e.contains::<Camera>())
        {
            let is_inspect = world
                .get_entity(cam)
                .ok()
                .is_some_and(|e| e.contains::<AiInspectCamera>());
            return Ok((cam, is_inspect));
        }
        return Err(BrpError::entity_not_found(cam));
    }

    if use_inspect_camera {
        if let Some(saved) = world.get_resource::<SavedGameCameras>()
            && let Some(existing) = saved.inspect_camera
            && world.get_entity(existing).is_ok()
        {
            return Ok((existing, true));
        }

        // Find active 3D cameras to clone projection/render target and deactivate them while inspecting.
        let mut q = world.query::<(Entity, &Camera, Option<&Projection>, Option<&RenderTarget>, Option<&Camera3d>)>();
        let active_cams: Vec<(Entity, isize, Option<Projection>, Option<RenderTarget>, bool)> = q
            .iter(world)
            .filter(|(_, cam, _, _, _)| cam.is_active)
            .map(|(e, cam, proj, rt, c3d)| (e, cam.order, proj.cloned(), rt.cloned(), c3d.is_some()))
            .collect();

        let template = active_cams
            .iter()
            .filter(|(_, _, _, _, is_3d)| *is_3d)
            .max_by_key(|(_, order, _, _, _)| *order)
            .or_else(|| active_cams.iter().max_by_key(|(_, order, _, _, _)| *order))
            .cloned();

        let mut deactivated = Vec::new();
        for (e, _, _, _, is_3d) in &active_cams {
            if *is_3d
                && let Ok(mut em) = world.get_entity_mut(*e)
                && let Some(mut cam) = em.get_mut::<Camera>()
            {
                cam.is_active = false;
                deactivated.push(*e);
            }
        }

        let mut inspect_cam = Camera::default();
        inspect_cam.order = 50;
        let projection = template
            .as_ref()
            .and_then(|t| t.2.clone())
            .unwrap_or_default();

        let mut spawned = world.spawn((
            Name::new("AiInspectCamera"),
            AiInspectCamera,
            Camera3d::default(),
            inspect_cam,
            projection,
            Transform::IDENTITY,
        ));
        if let Some(rt) = template.and_then(|t| t.3) {
            spawned.insert(rt);
        }
        let inspect_entity = spawned.id();

        let mut saved = world.get_resource_or_init::<SavedGameCameras>();
        saved.inspect_camera = Some(inspect_entity);
        saved.deactivated_cameras.extend(deactivated);
        return Ok((inspect_entity, true));
    }

    let mut q = world.query::<(Entity, &Camera)>();
    let best = q
        .iter(world)
        .filter(|(_, cam)| cam.is_active)
        .max_by_key(|(_, cam)| cam.order)
        .map(|(e, _)| e);
    best.map(|e| (e, false))
        .ok_or_else(|| BrpError::internal("No active Camera found in world"))
}

/// Computes combined world-space `(min, max)` AABB for an entity and all of its descendants.
pub fn compute_hierarchy_world_bounds(world: &World, root: Entity) -> Option<(Vec3, Vec3)> {
    let mut stack = vec![root];
    let mut min_pt = Vec3::splat(f32::INFINITY);
    let mut max_pt = Vec3::splat(f32::NEG_INFINITY);
    let mut found = false;

    while let Some(entity) = stack.pop() {
        let Ok(er) = world.get_entity(entity) else {
            continue;
        };
        if let (Some(aabb), Some(gt)) = (er.get::<Aabb>(), er.get::<GlobalTransform>()) {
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
                            found = true;
                        }
                    }
                }
            }
        }
        if let Some(children) = er.get::<Children>() {
            for child in children.iter() {
                stack.push(*child);
            }
        }
    }

    if found {
        return Some((min_pt, max_pt));
    }

    // Fallback to root's GlobalTransform origin with a unit box.
    world
        .get_entity(root)
        .ok()
        .and_then(|er| er.get::<GlobalTransform>())
        .map(|gt| {
            let p = gt.translation();
            (p - Vec3::splat(0.5), p + Vec3::splat(0.5))
        })
}

/// Handles `ai.camera_set` BRP requests.
pub fn process_ai_camera_set_request(In(params): In<Option<Value>>, world: &mut World) -> BrpResult {
    let parsed: AiCameraSetParams = match params {
        Some(value) => serde_json::from_value(value).map_err(|err| BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("Invalid ai.camera_set params: {err}"),
            data: None,
        })?,
        None => {
            return Err(BrpError {
                code: error_codes::INVALID_PARAMS,
                message: "Missing params for ai.camera_set".into(),
                data: None,
            });
        }
    };

    let (camera_entity, is_inspect) =
        resolve_or_spawn_camera(world, parsed.camera, parsed.use_inspect_camera)?;

    let position = Vec3::from_array(parsed.position);
    let tf = if let Some(look_at) = parsed.look_at {
        safe_looking_at(position, Vec3::from_array(look_at), parsed.up.map(Vec3::from_array))
    } else if let Some(rot) = parsed.rotation {
        Transform {
            translation: position,
            rotation: Quat::from_array(rot).normalize(),
            scale: Vec3::ONE,
        }
    } else {
        Transform::from_translation(position)
    };

    if let Ok(mut em) = world.get_entity_mut(camera_entity) {
        em.insert(tf);
    }

    serde_json::to_value(AiCameraResponse {
        camera: camera_entity,
        is_inspect_camera: is_inspect,
        position: tf.translation.to_array(),
        rotation: tf.rotation.to_array(),
        target: parsed.look_at,
        distance: parsed
            .look_at
            .map(|t| position.distance(Vec3::from_array(t))),
    })
    .map_err(BrpError::internal)
}

/// Handles `ai.camera_orbit` BRP requests.
pub fn process_ai_camera_orbit_request(
    In(params): In<Option<Value>>,
    world: &mut World,
) -> BrpResult {
    let parsed: AiCameraOrbitParams = match params {
        Some(value) => serde_json::from_value(value).map_err(|err| BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("Invalid ai.camera_orbit params: {err}"),
            data: None,
        })?,
        None => {
            return Err(BrpError {
                code: error_codes::INVALID_PARAMS,
                message: "Missing params for ai.camera_orbit".into(),
                data: None,
            });
        }
    };

    let target = if let Some(entity) = parsed.target_entity {
        let (min_pt, max_pt) = compute_hierarchy_world_bounds(world, entity)
            .ok_or_else(|| BrpError::entity_not_found(entity))?;
        (min_pt + max_pt) * 0.5
    } else if let Some(t) = parsed.target {
        Vec3::from_array(t)
    } else {
        Vec3::ZERO
    };

    let distance = parsed.distance.max(0.05);
    let position = target + orbit_offset(parsed.yaw_deg, parsed.pitch_deg, distance);
    let tf = safe_looking_at(position, target, None);

    let (camera_entity, is_inspect) =
        resolve_or_spawn_camera(world, parsed.camera, parsed.use_inspect_camera)?;
    if let Ok(mut em) = world.get_entity_mut(camera_entity) {
        em.insert(tf);
    }

    serde_json::to_value(AiCameraResponse {
        camera: camera_entity,
        is_inspect_camera: is_inspect,
        position: tf.translation.to_array(),
        rotation: tf.rotation.to_array(),
        target: Some(target.to_array()),
        distance: Some(distance),
    })
    .map_err(BrpError::internal)
}

/// Handles `ai.camera_frame_entity` BRP requests.
pub fn process_ai_camera_frame_entity_request(
    In(params): In<Option<Value>>,
    world: &mut World,
) -> BrpResult {
    let parsed: AiCameraFrameEntityParams = match params {
        Some(value) => serde_json::from_value(value).map_err(|err| BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("Invalid ai.camera_frame_entity params: {err}"),
            data: None,
        })?,
        None => {
            return Err(BrpError {
                code: error_codes::INVALID_PARAMS,
                message: "Missing params for ai.camera_frame_entity".into(),
                data: None,
            });
        }
    };

    let (min_pt, max_pt) = compute_hierarchy_world_bounds(world, parsed.entity)
        .ok_or_else(|| BrpError::entity_not_found(parsed.entity))?;
    let center = (min_pt + max_pt) * 0.5;
    let radius = ((max_pt - min_pt) * 0.5).length().max(0.1);

    let (camera_entity, is_inspect) =
        resolve_or_spawn_camera(world, parsed.camera, parsed.use_inspect_camera)?;

    let fov_y = world
        .get_entity(camera_entity)
        .ok()
        .and_then(|er| er.get::<Projection>())
        .and_then(|proj| match proj {
            Projection::Perspective(p) => Some(p.fov),
            _ => None,
        })
        .unwrap_or(core::f32::consts::FRAC_PI_4);
    let aspect = world
        .get_entity(camera_entity)
        .ok()
        .and_then(|er| er.get::<Camera>())
        .and_then(Camera::logical_viewport_size)
        .map(|sz| if sz.y > 0.0 { sz.x / sz.y } else { 16.0 / 9.0 })
        .unwrap_or(16.0 / 9.0);

    let half_v = (fov_y * 0.5).max(0.1);
    let half_h = (half_v.tan() * aspect).atan().max(0.1);
    let limiting_half_fov = half_v.min(half_h);
    let distance = (radius / limiting_half_fov.sin()) * parsed.padding.max(1.0);

    let position = center + orbit_offset(parsed.yaw_deg, parsed.pitch_deg, distance);
    let tf = safe_looking_at(position, center, None);

    if let Ok(mut em) = world.get_entity_mut(camera_entity) {
        em.insert(tf);
    }

    serde_json::to_value(AiCameraResponse {
        camera: camera_entity,
        is_inspect_camera: is_inspect,
        position: tf.translation.to_array(),
        rotation: tf.rotation.to_array(),
        target: Some(center.to_array()),
        distance: Some(distance),
    })
    .map_err(BrpError::internal)
}

/// Handles `ai.camera_restore` BRP requests by despawning [`AiInspectCamera`] and re-activating
/// the game cameras that were temporarily paused.
pub fn process_ai_camera_restore_request(
    In(_params): In<Option<Value>>,
    world: &mut World,
) -> BrpResult {
    let Some(mut saved) = world.get_resource_mut::<SavedGameCameras>() else {
        return Ok(serde_json::json!({ "restored": 0 }));
    };
    let inspect = saved.inspect_camera.take();
    let deactivated = core::mem::take(&mut saved.deactivated_cameras);

    if let Some(inspect_entity) = inspect
        && world.get_entity(inspect_entity).is_ok()
    {
        world.despawn(inspect_entity);
    }

    let mut restored = 0usize;
    for cam_entity in deactivated {
        if let Ok(mut em) = world.get_entity_mut(cam_entity)
            && let Some(mut cam) = em.get_mut::<Camera>()
        {
            cam.is_active = true;
            restored += 1;
        }
    }

    Ok(serde_json::json!({ "restored": restored }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbit_offset_matches_cardinal_angles() {
        let front = orbit_offset(0.0, 0.0, 10.0);
        assert!((front - Vec3::new(0.0, 0.0, 10.0)).length() < 1e-4);

        let right = orbit_offset(90.0, 0.0, 10.0);
        assert!((right - Vec3::new(10.0, 0.0, 0.0)).length() < 1e-4);
    }
}
