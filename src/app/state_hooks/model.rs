use crate::app::{Core, HangStatus, Live};
use crate::config::{Management, OnHang, ProjectConfig, ServiceHooks, StateHook};
use crate::store::model::{Action, Desired, Operation, Source, SuppressionKind};
use crate::util::now_ms;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Up,
    Down,
    Hang,
    Exhausted,
}

impl Kind {
    pub(super) const ALL: [Self; 4] = [Self::Up, Self::Down, Self::Hang, Self::Exhausted];

    pub(super) fn index(self) -> usize {
        match self {
            Self::Up => 0,
            Self::Down => 1,
            Self::Hang => 2,
            Self::Exhausted => 3,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Up => "on_up",
            Self::Down => "on_down",
            Self::Hang => "on_hang",
            Self::Exhausted => "on_recovery_exhausted",
        }
    }

    pub(super) fn config(self, hooks: &ServiceHooks) -> Option<&StateHook> {
        match self {
            Self::Up => hooks.on_up.as_ref(),
            Self::Down => hooks.on_down.as_ref(),
            Self::Hang => hooks.on_hang.as_ref(),
            Self::Exhausted => hooks.on_recovery_exhausted.as_ref(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ActiveFlags {
    recovery_active: bool,
    resume_active: bool,
    lifecycle_busy: bool,
    recovery_restart: bool,
}

impl ActiveFlags {
    fn include(&mut self, op: &Operation) {
        self.resume_active |= op.source == Source::Resume;
        if op.source == Source::Recovery {
            self.recovery_active = true;
            self.recovery_restart |= op.action == Action::Restart;
        } else {
            self.lifecycle_busy |= matches!(
                op.action,
                Action::Start | Action::Stop | Action::StopUntilRecovery | Action::Restart | Action::Exit | Action::Include
            ) || (matches!(op.action, Action::Sequence(_)) && op.extra["stage_running"]["kind"] == "operation");
        }
    }
}

/// One pass over operation history serves every snapshot captured by a state update.
#[derive(Default)]
pub(super) struct ActiveIndex {
    services: BTreeMap<String, ActiveFlags>,
}

impl ActiveIndex {
    pub(super) fn new(core: &Core) -> Self {
        let mut index = Self::default();
        for op in core.state.operations.iter().filter(|op| !op.is_terminal()) {
            for target in &op.targets {
                index.services.entry(target.uid.clone()).or_default().include(op);
            }
        }
        index
    }
}

#[derive(Clone, Debug)]
pub(super) struct Snapshot {
    pub sid: String,
    pub uid: String,
    /// Frozen config is shared by pending notifications rather than copying every command
    /// and inherited environment once per event.
    pub config: Arc<ProjectConfig>,
    pub live: Live,
    pub instance: Option<String>,
    pub pid: Option<i32>,
    pub reason: String,
    pub hang_reason: String,
    pub used: u32,
    pub limit: u32,
    pub budget_epoch: u64,
    pub suppressed: bool,
    pub expected_down: bool,
    pub lifecycle_busy: bool,
    pub hung: Option<bool>,
    pub exhausted: Option<bool>,
}

impl Snapshot {
    pub(super) fn read(c: &Core, sid: &str) -> Option<Self> {
        let r = c.state.services.get(sid)?;
        let mut active = ActiveFlags::default();
        for op in c
            .state
            .operations
            .iter()
            .filter(|op| !op.is_terminal() && op.targets.iter().any(|target| target.uid == r.uid))
        {
            active.include(op);
        }
        Self::read_active(c, sid, active)
    }

    pub(super) fn read_with_index(c: &Core, sid: &str, index: &ActiveIndex) -> Option<Self> {
        let uid = &c.state.services.get(sid)?.uid;
        Self::read_active(c, sid, index.services.get(uid).copied().unwrap_or_default())
    }

    pub(super) fn hooks(&self) -> &ServiceHooks {
        &self.config.services[&self.sid].hooks
    }

    fn read_active(c: &Core, sid: &str, active: ActiveFlags) -> Option<Self> {
        let cfg = c.cfg.services.get(sid)?;
        let r = c.state.services.get(sid).filter(|r| r.included)?;
        if cfg.hooks.is_empty() {
            return None;
        }
        let rt = c.rt.get(sid);
        let obs = rt.map(|rt| &rt.obs);
        let live = obs.map_or(Live::NotObserved, |obs| obs.liveness);
        let hang = rt.and_then(|rt| rt.hang.as_ref());
        let instance = obs
            .and_then(|obs| obs.instance_id.as_deref())
            .or_else(|| r.instance.as_ref().map(|i| i.instance_id.as_str()));
        let suppressed = c.bootstrapping
            || c.reloading
            || c.exiting.is_some()
            || c.restricted.is_some()
            || r.desired == Desired::Stopped
            || c.state
                .suppressions
                .iter()
                .any(|s| s.targets.contains(&r.uid) && matches!(s.kind, SuppressionKind::UserPause | SuppressionKind::TaskPause));
        let expected_down = r.instance.as_ref().is_some_and(|i| i.expected_end.is_some()) || active.recovery_restart;
        let hung = if cfg.hang_check.is_none() || matches!(live, Live::Absent | Live::Zombie) {
            Some(false)
        } else if live != Live::Alive {
            None
        } else {
            let in_grace = cfg
                .hang_check
                .as_ref()
                .is_some_and(|h| now_ms().saturating_sub(rt.map_or(0, |rt| rt.started_at_ms)) < h.startup_grace.0 as i64);
            match hang {
                Some(h) if h.confirmed_instance_id.is_none() || h.confirmed_instance_id.as_deref() != instance => None,
                Some(h) if h.status == HangStatus::Unknown || h.status == HangStatus::Checking => None,
                Some(h) if h.confirmed_hung == Some(true) && !in_grace => Some(true),
                _ => Some(false),
            }
        };
        let exhausted = if !cfg.enabled
            || cfg.management != Management::Managed
            || !cfg.recovery.enabled
            || r.budget.used < r.budget.limit
            || r.resume.is_some()
            || active.recovery_active
            || active.resume_active
        {
            Some(false)
        } else {
            match live {
                Live::Absent | Live::Zombie => Some(true),
                Live::Alive => {
                    if cfg.recovery.on_hang == OnHang::Restart {
                        hung
                    } else {
                        Some(false)
                    }
                }
                _ => None,
            }
        };
        Some(Self {
            sid: sid.into(),
            uid: r.uid.clone(),
            config: c.cfg.clone(),
            live,
            instance: instance.map(String::from),
            pid: obs.and_then(|obs| obs.pid),
            reason: obs.map_or_else(|| "not yet observed".into(), |obs| obs.reason.clone()),
            hang_reason: hang.map(|h| h.last_reason.clone()).unwrap_or_default(),
            used: r.budget.used,
            limit: r.budget.limit,
            budget_epoch: r.budget.epoch,
            suppressed,
            expected_down,
            lifecycle_busy: active.lifecycle_busy,
            hung,
            exhausted,
        })
    }

    pub(super) fn condition(&self, kind: Kind) -> Option<bool> {
        match kind {
            Kind::Up => match self.live {
                Live::Alive => Some(true),
                Live::Absent | Live::Zombie => Some(false),
                _ => None,
            },
            Kind::Down => match self.live {
                Live::Alive => Some(false),
                Live::Absent | Live::Zombie => Some(true),
                _ => None,
            },
            Kind::Hang => self.hung,
            Kind::Exhausted => self.exhausted,
        }
    }

    pub(super) fn blocked(&self, kind: Kind) -> bool {
        self.delivery_blocked(kind) || (kind == Kind::Down && self.expected_down)
    }

    pub(super) fn delivery_blocked(&self, kind: Kind) -> bool {
        self.suppressed || (kind != Kind::Up && self.lifecycle_busy)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Notice {
    pub id: u64,
    pub kind: Kind,
    pub snapshot: Snapshot,
    pub episode: u64,
    pub revision: u64,
    pub fence: u64,
    pub repeat: bool,
}

impl Notice {
    pub(super) fn hook(&self) -> &StateHook {
        self.kind
            .config(self.snapshot.hooks())
            .expect("a notification retains the configuration that declared its hook")
    }

    pub(super) fn reason(&self) -> String {
        match self.kind {
            Kind::Hang => self.snapshot.hang_reason.clone(),
            Kind::Exhausted => format!("recovery budget exhausted ({}/{})", self.snapshot.used, self.snapshot.limit),
            _ => self.snapshot.reason.clone(),
        }
    }
}
