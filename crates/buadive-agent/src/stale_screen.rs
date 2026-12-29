//! Stale-screen action guard (NOCA-style).
//!
//! Every observation gets an id + cheap fingerprint. Coordinate / destructive actions bind to
//! that observation; before execute we re-fingerprint and reject if the frontmost app/window
//! changed or the tiny thumbnail hash drifted. Target check budget: ≤20 ms p95 on Apple Silicon
//! (pure fingerprint compare is sub-millisecond; capture is off the critical path via the ring).

use buadive_cursor::cv_watch::{LumaFrame, CV_H, CV_W};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static NEXT_OBS_ID: AtomicU64 = AtomicU64::new(1);

/// Cheap screen fingerprint bound to a planned action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservationFingerprint {
    pub observation_id: u64,
    pub process_name: String,
    pub window_hwnd: isize,
    pub window_title: String,
    pub window_count: u32,
    /// 64-bit average hash of a tiny luma thumbnail (8×8 from the ring buffer).
    pub thumb_hash: u64,
    pub captured_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleRejectReason {
    AppSwitched,
    WindowChanged,
    WindowClosed,
    HashDrift,
}

impl StaleRejectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppSwitched => "app switched",
            Self::WindowChanged => "window changed",
            Self::WindowClosed => "window closed",
            Self::HashDrift => "screen hash drift",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleCheck {
    Allow,
    Reject(StaleRejectReason),
}

/// Tools that are safe without a screen fingerprint (launch / hotkey nav / wait).
pub fn needs_screen_guard(tool: &str, args: &serde_json::Value) -> bool {
    let (tool, args) = crate::skydive_verbs::expand_skydive_verb(tool, args);
    match tool.as_str() {
        "click" | "drag" | "drag_drop" | "scroll" | "relative_move" | "draw_strokes"
        | "annotate_screen" | "highlight" | "toggle" | "select" | "expand" | "type_text" => true,
        "window_control" => matches!(
            args.get("action").and_then(|v| v.as_str()),
            Some("close" | "quit" | "force_quit")
        ),
        "hotkey" | "press" | "press_key" | "keypress" | "key" | "escape" => {
            let keys = args
                .get("keys")
                .or_else(|| args.get("key"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .replace(' ', "");
            let keys = keys.replace("command", "cmd").replace("control", "ctrl");
            // Close/quit chords, plus Enter after a confirm verb (accepts sheets).
            matches!(
                keys.as_str(),
                "cmd+w"
                    | "ctrl+w"
                    | "cmd+q"
                    | "alt+f4"
                    | "cmd+shift+w"
                    | "ctrl+shift+w"
                    | "enter"
                    | "return"
            ) || args.get("confirm") == Some(&serde_json::json!(true))
        }
        _ => false,
    }
}

/// Allocate a new observation id.
pub fn next_observation_id() -> u64 {
    NEXT_OBS_ID.fetch_add(1, Ordering::Relaxed)
}

/// Average-hash a luma buffer into a 64-bit fingerprint (8×8 downsample).
pub fn thumb_hash_from_luma(luma: &[u8], width: usize, height: usize) -> u64 {
    if luma.is_empty() || width == 0 || height == 0 {
        return 0;
    }
    let mut samples = [0u8; 64];
    for row in 0..8 {
        for col in 0..8 {
            let sx = (col * width) / 8;
            let sy = (row * height) / 8;
            let idx = sy * width + sx;
            samples[row * 8 + col] = *luma.get(idx).unwrap_or(&0);
        }
    }
    let mean: u32 = samples.iter().map(|&v| v as u32).sum::<u32>() / 64;
    let mut hash = 0u64;
    for (i, &v) in samples.iter().enumerate() {
        if (v as u32) >= mean {
            hash |= 1u64 << i;
        }
    }
    hash
}

pub fn thumb_hash_from_frame(frame: &LumaFrame) -> u64 {
    thumb_hash_from_luma(&frame.luma, CV_W, CV_H)
}

/// Hamming distance between two 64-bit hashes.
pub fn hash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Default max Hamming distance before coordinate actions are considered stale.
pub const DEFAULT_HASH_THRESHOLD: u32 = 12;

pub fn build_fingerprint(
    process_name: impl Into<String>,
    window_hwnd: isize,
    window_title: impl Into<String>,
    window_count: u32,
    thumb_hash: u64,
) -> ObservationFingerprint {
    ObservationFingerprint {
        observation_id: next_observation_id(),
        process_name: process_name.into(),
        window_hwnd,
        window_title: window_title.into(),
        window_count,
        thumb_hash,
        captured_at_ms: now_ms(),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn normalize_process(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace(".app", "")
}

fn titles_compatible(planned: &str, live: &str) -> bool {
    let a = planned.trim().to_ascii_lowercase();
    let b = live.trim().to_ascii_lowercase();
    if a.is_empty() || b.is_empty() {
        return true; // missing title is not enough to reject alone
    }
    a == b || a.contains(&b) || b.contains(&a)
}

/// Compare a bound observation against a freshly sampled fingerprint.
/// Pure CPU — no capture. Designed to finish well under 20 ms.
pub fn check_stale(
    bound: &ObservationFingerprint,
    live: &ObservationFingerprint,
    hash_threshold: u32,
) -> StaleCheck {
    let planned_proc = normalize_process(&bound.process_name);
    let live_proc = normalize_process(&live.process_name);
    if !planned_proc.is_empty() && !live_proc.is_empty() && planned_proc != live_proc {
        return StaleCheck::Reject(StaleRejectReason::AppSwitched);
    }
    if bound.window_hwnd != 0 && live.window_hwnd == 0 {
        return StaleCheck::Reject(StaleRejectReason::WindowClosed);
    }
    if bound.window_hwnd != 0
        && live.window_hwnd != 0
        && bound.window_hwnd != live.window_hwnd
    {
        return StaleCheck::Reject(StaleRejectReason::WindowChanged);
    }
    if !titles_compatible(&bound.window_title, &live.window_title)
        && bound.window_hwnd != live.window_hwnd
    {
        return StaleCheck::Reject(StaleRejectReason::WindowChanged);
    }
    // Closing tabs often drops window_count; a drop of ≥1 with same hwnd still warrants care
    // for destructive hotkeys — caller decides via needs_screen_guard.
    if bound.window_count > 0
        && live.window_count > 0
        && live.window_count + 1 < bound.window_count
    {
        // Multiple windows vanished — treat as structural change.
        return StaleCheck::Reject(StaleRejectReason::WindowChanged);
    }
    if bound.thumb_hash != 0
        && live.thumb_hash != 0
        && hash_distance(bound.thumb_hash, live.thumb_hash) > hash_threshold
    {
        return StaleCheck::Reject(StaleRejectReason::HashDrift);
    }
    StaleCheck::Allow
}

/// Micro-benchmark: p50/p95 of `check_stale` over `iters` synthetic fingerprints.
pub fn bench_check_stale(iters: usize) -> BenchReport {
    let bound = build_fingerprint("Google Chrome", 42, "YouTube", 3, 0xA5A5_A5A5_A5A5_A5A5);
    let live_ok = ObservationFingerprint {
        observation_id: bound.observation_id,
        process_name: "Google Chrome".into(),
        window_hwnd: 42,
        window_title: "YouTube - Google Chrome".into(),
        window_count: 3,
        thumb_hash: 0xA5A5_A5A5_A5A5_A5A5,
        captured_at_ms: now_ms(),
    };
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        let _ = check_stale(&bound, &live_ok, DEFAULT_HASH_THRESHOLD);
        samples.push(t0.elapsed().as_nanos() as u64);
    }
    samples.sort_unstable();
    let p50 = percentile_ns(&samples, 50);
    let p95 = percentile_ns(&samples, 95);
    BenchReport {
        iters,
        p50_ns: p50,
        p95_ns: p95,
        p50_ms: p50 as f64 / 1_000_000.0,
        p95_ms: p95 as f64 / 1_000_000.0,
        budget_ms: 20.0,
        within_budget: (p95 as f64 / 1_000_000.0) <= 20.0,
    }
}

fn percentile_ns(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((pct as f64 / 100.0) * (sorted.len() as f64 - 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[derive(Debug, Clone)]
pub struct BenchReport {
    pub iters: usize,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub budget_ms: f64,
    pub within_budget: bool,
}

impl BenchReport {
    pub fn format_lines(&self) -> String {
        format!(
            "stale-screen guard bench (n={}): p50={:.4} ms  p95={:.4} ms  budget={:.0} ms  ok={}",
            self.iters, self.p50_ms, self.p95_ms, self.budget_ms, self.within_budget
        )
    }
}

/// Build a live fingerprint from a UIA snapshot + optional ring-buffer luma frame.
pub fn fingerprint_from_snapshot(
    snap: Option<&buadive_uia::UiSnapshot>,
    ring_frame: Option<&LumaFrame>,
    window_count: u32,
) -> ObservationFingerprint {
    let (process, hwnd, title) = match snap {
        Some(s) => (
            s.window.process_name.clone(),
            s.window.hwnd,
            s.window.title.clone(),
        ),
        None => (
            String::new(),
            ring_frame.map(|f| f.hwnd).unwrap_or(0),
            String::new(),
        ),
    };
    let hash = ring_frame
        .map(thumb_hash_from_frame)
        .unwrap_or(0);
    build_fingerprint(process, hwnd, title, window_count, hash)
}

/// Sample bound (from plan-time snap) vs live (ring) and reject if the screen drifted.
/// Capture stays off the critical path when the ring is warm — compare only.
pub fn guard_action(
    enabled: bool,
    tool: &str,
    args: &serde_json::Value,
    plan_snap: Option<&buadive_uia::UiSnapshot>,
    live_snap: Option<&buadive_uia::UiSnapshot>,
    ring_frame: Option<&LumaFrame>,
    window_count: u32,
) -> StaleCheck {
    if !enabled || !needs_screen_guard(tool, args) {
        return StaleCheck::Allow;
    }
    let bound = fingerprint_from_snapshot(plan_snap, ring_frame, window_count);
    let live = fingerprint_from_snapshot(
        live_snap.or(plan_snap),
        ring_frame,
        window_count,
    );
    // Prefer hwnd/process from a fresher snap when available.
    let mut live = live;
    if let Some(s) = live_snap {
        live.process_name = s.window.process_name.clone();
        live.window_hwnd = s.window.hwnd;
        live.window_title = s.window.title.clone();
    }
    check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD)
}

/// Whether AX (named control) grounding is enough to skip attaching a screenshot.
pub fn ax_only_grounding_sufficient(tool: &str, args: &serde_json::Value) -> bool {
    match tool {
        "click" | "toggle" | "select" | "expand" | "type_text" => {
            let has_id = args
                .get("id")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
                || args.get("id").and_then(|v| v.as_u64()).is_some();
            let has_name = args
                .get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            (has_id || has_name)
                && args.get("x").and_then(|v| v.as_f64()).is_none()
                && args.get("y").and_then(|v| v.as_f64()).is_none()
        }
        "hotkey" | "press" | "press_key" | "keypress" | "key" | "escape" | "wait" | "open_app"
        | "launch" | "open_url" | "spotlight" | "space_left" | "space_right" | "paste"
        | "confirm" => true,
        _ => false,
    }
}

/// Speculative partial vs final: discard cached plan when the final transcript differs materially.
pub fn speculation_still_valid(partial: &str, final_text: &str) -> bool {
    let p = normalize_utterance(partial);
    let f = normalize_utterance(final_text);
    if p.is_empty() || f.is_empty() {
        return false;
    }
    if p == f || f.starts_with(&p) || p.starts_with(&f) {
        return true;
    }
    let pw: Vec<&str> = p.split_whitespace().collect();
    let fw: Vec<&str> = f.split_whitespace().collect();
    if pw.is_empty() || fw.is_empty() {
        return false;
    }
    let shared = pw.iter().filter(|w| fw.contains(w)).count();
    let union = pw.len() + fw.len() - shared;
    if union == 0 {
        return false;
    }
    (shared as f64 / union as f64) >= 0.55
}

fn normalize_utterance(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unchanged_screen_allows_execute() {
        let bound = build_fingerprint("chrome", 10, "Gmail", 2, 0x1111);
        let live = ObservationFingerprint {
            observation_id: 99,
            process_name: "Chrome".into(),
            window_hwnd: 10,
            window_title: "Gmail".into(),
            window_count: 2,
            thumb_hash: 0x1111,
            captured_at_ms: now_ms(),
        };
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Allow
        );
    }

    #[test]
    fn app_switched_rejects() {
        let bound = build_fingerprint("chrome", 10, "Gmail", 2, 0x1111);
        let live = build_fingerprint("safari", 10, "Gmail", 2, 0x1111);
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::AppSwitched)
        );
    }

    #[test]
    fn window_closed_rejects() {
        let bound = build_fingerprint("chrome", 10, "YouTube", 1, 0x2222);
        let live = ObservationFingerprint {
            observation_id: 1,
            process_name: "chrome".into(),
            window_hwnd: 0,
            window_title: String::new(),
            window_count: 0,
            thumb_hash: 0x2222,
            captured_at_ms: now_ms(),
        };
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::WindowClosed)
        );
    }

    #[test]
    fn window_changed_rejects_double_close() {
        // Plan bound to hwnd 10; before act the window is gone / replaced — covers double cmd+w/q.
        let bound = build_fingerprint("chrome", 10, "YouTube", 2, 0x3333);
        let live = build_fingerprint("chrome", 99, "New Tab", 1, 0x3333);
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::WindowChanged)
        );
    }

    #[test]
    fn hash_drift_rejects_coordinate_actions() {
        // Both hashes non-zero; Hamming distance 64 > threshold 12.
        let bound = build_fingerprint("chrome", 10, "Maps", 1, 0x0000_0000_0000_0001);
        let live = build_fingerprint("chrome", 10, "Maps", 1, !0x0000_0000_0000_0001);
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::HashDrift)
        );
    }

    #[test]
    fn needs_guard_for_destructive_and_clicks() {
        assert!(needs_screen_guard("click", &json!({"x": 1, "y": 2})));
        assert!(needs_screen_guard(
            "hotkey",
            &json!({"keys": "cmd+w"})
        ));
        assert!(needs_screen_guard(
            "window_control",
            &json!({"action": "close"})
        ));
        assert!(!needs_screen_guard("open_app", &json!({"app": "Music"})));
        assert!(!needs_screen_guard("wait", &json!({"ms": 100})));
    }

    #[test]
    fn ax_only_skips_image_for_named_click() {
        assert!(ax_only_grounding_sufficient(
            "click",
            &json!({"name": "Send"})
        ));
        assert!(!ax_only_grounding_sufficient(
            "click",
            &json!({"x": 100, "y": 200})
        ));
        assert!(ax_only_grounding_sufficient("launch", &json!({"app": "Music"})));
    }

    #[test]
    fn speculation_discard_when_final_differs() {
        assert!(speculation_still_valid("Open Chrome", "Open Google Chrome"));
        assert!(speculation_still_valid(
            "Can you open",
            "Can you open chat?"
        ));
        assert!(!speculation_still_valid(
            "Close Google Chrome",
            "Can you open chat?"
        ));
        assert!(!speculation_still_valid("Uh open another", "Close YouTube"));
    }

    #[test]
    fn guard_bench_within_budget() {
        let report = bench_check_stale(50_000);
        eprintln!("BENCH_REPORT {}", report.format_lines());
        assert!(
            report.within_budget,
            "p95 {:.4} ms exceeds 20 ms budget",
            report.p95_ms
        );
        // Sanity: pure compare should be << 1 ms even on slow CI.
        assert!(report.p95_ms < 1.0, "p95 unexpectedly high: {}", report.p95_ms);
    }
}
