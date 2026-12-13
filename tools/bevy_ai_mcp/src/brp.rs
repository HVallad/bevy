//! Timeout-protected BRP client wrapper over `bevy_remote::client::BrpClient`.

use anyhow::{Result, anyhow, bail};
use async_io::Timer;
use bevy_remote::client::{BrpClient, BrpClientError};
use bevy_tasks::{IoTaskPool, TaskPoolBuilder, futures_lite::future};
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

static IO_POOL_INIT: OnceLock<()> = OnceLock::new();

/// Ensures `IoTaskPool` is initialized with worker threads so `BrpClient`'s detached HTTP
/// connection driver makes progress in standalone CLI/MCP processes.
pub fn ensure_io_pool() {
    IO_POOL_INIT.get_or_init(|| {
        IoTaskPool::get_or_init(|| {
            TaskPoolBuilder::new()
                .num_threads(4)
                .thread_name("bevy-ai-mcp-io".into())
                .build()
        });
    });
}

/// Calls a one-shot BRP method with a hard wall-clock timeout.
pub fn call_brp(
    host: &str,
    port: u16,
    method: &str,
    params: Option<Value>,
    timeout: Duration,
) -> Result<Value> {
    if method.ends_with("+watch") {
        bail!(
            "Streaming BRP method `{method}` (+watch) is not supported for one-shot calls; use polling methods instead"
        );
    }

    ensure_io_pool();
    let client = BrpClient::new(host, port);
    let method_owned = method.to_string();

    future::block_on(async move {
        let req = async {
            client
                .call(&method_owned, params)
                .await
                .map_err(|err| map_brp_error(&method_owned, err))
        };
        let timer = async {
            Timer::after(timeout).await;
            Err(anyhow!(
                "BRP call `{method_owned}` timed out after {:.1}s",
                timeout.as_secs_f64()
            ))
        };
        future::or(req, timer).await
    })
}

fn map_brp_error(method: &str, err: BrpClientError) -> anyhow::Error {
    match err {
        BrpClientError::Remote(remote) => {
            anyhow!(
                "BRP error on `{method}` (code {}): {}",
                remote.code,
                remote.message
            )
        }
        other => anyhow!("BRP transport error on `{method}`: {other}"),
    }
}
