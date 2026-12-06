//! Named pause points for deterministic interleaving tests.
//!
//! Production code calls [`Hooks::point`] / [`Hooks::point_blocking`] at a few linearisation
//! boundaries. When no test has armed a point this is a cheap map lookup and returns
//! immediately. A test arms a point, waits until a task has *arrived* at it, performs other
//! actions (e.g. submits a stop), then releases it.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
struct PointState {
    armed: bool,
    arrived: u64,
    released: bool,
}

#[derive(Default)]
pub struct Point {
    st: Mutex<PointState>,
    cv: Condvar,
}

#[derive(Default)]
pub struct Hooks {
    points: Mutex<HashMap<String, Arc<Point>>>,
}

pub const COMMIT: &str = "commit";
pub const GATE_RELEASE: &str = "gate_release";
pub const RUN_OP: &str = "run_op";

impl Hooks {
    fn get(&self, name: &str) -> Option<Arc<Point>> {
        let m = self.points.lock().unwrap();
        if m.is_empty() {
            return None;
        }
        m.get(name).cloned()
    }

    /// Arm `name`: subsequent arrivals block until [`release`](Self::release).
    pub fn arm(&self, name: &str) {
        let p = Arc::new(Point::default());
        p.st.lock().unwrap().armed = true;
        self.points.lock().unwrap().insert(name.to_string(), p);
    }

    pub fn release(&self, name: &str) {
        if let Some(p) = self.points.lock().unwrap().remove(name) {
            let mut s = p.st.lock().unwrap();
            s.released = true;
            s.armed = false;
            p.cv.notify_all();
        }
    }

    /// Block (synchronously) until at least `n` arrivals at an armed point.
    pub fn wait_arrived(&self, name: &str, n: u64, timeout: Duration) -> bool {
        let Some(p) = self.get(name) else { return false };
        let deadline = std::time::Instant::now() + timeout;
        let mut s = p.st.lock().unwrap();
        while s.arrived < n {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            s = p.cv.wait_timeout(s, left).unwrap().0;
        }
        true
    }

    /// Synchronous pause point (std threads).
    pub fn point_blocking(&self, name: &str) {
        let Some(p) = self.get(name) else { return };
        let mut s = p.st.lock().unwrap();
        if !s.armed {
            return;
        }
        s.arrived += 1;
        p.cv.notify_all();
        while !s.released {
            s = p.cv.wait(s).unwrap();
        }
    }

    /// Async pause point (polls; only ever slow when armed by a test).
    pub async fn point(&self, name: &str) {
        let Some(p) = self.get(name) else { return };
        {
            let mut s = p.st.lock().unwrap();
            if !s.armed {
                return;
            }
            s.arrived += 1;
            p.cv.notify_all();
        }
        loop {
            if p.st.lock().unwrap().released {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

pub const GATE_RELEASE_A: &str = "gate_release:a";
pub const GATE_RELEASE_B: &str = "gate_release:b";
