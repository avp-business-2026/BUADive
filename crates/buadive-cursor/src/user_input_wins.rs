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
static ESC_WAS_DOWN: AtomicBool = AtomicBool::new(false);
static ESC_DOUBLE_STOP: AtomicBool = AtomicBool::new(false);
static SYNTHETIC_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

const ESC_DOUBLE_WINDOW_MS: u64 = 1000;
/// Idle hold after last physical motion before auto-resume (Skydive-style).
const PHYSICAL_PAUSE_HOLD_MS: u64 = 800;
/// First edge when pause becomes active (for one-shot logging).
static PHYSICAL_PAUSE_EDGE: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Mark that Dive itself is injecting input (ignored by physical-input detectors).
pub fn mark_synthetic_activity(hold: Duration) {
    let until = now_ms().saturating_add(hold.as_millis() as u64);
    SYNTHETIC_UNTIL_MS.fetch_max(until, Ordering::AcqRel);
}

pub fn is_synthetic_activity_active() -> bool {
    now_ms() < SYNTHETIC_UNTIL_MS.load(Ordering::Acquire)
}

/// Record physical mouse/keyboard activity — pauses agent actions briefly.
pub fn note_physical_input() {
    if is_synthetic_activity_active() || crate::input::is_synthetic_pointer_active() {
        return;
    }
    let was = PHYSICAL_PAUSE.swap(true, Ordering::AcqRel);
    if !was {
        PHYSICAL_PAUSE_EDGE.store(true, Ordering::Release);
    }
    PHYSICAL_PAUSE_UNTIL_MS.store(
        now_ms().saturating_add(PHYSICAL_PAUSE_HOLD_MS),
        Ordering::Release,
    );
}

/// Consume a one-shot edge when physical pause just became active (for `paused: physical input` logs).
pub fn take_physical_pause_started() -> bool {
    PHYSICAL_PAUSE_EDGE.swap(false, Ordering::AcqRel)
}

/// True while the agent should yield to the user. Auto-clears after idle hold.
pub fn physical_input_pause_active() -> bool {
    if !PHYSICAL_PAUSE.load(Ordering::Acquire) {
        return false;
    }
    let until = PHYSICAL_PAUSE_UNTIL_MS.load(Ordering::Acquire);
    if now_ms() >= until {
        PHYSICAL_PAUSE.store(false, Ordering::Release);
        PHYSICAL_PAUSE_EDGE.store(false, Ordering::Release);
        return false;
    }
    true
}

pub fn clear_physical_pause() {
    PHYSICAL_PAUSE.store(false, Ordering::Release);
    PHYSICAL_PAUSE_UNTIL_MS.store(0, Ordering::Release);
    PHYSICAL_PAUSE_EDGE.store(false, Ordering::Release);
}

/// Milliseconds remaining on the current physical-pause hold (0 if inactive).
pub fn physical_pause_remaining_ms() -> u64 {
    if !PHYSICAL_PAUSE.load(Ordering::Acquire) {
        return 0;
    }
    let until = PHYSICAL_PAUSE_UNTIL_MS.load(Ordering::Acquire);
    until.saturating_sub(now_ms())
}

/// Feed Esc key state. Counts **rising edges** only (false→true), so a held Esc polled every
/// 16 ms is one press — not an Esc-twice. `synthetic` is Dive's own Escape hotkey; general
/// synthetic mouse/hotkey activity does **not** swallow physical Esc (hard-stop must win).
pub fn note_escape_edge(is_down: bool, synthetic: bool) -> bool {
    if synthetic {
        if !is_down {
            ESC_WAS_DOWN.store(false, Ordering::Release);
        }
        return ESC_DOUBLE_STOP.load(Ordering::Acquire);
    }
    let was_down = ESC_WAS_DOWN.swap(is_down, Ordering::AcqRel);
    if !is_down {
        return ESC_DOUBLE_STOP.load(Ordering::Acquire);
    }
    if was_down {
        // Level still held — not a new press.
        return ESC_DOUBLE_STOP.load(Ordering::Acquire);
    }
    // Rising edge.
    let now = now_ms();
    let prev = LAST_ESC_DOWN_MS.swap(now, Ordering::AcqRel);
    if prev != 0 && now.saturating_sub(prev) <= ESC_DOUBLE_WINDOW_MS {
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
    ESC_WAS_DOWN.store(false, Ordering::Release);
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
    if is_synthetic_activity_active() || crate::input::is_synthetic_pointer_active() {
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
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    // Process-wide atomics — serialize these tests so parallel cargo threads don't race.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn esc_twice_within_one_second_stops() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_for_tests();
        assert!(!note_escape_edge(true, false)); // press 1
        assert!(!note_escape_edge(false, false)); // release
        thread::sleep(Duration::from_millis(30));
        assert!(note_escape_edge(true, false)); // press 2
        assert!(escape_double_tap_stop());
        clear_escape_double_tap();
        assert!(!escape_double_tap_stop());
    }

    #[test]
    fn esc_held_level_is_one_press() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_for_tests();
        assert!(!note_escape_edge(true, false));
        // Simulate 16ms notch polls while held.
        assert!(!note_escape_edge(true, false));
        assert!(!note_escape_edge(true, false));
        assert!(!escape_double_tap_stop());
        assert!(!note_escape_edge(false, false));
        thread::sleep(Duration::from_millis(30));
        assert!(note_escape_edge(true, false));
        assert!(escape_double_tap_stop());
    }

    #[test]
    fn synthetic_esc_does_not_stop() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_for_tests();
        assert!(!note_escape_edge(true, true));
        assert!(!note_escape_edge(false, true));
        thread::sleep(Duration::from_millis(30));
        assert!(!note_escape_edge(true, true));
        assert!(!escape_double_tap_stop());
    }

    #[test]
    fn physical_esc_counts_during_synthetic_mouse() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_for_tests();
        mark_synthetic_activity(Duration::from_millis(400));
        assert!(!note_escape_edge(true, false));
        assert!(!note_escape_edge(false, false));
        thread::sleep(Duration::from_millis(30));
        assert!(note_escape_edge(true, false));
        assert!(escape_double_tap_stop());
    }

    #[test]
    fn physical_input_pauses_then_clears() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_for_tests();
        note_physical_input();
        assert!(physical_input_pause_active());
        clear_physical_pause();
        assert!(!physical_input_pause_active());
    }
}
