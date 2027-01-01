#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod auth;
mod core;
mod downloader;
mod innertube;
mod integrations;
mod lyrics;
mod resolver;
mod transfer;
mod ui;

use std::time::Duration;

use crate::core::config::AppConfig;

/// Tokio worker & blocking thread limits to keep stack and allocator arena overhead minimal.
const TOKIO_WORKER_THREADS: usize = 2;
const TOKIO_MAX_BLOCKING_THREADS: usize = 1;

fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(TOKIO_WORKER_THREADS)
        .max_blocking_threads(TOKIO_MAX_BLOCKING_THREADS)
        .thread_stack_size(1024 * 1024)
        .thread_keep_alive(Duration::from_secs(5))
        .enable_all()
        .build()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|arg| arg == "--toggle-island") {
        let _ = integrations::single_instance::SingleInstanceGuard::send_toggle_island();
        return Ok(());
    }
    core::mem::configure_allocator();
    let Some(instance_guard) = integrations::single_instance::SingleInstanceGuard::acquire_or_notify()
    else {
        return Ok(());
    };
    let runtime = build_runtime()?;
    let config = AppConfig::load();
    if let Err(err) = ui::run(runtime.handle(), config, instance_guard) {
        if let Some(dir) = auth::config_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("startup_error.log"), format!("{err}\n"));
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokio_runtime_uses_two_workers() {
        assert_eq!(TOKIO_WORKER_THREADS, 2);
        let rt = build_runtime().expect("runtime should initialize");
        let value = rt.handle().block_on(async { 42 });
        assert_eq!(value, 42);
    }
}
