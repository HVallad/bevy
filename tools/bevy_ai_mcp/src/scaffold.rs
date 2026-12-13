//! Scaffolds standalone external Bevy 0.20 game repositories from `templates/ai_game`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Parameters for `bevy_new_game`.
#[derive(Debug, Clone, Deserialize)]
pub struct NewGameParams {
    /// Crate / package name (lowercase snake_case recommended, e.g. `"space_miner"`).
    pub name: String,
    /// Target directory where the new game repo will be created (e.g. `"E:/Coding/SpaceMiner"`).
    pub target_dir: PathBuf,
    /// Path to the local Bevy fork (defaults to `E:/Coding/Bevy` or detected repo root).
    #[serde(default)]
    pub bevy_path: Option<PathBuf>,
    /// Shared `CARGO_TARGET_DIR` to write into `.cargo/config.toml` so new games reuse compiled Bevy artifacts.
    #[serde(default)]
    pub shared_target_dir: Option<PathBuf>,
    /// Initialize a git repository in `target_dir` (default `true`).
    #[serde(default = "default_true")]
    pub git_init: bool,
}

fn default_true() -> bool {
    true
}

/// Result of `bevy_new_game`.
#[derive(Debug, Clone, Serialize)]
pub struct NewGameResult {
    /// Created project directory.
    pub project_dir: String,
    /// List of generated relative file paths.
    pub created_files: Vec<String>,
    /// Whether `git init` ran successfully.
    pub git_initialized: bool,
    /// Suggested next MCP tool call / command.
    pub next_step: String,
}

/// Resolves the Bevy fork root containing `templates/ai_game`.
pub fn default_bevy_root() -> PathBuf {
    if let Ok(env_root) = std::env::var("BEVY_AI_FORK_ROOT") {
        let p = PathBuf::from(env_root);
        if p.join("templates").join("ai_game").is_dir() {
            return p;
        }
    }
    let compile_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    if let Some(root) = compile_root
        && root.join("templates").join("ai_game").is_dir()
    {
        return root;
    }
    PathBuf::from(r"E:\Coding\Bevy")
}

/// Scaffolds a new standalone Bevy game repository from `templates/ai_game`.
pub fn scaffold_new_game(params: &NewGameParams) -> Result<NewGameResult> {
    let crate_name = sanitize_crate_name(&params.name)?;
    let bevy_root = params
        .bevy_path
        .clone()
        .unwrap_or_else(default_bevy_root);
    let template_dir = bevy_root.join("templates").join("ai_game");
    if !template_dir.is_dir() {
        bail!(
            "Starter template directory not found at {}",
            template_dir.display()
        );
    }

    if params.target_dir.exists() {
        let has_entries = std::fs::read_dir(&params.target_dir)?
            .next()
            .is_some();
        if has_entries {
            bail!(
                "Target directory already exists and is not empty: {}",
                params.target_dir.display()
            );
        }
    } else {
        std::fs::create_dir_all(&params.target_dir)?;
    }

    let bevy_path_toml = bevy_root.to_string_lossy().replace('\\', "/");
    let shared_target_line = params
        .shared_target_dir
        .as_ref()
        .map(|p| {
            format!(
                "[build]\ntarget-dir = \"{}\"\n",
                p.to_string_lossy().replace('\\', "/")
            )
        })
        .unwrap_or_else(|| {
            "# Tip: uncomment to share Bevy build cache across game repos:\n# [build]\n# target-dir = \"E:/Coding/bevy-shared-target\"\n"
                .to_string()
        });

    let mut created_files = Vec::new();
    copy_template_recursive(
        &template_dir,
        &template_dir,
        &params.target_dir,
        &crate_name,
        &bevy_path_toml,
        &shared_target_line,
        &mut created_files,
    )?;

    let mut git_initialized = false;
    if params.git_init {
        if let Ok(status) = Command::new("git")
            .arg("init")
            .current_dir(&params.target_dir)
            .status()
        {
            git_initialized = status.success();
        }
    }

    let project_dir = params.target_dir.to_string_lossy().to_string();
    Ok(NewGameResult {
        next_step: format!(
            "Call bevy_launch with project_dir=\"{project_dir}\" and features=[\"dev\"] to build and run in silent AI mode."
        ),
        project_dir,
        created_files,
        git_initialized,
    })
}

fn sanitize_crate_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("Game crate name cannot be empty");
    }
    let normalized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if normalized
        .chars()
        .next()
        .is_none_or(|c| !c.is_ascii_alphabetic() && c != '_')
    {
        bail!("Game crate name `{name}` must start with a letter or underscore");
    }
    Ok(normalized)
}

fn copy_template_recursive(
    template_root: &Path,
    current_src: &Path,
    dest_root: &Path,
    crate_name: &str,
    bevy_path_toml: &str,
    shared_target_block: &str,
    created: &mut Vec<String>,
) -> Result<()> {
    for entry in std::fs::read_dir(current_src)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(template_root)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        // Never copy local target/ or .git/ from template directory.
        if rel_str == "target" || rel_str == ".git" || rel_str == "Cargo.lock" {
            continue;
        }

        let dest = dest_root.join(rel);
        if path.is_dir() {
            std::fs::create_dir_all(&dest)?;
            copy_template_recursive(
                template_root,
                &path,
                dest_root,
                crate_name,
                bevy_path_toml,
                shared_target_block,
                created,
            )?;
        } else {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed reading template file {}", path.display()))?;
            let rendered = raw
                .replace("{{GAME_NAME}}", crate_name)
                .replace("{{BEVY_PATH}}", bevy_path_toml)
                .replace("{{SHARED_TARGET_BLOCK}}", shared_target_block);
            std::fs::write(&dest, rendered)?;
            created.push(rel_str);
        }
    }
    Ok(())
}
