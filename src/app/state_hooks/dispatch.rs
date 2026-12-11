use super::model::{ActiveIndex, Kind, Notice, Snapshot};
use crate::app::Core;
use crate::config::ProjectConfig;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const PER_SERVICE_QUEUE: usize = 16;
const TOTAL_QUEUE: usize = 4096;

#[derive(Default)]
struct Slot {
    active: bool,
    episode: u64,
    revision: u64,
    announced: bool,
    delivered: bool,
    completed: Option<Instant>,
    delivery_blocked: bool,
}

impl Slot {
    fn update(&mut self, condition: Option<bool>, restart: bool) {
        if restart || condition == Some(false) {
            self.active = false;
            self.announced = false;
            self.delivered = false;
            self.completed = None;
        }
        if condition == Some(true) && !self.active {
            self.active = true;
            self.episode += 1;
        }
    }
}

struct Tracker {
    uid: String,
    config: Arc<ProjectConfig>,
    slots: [Slot; 4],
    last_alive_instance: Option<String>,
    budget_epoch: u64,
    fence: u64,
    suppressed: bool,
}

impl Tracker {
    fn new(s: &Snapshot, fence: u64) -> Self {
        Self {
            uid: s.uid.clone(),
            config: s.config.clone(),
            slots: std::array::from_fn(|_| Slot::default()),
            last_alive_instance: None,
            budget_epoch: s.budget_epoch,
            fence,
            suppressed: false,
        }
    }
}

#[derive(Default)]
struct State {
    trackers: BTreeMap<String, Tracker>,
    queue: VecDeque<Notice>,
    running: BTreeSet<String>,
    next_id: u64,
    next_fence: u64,
    dropped: u64,
}

/// Captured events are bounded independently of lifecycle and log queues. All callers that
/// also need Core acquire Core first; no path acquires Core while holding this mutex.
#[derive(Default)]
pub(crate) struct Dispatcher {
    inner: Mutex<State>,
    pub(super) wake: tokio::sync::Notify,
}

impl Dispatcher {
    pub(crate) fn record(&self, core: &Core) {
        if !core.cfg.services.values().any(|service| !service.hooks.is_empty()) {
            self.record_snapshots(Vec::new(), Instant::now());
            return;
        }
        let active = ActiveIndex::new(core);
        let snapshots: Vec<_> = core
            .cfg
            .services
            .keys()
            .filter_map(|sid| Snapshot::read_with_index(core, sid, &active))
            .collect();
        self.record_snapshots(snapshots, Instant::now());
    }

    fn record_snapshots(&self, snapshots: Vec<Snapshot>, now: Instant) {
        let mut state = self.inner.lock().unwrap();
        let retained: BTreeSet<_> = snapshots.iter().map(|s| s.sid.clone()).collect();
        state.trackers.retain(|sid, _| retained.contains(sid));
        state.queue.retain(|n| retained.contains(&n.snapshot.sid));
        let mut changed = false;
        for s in snapshots {
            let replace = state.trackers.get(&s.sid).is_none_or(|t| t.uid != s.uid);
            if replace {
                state.next_fence += 1;
                let tracker = Tracker::new(&s, state.next_fence);
                state.trackers.insert(s.sid.clone(), tracker);
                state.queue.retain(|n| n.snapshot.sid != s.sid);
            }
            let mut tracker = state.trackers.remove(&s.sid).unwrap();
            for kind in Kind::ALL {
                if !Arc::ptr_eq(&tracker.config, &s.config) && kind.config(&tracker.config.services[&s.sid].hooks) != kind.config(s.hooks()) {
                    let slot = &mut tracker.slots[kind.index()];
                    *slot = Slot {
                        revision: slot.revision + 1,
                        episode: slot.episode,
                        ..Default::default()
                    };
                    state.queue.retain(|n| n.snapshot.sid != s.sid || n.kind != kind);
                }
            }
            tracker.config = s.config.clone();
            let new_instance = s.live == crate::app::Live::Alive && tracker.last_alive_instance != s.instance;
            if s.live == crate::app::Live::Alive {
                tracker.last_alive_instance = s.instance.clone();
            }
            let budget_reset = tracker.budget_epoch != s.budget_epoch;
            tracker.budget_epoch = s.budget_epoch;
            // Each newly entered suppression invalidates already prepared deliveries as
            // well as queued work. It does not erase the real observed state.
            if s.suppressed && !tracker.suppressed {
                state.next_fence += 1;
                tracker.fence = state.next_fence;
                state.queue.retain(|n| n.snapshot.sid != s.sid);
                for slot in &mut tracker.slots {
                    if !slot.delivered {
                        slot.announced = false;
                    }
                }
            }
            tracker.suppressed = s.suppressed;
            for kind in Kind::ALL {
                let condition = s.condition(kind);
                let slot = &mut tracker.slots[kind.index()];
                slot.update(
                    condition,
                    (new_instance && matches!(kind, Kind::Up | Kind::Hang)) || (budget_reset && kind == Kind::Exhausted),
                );
                let blocked = s.blocked(kind);
                if s.delivery_blocked(kind) {
                    if !slot.delivery_blocked {
                        state.queue.retain(|n| n.snapshot.sid != s.sid || n.kind != kind);
                    }
                    if kind != Kind::Up || !slot.delivered {
                        slot.announced = false;
                        slot.completed = None;
                    }
                }
                slot.delivery_blocked = s.delivery_blocked(kind);
                if blocked || condition != Some(true) {
                    continue;
                }
                let Some(hook) = kind.config(s.hooks()) else { continue };
                let repeat = slot.announced
                    && hook
                        .repeat_interval
                        .is_some_and(|interval| slot.completed.is_some_and(|done| now.saturating_duration_since(done) >= interval.dur()));
                if slot.announced && !repeat {
                    continue;
                }
                // A repeat never overlaps any notification for the same service.
                if repeat && state.running.contains(&s.sid) {
                    continue;
                }
                if state
                    .queue
                    .iter()
                    .any(|n| n.snapshot.sid == s.sid && n.kind == kind && n.episode == slot.episode)
                {
                    continue;
                }
                if state.queue.len() >= TOTAL_QUEUE || state.queue.iter().filter(|n| n.snapshot.sid == s.sid).count() >= PER_SERVICE_QUEUE {
                    state.dropped = state.dropped.saturating_add(1);
                    continue;
                }
                state.next_id += 1;
                let id = state.next_id;
                state.queue.push_back(Notice {
                    id,
                    kind,
                    snapshot: s.clone(),
                    episode: slot.episode,
                    revision: slot.revision,
                    fence: tracker.fence,
                    repeat,
                });
                slot.announced = true;
                // Keep the previous completion until this invocation actually finishes.
                // Pending/running work already prevents overlap; clearing the clock here
                // would permanently disable repeats if Unknown invalidated queued work.
                changed = true;
            }
            state.trackers.insert(s.sid.clone(), tracker);
        }
        drop(state);
        if changed {
            self.wake.notify_one();
        }
    }

    pub(super) fn take(&self, core: &Core) -> Option<Notice> {
        if core.commits_in_flight != 0 {
            return None;
        }
        let mut state = self.inner.lock().unwrap();
        let mut index = 0;
        while index < state.queue.len() {
            let n = &state.queue[index];
            if !valid(&state, core, n) {
                state.queue.remove(index);
                continue;
            }
            if state.running.contains(&n.snapshot.sid) {
                index += 1;
                continue;
            }
            let n = state.queue.remove(index).unwrap();
            state.running.insert(n.snapshot.sid.clone());
            return Some(n);
        }
        None
    }

    /// Called under Core's lock immediately before opening the executor gate.
    pub(super) fn permit(&self, core: &Core, n: &Notice) -> bool {
        core.commits_in_flight == 0 && valid(&self.inner.lock().unwrap(), core, n)
    }

    pub(super) fn started(&self, n: &Notice) {
        let mut state = self.inner.lock().unwrap();
        if let Some(t) = state.trackers.get_mut(&n.snapshot.sid)
            && t.fence == n.fence
            && t.slots[n.kind.index()].episode == n.episode
            && t.slots[n.kind.index()].revision == n.revision
        {
            t.slots[n.kind.index()].delivered = true;
        }
    }

    pub(super) fn complete(&self, n: &Notice, attempted: bool, cleaned: bool) {
        let mut state = self.inner.lock().unwrap();
        if cleaned {
            state.running.remove(&n.snapshot.sid);
        }
        if let Some(t) = state.trackers.get_mut(&n.snapshot.sid)
            && t.fence == n.fence
            && t.slots[n.kind.index()].episode == n.episode
            && t.slots[n.kind.index()].revision == n.revision
        {
            let slot = &mut t.slots[n.kind.index()];
            if attempted {
                slot.completed = Some(Instant::now());
            } else if !n.repeat {
                slot.announced = slot.delivered;
                slot.completed = None;
            }
        }
        drop(state);
        self.wake.notify_one();
    }

    pub(super) fn take_dropped(&self) -> u64 {
        std::mem::take(&mut self.inner.lock().unwrap().dropped)
    }
}

fn valid(state: &State, core: &Core, n: &Notice) -> bool {
    let Some(s) = Snapshot::read(core, &n.snapshot.sid) else { return false };
    let Some(t) = state.trackers.get(&s.sid) else { return false };
    if s.uid != n.snapshot.uid
        || t.fence != n.fence
        || s.delivery_blocked(n.kind)
        || t.slots[n.kind.index()].revision != n.revision
        || n.kind.config(s.hooks()) != Some(n.hook())
    {
        return false;
    }
    if n.kind == Kind::Exhausted && s.budget_epoch != n.snapshot.budget_epoch {
        return false;
    }
    // Initial events describe observed transitions and preserve order even if a service
    // recovered quickly. Repeats describe *current* conditions and must never outlive them.
    !n.repeat || (s.condition(n.kind) == Some(true) && t.slots[n.kind.index()].episode == n.episode)
}

#[cfg(test)]
pub(super) mod test_support {
    use super::*;
    impl Dispatcher {
        pub(in crate::app::state_hooks) fn feed(&self, snapshots: Vec<Snapshot>, now: Instant) {
            self.record_snapshots(snapshots, now);
        }
        pub(in crate::app::state_hooks) fn queued(&self) -> Vec<Notice> {
            self.inner.lock().unwrap().queue.iter().cloned().collect()
        }
        pub(in crate::app::state_hooks) fn drain(&self) -> Vec<Notice> {
            self.inner.lock().unwrap().queue.drain(..).collect()
        }
    }
}
