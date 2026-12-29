//! Continuous low-fps screen capture into a ring buffer so the agent critical path
//! never waits on a fresh screenshot. Callers read `latest()`; a background sampler
//! refreshes at ~2–4 Hz when started.

use crate::cv_watch::{capture_cv_frame, LumaFrame};
use parking_lot::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const RING_CAP: usize = 4;

#[derive(Debug, Clone)]
pub struct RingFrame {
    pub frame: LumaFrame,
    pub captured_at: Instant,
}

#[derive(Default)]
struct RingInner {
    slots: Vec<Option<RingFrame>>,
    write: usize,
}

/// Process-wide continuous capture ring.
#[derive(Clone, Default)]
pub struct FrameRing {
    inner: Arc<RwLock<RingInner>>,
    running: Arc<AtomicBool>,
    /// Bumped on stop/start so a stale sampler exits even if `running` flips true again
    /// before its sleep ends.
    generation: Arc<AtomicU64>,
}

impl FrameRing {
    pub fn global() -> &'static FrameRing {
        static RING: std::sync::OnceLock<FrameRing> = std::sync::OnceLock::new();
        RING.get_or_init(FrameRing::default)
    }

    /// Push a frame (used by the sampler and tests).
    pub fn push(&self, frame: LumaFrame) {
        let entry = RingFrame {
            frame,
            captured_at: Instant::now(),
        };
        let mut g = self.inner.write();
        if g.slots.len() < RING_CAP {
            g.slots.resize_with(RING_CAP, || None);
        }
        let idx = g.write % RING_CAP;
        g.slots[idx] = Some(entry);
        g.write = g.write.wrapping_add(1);
    }

    /// Latest frame if any (may be a few hundred ms old — still fresher than on-demand capture).
    pub fn latest(&self) -> Option<RingFrame> {
        let g = self.inner.read();
        if g.slots.is_empty() {
            return None;
        }
        let mut best: Option<&RingFrame> = None;
        for slot in &g.slots {
            if let Some(f) = slot {
                if best.is_none_or(|b| f.captured_at >= b.captured_at) {
                    best = Some(f);
                }
            }
        }
        best.cloned()
    }

    pub fn clear(&self) {
        let mut g = self.inner.write();
        g.slots.clear();
        g.write = 0;
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// Start background sampling at `interval`. Idempotent while already running.
    pub fn start_sampler(&self, interval: Duration) {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let sampler_gen = self.generation.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let ring = self.clone();
        let _ = thread::Builder::new()
            .name("buadive-frame-ring".into())
            .spawn(move || {
                while ring.running.load(Ordering::Relaxed)
                    && ring.generation.load(Ordering::Relaxed) == sampler_gen
                {
                    match capture_cv_frame(None) {
                        Ok(frame) => ring.push(frame),
                        Err(_) => {
                            // Permission / transient errors — keep trying slowly.
                        }
                    }
                    thread::sleep(interval);
                }
            });
    }

    pub fn stop_sampler(&self) {
        self.running.store(false, Ordering::SeqCst);
        // Invalidate any in-flight sampler so a quick restart cannot leave two threads.
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

/// Ensure the global ring is sampling (call on listen start / app boot).
pub fn ensure_frame_ring_running() {
    FrameRing::global().start_sampler(Duration::from_millis(280));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cv_watch::{CV_H, CV_W};

    fn dummy_frame(hwnd: isize) -> LumaFrame {
        LumaFrame {
            hwnd,
            bounds: (0, 0, 100, 100),
            region: None,
            luma: vec![40; CV_W * CV_H],
            edges: vec![0; CV_W * CV_H],
        }
    }

    #[test]
    fn ring_keeps_latest() {
        let ring = FrameRing::default();
        ring.push(dummy_frame(1));
        thread::sleep(Duration::from_millis(2));
        ring.push(dummy_frame(2));
        let latest = ring.latest().expect("frame");
        assert_eq!(latest.frame.hwnd, 2);
    }
}
