//! User-input-wins: physical mouse/keyboard pauses agent actions; Esc twice within 1s hard-stops.
//!
//! Synthetic Dive events are marked via `mark_synthetic_*` so CGEventTap / pollers can ignore them.
//! On platforms without a live tap, callers poll `escape_double_tap_stop()` and
//! `physical_input_pause_active()`.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static PHYSICAL_PAUSE: AtomicBool = AtomicBool::new(false);
static PHYSICAL_PAUSE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static LAST_ESC_DOWN_MS: AtomicU64 = AtomicU64::new(0);
static ESC_DOUBLE_STOP: AtomicBool = AtomicBool::new(false);
static SYNTHETIC_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

const ESC_DOUBLE_WINDOW_MS: u64 = 1000;
const PHYSICAL_PAUSE_HOLD_MS: u64 = 450;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Mark that Dive itself is injecting input (ignored by physical-input detectors).
pub fn mark_synthetic_activity(hold: Duration) {
    let until = now_ms().saturating_add(hold.as_millis() as u64);
    SYNTHETIC_UNTIL_MS
        .fetch_max(until, Ordering::AcqRel);
}

pub fn is_synthetic_activity_active() -> bool {
    now_ms() < SYNTHETIC_UNTIL_MS.load(Ordering::Acquire)
}

/// Record physical mouse/keyboard activity — pauses agent actions briefly.
pub fn note_physical_input() {
    if is_synthetic_activity_active() {
        return;
    }
    PHYSICAL_PAUSE.store(true, Ordering::Release);
    PHYSICAL_PAUSE_UNTIL_MS.store(
        now_ms().saturating_add(PHYSICAL_PAUSE_HOLD_MS),
        Ordering::Release,
    );
}

/// True while the agent should yield to the user.
pub fn physical_input_pause_active() -> bool {
    if !PHYSICAL_PAUSE.load(Ordering::Acquire) {
        return false;
    }
    let until = PHYSICAL_PAUSE_UNTIL_MS.load(Ordering::Acquire);
    if now_ms() >= until {
        PHYSICAL_PAUSE.store(false, Ordering::Release);
        return false;
    }
    true
}

pub fn clear_physical_pause() {
    PHYSICAL_PAUSE.store(false, Ordering::Release);
    PHYSICAL_PAUSE_UNTIL_MS.store(0, Ordering::Release);
}

/// Feed Esc key-down edges. Returns true when Esc was pressed twice within 1 second
/// (hard-stop). Ignores synthetic Escape.
pub fn note_escape_edge(is_down: bool, synthetic: bool) -> bool {
    if synthetic || is_synthetic_activity_active() {
        return false;
    }
    if !is_down {
        return ESC_DOUBLE_STOP.load(Ordering::Acquire);
    }
    let now = now_ms();
    let prev = LAST_ESC_DOWN_MS.swap(now, Ordering::AcqRel);
    if prev != 0 && now.saturating_sub(prev) <= ESC_DOUBLE_WINDOW_MS && now != prev {
        ESC_DOUBLE_STOP.store(true, Ordering::Release);
        return true;
    }
    false
}

pub fn escape_double_tap_stop() -> bool {
    ESC_DOUBLE_STOP.load(Ordering::Acquire)
}

pub fn clear_escape_double_tap() {
    ESC_DOUBLE_STOP.store(false, Ordering::Release);
    LAST_ESC_DOWN_MS.store(0, Ordering::Release);
}

/// Test helper: reset all flags.
#[cfg(test)]
pub fn reset_for_tests() {
    clear_physical_pause();
    clear_escape_double_tap();
    SYNTHETIC_UNTIL_MS.store(0, Ordering::Release);
}

/// Shared last-cursor sample for detecting physical mouse motion without a tap.
static LAST_CURSOR: Mutex<Option<(i32, i32, Instant)>> = Mutex::new(None);

/// Compare current cursor to last sample; if it moved while Dive is idle, treat as physical.
pub fn poll_cursor_as_physical(x: i32, y: i32) {
    if is_synthetic_activity_active() {
        *LAST_CURSOR.lock() = Some((x, y, Instant::now()));
        return;
    }
    let mut g = LAST_CURSOR.lock();
    if let Some((lx, ly, _)) = *g {
        if (lx - x).abs() > 2 || (ly - y).abs() > 2 {
            note_physical_input();
        }
    }
    *g = Some((x, y, Instant::now()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn esc_twice_within_one_second_stops() {
        reset_for_tests();
        assert!(!note_escape_edge(true, false));
        thread::sleep(Duration::from_millis(30));
        assert!(note_escape_edge(true, false));
        assert!(escape_double_tap_stop());
        clear_escape_double_tap();
        assert!(!escape_double_tap_stop());
    }

    #[test]
    fn synthetic_esc_does_not_stop() {
        reset_for_tests();
        assert!(!note_escape_edge(true, true));
        thread::sleep(Duration::from_millis(30));
        assert!(!note_escape_edge(true, true));
        assert!(!escape_double_tap_stop());
    }

    #[test]
    fn physical_input_pauses_then_clears() {
        reset_for_tests();
        note_physical_input();
        assert!(physical_input_pause_active());
        clear_physical_pause();
        assert!(!physical_input_pause_active());
    }
}
