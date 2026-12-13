//! DPI-aware 3D/2D spatial and UI layout snapshots (`ai.spatial_snapshot`).

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use bevy_camera::Camera;
use bevy_camera::primitives::{Aabb, Frustum};
use bevy_camera::visibility::{InheritedVisibility, ViewVisibility};
use bevy_diagnostic::FrameCount;
use bevy_ecs::entity::Entity;
use bevy_ecs::name::Name;
use bevy_ecs::system::In;
use bevy_ecs::world::World;
use bevy_math::{Vec3, Vec3A};
use bevy_remote::{BrpError, BrpResult, error_codes};
use bevy_time::Time;
use bevy_transform::components::GlobalTransform;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "ui")]
use bevy_text::TextSpan;
#[cfg(feature = "ui")]
use bevy_ui::{ComputedNode, UiGlobalTransform, widget::Text};

/// BRP method name for capturing a spatial + UI snapshot (`ai.spatial_snapshot`).
pub const BRP_AI_SPATIAL_SNAPSHOT_METHOD: &str = "ai.spatial_snapshot";

const DEFAULT_ENTITY_LIMIT: usize = 30;
const DEFAULT_UI_LIMIT: usize = 50;

/// Parameters for `ai.spatial_snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSpatialSnapshotParams {
    /// Camera entity to project from (defaults to highest-order active [`Camera`]).
    pub camera: Option<Entity>,
    /// Include 3D/2D scene entities (default `true`).
    pub include_entities: bool,
    /// Include UI layout nodes (default `true`).
    pub include_ui: bool,
    /// Only include entities that have a [`Name`] component (default `false`; named entities are always prioritized first).
    pub named_only: bool,
    /// Only include entities intersecting the selected camera's frustum (default `false`).
    pub visible_only: bool,
    /// Case-insensitive substring filter on entity [`Name`].
    pub name_filter: Option<String>,
    /// Maximum number of 3D/2D entities returned (default `30`).
    pub limit: usize,
    /// Maximum number of UI nodes returned (default `50`).
    pub ui_limit: usize,
}

impl Default for AiSpatialSnapshotParams {
    fn default() -> Self {
        Self {
            camera: None,
            include_entities: true,
            include_ui: true,
            named_only: false,
            visible_only: false,
            name_filter: None,
            limit: DEFAULT_ENTITY_LIMIT,
            ui_limit: DEFAULT_UI_LIMIT,
        }
    }
}

/// Snapshot of the selected camera and its viewport coordinate spaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraSnapshot {
    /// Camera entity ID.
    pub entity: Entity,
    /// Optional entity [`Name`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// World-space position `[x, y, z]`.
    pub position: [f32; 3],
    /// World-space rotation quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// World-space forward unit vector.
    pub forward: [f32; 3],
    /// World-space up unit vector.
    pub up: [f32; 3],
    /// Logical viewport size `[width, height]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_viewport_size: Option<[f32; 2]>,
    /// Physical viewport size `[width, height]` in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical_viewport_size: Option<[u32; 2]>,
    /// Viewport physical origin `[x, y]` in pixels.
    pub viewport_origin_physical: [u32; 2],
    /// DPI scale factor (`physical / logical`).
    pub scale_factor: f32,
    /// Whether the camera is currently active.
    pub is_active: bool,
}

/// Axis-aligned bounding box in world space.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldAabbInfo {
    /// Minimum world corner `[x, y, z]`.
    pub min: [f32; 3],
    /// Maximum world corner `[x, y, z]`.
    pub max: [f32; 3],
}

/// Spatial info for a single 3D/2D entity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntitySpatialInfo {
    /// Entity ID.
    pub entity: Entity,
    /// Optional entity [`Name`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// World-space translation `[x, y, z]`.
    pub translation: [f32; 3],
    /// World-space rotation quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// World-space scale `[x, y, z]`.
    pub scale: [f32; 3],
    /// World-space AABB computed from all 8 transformed corners of [`Aabb`], if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world_aabb: Option<WorldAabbInfo>,
    /// Projected logical viewport coordinates `[x, y, depth]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_pos_logical: Option<[f32; 3]>,
    /// Projected physical pixel coordinates `[x, y]` (matching `input.click` coordinates).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_pos_physical: Option<[f32; 2]>,
    /// True if projected center falls inside the camera viewport with positive depth.
    pub in_viewport: bool,
    /// Value of [`InheritedVisibility`], if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inherited_visible: Option<bool>,
    /// Value of [`ViewVisibility`] (aggregated across all cameras/views), if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub any_view_visible: Option<bool>,
    /// True when the entity's AABB (or origin) intersects the selected camera's [`Frustum`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_camera_frustum: Option<bool>,
}

/// Physical pixel rectangle for a UI node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiRectPhysical {
    /// Top-left X in physical pixels.
    pub x: f32,
    /// Top-left Y in physical pixels.
    pub y: f32,
    /// Width in physical pixels.
    pub width: f32,
    /// Height in physical pixels.
    pub height: f32,
}

/// Spatial info for a UI layout node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiNodeSpatialInfo {
    /// UI node entity ID.
    pub entity: Entity,
    /// Optional entity [`Name`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Physical bounding rectangle (origin top-left).
    pub rect_physical: UiRectPhysical,
    /// Physical center `[x, y]` suitable for `input.click`.
    pub center_physical: [f32; 2],
    /// Whether the UI node is visible in the hierarchy.
    pub visible: bool,
    /// Text content from [`Text`] (if present).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Response for `ai.spatial_snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSpatialSnapshotResponse {
    /// Frame count at snapshot time.
    pub frame: u32,
    /// Elapsed time in seconds.
    pub elapsed_secs: f64,
    /// Total count of entities with [`GlobalTransform`] in the world.
    pub total_spatial_entities: usize,
    /// Selected camera info, if a camera exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraSnapshot>,
    /// Captured 3D/2D entities (truncated to `limit`, named entities prioritized).
    pub entities: Vec<EntitySpatialInfo>,
    /// Captured UI nodes (truncated to `ui_limit`).
    pub ui_nodes: Vec<UiNodeSpatialInfo>,
}

/// Transforms all 8 corners of a local [`Aabb`] by `transform` to produce an exact world AABB.
pub fn compute_world_aabb(aabb: &Aabb, transform: &GlobalTransform) -> Option<WorldAabbInfo> {
    let affine = transform.affine();
    let c = aabb.center;
    let h = aabb.half_extents;
    let mut min_pt = Vec3::splat(f32::INFINITY);
    let mut max_pt = Vec3::splat(f32::NEG_INFINITY);
    let mut valid = false;

    for sx in [-1.0_f32, 1.0] {
        for sy in [-1.0_f32, 1.0] {
            for sz in [-1.0_f32, 1.0] {
                let corner = c + Vec3A::new(h.x * sx, h.y * sy, h.z * sz);
                let world_pt: Vec3 = affine.transform_point3a(corner).into();
                if world_pt.is_finite() {
                    min_pt = min_pt.min(world_pt);
                    max_pt = max_pt.max(world_pt);
                    valid = true;
                }
            }
        }
    }

    valid.then_some(WorldAabbInfo {
        min: min_pt.to_array(),
        max: max_pt.to_array(),
    })
}

fn select_camera(
    world: &mut World,
    requested: Option<Entity>,
) -> Result<Option<(Entity, Camera, GlobalTransform, Option<Frustum>, Option<String>)>, BrpError> {
    if let Some(entity) = requested {
        let Ok(er) = world.get_entity(entity) else {
            return Err(BrpError::entity_not_found(entity));
        };
        let Some(cam) = er.get::<Camera>().cloned() else {
            return Err(BrpError::component_not_present(
                "bevy_camera::Camera",
                entity,
            ));
        };
        let Some(gt) = er.get::<GlobalTransform>().copied() else {
            return Err(BrpError::component_not_present(
                "bevy_transform::components::global_transform::GlobalTransform",
                entity,
            ));
        };
        let frustum = er.get::<Frustum>().copied();
        let name = er.get::<Name>().map(|n| n.as_str().to_string());
        return Ok(Some((entity, cam, gt, frustum, name)));
    }

    let mut q = world.query::<(
        Entity,
        &Camera,
        &GlobalTransform,
        Option<&Frustum>,
        Option<&Name>,
    )>();
    let best = q
        .iter(world)
        .filter(|(_, cam, _, _, _)| cam.is_active)
        .max_by_key(|(_, cam, _, _, _)| cam.order)
        .map(|(e, cam, gt, f, n)| (e, cam.clone(), *gt, f.copied(), n.map(|n| n.as_str().to_string())));
    Ok(best)
}

/// Handles `ai.spatial_snapshot` BRP requests.
pub fn process_ai_spatial_snapshot_request(
    In(params): In<Option<Value>>,
    world: &mut World,
) -> BrpResult {
    let parsed: AiSpatialSnapshotParams = match params {
        None | Some(Value::Null) => AiSpatialSnapshotParams::default(),
        Some(value) => serde_json::from_value(value).map_err(|err| BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("Invalid ai.spatial_snapshot params: {err}"),
            data: None,
        })?,
    };

    let frame = world
        .get_resource::<FrameCount>()
        .map(|f| f.0)
        .unwrap_or(0);
    let elapsed_secs = world
        .get_resource::<Time>()
        .map(|t| t.elapsed_secs_f64())
        .unwrap_or(0.0);

    let selected_cam = select_camera(world, parsed.camera)?;
    let (camera_snapshot, scale_factor, viewport_origin, logical_size) =
        if let Some((cam_entity, ref cam, cam_gt, _, ref cam_name)) = selected_cam {
            let logical = cam.logical_viewport_size();
            let physical = cam.physical_viewport_size();
            let origin = cam
                .physical_viewport_rect()
                .map(|r| [r.min.x, r.min.y])
                .unwrap_or([0, 0]);
            let sf = match (logical, physical) {
                (Some(l), Some(p)) if l.x > 0.0 => p.x as f32 / l.x,
                _ => 1.0,
            };
            let (_, rot, pos) = cam_gt.to_scale_rotation_translation();
            let forward: Vec3 = cam_gt.forward().into();
            let up: Vec3 = cam_gt.up().into();
            (
                Some(CameraSnapshot {
                    entity: cam_entity,
                    name: cam_name.clone(),
                    position: pos.to_array(),
                    rotation: rot.to_array(),
                    forward: forward.to_array(),
                    up: up.to_array(),
                    logical_viewport_size: logical.map(|v| [v.x, v.y]),
                    physical_viewport_size: physical.map(|v| [v.x, v.y]),
                    viewport_origin_physical: origin,
                    scale_factor: sf,
                    is_active: cam.is_active,
                }),
                sf,
                origin,
                logical,
            )
        } else {
            (None, 1.0, [0, 0], None)
        };

    let name_filter = parsed.name_filter.as_deref().map(str::to_ascii_lowercase);
    let mut total_spatial_entities = 0usize;
    let mut entities = Vec::new();

    if parsed.include_entities {
        let mut q = world.query::<(
            Entity,
            &GlobalTransform,
            Option<&Name>,
            Option<&Aabb>,
            Option<&InheritedVisibility>,
            Option<&ViewVisibility>,
        )>();

        for (entity, gt, name, aabb, inherited_vis, view_vis) in q.iter(world) {
            total_spatial_entities += 1;

            if selected_cam.as_ref().is_some_and(|(ce, _, _, _, _)| *ce == entity) {
                continue;
            }
            let name_str = name.map(|n| n.as_str().to_string());
            if parsed.named_only && name_str.is_none() {
                continue;
            }
            if let Some(ref needle) = name_filter {
                let matches = name_str
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(needle));
                if !matches {
                    continue;
                }
            }

            let (scale, rotation, translation) = gt.to_scale_rotation_translation();
            let world_aabb = aabb.and_then(|a| compute_world_aabb(a, gt));

            let (screen_pos_logical, screen_pos_physical, in_viewport, in_camera_frustum) =
                if let Some((_, ref cam, cam_gt, frustum, _)) = selected_cam {
                    let proj = cam.world_to_viewport_with_depth(&cam_gt, translation).ok();
                    let (logical_arr, physical_arr, inside) = match proj {
                        Some(p) => {
                            let inside = p.z > 0.0
                                && logical_size.is_some_and(|sz| {
                                    p.x >= 0.0 && p.x <= sz.x && p.y >= 0.0 && p.y <= sz.y
                                });
                            let px = viewport_origin[0] as f32 + p.x * scale_factor;
                            let py = viewport_origin[1] as f32 + p.y * scale_factor;
                            (Some([p.x, p.y, p.z]), Some([px, py]), inside)
                        }
                        None => (None, None, false),
                    };
                    let frustum_hit = frustum.map(|f| match aabb {
                        Some(a) => f.intersects_obb(a, &gt.affine(), true, true),
                        None => inside,
                    });
                    (logical_arr, physical_arr, inside, frustum_hit)
                } else {
                    (None, None, false, None)
                };

            if parsed.visible_only && in_camera_frustum != Some(true) && !in_viewport {
                continue;
            }

            entities.push(EntitySpatialInfo {
                entity,
                name: name_str,
                translation: translation.to_array(),
                rotation: rotation.to_array(),
                scale: scale.to_array(),
                world_aabb,
                screen_pos_logical,
                screen_pos_physical,
                in_viewport,
                inherited_visible: inherited_vis.map(|v| v.get()),
                any_view_visible: view_vis.map(|v| v.get()),
                in_camera_frustum,
            });
        }

        // Prioritize named entities and visible entities first before truncating to limit.
        entities.sort_by_key(|e| (e.name.is_none(), !e.in_viewport, e.entity.index_u32()));
        entities.truncate(parsed.limit);
    }

    let mut ui_nodes = Vec::new();
    #[cfg(feature = "ui")]
    if parsed.include_ui {
        let mut q = world.query::<(
            Entity,
            &ComputedNode,
            &UiGlobalTransform,
            Option<&Name>,
            Option<&InheritedVisibility>,
            Option<&Text>,
            Option<&TextSpan>,
        )>();
        for (entity, computed, ui_gt, name, inherited_vis, text, span) in q.iter(world) {
            let size = computed.size();
            if size.x <= 0.0 && size.y <= 0.0 {
                continue;
            }
            let name_str = name.map(|n| n.as_str().to_string());
            if let Some(ref needle) = name_filter {
                let matches = name_str
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(needle));
                if !matches {
                    continue;
                }
            }
            let center = ui_gt.translation;
            let top_left = center - size * 0.5;
            let text_str = text
                .map(|t| t.0.clone())
                .or_else(|| span.map(|s| s.0.clone()));
            let visible = inherited_vis.map(|v| v.get()).unwrap_or(true);

            if parsed.visible_only && !visible {
                continue;
            }

            ui_nodes.push(UiNodeSpatialInfo {
                entity,
                name: name_str,
                rect_physical: UiRectPhysical {
                    x: top_left.x,
                    y: top_left.y,
                    width: size.x,
                    height: size.y,
                },
                center_physical: [center.x, center.y],
                visible,
                text: text_str,
            });
        }
        ui_nodes.sort_by_key(|n| (n.name.is_none() && n.text.is_none(), n.entity.index_u32()));
        ui_nodes.truncate(parsed.ui_limit);
    }

    serde_json::to_value(AiSpatialSnapshotResponse {
        frame,
        elapsed_secs,
        total_spatial_entities,
        camera: camera_snapshot,
        entities,
        ui_nodes,
    })
    .map_err(BrpError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_math::Quat;
    use bevy_transform::components::Transform;

    #[test]
    fn world_aabb_handles_rotation_and_scale() {
        let local = Aabb::from_min_max(Vec3::splat(-1.0), Vec3::splat(1.0));
        let tf = Transform {
            translation: Vec3::new(10.0, 0.0, 0.0),
            rotation: Quat::from_rotation_y(core::f32::consts::FRAC_PI_4),
            scale: Vec3::splat(2.0),
        };
        let gt = GlobalTransform::from(tf);
        let world_aabb = compute_world_aabb(&local, &gt).unwrap();
        let expected_half_xz = 2.0 * core::f32::consts::SQRT_2;
        assert!((world_aabb.min[0] - (10.0 - expected_half_xz)).abs() < 1e-3);
        assert!((world_aabb.max[0] - (10.0 + expected_half_xz)).abs() < 1e-3);
        assert!((world_aabb.min[1] - (-2.0)).abs() < 1e-3);
        assert!((world_aabb.max[1] - 2.0).abs() < 1e-3);
    }
}
