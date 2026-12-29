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
    /// 64-bit perceptual hash of a tiny luma thumbnail.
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

fn hotkey_keys(args: &serde_json::Value) -> String {
    let val = args
        .get("keys")
        .or_else(|| args.get("key"))
        .or_else(|| args.get("combo"));
    let raw = match val {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .collect::<Vec<_>>()
            .join("+"),
        _ => String::new(),
    };
    raw.to_ascii_lowercase()
        .replace(' ', "")
        .replace("command", "cmd")
        .replace("control", "ctrl")
        .replace("option", "alt")
}

fn is_close_or_quit_chord(keys: &str) -> bool {
    // Normalize modifier order for common close/quit chords.
    let parts: Vec<&str> = keys.split('+').filter(|p| !p.is_empty()).collect();
    let has = |name: &str| parts.iter().any(|p| *p == name);
    let main = parts.last().copied().unwrap_or("");
    match main {
        "w" if has("cmd") || has("ctrl") => true, // includes shift/option variants
        "q" if has("cmd") => true,
        "f4" if has("alt") => true,
        "enter" | "return" => parts.len() == 1,
        _ => false,
    }
}

/// Tools that must re-check the screen before acting.
pub fn needs_screen_guard(tool: &str, args: &serde_json::Value) -> bool {
    let (tool, args) = crate::skydive_verbs::expand_skydive_verb(tool, args);
    match tool.as_str() {
        "click" | "drag" | "drag_drop" | "scroll" | "relative_move" | "draw_strokes"
        | "annotate_screen" | "highlight" | "toggle" | "select" | "expand" | "type_text" => true,
        "quit_app" => true,
        "window_control" => matches!(
            args.get("action").and_then(|v| v.as_str()),
            Some("close" | "quit" | "force_quit")
        ),
        "clipboard_write" => true,
        "hotkey" | "press" | "press_key" | "keypress" | "key" | "escape" | "hold_key" => {
            let keys = hotkey_keys(&args);
            is_close_or_quit_chord(&keys)
                || args.get("confirm") == Some(&serde_json::json!(true))
                || args.get("spotlight") == Some(&serde_json::json!(true))
                || args.get("paste") == Some(&serde_json::json!(true))
                || keys == "cmd+v"
                || keys == "ctrl+v"
                || keys == "cmd+space"
                || keys == "win+s"
        }
        _ => false,
    }
}

/// Allocate a new observation id.
pub fn next_observation_id() -> u64 {
    NEXT_OBS_ID.fetch_add(1, Ordering::Relaxed)
}

/// Perceptual hash: 8×8 **block averages** (not single point samples) + brightness tag
/// so uniform dark vs bright screens do not collide.
pub fn thumb_hash_from_luma(luma: &[u8], width: usize, height: usize) -> u64 {
    if luma.is_empty() || width == 0 || height == 0 {
        return 0;
    }
    let mut samples = [0u8; 64];
    for row in 0..8 {
        for col in 0..8 {
            let x0 = (col * width) / 8;
            let x1 = ((col + 1) * width) / 8;
            let y0 = (row * height) / 8;
            let y1 = ((row + 1) * height) / 8;
            let mut sum = 0u32;
            let mut n = 0u32;
            for y in y0..y1.max(y0 + 1).min(height) {
                for x in x0..x1.max(x0 + 1).min(width) {
                    sum += u32::from(*luma.get(y * width + x).unwrap_or(&0));
                    n += 1;
                }
            }
            samples[row * 8 + col] = if n == 0 { 0 } else { (sum / n) as u8 };
        }
    }
    let mean: u32 = samples.iter().map(|&v| v as u32).sum::<u32>() / 64;
    // Uniform frame: encode brightness so black ≠ white (classic aHash collapses).
    if samples.iter().all(|&v| (v as i16 - samples[0] as i16).abs() <= 2) {
        let m = u64::from(mean);
        // Spread brightness across many bits so Hamming distance >> threshold.
        return m.wrapping_mul(0x0101_0101_0101_0101) ^ 0xA5A5_A5A5_A5A5_A5A5;
    }
    let mut hash = 0u64;
    for (i, &v) in samples.iter().enumerate() {
        if (v as u32) >= mean {
            hash |= 1u64 << i;
        }
    }
    // Fold mean into high nibble so near-uniform but distinct means still diverge.
    hash ^ (u64::from(mean) << 56)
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
    // Tab / document title change with the same hwnd (e.g. YouTube → Gmail).
    if !titles_compatible(&bound.window_title, &live.window_title) {
        return StaleCheck::Reject(StaleRejectReason::WindowChanged);
    }
    // Window count collapsed (including → 0) or dropped by more than one.
    if bound.window_count > 0 && live.window_count < bound.window_count {
        if live.window_count == 0 || live.window_count + 1 < bound.window_count {
            return StaleCheck::Reject(StaleRejectReason::WindowChanged);
        }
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

/// Build a fingerprint from a UIA snapshot + optional ring-buffer luma frame.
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
    let hash = ring_frame.map(thumb_hash_from_frame).unwrap_or(0);
    build_fingerprint(process, hwnd, title, window_count, hash)
}

/// Sample bound (plan-time snap + plan ring) vs live (fresh snap + live ring).
///
/// - Bound hash comes only from `plan_ring` (never rebuilt from the live ring).
/// - Live hwnd prefers the ring when it disagrees with a stale snap copy.
pub fn guard_action(
    enabled: bool,
    tool: &str,
    args: &serde_json::Value,
    plan_snap: Option<&buadive_uia::UiSnapshot>,
    live_snap: Option<&buadive_uia::UiSnapshot>,
    plan_ring: Option<&LumaFrame>,
    live_ring: Option<&LumaFrame>,
    plan_window_count: u32,
    live_window_count: u32,
) -> StaleCheck {
    if !enabled || !needs_screen_guard(tool, args) {
        return StaleCheck::Allow;
    }
    let bound = fingerprint_from_snapshot(plan_snap, plan_ring, plan_window_count);
    let mut live = fingerprint_from_snapshot(live_snap, live_ring, live_window_count);
    if let Some(s) = live_snap {
        live.process_name = s.window.process_name.clone();
        live.window_title = s.window.title.clone();
        live.window_hwnd = s.window.hwnd;
    }
    // Ring is the freshest foreground hwnd signal when the snap was not refreshed.
    if let Some(ring) = live_ring {
        if ring.hwnd != 0 {
            if live.window_hwnd == 0
                || (bound.window_hwnd != 0
                    && live_snap.is_some_and(|s| s.window.hwnd == bound.window_hwnd)
                    && ring.hwnd != bound.window_hwnd)
            {
                live.window_hwnd = ring.hwnd;
            }
        }
        if live.thumb_hash == 0 {
            live.thumb_hash = thumb_hash_from_frame(ring);
        }
    }
    check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD)
}

/// Back-compat helper: single ring treated as **live** only (bound hash stays 0 unless plan_ring passed via full API).
pub fn guard_action_live_ring(
    enabled: bool,
    tool: &str,
    args: &serde_json::Value,
    plan_snap: Option<&buadive_uia::UiSnapshot>,
    live_snap: Option<&buadive_uia::UiSnapshot>,
    live_ring: Option<&LumaFrame>,
    live_window_count: u32,
) -> StaleCheck {
    let plan_wc = plan_snap.map(|_| live_window_count).unwrap_or(0);
    guard_action(
        enabled,
        tool,
        args,
        plan_snap,
        live_snap,
        None,
        live_ring,
        plan_wc,
        live_window_count,
    )
}

/// Whether AX (named control) grounding is enough to skip attaching a screenshot.
pub fn ax_only_grounding_sufficient(tool: &str, args: &serde_json::Value) -> bool {
    match tool {
        "click" | "toggle" | "select" | "expand" => {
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
        // Focused-field type_text (local "Type hello world") needs no screenshot.
        "type_text" => {
            let has_text = args
                .get("text")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            has_text
                && args.get("x").and_then(|v| v.as_f64()).is_none()
                && args.get("y").and_then(|v| v.as_f64()).is_none()
        }
        "hotkey" | "press" | "press_key" | "keypress" | "key" | "escape" | "wait" | "open_app"
        | "launch" | "open_url" | "spotlight" | "space_left" | "space_right" | "paste"
        | "confirm" | "quit_app" => true,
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
    if p == f {
        return true;
    }
    // Proper prefix only when the final continues the same words (word-boundary).
    if f.starts_with(&p)
        && (f.len() == p.len() || f.as_bytes().get(p.len()) == Some(&b' '))
    {
        return true;
    }
    let pw: Vec<&str> = p.split_whitespace().collect();
    let fw: Vec<&str> = f.split_whitespace().collect();
    if pw.is_empty() || fw.is_empty() {
        return false;
    }
    // First content verb / target must agree — blocks can→cancel, open→close, Chrome→Safari.
    if pw[0] != fw[0] {
        return false;
    }
    const ANTONYMS: &[(&str, &str)] = &[
        ("open", "close"),
        ("close", "open"),
        ("start", "stop"),
        ("stop", "start"),
        ("launch", "quit"),
        ("quit", "launch"),
    ];
    for (a, b) in ANTONYMS {
        if pw.contains(a) && fw.contains(b) {
            return false;
        }
    }
    // Final is a refinement of the partial (every partial token appears in the final).
    if pw.iter().all(|w| fw.contains(w)) {
        return true;
    }
    // Distinct app / target tokens after a shared verb (open chrome vs open safari / firefox).
    if pw.len() >= 2 && fw.len() >= 2 {
        let p_targets: Vec<&str> = pw[1..].to_vec();
        let f_targets: Vec<&str> = fw[1..].to_vec();
        let shared_targets = p_targets.iter().filter(|t| f_targets.contains(t)).count();
        if shared_targets == 0 {
            return false;
        }
    }
    let shared = pw.iter().filter(|w| fw.contains(w)).count();
    let union = pw.len() + fw.len() - shared;
    if union == 0 {
        return false;
    }
    (shared as f64 / union as f64) >= 0.7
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
    use buadive_uia::{UiSnapshot, WindowInfo};
    use serde_json::json;

    fn snap(process: &str, hwnd: isize, title: &str) -> UiSnapshot {
        UiSnapshot {
            window: WindowInfo {
                hwnd,
                process_name: process.into(),
                title: title.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn frame_fill(hwnd: isize, fill: u8) -> LumaFrame {
        LumaFrame {
            hwnd,
            bounds: (0, 0, 960, 540),
            region: None,
            luma: vec![fill; CV_W * CV_H],
            edges: vec![0; CV_W * CV_H],
        }
    }

    fn patterned(hwnd: isize, invert: bool) -> LumaFrame {
        let mut luma = vec![0u8; CV_W * CV_H];
        for y in 0..CV_H {
            for x in 0..CV_W {
                let on = (x / 12 + y / 7) % 2 == 0;
                let v = if on { 220 } else { 20 };
                luma[y * CV_W + x] = if invert { 255 - v } else { v };
            }
        }
        LumaFrame {
            hwnd,
            bounds: (0, 0, 960, 540),
            region: None,
            luma,
            edges: vec![0; CV_W * CV_H],
        }
    }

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
        let bound = build_fingerprint("chrome", 10, "YouTube", 2, 0x3333);
        let live = build_fingerprint("chrome", 99, "New Tab", 1, 0x3333);
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::WindowChanged)
        );
    }

    #[test]
    fn same_hwnd_tab_title_change_rejects() {
        let bound = build_fingerprint("chrome", 10, "YouTube", 1, 0);
        let live = build_fingerprint("chrome", 10, "Gmail", 1, 0);
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::WindowChanged)
        );
    }

    #[test]
    fn window_count_drop_to_zero_rejects() {
        let bound = build_fingerprint("chrome", 10, "YouTube", 3, 0x1111);
        let live = build_fingerprint("chrome", 10, "YouTube", 0, 0x1111);
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::WindowChanged)
        );
    }

    #[test]
    fn hash_drift_rejects_coordinate_actions() {
        let bound = build_fingerprint("chrome", 10, "Maps", 1, 0x0000_0000_0000_0001);
        let live = build_fingerprint("chrome", 10, "Maps", 1, !0x0000_0000_0000_0001);
        assert_eq!(
            check_stale(&bound, &live, DEFAULT_HASH_THRESHOLD),
            StaleCheck::Reject(StaleRejectReason::HashDrift)
        );
    }

    #[test]
    fn guard_rejects_app_switch_with_distinct_live_snap() {
        let plan = snap("Google Chrome", 10, "YouTube");
        let live = snap("Safari", 99, "Start Page");
        let ring = frame_fill(99, 220);
        let got = guard_action(
            true,
            "click",
            &json!({"x": 40, "y": 80}),
            Some(&plan),
            Some(&live),
            Some(&frame_fill(10, 40)),
            Some(&ring),
            1,
            1,
        );
        assert!(matches!(got, StaleCheck::Reject(StaleRejectReason::AppSwitched)));
    }

    #[test]
    fn guard_uses_plan_ring_hash_not_live_ring_for_bound() {
        let same = snap("Google Chrome", 10, "Maps");
        let plan_frame = patterned(10, false);
        let live_frame = patterned(10, true);
        let got = guard_action(
            true,
            "click",
            &json!({"x": 12, "y": 34}),
            Some(&same),
            Some(&same),
            Some(&plan_frame),
            Some(&live_frame),
            1,
            1,
        );
        assert!(matches!(got, StaleCheck::Reject(StaleRejectReason::HashDrift)));
    }

    #[test]
    fn guard_ring_hwnd_disagrees_with_stale_snap() {
        let plan = snap("Google Chrome", 10, "YouTube");
        let ring_other = frame_fill(77, 40);
        let got = guard_action(
            true,
            "click",
            &json!({"x": 1, "y": 2}),
            Some(&plan),
            Some(&plan), // stale copy of plan
            Some(&frame_fill(10, 40)),
            Some(&ring_other),
            1,
            1,
        );
        assert!(matches!(
            got,
            StaleCheck::Reject(StaleRejectReason::WindowChanged)
        ));
    }

    #[test]
    fn thumb_hash_block_avg_and_uniform_brightness() {
        let dark = frame_fill(10, 10);
        let bright = frame_fill(10, 240);
        let hd = thumb_hash_from_frame(&dark);
        let hb = thumb_hash_from_frame(&bright);
        assert_ne!(hd, hb);
        assert!(hash_distance(hd, hb) > DEFAULT_HASH_THRESHOLD);

        let mut a = vec![0u8; CV_W * CV_H];
        let mut b = vec![255u8; CV_W * CV_H];
        // Only the old point-sample lattice matches — block avg must still diverge.
        for row in 0..8 {
            for col in 0..8 {
                let sx = (col * CV_W) / 8;
                let sy = (row * CV_H) / 8;
                a[sy * CV_W + sx] = 80;
                b[sy * CV_W + sx] = 80;
            }
        }
        let ha = thumb_hash_from_luma(&a, CV_W, CV_H);
        let hb2 = thumb_hash_from_luma(&b, CV_W, CV_H);
        assert_ne!(ha, hb2);
        assert!(hash_distance(ha, hb2) > DEFAULT_HASH_THRESHOLD);
    }

    #[test]
    fn needs_guard_for_destructive_and_clicks() {
        assert!(needs_screen_guard("click", &json!({"x": 1, "y": 2})));
        assert!(needs_screen_guard("hotkey", &json!({"keys": "cmd+w"})));
        assert!(needs_screen_guard(
            "hotkey",
            &json!({"keys": ["cmd", "w"]})
        ));
        assert!(needs_screen_guard(
            "hotkey",
            &json!({"keys": "shift+cmd+w"})
        ));
        assert!(needs_screen_guard(
            "hotkey",
            &json!({"keys": "cmd+option+w"})
        ));
        assert!(needs_screen_guard("hold_key", &json!({"key": "cmd+w"})));
        assert!(needs_screen_guard("confirm", &json!({})));
        assert!(needs_screen_guard(
            "paste",
            &json!({"text": "secret"})
        ));
        assert!(needs_screen_guard(
            "spotlight",
            &json!({"query": "Mail"})
        ));
        assert!(needs_screen_guard(
            "window_control",
            &json!({"action": "close"})
        ));
        assert!(!needs_screen_guard("open_app", &json!({"app": "Music"})));
        assert!(!needs_screen_guard("wait", &json!({"ms": 100})));
    }

    #[test]
    fn confirm_after_app_switch_rejects() {
        let plan = snap("Google Chrome", 10, "YouTube");
        let live = snap("Safari", 99, "Start Page");
        let got = guard_action(
            true,
            "confirm",
            &json!({}),
            Some(&plan),
            Some(&live),
            None,
            None,
            1,
            1,
        );
        assert!(matches!(got, StaleCheck::Reject(StaleRejectReason::AppSwitched)));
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
        assert!(ax_only_grounding_sufficient(
            "launch",
            &json!({"app": "Music"})
        ));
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
        assert!(!speculation_still_valid("open mail", "open mailbox"));
        assert!(!speculation_still_valid("can", "cancel the payment"));
        assert!(!speculation_still_valid(
            "open chrome please now",
            "close chrome please now"
        ));
        assert!(!speculation_still_valid(
            "open open open chrome",
            "open firefox browser now"
        ));
        assert!(!speculation_still_valid("Open Chrome", "Open Safari"));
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
        assert!(report.p95_ms < 1.0, "p95 unexpectedly high: {}", report.p95_ms);
    }
}
