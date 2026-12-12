//! Message-budget ledger (TECHNICAL-DESIGN §3.4, §13.3).
//!
//! Four independent pools, so that a saturated class can never starve another:
//!
//! * [`Class::Control`] — admitted but not yet started mutations (bounded by the operation
//!   limit; the reserved part is the stop budget).
//! * [`Class::Completion`] — **must not be dropped**: every registered piece of work reserves
//!   one slot when it is registered and keeps it until its completion has been delivered to
//!   the coordinator. Capacity is reserved at registration time, never borrowed later.
//! * [`Class::Output`] — log/subscription data, droppable and reported as a Gap.
//! * [`Class::Check`] — read-only inspections, bounded separately from control work.
//!
//! The ledger only *counts*; it never blocks a thread. A class that is full returns `false`
//! from [`Ledger::try_reserve`] and the caller must either reject explicitly (control) or
//! report the drop (output).

use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Control,
    Completion,
    Output,
    Check,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct LedgerReport {
    pub used: u64,
    pub reserved: u64,
    pub limit: u64,
    pub dropped: u64,
}

#[derive(Default, Debug)]
struct Holding {
    reserved: u64,
    used: u64,
}

#[derive(Default, Debug)]
struct Pool {
    used: u64,
    reserved: u64,
    limit: u64,
    dropped: u64,
    /// Reserved or in-use slots per work item, so a release can never free someone else's.
    holders: BTreeMap<String, Holding>,
}

#[derive(Debug)]
pub struct Ledger {
    pools: Mutex<BTreeMap<Class, Pool>>,
}

impl Ledger {
    pub fn new(limits: &[(Class, u64)]) -> Ledger {
        let mut pools = BTreeMap::new();
        for (c, l) in limits {
            pools.insert(
                *c,
                Pool {
                    used: 0,
                    reserved: 0,
                    limit: *l,
                    dropped: 0,
                    holders: BTreeMap::new(),
                },
            );
        }
        Ledger { pools: Mutex::new(pools) }
    }

    /// Reserve `n` slots for the work item `id`. False when the class has no capacity; the
    /// caller must not proceed with work whose completion could then be lost.
    pub fn try_reserve(&self, class: Class, id: &str, n: u64) -> bool {
        let mut p = self.pools.lock().unwrap();
        let Some(pool) = p.get_mut(&class) else { return false };
        if n > pool.limit - pool.used - pool.reserved {
            return false;
        }
        pool.reserved += n;
        pool.holders.entry(id.to_string()).or_default().reserved += n;
        true
    }

    /// The reserved slots of `id` are now in use (the work started). The holder entry is kept
    /// so that exactly this item's slots can be freed later.
    pub fn commit(&self, class: Class, id: &str) {
        let mut p = self.pools.lock().unwrap();
        let Some(pool) = p.get_mut(&class) else { return };
        let Some(holder) = pool.holders.get_mut(id) else { return };
        let n = std::mem::take(&mut holder.reserved);
        holder.used += n;
        pool.reserved -= n;
        pool.used += n;
    }

    /// Give the reserved slots back (work provably did not start).
    pub fn release(&self, class: Class, id: &str) {
        let mut p = self.pools.lock().unwrap();
        let Some(pool) = p.get_mut(&class) else { return };
        let Some(holder) = pool.holders.get_mut(id) else { return };
        pool.reserved -= std::mem::take(&mut holder.reserved);
        if holder.used == 0 {
            pool.holders.remove(id);
        }
    }

    /// Free the slots of work whose completion has been delivered. An id that this ledger
    /// never saw frees nothing (it must never release another item's capacity).
    pub fn finish(&self, class: Class, id: &str) {
        let mut p = self.pools.lock().unwrap();
        let Some(pool) = p.get_mut(&class) else { return };
        let Some(holder) = pool.holders.remove(id) else { return };
        pool.reserved -= holder.reserved;
        pool.used -= holder.used;
    }

    /// Record a dropped item in a droppable class (output only).
    pub fn record_drop(&self, class: Class, n: u64) {
        let mut p = self.pools.lock().unwrap();
        if let Some(pool) = p.get_mut(&class) {
            pool.dropped += n;
        }
    }

    /// Plain counter use for classes without per-item reservation (control, check).
    pub fn enter(&self, class: Class) -> bool {
        let mut p = self.pools.lock().unwrap();
        let Some(pool) = p.get_mut(&class) else { return false };
        if pool.used + pool.reserved >= pool.limit {
            return false;
        }
        pool.used += 1;
        true
    }

    pub fn leave(&self, class: Class) {
        let mut p = self.pools.lock().unwrap();
        if let Some(pool) = p.get_mut(&class)
            && pool.used > pool.holders.values().map(|h| h.used).sum::<u64>()
        {
            pool.used -= 1;
        }
    }

    pub fn report(&self) -> BTreeMap<Class, LedgerReport> {
        let p = self.pools.lock().unwrap();
        p.iter()
            .map(|(c, pool)| {
                (
                    *c,
                    LedgerReport {
                        used: pool.used,
                        reserved: pool.reserved,
                        limit: pool.limit,
                        dropped: pool.dropped,
                    },
                )
            })
            .collect()
    }

    /// Is there capacity for `n` more completions right now?
    pub fn completion_available(&self, n: u64) -> bool {
        let p = self.pools.lock().unwrap();
        p.get(&Class::Completion)
            .map(|pool| n <= pool.limit - pool.used - pool.reserved)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_is_per_holder() {
        let l = Ledger::new(&[(Class::Completion, 2)]);
        assert!(l.try_reserve(Class::Completion, "exec-1", 1));
        assert!(l.try_reserve(Class::Completion, "exec-2", 1));
        assert!(!l.try_reserve(Class::Completion, "exec-3", 1), "no capacity left");
        // releasing one specific holder frees exactly one slot
        l.release(Class::Completion, "exec-1");
        assert!(l.try_reserve(Class::Completion, "exec-3", 1));
        assert!(!l.try_reserve(Class::Completion, "exec-4", 1));
        // finishing a holder frees its slot; unknown ids never free someone else's
        l.finish(Class::Completion, "exec-2");
        assert!(l.completion_available(1));
        l.finish(Class::Completion, "nonexistent");
        assert!(l.completion_available(1));
        // exec-3 still holds its reservation; exec-2 was finished, exec-1 released
        let r = l.report();
        let c = r[&Class::Completion];
        assert_eq!((c.reserved, c.used, c.limit), (1, 0, 2));
    }

    #[test]
    fn interleaved_completion_only_frees_the_owners_slots() {
        use Class::Completion;
        let ledger = Ledger::new(&[(Completion, 2)]);
        for _ in 0..128 {
            assert!(ledger.try_reserve(Completion, "a", 1));
            ledger.commit(Completion, "a");
            ledger.commit(Completion, "a");
            assert!(ledger.try_reserve(Completion, "b", 1));
            ledger.finish(Completion, "a");
            ledger.finish(Completion, "a");
            let pool = ledger.report()[&Completion];
            assert_eq!((pool.used, pool.reserved), (0, 1));
            ledger.commit(Completion, "b");
            ledger.release(Completion, "b");
            assert!(ledger.try_reserve(Completion, "b", 1));
            ledger.release(Completion, "b");
            assert_eq!(ledger.report()[&Completion].used, 1);
            ledger.finish(Completion, "b");
            assert!(ledger.completion_available(2));
        }
    }

    #[test]
    fn pools_do_not_starve_each_other() {
        let l = Ledger::new(&[(Class::Control, 1), (Class::Output, 1), (Class::Check, 1)]);
        assert!(l.enter(Class::Control));
        assert!(!l.enter(Class::Control), "control is full");
        // an unrelated class is unaffected
        assert!(l.enter(Class::Output));
        assert!(l.enter(Class::Check));
        l.record_drop(Class::Output, 7);
        let r = l.report();
        assert_eq!(r[&Class::Output].dropped, 7);
        assert_eq!(r[&Class::Control].dropped, 0);
        l.leave(Class::Control);
        assert!(l.enter(Class::Control));
    }
}
