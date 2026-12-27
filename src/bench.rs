//! `--bench` latency, memory, and binary-size profiler.
//!
//! Runs 100 synthetic state-machine + resident DirectComposition/Direct2D
//! render/commit cycles timed via `QueryPerformanceCounter`, measures idle vs.
//! post-bench memory via `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX`),
//! and prints a Markdown table ready for `README.md`.

use std::fs;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::icons::IconBitmap;
use crate::overlay::{GlassOverlay, OverlayItem};
use crate::state::{Key, KeyEvent, SCAN_CODE_TILDE, StateMachine};

const ITERATIONS: usize = 100;
const BUDGET_BINARY_BYTES: u64 = 3 * 1024 * 1024;
const BUDGET_RAM_MB: f64 = 25.0;
const BUDGET_P99_MS: f64 = 5.0;

/// Memory snapshot in bytes from `PROCESS_MEMORY_COUNTERS_EX`.
#[derive(Debug, Clone, Copy)]
struct MemorySnapshot {
    private_bytes: usize,
    working_set_bytes: usize,
}

/// Computes the nearest-rank percentile (in milliseconds) over `samples`.
///
/// Works on unsorted slices and returns `0.0` for empty input.
#[must_use]
pub fn percentile_ms(samples: &[f64], percentile: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);

    let p = percentile.clamp(0.0, 100.0);
    if p == 0.0 {
        return sorted[0];
    }
    let rank = ((p / 100.0) * (sorted.len() as f64)).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn query_qpc() -> i64 {
    let mut count = 0i64;
    // SAFETY: `QueryPerformanceCounter` takes a valid writable `i64`.
    unsafe {
        let _ = QueryPerformanceCounter(&raw mut count);
    }
    count
}

fn query_qpf() -> Result<i64, String> {
    let mut freq = 0i64;
    // SAFETY: `QueryPerformanceFrequency` takes a valid writable `i64`.
    unsafe {
        QueryPerformanceFrequency(&raw mut freq)
            .map_err(|e| format!("QueryPerformanceFrequency failed: {e}"))?;
    }
    if freq <= 0 {
        return Err("invalid QPC frequency".to_owned());
    }
    Ok(freq)
}

fn query_memory() -> Result<MemorySnapshot, String> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: Querying memory counters for the current process.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut counters).cast(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
        .map_err(|e| format!("GetProcessMemoryInfo failed: {e}"))?;
    }
    Ok(MemorySnapshot {
        private_bytes: counters.PrivateUsage,
        working_set_bytes: counters.WorkingSetSize,
    })
}

fn bytes_to_mb(bytes: u64) -> f64 {
    (bytes as f64) / (1024.0 * 1024.0)
}

fn synthetic_items() -> Vec<OverlayItem> {
    let titles = [
        "Visual Studio Code",
        "Windows Terminal",
        "File Explorer",
        "Google Chrome",
        "Settings",
        "Notepad",
    ];
    let counts = [2usize, 3, 1, 5, 1, 1];
    titles
        .iter()
        .zip(counts)
        .enumerate()
        .map(|(i, (&title, window_count))| {
            let mut pixels = vec![0u8; 64 * 64 * 4];
            let b = (140u8).wrapping_add((i * 20) as u8);
            let g = (110u8).wrapping_add((i * 15) as u8);
            let r = (90u8).wrapping_add((i * 25) as u8);
            for chunk in pixels.chunks_exact_mut(4) {
                chunk[0] = b;
                chunk[1] = g;
                chunk[2] = r;
                chunk[3] = 255;
            }
            OverlayItem {
                title: title.to_owned(),
                window_count,
                icon: Some(IconBitmap {
                    width: 64,
                    height: 64,
                    pixels,
                }),
            }
        })
        .collect()
}

/// Runs the 100-iteration QPC benchmark and prints a Markdown report.
pub fn run_bench() -> Result<(), String> {
    let exe_path = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let exe_bytes = fs::metadata(&exe_path)
        .map_err(|e| format!("metadata failed: {e}"))?
        .len();
    let exe_mb = bytes_to_mb(exe_bytes);

    let freq = query_qpf()? as f64;
    let idle_mem = query_memory()?;

    let mut overlay = GlassOverlay::create()?;
    let items = synthetic_items();
    let mut sm = StateMachine::new();

    // Warm one frame off-clock to mirror a resident pre-warmed overlay.
    overlay.render_and_show(&items, 0)?;

    let mut samples_ms = Vec::with_capacity(ITERATIONS);
    for i in 0..ITERATIONS {
        let sel = i % items.len();
        let t0 = query_qpc();

        // Synthetic atomic Alt+Tab -> Alt+~ -> Alt release cycle.
        let _ = sm.handle_event(KeyEvent {
            key: Key::AltLeft,
            scan_code: 0x38,
            is_down: true,
        });
        let _ = sm.handle_event(KeyEvent {
            key: Key::Tab,
            scan_code: 0x0F,
            is_down: true,
        });
        let _ = sm.handle_event(KeyEvent {
            key: Key::Other,
            scan_code: SCAN_CODE_TILDE,
            is_down: true,
        });
        overlay.render_and_show(&items, sel)?;
        let _ = sm.handle_event_with_commit(KeyEvent {
            key: Key::AltLeft,
            scan_code: 0x38,
            is_down: false,
        });

        let t1 = query_qpc();
        samples_ms.push(((t1 - t0) as f64) * 1000.0 / freq);
    }

    let post_mem = query_memory()?;
    overlay.hide();

    let p50 = percentile_ms(&samples_ms, 50.0);
    let p95 = percentile_ms(&samples_ms, 95.0);
    let p99 = percentile_ms(&samples_ms, 99.0);

    let idle_priv_mb = bytes_to_mb(idle_mem.private_bytes as u64);
    let idle_ws_mb = bytes_to_mb(idle_mem.working_set_bytes as u64);
    let post_priv_mb = bytes_to_mb(post_mem.private_bytes as u64);
    let post_ws_mb = bytes_to_mb(post_mem.working_set_bytes as u64);

    let size_status = if exe_bytes < BUDGET_BINARY_BYTES {
        "PASS"
    } else {
        "FAIL"
    };
    let ram_status = if post_priv_mb < BUDGET_RAM_MB {
        "PASS"
    } else {
        "FAIL"
    };
    let p99_status = if p99 < BUDGET_P99_MS { "PASS" } else { "FAIL" };

    println!(
        "| Metric | `glassalt` v{} | Target | Status |",
        env!("CARGO_PKG_VERSION")
    );
    println!("| --- | --- | --- | --- |");
    println!(
        "| Binary size | `{exe_mb:.2} MB` ({exe_bytes} bytes) | `< 3.00 MB` | {size_status} |"
    );
    println!(
        "| Private RAM (idle / post-bench) | `{idle_priv_mb:.2} MB` / `{post_priv_mb:.2} MB` | `< 25.00 MB` | {ram_status} |"
    );
    println!(
        "| Working set (idle / post-bench) | `{idle_ws_mb:.2} MB` / `{post_ws_mb:.2} MB` | — | — |"
    );
    println!("| Popup latency P50 ({ITERATIONS} runs) | `{p50:.3} ms` | — | — |");
    println!("| Popup latency P95 ({ITERATIONS} runs) | `{p95:.3} ms` | — | — |");
    println!(
        "| Popup latency P99 ({ITERATIONS} runs) | `{p99:.3} ms` | `< 5.000 ms` | {p99_status} |"
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_handles_empty_slice() {
        assert_eq!(percentile_ms(&[], 50.0), 0.0);
        assert_eq!(percentile_ms(&[], 99.0), 0.0);
    }

    #[test]
    fn percentile_computes_p50_p95_p99_on_sorted_and_unsorted() {
        let sorted: Vec<f64> = (1..=100).map(|v| v as f64).collect();
        assert_eq!(percentile_ms(&sorted, 50.0), 50.0);
        assert_eq!(percentile_ms(&sorted, 95.0), 95.0);
        assert_eq!(percentile_ms(&sorted, 99.0), 99.0);

        let mut unsorted = sorted.clone();
        unsorted.reverse();
        assert_eq!(percentile_ms(&unsorted, 50.0), 50.0);
        assert_eq!(percentile_ms(&unsorted, 95.0), 95.0);
        assert_eq!(percentile_ms(&unsorted, 99.0), 99.0);
    }

    #[test]
    fn percentile_clamps_bounds() {
        let samples = [1.5, 3.0, 2.0];
        assert_eq!(percentile_ms(&samples, 0.0), 1.5);
        assert_eq!(percentile_ms(&samples, 100.0), 3.0);
    }
}
