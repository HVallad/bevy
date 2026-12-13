//! Opt-in structured tracing log capture for [`crate::AiHarnessPlugin`].

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use bevy_ecs::system::In;
use bevy_ecs::world::World;
use bevy_remote::{BrpError, BrpResult, error_codes};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// BRP method name for reading captured in-app tracing logs.
pub const BRP_AI_LOGS_METHOD: &str = "ai.logs";

const DEFAULT_MAX_LOG_ENTRIES: usize = 1000;

/// A single structured tracing log entry captured in-process.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiLogEntry {
    /// Monotonically increasing sequence number.
    pub seq: u64,
    /// Unix timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Log level (`TRACE`, `DEBUG`, `INFO`, `WARN`, `ERROR`).
    pub level: String,
    /// Tracing target module path.
    pub target: String,
    /// Formatted log message.
    pub message: String,
}

#[derive(Debug)]
struct LogRingState {
    next_seq: u64,
    capacity: usize,
    entries: VecDeque<AiLogEntry>,
    installed: bool,
}

impl Default for LogRingState {
    fn default() -> Self {
        Self {
            next_seq: 1,
            capacity: DEFAULT_MAX_LOG_ENTRIES,
            entries: VecDeque::with_capacity(DEFAULT_MAX_LOG_ENTRIES),
            installed: false,
        }
    }
}

static GLOBAL_LOG_RING: OnceLock<Arc<Mutex<LogRingState>>> = OnceLock::new();

fn global_ring() -> &'static Arc<Mutex<LogRingState>> {
    GLOBAL_LOG_RING.get_or_init(|| Arc::new(Mutex::new(LogRingState::default())))
}

/// Pushes an entry into the global in-app log ring buffer.
pub fn record_log_entry(level: &str, target: &str, message: String) {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if let Ok(mut state) = global_ring().lock() {
        let seq = state.next_seq;
        state.next_seq += 1;
        if state.entries.len() >= state.capacity {
            state.entries.pop_front();
        }
        state.entries.push_back(AiLogEntry {
            seq,
            timestamp_ms,
            level: level.to_string(),
            target: target.to_string(),
            message,
        });
    }
}

/// Returns whether [`ai_log_layer`] has been installed into the app's `LogPlugin`.
pub fn is_log_capture_installed() -> bool {
    global_ring()
        .lock()
        .map(|state| state.installed)
        .unwrap_or(false)
}

/// Parameters for `ai.logs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AiLogsParams {
    /// Minimum severity (`TRACE`, `DEBUG`, `INFO`, `WARN`, `ERROR`).
    pub min_level: Option<String>,
    /// Return only entries with `seq > since_seq`.
    pub since_seq: Option<u64>,
    /// Case-insensitive substring filter on `target`.
    pub target_contains: Option<String>,
    /// Maximum number of entries to return (default 50).
    pub limit: Option<usize>,
}

/// Response payload for `ai.logs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiLogsResponse {
    /// Whether in-process tracing capture was installed via `ai_log_layer`.
    pub log_capture_installed: bool,
    /// Sequence cursor for incremental polling (`since_seq`).
    pub next_seq: u64,
    /// Filtered log entries in chronological order.
    pub entries: Vec<AiLogEntry>,
}

fn level_rank(level: &str) -> u8 {
    match level.to_ascii_uppercase().as_str() {
        "TRACE" => 0,
        "DEBUG" => 1,
        "INFO" => 2,
        "WARN" | "WARNING" => 3,
        "ERROR" => 4,
        _ => 0,
    }
}

/// Queries the global in-app log ring buffer.
pub fn query_logs(params: &AiLogsParams) -> AiLogsResponse {
    let min_rank = params.min_level.as_deref().map(level_rank).unwrap_or(0);
    let since_seq = params.since_seq.unwrap_or(0);
    let target_filter = params
        .target_contains
        .as_deref()
        .map(str::to_ascii_lowercase);
    let limit = params.limit.unwrap_or(50).min(1000);

    let Ok(state) = global_ring().lock() else {
        return AiLogsResponse {
            log_capture_installed: false,
            next_seq: 1,
            entries: Vec::new(),
        };
    };

    let filtered: Vec<AiLogEntry> = state
        .entries
        .iter()
        .filter(|entry| entry.seq > since_seq)
        .filter(|entry| level_rank(&entry.level) >= min_rank)
        .filter(|entry| {
            target_filter
                .as_deref()
                .is_none_or(|needle| entry.target.to_ascii_lowercase().contains(needle))
        })
        .cloned()
        .collect();

    let start = filtered.len().saturating_sub(limit);
    AiLogsResponse {
        log_capture_installed: state.installed,
        next_seq: state.next_seq.saturating_sub(1),
        entries: filtered[start..].to_vec(),
    }
}

/// Handles `ai.logs` BRP requests.
pub fn process_ai_logs_request(In(params): In<Option<Value>>, _world: &World) -> BrpResult {
    let parsed: AiLogsParams = match params {
        None | Some(Value::Null) => AiLogsParams::default(),
        Some(value) => serde_json::from_value(value).map_err(|err| BrpError {
            code: error_codes::INVALID_PARAMS,
            message: format!("Invalid ai.logs params: {err}"),
            data: None,
        })?,
    };
    serde_json::to_value(query_logs(&parsed)).map_err(BrpError::internal)
}

#[cfg(feature = "log_capture")]
mod tracing_capture {
    use super::*;
    use bevy_app::App;
    use bevy_log::BoxedLayer;
    use bevy_log::tracing::{Event, Subscriber};
    use bevy_log::tracing::field::{Field, Visit};
    use bevy_log::tracing_subscriber::Layer;
    use bevy_log::tracing_subscriber::layer::Context;

    struct MessageVisitor {
        message: Option<String>,
        extras: Vec<String>,
    }

    impl MessageVisitor {
        fn new() -> Self {
            Self {
                message: None,
                extras: Vec::new(),
            }
        }

        fn finish(self) -> String {
            match (self.message, self.extras.is_empty()) {
                (Some(msg), true) => msg,
                (Some(msg), false) => alloc::format!("{msg} [{}]", self.extras.join(", ")),
                (None, false) => self.extras.join(", "),
                (None, true) => String::new(),
            }
        }
    }

    impl Visit for MessageVisitor {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "message" {
                self.message = Some(value.to_string());
            } else {
                self.extras.push(alloc::format!("{}={value}", field.name()));
            }
        }

        fn record_debug(&mut self, field: &Field, value: &dyn core::fmt::Debug) {
            if field.name() == "message" {
                self.message = Some(alloc::format!("{value:?}"));
            } else {
                self.extras
                    .push(alloc::format!("{}={value:?}", field.name()));
            }
        }
    }

    struct AiLogCaptureLayer;

    impl<S: Subscriber> Layer<S> for AiLogCaptureLayer {
        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            let meta = event.metadata();
            let mut visitor = MessageVisitor::new();
            event.record(&mut visitor);
            record_log_entry(meta.level().as_str(), meta.target(), visitor.finish());
        }
    }

    /// Pass this to `LogPlugin { custom_layer: bevy_ai_harness::logs::ai_log_layer, ..default() }`
    /// to capture structured in-app tracing events for `ai.logs`.
    pub fn ai_log_layer(_app: &mut App) -> Option<BoxedLayer> {
        if let Ok(mut state) = global_ring().lock() {
            state.installed = true;
        }
        Some(Box::new(AiLogCaptureLayer))
    }
}

#[cfg(feature = "log_capture")]
pub use tracing_capture::ai_log_layer;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_ring_filters_by_level_and_seq() {
        let base_seq = query_logs(&AiLogsParams::default()).next_seq;
        record_log_entry("INFO", "my_game::init", "hello info".into());
        record_log_entry("ERROR", "my_game::render", "shader failed".into());

        let errors = query_logs(&AiLogsParams {
            min_level: Some("WARN".into()),
            since_seq: Some(base_seq),
            target_contains: Some("render".into()),
            limit: Some(10),
        });
        assert_eq!(errors.entries.len(), 1);
        assert_eq!(errors.entries[0].level, "ERROR");
        assert_eq!(errors.entries[0].message, "shader failed");
    }
}
