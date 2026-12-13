//! Serialized, worker-offloaded GPU screenshot capture (`ai.screenshot`) with frame health stats.

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use bevy_camera::{Camera, RenderTarget};
use bevy_color::{ColorToPacked, LinearRgba, Srgba};
use bevy_diagnostic::FrameCount;
use bevy_ecs::entity::Entity;
use bevy_ecs::observer::On;
use bevy_ecs::resource::Resource;
use bevy_ecs::system::{In, Res};
use bevy_ecs::world::World;
use bevy_platform::collections::HashMap;
use bevy_remote::{BrpError, BrpResponder, BrpResult, error_codes};
use bevy_render::view::screenshot::{Screenshot, ScreenshotCaptured};
use bevy_tasks::AsyncComputeTaskPool;
use bevy_window::WindowRef;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage, imageops::FilterType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::AiHarnessConfig;

/// BRP method name for capturing a screenshot (`ai.screenshot`).
pub const BRP_AI_SCREENSHOT_METHOD: &str = "ai.screenshot";

const DEFAULT_TIMEOUT_FRAMES: u32 = 180;
static NEXT_SHOT_ID: AtomicU64 = AtomicU64::new(1);

/// Parameters for `ai.screenshot`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AiScreenshotParams {
    /// Destination `.png` path. Auto-generated in `AiHarnessConfig::screenshot_dir` if omitted.
    pub path: Option<PathBuf>,
    /// Specific window entity to capture.
    pub window: Option<Entity>,
    /// Specific camera entity whose [`RenderTarget`] will be captured.
    pub camera: Option<Entity>,
    /// Optional maximum width (preserves aspect ratio).
    pub max_width: Option<u32>,
    /// Optional maximum height (preserves aspect ratio).
    pub max_height: Option<u32>,
    /// Maximum number of frames to wait before timing out (default `180`).
    pub timeout_frames: Option<u32>,
}

/// Frame health metrics computed on the captured RGB pixels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiFrameStats {
    /// Mean normalized luminance (`0.0..=1.0`).
    pub mean_luma: f32,
    /// Standard deviation of normalized luminance.
    pub std_dev_luma: f32,
    /// Fraction of pixels near pure black (`luma < 0.01`).
    pub near_black_pct: f32,
    /// Fraction of pixels near pure white (`luma > 0.99`).
    pub near_white_pct: f32,
    /// True when pixel luminance variance is essentially zero.
    pub is_uniform: bool,
    /// Advisory flag: true when frame is uniform or >99.5% pure black.
    pub is_blank_candidate: bool,
}

/// Response for `ai.screenshot`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiScreenshotResponse {
    /// Absolute path to the saved PNG file on disk.
    pub path: String,
    /// Width of the saved image in pixels.
    pub width: u32,
    /// Height of the saved image in pixels.
    pub height: u32,
    /// Frame number when the capture completed.
    pub frame: u32,
    /// Number of active cameras sharing this render target (discloses multi-camera compositing).
    pub cameras_on_target: usize,
    /// Frame health statistics.
    pub stats: AiFrameStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TargetKey {
    PrimaryWindow,
    Window(Entity),
    Image(bevy_asset::AssetId<bevy_image::Image>),
}

struct QueuedScreenshot {
    target_key: TargetKey,
    target: RenderTarget,
    cameras_on_target: usize,
    output_path: PathBuf,
    max_width: Option<u32>,
    max_height: Option<u32>,
    deadline_frame: u32,
    responder: BrpResponder,
}

struct ActiveScreenshot {
    screenshot_entity: Entity,
    deadline_frame: u32,
    slot: Arc<Mutex<Option<BrpResponder>>>,
}

/// Per-target serialized screenshot queue so concurrent captures never get dropped by `bevy_render`.
#[derive(Resource, Default)]
pub(crate) struct ScreenshotCoordinator {
    in_flight: HashMap<TargetKey, ActiveScreenshot>,
    queued: HashMap<TargetKey, VecDeque<QueuedScreenshot>>,
}

/// Handles `ai.screenshot` deferred BRP requests.
pub fn process_ai_screenshot_request(
    In((params, responder)): In<(Option<Value>, BrpResponder)>,
    world: &mut World,
) {
    let parsed: AiScreenshotParams = match params {
        None | Some(Value::Null) => AiScreenshotParams::default(),
        Some(value) => match serde_json::from_value(value) {
            Ok(p) => p,
            Err(err) => {
                responder.respond(Err(BrpError {
                    code: error_codes::INVALID_PARAMS,
                    message: format!("Invalid ai.screenshot params: {err}"),
                    data: None,
                }));
                return;
            }
        },
    };

    let (target_key, target) = match resolve_target(world, parsed.window, parsed.camera) {
        Ok(resolved) => resolved,
        Err(err) => {
            responder.respond(Err(err));
            return;
        }
    };

    let cameras_on_target = count_cameras_for_target(world, &target_key);
    let output_path = resolve_output_path(world, parsed.path);
    let current_frame = world
        .get_resource::<FrameCount>()
        .map(|f| f.0)
        .unwrap_or(0);
    let deadline_frame =
        current_frame.saturating_add(parsed.timeout_frames.unwrap_or(DEFAULT_TIMEOUT_FRAMES));

    let req = QueuedScreenshot {
        target_key: target_key.clone(),
        target,
        cameras_on_target,
        output_path,
        max_width: parsed.max_width,
        max_height: parsed.max_height,
        deadline_frame,
        responder,
    };

    world
        .get_resource_or_init::<ScreenshotCoordinator>()
        .queued
        .entry(target_key)
        .or_default()
        .push_back(req);
}

fn resolve_target(
    world: &World,
    window: Option<Entity>,
    camera: Option<Entity>,
) -> Result<(TargetKey, RenderTarget), BrpError> {
    if let (Some(_), Some(_)) = (window, camera) {
        return Err(BrpError {
            code: error_codes::INVALID_PARAMS,
            message: "Specify either `window` or `camera`, not both".into(),
            data: None,
        });
    }

    if let Some(window_entity) = window {
        return Ok((
            TargetKey::Window(window_entity),
            RenderTarget::Window(WindowRef::Entity(window_entity)),
        ));
    }

    if let Some(camera_entity) = camera {
        let Ok(entity_ref) = world.get_entity(camera_entity) else {
            return Err(BrpError::entity_not_found(camera_entity));
        };
        if !entity_ref.contains::<Camera>() {
            return Err(BrpError::component_not_present(
                "bevy_camera::Camera",
                camera_entity,
            ));
        }
        let target = entity_ref
            .get::<RenderTarget>()
            .cloned()
            .unwrap_or(RenderTarget::Window(WindowRef::Primary));
        return target_to_key(target);
    }

    Ok((
        TargetKey::PrimaryWindow,
        RenderTarget::Window(WindowRef::Primary),
    ))
}

fn target_to_key(target: RenderTarget) -> Result<(TargetKey, RenderTarget), BrpError> {
    match &target {
        RenderTarget::Window(WindowRef::Primary) => Ok((TargetKey::PrimaryWindow, target)),
        RenderTarget::Window(WindowRef::Entity(e)) => Ok((TargetKey::Window(*e), target)),
        RenderTarget::Image(img_target) => Ok((TargetKey::Image(img_target.handle.id()), target)),
        _ => Err(BrpError::internal(
            "Unsupported RenderTarget variant for ai.screenshot",
        )),
    }
}

fn count_cameras_for_target(world: &World, key: &TargetKey) -> usize {
    let mut count = 0usize;
    for archetype in world.archetypes().iter() {
        for entity_ref in archetype.entities() {
            let Ok(er) = world.get_entity(entity_ref.id()) else {
                continue;
            };
            let Some(cam) = er.get::<Camera>() else {
                continue;
            };
            if !cam.is_active {
                continue;
            }
            let target = er
                .get::<RenderTarget>()
                .cloned()
                .unwrap_or(RenderTarget::Window(WindowRef::Primary));
            if let Ok((cam_key, _)) = target_to_key(target)
                && &cam_key == key
            {
                count += 1;
            }
        }
    }
    count
}

fn resolve_output_path(world: &World, explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit {
        return path;
    }
    let dir = world
        .get_resource::<AiHarnessConfig>()
        .map(|cfg| cfg.screenshot_dir.clone())
        .unwrap_or_else(|| std::env::temp_dir().join("bevy_ai_screenshots"));
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = NEXT_SHOT_ID.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("shot-{ts}-{seq}.png"))
}

/// System run in `RemoteLast` to pump the per-target screenshot queue and enforce deadlines.
pub(crate) fn drive_screenshot_queue(world: &mut World) {
    if !world.contains_resource::<ScreenshotCoordinator>() {
        return;
    }

    let current_frame = world
        .get_resource::<FrameCount>()
        .map(|f| f.0)
        .unwrap_or(0);

    // 1. Prune finished, disconnected, or timed-out in-flight screenshots.
    let mut expired_keys = Vec::new();
    let mut despawn_entities = Vec::new();
    {
        let coord = world.resource::<ScreenshotCoordinator>();
        for (key, active) in &coord.in_flight {
            let slot_taken = active.slot.lock().map(|g| g.is_none()).unwrap_or(true);
            let client_closed = active
                .slot
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(BrpResponder::is_closed))
                .unwrap_or(false);
            let timed_out = current_frame >= active.deadline_frame;
            if slot_taken || client_closed || timed_out {
                expired_keys.push((key.clone(), slot_taken, client_closed, timed_out));
            }
        }
    }

    for (key, slot_taken, _client_closed, timed_out) in expired_keys {
        let active = world
            .resource_mut::<ScreenshotCoordinator>()
            .in_flight
            .remove(&key);
        if let Some(active) = active {
            if !slot_taken {
                despawn_entities.push(active.screenshot_entity);
                if let Ok(mut guard) = active.slot.lock()
                    && let Some(responder) = guard.take()
                    && !responder.is_closed()
                    && timed_out
                {
                    responder.respond(Err(BrpError::internal(format!(
                        "Screenshot timed out after waiting until frame {current_frame}"
                    ))));
                }
            }
        }
    }

    for entity in despawn_entities {
        if world.get_entity(entity).is_ok() {
            world.despawn(entity);
        }
    }

    // 2. Start the next queued request for every idle target.
    let mut to_start = Vec::new();
    {
        let mut coord = world.resource_mut::<ScreenshotCoordinator>();
        let idle_keys: Vec<TargetKey> = coord
            .queued
            .keys()
            .filter(|k| !coord.in_flight.contains_key(*k))
            .cloned()
            .collect();

        for key in idle_keys {
            if let Some(queue) = coord.queued.get_mut(&key) {
                while let Some(req) = queue.pop_front() {
                    if req.responder.is_closed() {
                        continue;
                    }
                    to_start.push(req);
                    break;
                }
            }
        }
        coord.queued.retain(|_, q| !q.is_empty());
    }

    for req in to_start {
        let key = req.target_key.clone();
        let output_path = req.output_path.clone();
        let max_width = req.max_width;
        let max_height = req.max_height;
        let cameras_on_target = req.cameras_on_target;
        let deadline_frame = req.deadline_frame;
        let target = req.target.clone();
        let slot = Arc::new(Mutex::new(Some(req.responder)));
        let observer_slot = slot.clone();

        let screenshot_entity = world
            .spawn(Screenshot(target))
            .observe(
                move |captured: On<ScreenshotCaptured>, frame_count: Option<Res<FrameCount>>| {
                    let responder = observer_slot
                        .lock()
                        .ok()
                        .and_then(|mut guard| guard.take());
                    let Some(responder) = responder else {
                        return;
                    };
                    if responder.is_closed() {
                        return;
                    }

                    let frame = frame_count.map(|f| f.0).unwrap_or(0);
                    let image = captured.image.clone();
                    let path = output_path.clone();

                    AsyncComputeTaskPool::get()
                        .spawn(async move {
                            let result = encode_and_save_screenshot(
                                image,
                                path,
                                max_width,
                                max_height,
                                frame,
                                cameras_on_target,
                            );
                            responder.respond(result);
                        })
                        .detach();
                },
            )
            .id();

        world.resource_mut::<ScreenshotCoordinator>().in_flight.insert(
            key,
            ActiveScreenshot {
                screenshot_entity,
                deadline_frame,
                slot,
            },
        );
    }
}

fn encode_and_save_screenshot(
    image: bevy_image::Image,
    path: PathBuf,
    max_width: Option<u32>,
    max_height: Option<u32>,
    frame: u32,
    cameras_on_target: usize,
) -> BrpResult {
    let dyn_img = image
        .try_into_dynamic()
        .map_err(|err| BrpError::internal(format!("Failed to convert screenshot image: {err}")))?;

    let mut rgb = to_canonical_rgb8(dyn_img);
    if max_width.is_some() || max_height.is_some() {
        let (w, h) = rgb.dimensions();
        let mw = max_width.unwrap_or(w).max(1);
        let mh = max_height.unwrap_or(h).max(1);
        if w > mw || h > mh {
            let resized = DynamicImage::ImageRgb8(rgb).resize(mw, mh, FilterType::Triangle);
            rgb = resized.to_rgb8();
        }
    }

    let stats = compute_frame_stats(&rgb);
    let (width, height) = rgb.dimensions();

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| {
            BrpError::internal(format!(
                "Failed to create screenshot directory {}: {err}",
                parent.display()
            ))
        })?;
    }

    let tmp_path = path.with_extension("png.tmp");
    rgb.save_with_format(&tmp_path, ImageFormat::Png)
        .map_err(|err| {
            BrpError::internal(format!(
                "Failed to write screenshot PNG {}: {err}",
                tmp_path.display()
            ))
        })?;
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::rename(&tmp_path, &path).map_err(|err| {
        BrpError::internal(format!(
            "Failed to finalize screenshot {}: {err}",
            path.display()
        ))
    })?;

    let abs_path = std::fs::canonicalize(&path).unwrap_or(path);
    let clean_path = strip_windows_verbatim_prefix(&abs_path);

    serde_json::to_value(AiScreenshotResponse {
        path: clean_path,
        width,
        height,
        frame,
        cameras_on_target,
        stats,
    })
    .map_err(BrpError::internal)
}

fn strip_windows_verbatim_prefix(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn to_canonical_rgb8(dyn_img: DynamicImage) -> RgbImage {
    match dyn_img {
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_) => {
            let rgb32 = dyn_img.into_rgb32f();
            RgbImage::from_fn(rgb32.width(), rgb32.height(), |x, y| {
                let [r, g, b] = rgb32.get_pixel(x, y).0;
                let clean = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
                Rgb(
                    Srgba::from(LinearRgba::rgb(clean(r), clean(g), clean(b)))
                        .to_u8_array_no_alpha(),
                )
            })
        }
        other => other.to_rgb8(),
    }
}

/// Computes frame health metrics (`mean_luma`, `std_dev_luma`, `is_blank_candidate`) on an RGB8 image.
pub fn compute_frame_stats(rgb: &RgbImage) -> AiFrameStats {
    let total = (rgb.width() as usize) * (rgb.height() as usize);
    if total == 0 {
        return AiFrameStats {
            mean_luma: 0.0,
            std_dev_luma: 0.0,
            near_black_pct: 1.0,
            near_white_pct: 0.0,
            is_uniform: true,
            is_blank_candidate: true,
        };
    }

    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut near_black = 0usize;
    let mut near_white = 0usize;

    for pixel in rgb.pixels() {
        let [r, g, b] = pixel.0;
        let luma = (0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)) / 255.0;
        sum += luma;
        sum_sq += luma * luma;
        if luma < 0.01 {
            near_black += 1;
        } else if luma > 0.99 {
            near_white += 1;
        }
    }

    let n = total as f64;
    let mean = sum / n;
    let variance = (sum_sq / n - mean * mean).max(0.0);
    let std_dev = variance.sqrt();
    let near_black_pct = (near_black as f64 / n) as f32;
    let near_white_pct = (near_white as f64 / n) as f32;
    let is_uniform = std_dev < 0.002;
    let is_blank_candidate = is_uniform || near_black_pct > 0.995;

    AiFrameStats {
        mean_luma: mean as f32,
        std_dev_luma: std_dev as f32,
        near_black_pct,
        near_white_pct,
        is_uniform,
        is_blank_candidate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_stats_detects_blank_vs_non_blank() {
        let black = RgbImage::from_pixel(16, 16, Rgb([0, 0, 0]));
        let black_stats = compute_frame_stats(&black);
        assert!(black_stats.is_uniform);
        assert!(black_stats.is_blank_candidate);
        assert!(black_stats.near_black_pct > 0.99);

        let mut checkerboard = RgbImage::new(16, 16);
        for (x, y, p) in checkerboard.enumerate_pixels_mut() {
            *p = if (x + y) % 2 == 0 {
                Rgb([20, 40, 60])
            } else {
                Rgb([200, 180, 160])
            };
        }
        let cb_stats = compute_frame_stats(&checkerboard);
        assert!(!cb_stats.is_uniform);
        assert!(!cb_stats.is_blank_candidate);
        assert!(cb_stats.std_dev_luma > 0.2);
    }
}
