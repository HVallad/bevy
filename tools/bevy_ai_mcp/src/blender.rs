//! Headless Blender 3.6/4.x `.blend`/Python -> `.glb` asset pipeline.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Export preset controlling modifier application, animations, and morph targets.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlenderExportPreset {
    /// Static prop/environment mesh: applies modifiers (`export_apply=True`), disables Draco.
    #[default]
    StaticProp,
    /// Rigged character: preserves shape keys/armatures (`export_apply=False`), exports animations.
    RiggedCharacter,
    /// Morph-target model: preserves shape keys (`export_apply=False`, `export_morph=True`).
    MorphTarget,
    /// Environment scene: applies modifiers, exports lights/cameras/extras.
    Environment,
}

/// Parameters for `bevy_blender_export`.
#[derive(Debug, Clone, Deserialize)]
pub struct BlenderExportParams {
    /// Output `.glb` path.
    pub output_glb: PathBuf,
    /// Existing `.blend` file to convert to `.glb` (optional if `python_script` or `script_path` is provided).
    #[serde(default)]
    pub blend_file: Option<PathBuf>,
    /// Inline Blender Python (`bpy`) script to generate or modify a scene before exporting.
    #[serde(default)]
    pub python_script: Option<String>,
    /// Path to a `.py` Blender script to execute before exporting.
    #[serde(default)]
    pub script_path: Option<PathBuf>,
    /// Export preset (`static_prop`, `rigged_character`, `morph_target`, `environment`).
    #[serde(default)]
    pub preset: BlenderExportPreset,
    /// Clear Blender's default cube/camera/light before running a procedural script (default `true` when no `blend_file`).
    #[serde(default)]
    pub clear_default_scene: Option<bool>,
    /// Override Blender executable path (auto-detected if omitted).
    #[serde(default)]
    pub blender_path: Option<PathBuf>,
    /// Timeout in seconds (default `120`).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Result of `bevy_blender_export`.
#[derive(Debug, Clone, Serialize)]
pub struct BlenderExportResult {
    /// Path to the Blender executable that ran.
    pub blender_exe: String,
    /// Final verified `.glb` output path.
    pub output_glb: String,
    /// Size of the exported `.glb` in bytes.
    pub file_size_bytes: u64,
    /// Bounded stdout tail from Blender.
    pub stdout: String,
    /// Bounded stderr tail from Blender.
    pub stderr: String,
}

/// Locates a Blender executable via explicit override, `BEVY_BLENDER_PATH`, `PATH`, or standard
/// Windows `C:\Program Files\Blender Foundation\Blender *` directories.
pub fn find_blender(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.exists() {
            return Ok(p.to_path_buf());
        }
        bail!("Configured blender_path does not exist: {}", p.display());
    }

    if let Ok(env_path) = std::env::var("BEVY_BLENDER_PATH") {
        let p = PathBuf::from(env_path);
        if p.exists() {
            return Ok(p);
        }
    }

    if let Ok(output) = Command::new("where").arg("blender").output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(first) = stdout.lines().next().map(str::trim).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(first);
            if p.exists() {
                return Ok(p);
            }
        }
    }

    let base = Path::new(r"C:\Program Files\Blender Foundation");
    if base.is_dir()
        && let Ok(entries) = std::fs::read_dir(base)
    {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("blender.exe"))
            .filter(|p| p.exists())
            .collect();
        candidates.sort();
        if let Some(best) = candidates.pop() {
            return Ok(best);
        }
    }

    bail!(
        "Could not locate Blender executable. Set BEVY_BLENDER_PATH or pass `blender_path` explicitly."
    )
}

/// Executes headless Blender to export or generate a `.glb` file cleanly.
pub fn run_blender_export(params: &BlenderExportParams) -> Result<BlenderExportResult> {
    if params.blend_file.is_none() && params.python_script.is_none() && params.script_path.is_none()
    {
        bail!("Provide at least one of `blend_file`, `python_script`, or `script_path`");
    }

    let blender_exe = find_blender(params.blender_path.as_deref())?;

    if let Some(parent) = params.output_glb.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create output directory {}", parent.display())
        })?;
    }

    let tmp_dir = std::env::temp_dir().join("bevy_ai_blender");
    std::fs::create_dir_all(&tmp_dir)?;
    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let stem = params
        .output_glb
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("export");
    let tmp_glb = params
        .output_glb
        .with_file_name(format!(".{stem}.{run_id}.tmp.glb"));
    if tmp_glb.exists() {
        let _ = std::fs::remove_file(&tmp_glb);
    }

    let clear_default = params
        .clear_default_scene
        .unwrap_or(params.blend_file.is_none());

    let user_code = if let Some(ref script) = params.python_script {
        script.clone()
    } else if let Some(ref script_path) = params.script_path {
        std::fs::read_to_string(script_path)
            .with_context(|| format!("Failed to read script_path {}", script_path.display()))?
    } else {
        String::new()
    };

    let (export_apply, export_animations, export_morph) = match params.preset {
        BlenderExportPreset::StaticProp => ("True", "False", "False"),
        BlenderExportPreset::RiggedCharacter => ("False", "True", "True"),
        BlenderExportPreset::MorphTarget => ("False", "True", "True"),
        BlenderExportPreset::Environment => ("True", "False", "False"),
    };

    let escaped_out = tmp_glb
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('\'', "\\'");

    let wrapper_py = format!(
        r#"import bpy, sys, os

{clear_block}
# --- User / AI script ---
{user_code}
# --- Export GLB (Bevy 0.20 compatible, Draco disabled) ---
res = bpy.ops.export_scene.gltf(
    filepath='{escaped_out}',
    export_format='GLB',
    export_apply={export_apply},
    export_extras=True,
    export_yup=True,
    export_animations={export_animations},
    export_morph={export_morph},
    export_draco_mesh_compression_enable=False,
)
if 'FINISHED' not in res:
    print(f"GLTF export failed with result: {{res}}", file=sys.stderr)
    sys.exit(2)
"#,
        clear_block = if clear_default {
            "bpy.ops.wm.read_factory_settings(use_empty=True)"
        } else {
            ""
        }
    );

    let wrapper_path = tmp_dir.join(format!("export_{run_id}.py"));
    std::fs::write(&wrapper_path, wrapper_py)?;

    let mut cmd = Command::new(&blender_exe);
    cmd.arg("--background")
        .arg("--factory-startup")
        .arg("-noaudio")
        .arg("--python-exit-code")
        .arg("1");

    if let Some(ref blend) = params.blend_file {
        if !blend.exists() {
            bail!("blend_file does not exist: {}", blend.display());
        }
        cmd.arg("--disable-autoexec").arg(blend);
    }

    cmd.arg("--python")
        .arg(&wrapper_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to launch Blender at {}", blender_exe.display()))?;

    let timeout = Duration::from_secs(params.timeout_secs.unwrap_or(120));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&wrapper_path);
            bail!("Blender export timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let output = child.wait_with_output()?;
    let _ = std::fs::remove_file(&wrapper_path);

    let stdout = truncate_tail(&String::from_utf8_lossy(&output.stdout), 4000);
    let stderr = truncate_tail(&String::from_utf8_lossy(&output.stderr), 4000);

    if !status.success() {
        bail!(
            "Blender exited with status {status}.\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );
    }

    // Validate GLB header (`glTF` magic bytes) and non-zero size before moving into place.
    let bytes = std::fs::read(&tmp_glb).with_context(|| {
        format!(
            "Blender finished without writing expected GLB at {}",
            tmp_glb.display()
        )
    })?;
    if bytes.len() < 12 || &bytes[0..4] != b"glTF" {
        let _ = std::fs::remove_file(&tmp_glb);
        bail!(
            "Exported file is not a valid binary GLB ({} bytes)",
            bytes.len()
        );
    }

    if params.output_glb.exists() {
        let _ = std::fs::remove_file(&params.output_glb);
    }
    std::fs::rename(&tmp_glb, &params.output_glb).map_err(|err| {
        anyhow!(
            "Failed to move exported GLB into {}: {err}",
            params.output_glb.display()
        )
    })?;

    let canonical = std::fs::canonicalize(&params.output_glb)
        .unwrap_or_else(|_| params.output_glb.clone());
    let clean_out = canonical
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(ToString::to_string)
        .unwrap_or_else(|| canonical.to_string_lossy().to_string());

    Ok(BlenderExportResult {
        blender_exe: blender_exe.to_string_lossy().to_string(),
        output_glb: clean_out,
        file_size_bytes: bytes.len() as u64,
        stdout,
        stderr,
    })
}

fn truncate_tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) && start < s.len() {
        start += 1;
    }
    format!("...(truncated)...\n{}", &s[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blender_discovery_finds_installed_blender_if_present() {
        let base = Path::new(r"C:\Program Files\Blender Foundation");
        if base.is_dir() {
            let exe = find_blender(None).expect("should find installed Blender");
            assert!(exe.exists());
        }
    }
}
