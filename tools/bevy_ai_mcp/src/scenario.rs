//! Visual diffing, 2x2 contact sheet stitching, semantic selectors, condition waits,
//! and declarative multi-step scenario execution.

use anyhow::{Context, Result, anyhow, bail};
use image::{ImageFormat, Rgb, RgbImage, imageops};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::session::SessionManager;

/// Result of comparing two PNG screenshots pixel-by-pixel.
#[derive(Debug, Clone, Serialize)]
pub struct ImageDiffResult {
    pub baseline_path: String,
    pub actual_path: String,
    pub width: u32,
    pub height: u32,
    pub dimensions_match: bool,
    pub mean_abs_diff: f32,
    pub diff_pixel_pct: f32,
    pub max_channel_diff: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_image_path: Option<String>,
}

/// Compares two PNG files and optionally writes a highlighted visual diff PNG.
pub fn diff_images(
    baseline_path: &Path,
    actual_path: &Path,
    pixel_threshold: u8,
    save_diff_path: Option<&Path>,
) -> Result<ImageDiffResult> {
    let base = image::open(baseline_path)
        .with_context(|| format!("Failed to open baseline image {}", baseline_path.display()))?
        .to_rgb8();
    let act = image::open(actual_path)
        .with_context(|| format!("Failed to open actual image {}", actual_path.display()))?
        .to_rgb8();

    let (bw, bh) = base.dimensions();
    let (aw, ah) = act.dimensions();
    let dimensions_match = bw == aw && bh == ah;

    let act_aligned = if dimensions_match {
        act
    } else {
        imageops::resize(&act, bw, bh, imageops::FilterType::Triangle)
    };

    let total = (bw as usize) * (bh as usize);
    let mut sum_diff = 0u64;
    let mut diff_pixels = 0usize;
    let mut max_ch = 0u8;
    let mut diff_img = save_diff_path.map(|_| RgbImage::new(bw, bh));

    for (x, y, bp) in base.enumerate_pixels() {
        let ap = act_aligned.get_pixel(x, y);
        let dr = bp[0].abs_diff(ap[0]);
        let dg = bp[1].abs_diff(ap[1]);
        let db = bp[2].abs_diff(ap[2]);
        let m = dr.max(dg).max(db);
        max_ch = max_ch.max(m);
        sum_diff += u64::from(dr) + u64::from(dg) + u64::from(db);
        let changed = m > pixel_threshold;
        if changed {
            diff_pixels += 1;
        }
        if let Some(ref mut out) = diff_img {
            let px = if changed {
                Rgb([255, 40, 140])
            } else {
                Rgb([ap[0] / 3, ap[1] / 3, ap[2] / 3])
            };
            out.put_pixel(x, y, px);
        }
    }

    let diff_image_path = if let (Some(path), Some(img)) = (save_diff_path, diff_img) {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        img.save_with_format(path, ImageFormat::Png)?;
        Some(path.to_string_lossy().to_string())
    } else {
        None
    };

    let mean_abs_diff = if total > 0 {
        (sum_diff as f64 / (total as f64 * 3.0 * 255.0)) as f32
    } else {
        0.0
    };
    let diff_pixel_pct = if total > 0 {
        (diff_pixels as f64 / total as f64 * 100.0) as f32
    } else {
        0.0
    };

    Ok(ImageDiffResult {
        baseline_path: baseline_path.to_string_lossy().to_string(),
        actual_path: actual_path.to_string_lossy().to_string(),
        width: bw,
        height: bh,
        dimensions_match,
        mean_abs_diff,
        diff_pixel_pct,
        max_channel_diff: max_ch,
        diff_image_path,
    })
}

/// Stitches up to 4 rendered angle PNGs into a single 2x2 contact sheet PNG with thin dividers.
pub fn stitch_contact_sheet_2x2(images: &[PathBuf], output_path: &Path) -> Result<(u32, u32)> {
    if images.is_empty() {
        bail!("No angle screenshots provided to stitch_contact_sheet_2x2");
    }

    let loaded: Vec<RgbImage> = images
        .iter()
        .take(4)
        .map(|p| {
            image::open(p)
                .with_context(|| format!("Failed to open tile {}", p.display()))
                .map(|i| i.to_rgb8())
        })
        .collect::<Result<Vec<_>>>()?;

    let tile_w = loaded[0].width().min(640);
    let tile_h = loaded[0].height().min(480);
    let border = 4u32;
    let out_w = tile_w * 2 + border;
    let out_h = tile_h * 2 + border;
    let mut sheet = RgbImage::from_pixel(out_w, out_h, Rgb([36, 40, 48]));

    let offsets = [
        (0, 0),
        (tile_w + border, 0),
        (0, tile_h + border),
        (tile_w + border, tile_h + border),
    ];

    for (idx, tile) in loaded.iter().enumerate() {
        let resized = if tile.width() != tile_w || tile.height() != tile_h {
            imageops::resize(tile, tile_w, tile_h, imageops::FilterType::Triangle)
        } else {
            tile.clone()
        };
        let (ox, oy) = offsets[idx];
        imageops::overlay(&mut sheet, &resized, i64::from(ox), i64::from(oy));
    }

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    sheet.save_with_format(output_path, ImageFormat::Png)?;
    Ok((out_w, out_h))
}

/// Resolves a UI or 3D entity ID by exact [`Name`] using `ai.spatial_snapshot`.
pub fn resolve_entity_by_name(
    sessions: &SessionManager,
    session_id: Option<&str>,
    name: &str,
    ui_only: bool,
) -> Result<Value> {
    let snap = sessions.call_session_brp(
        session_id,
        "ai.spatial_snapshot",
        Some(json!({
            "name_filter": name,
            "include_entities": !ui_only,
            "include_ui": true,
            "limit": 50,
            "ui_limit": 50
        })),
        Duration::from_secs(10),
    )?;

    let mut matches = Vec::new();
    if let Some(ui) = snap.get("ui_nodes").and_then(Value::as_array) {
        for node in ui {
            if node.get("name").and_then(Value::as_str) == Some(name)
                && let Some(entity) = node.get("entity")
            {
                matches.push(entity.clone());
            }
        }
    }
    if !ui_only && matches.is_empty() {
        if let Some(entities) = snap.get("entities").and_then(Value::as_array) {
            for ent in entities {
                if ent.get("name").and_then(Value::as_str) == Some(name)
                    && let Some(entity) = ent.get("entity")
                {
                    matches.push(entity.clone());
                }
            }
        }
    }

    match matches.len() {
        0 => bail!("No entity found with exact Name `{name}`"),
        1 => Ok(matches.into_iter().next().unwrap()),
        n => bail!("Selector `{name}` is ambiguous ({n} matching entities)"),
    }
}

/// A single declarative scenario step.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScenarioStep {
    WaitFrames {
        frames: u32,
    },
    WaitUntil {
        #[serde(default)]
        entity_exists: Option<String>,
        #[serde(default)]
        text_contains: Option<String>,
        #[serde(default = "default_wait_timeout_ms")]
        timeout_ms: u64,
    },
    Click {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        entity: Option<Value>,
        #[serde(default)]
        window: Option<Value>,
        #[serde(default)]
        position: Option<[f32; 2]>,
        #[serde(default)]
        hold: Option<u32>,
    },
    Key {
        key_code: String,
        #[serde(default)]
        hold: Option<u32>,
        #[serde(default)]
        state: Option<String>,
    },
    Type {
        text: String,
    },
    CameraSet {
        position: [f32; 3],
        #[serde(default)]
        look_at: Option<[f32; 3]>,
        #[serde(default)]
        use_inspect_camera: Option<bool>,
    },
    CameraOrbit {
        #[serde(default)]
        target: Option<[f32; 3]>,
        #[serde(default)]
        target_name: Option<String>,
        yaw_deg: f32,
        pitch_deg: f32,
        distance: f32,
    },
    CameraRestore,
    Screenshot {
        #[serde(default)]
        path: Option<PathBuf>,
        #[serde(default)]
        max_width: Option<u32>,
        #[serde(default)]
        fail_on_blank: bool,
        #[serde(default)]
        baseline_path: Option<PathBuf>,
        #[serde(default)]
        max_diff_pct: Option<f32>,
    },
    AssertEntity {
        name: String,
        #[serde(default)]
        must_be_in_viewport: bool,
    },
    AssertText {
        name: String,
        contains: String,
    },
    AssertNoErrors,
    Brp {
        method: String,
        #[serde(default)]
        params: Option<Value>,
    },
}

fn default_wait_timeout_ms() -> u64 {
    5000
}

/// Per-step outcome inside a scenario report.
#[derive(Debug, Clone, Serialize)]
pub struct ScenarioStepResult {
    pub index: usize,
    pub step: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Full outcome of `bevy_run_scenario`.
#[derive(Debug, Clone, Serialize)]
pub struct ScenarioReport {
    pub passed: bool,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub screenshots: Vec<String>,
    pub steps: Vec<ScenarioStepResult>,
}

/// Executes a declarative scenario against a ready session.
pub fn execute_scenario(
    sessions: &SessionManager,
    session_id: Option<&str>,
    steps: &[ScenarioStep],
    stop_on_failure: bool,
) -> ScenarioReport {
    let mut results = Vec::with_capacity(steps.len());
    let mut screenshots = Vec::new();
    let mut all_passed = true;

    for (index, step) in steps.iter().enumerate() {
        let label = step_label(step);
        match execute_one_step(sessions, session_id, step, &mut screenshots) {
            Ok(detail) => results.push(ScenarioStepResult {
                index,
                step: label,
                passed: true,
                detail: Some(detail),
                error: None,
            }),
            Err(err) => {
                all_passed = false;
                results.push(ScenarioStepResult {
                    index,
                    step: label,
                    passed: false,
                    detail: None,
                    error: Some(err.to_string()),
                });
                if stop_on_failure {
                    break;
                }
            }
        }
    }

    ScenarioReport {
        passed: all_passed,
        completed_steps: results.len(),
        total_steps: steps.len(),
        screenshots,
        steps: results,
    }
}

fn step_label(step: &ScenarioStep) -> String {
    match step {
        ScenarioStep::WaitFrames { frames } => format!("wait_frames({frames})"),
        ScenarioStep::WaitUntil { .. } => "wait_until".into(),
        ScenarioStep::Click { name, .. } => format!("click({})", name.as_deref().unwrap_or("target")),
        ScenarioStep::Key { key_code, .. } => format!("key({key_code})"),
        ScenarioStep::Type { .. } => "type".into(),
        ScenarioStep::CameraSet { .. } => "camera_set".into(),
        ScenarioStep::CameraOrbit { .. } => "camera_orbit".into(),
        ScenarioStep::CameraRestore => "camera_restore".into(),
        ScenarioStep::Screenshot { .. } => "screenshot".into(),
        ScenarioStep::AssertEntity { name, .. } => format!("assert_entity({name})"),
        ScenarioStep::AssertText { name, .. } => format!("assert_text({name})"),
        ScenarioStep::AssertNoErrors => "assert_no_errors".into(),
        ScenarioStep::Brp { method, .. } => format!("brp({method})"),
    }
}

fn execute_one_step(
    sessions: &SessionManager,
    session_id: Option<&str>,
    step: &ScenarioStep,
    screenshots: &mut Vec<String>,
) -> Result<Value> {
    let timeout = Duration::from_secs(15);
    match step {
        ScenarioStep::WaitFrames { frames } => sessions.call_session_brp(
            session_id,
            "ai.wait_frames",
            Some(json!({ "frames": frames })),
            Duration::from_secs(30),
        ),
        ScenarioStep::WaitUntil {
            entity_exists,
            text_contains,
            timeout_ms,
        } => {
            let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
            loop {
                let snap = sessions.call_session_brp(
                    session_id,
                    "ai.spatial_snapshot",
                    Some(json!({ "limit": 100, "ui_limit": 100 })),
                    Duration::from_secs(5),
                )?;

                let entity_ok = match entity_exists {
                    Some(name) => {
                        let in_ents = snap
                            .get("entities")
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                arr.iter()
                                    .any(|e| e.get("name").and_then(Value::as_str) == Some(name))
                            });
                        let in_ui = snap
                            .get("ui_nodes")
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                arr.iter()
                                    .any(|e| e.get("name").and_then(Value::as_str) == Some(name))
                            });
                        in_ents || in_ui
                    }
                    None => true,
                };

                let text_ok = match text_contains {
                    Some(needle) => snap
                        .get("ui_nodes")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|u| {
                                u.get("text")
                                    .and_then(Value::as_str)
                                    .is_some_and(|t| t.contains(needle))
                            })
                        }),
                    None => true,
                };

                if entity_ok && text_ok {
                    return Ok(json!({ "matched": true, "frame": snap["frame"] }));
                }
                if Instant::now() >= deadline {
                    bail!("wait_until timed out after {timeout_ms}ms");
                }
                std::thread::sleep(Duration::from_millis(80));
            }
        }
        ScenarioStep::Click {
            name,
            entity,
            window,
            position,
            hold,
        } => {
            let mut params = serde_json::Map::new();
            if let Some(name) = name {
                let resolved = resolve_entity_by_name(sessions, session_id, name, true)?;
                params.insert("entity".into(), resolved);
            } else if let Some(ent) = entity {
                params.insert("entity".into(), ent.clone());
            } else if let (Some(w), Some(p)) = (window, position) {
                params.insert("window".into(), w.clone());
                params.insert("position".into(), json!(p));
            } else {
                bail!("click step requires `name`, `entity`, or both `window` and `position`");
            }
            if let Some(h) = hold {
                params.insert("hold".into(), json!(h));
            }
            sessions.call_session_brp(session_id, "input.click", Some(Value::Object(params)), timeout)
        }
        ScenarioStep::Key {
            key_code,
            hold,
            state,
        } => {
            let mut params = serde_json::Map::new();
            params.insert("key_code".into(), json!(key_code));
            if let Some(h) = hold {
                params.insert("hold".into(), json!(h));
            }
            if let Some(s) = state {
                params.insert("state".into(), json!(s));
            }
            sessions.call_session_brp(session_id, "input.key", Some(Value::Object(params)), timeout)
        }
        ScenarioStep::Type { text } => sessions.call_session_brp(
            session_id,
            "input.type",
            Some(json!({ "text": text })),
            timeout,
        ),
        ScenarioStep::CameraSet {
            position,
            look_at,
            use_inspect_camera,
        } => sessions.call_session_brp(
            session_id,
            "ai.camera_set",
            Some(json!({
                "position": position,
                "look_at": look_at,
                "use_inspect_camera": use_inspect_camera.unwrap_or(true)
            })),
            timeout,
        ),
        ScenarioStep::CameraOrbit {
            target,
            target_name,
            yaw_deg,
            pitch_deg,
            distance,
        } => {
            let mut params = json!({
                "yaw_deg": yaw_deg,
                "pitch_deg": pitch_deg,
                "distance": distance
            });
            if let Some(tn) = target_name {
                let ent = resolve_entity_by_name(sessions, session_id, tn, false)?;
                params["target_entity"] = ent;
            } else if let Some(t) = target {
                params["target"] = json!(t);
            }
            sessions.call_session_brp(session_id, "ai.camera_orbit", Some(params), timeout)
        }
        ScenarioStep::CameraRestore => {
            sessions.call_session_brp(session_id, "ai.camera_restore", None, timeout)
        }
        ScenarioStep::Screenshot {
            path,
            max_width,
            fail_on_blank,
            baseline_path,
            max_diff_pct,
        } => {
            let res = sessions.call_session_brp(
                session_id,
                "ai.screenshot",
                Some(json!({
                    "path": path,
                    "max_width": max_width.unwrap_or(960)
                })),
                Duration::from_secs(20),
            )?;
            let shot_path = res
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("ai.screenshot response missing path"))?
                .to_string();
            screenshots.push(shot_path.clone());

            if *fail_on_blank
                && res
                    .pointer("/stats/is_blank_candidate")
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                bail!("Screenshot at `{shot_path}` detected as blank/uniform frame");
            }

            if let Some(baseline) = baseline_path {
                let diff = diff_images(baseline, Path::new(&shot_path), 8, None)?;
                let limit = max_diff_pct.unwrap_or(1.0);
                if diff.diff_pixel_pct > limit {
                    bail!(
                        "Screenshot diff {:.2}% exceeds max_diff_pct {:.2}% against {}",
                        diff.diff_pixel_pct,
                        limit,
                        baseline.display()
                    );
                }
                return Ok(json!({ "screenshot": res, "diff": diff }));
            }
            Ok(res)
        }
        ScenarioStep::AssertEntity {
            name,
            must_be_in_viewport,
        } => {
            let snap = sessions.call_session_brp(
                session_id,
                "ai.spatial_snapshot",
                Some(json!({ "name_filter": name, "limit": 50, "ui_limit": 50 })),
                timeout,
            )?;
            let found = snap
                .get("entities")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|e| e.get("name").and_then(Value::as_str) == Some(name.as_str()))
                });
            let Some(entity) = found else {
                bail!("Expected entity named `{name}` was not found");
            };
            if *must_be_in_viewport
                && entity.get("in_viewport").and_then(Value::as_bool) != Some(true)
            {
                bail!("Entity `{name}` exists but is not inside the camera viewport");
            }
            Ok(entity.clone())
        }
        ScenarioStep::AssertText { name, contains } => {
            let snap = sessions.call_session_brp(
                session_id,
                "ai.spatial_snapshot",
                Some(json!({
                    "name_filter": name,
                    "include_entities": false,
                    "include_ui": true,
                    "ui_limit": 50
                })),
                timeout,
            )?;
            let found = snap
                .get("ui_nodes")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|e| e.get("name").and_then(Value::as_str) == Some(name.as_str()))
                });
            let Some(node) = found else {
                bail!("Expected UI node named `{name}` was not found");
            };
            let actual = node.get("text").and_then(Value::as_str).unwrap_or("");
            if !actual.contains(contains.as_str()) {
                bail!("UI node `{name}` text `{actual}` does not contain `{contains}`");
            }
            Ok(json!({ "name": name, "text": actual }))
        }
        ScenarioStep::AssertNoErrors => {
            let stderr = sessions.process_logs(session_id, "stderr", 200, Some("ERROR"))?;
            let mut app_errors = Vec::new();
            if let Ok(logs) = sessions.call_session_brp(
                session_id,
                "ai.logs",
                Some(json!({ "min_level": "ERROR", "limit": 20 })),
                Duration::from_secs(5),
            ) && let Some(entries) = logs.get("entries").and_then(Value::as_array)
            {
                for e in entries {
                    app_errors.push(e.to_string());
                }
            }
            if !stderr.is_empty() || !app_errors.is_empty() {
                bail!(
                    "Found runtime errors: stderr={:?}, app_logs={:?}",
                    stderr,
                    app_errors
                );
            }
            Ok(json!({ "errors": 0 }))
        }
        ScenarioStep::Brp { method, params } => {
            sessions.call_session_brp(session_id, method, params.clone(), timeout)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_images_measures_identical_and_changed() {
        let dir = std::env::temp_dir().join("bevy_ai_diff_test");
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let c = dir.join("c.png");
        let diff_out = dir.join("diff.png");

        let img1 = RgbImage::from_pixel(16, 16, Rgb([40, 80, 120]));
        img1.save(&a).unwrap();
        img1.save(&b).unwrap();

        let mut img2 = img1.clone();
        for x in 0..8 {
            for y in 0..16 {
                img2.put_pixel(x, y, Rgb([200, 10, 10]));
            }
        }
        img2.save(&c).unwrap();

        let same = diff_images(&a, &b, 5, None).unwrap();
        assert_eq!(same.diff_pixel_pct, 0.0);
        assert_eq!(same.max_channel_diff, 0);

        let changed = diff_images(&a, &c, 5, Some(&diff_out)).unwrap();
        assert!((changed.diff_pixel_pct - 50.0).abs() < 0.1);
        assert!(diff_out.exists());
    }
}
