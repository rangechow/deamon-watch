//! Frontend sessions: display contexts owned by the manager, independent of tasks.

use crate::config::SessionLimits;
use crate::util::{new_id, now_ms};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct Session {
    pub session_id: String,
    pub run_id: String,
    pub principal_uid: u32,
    pub read_only: bool,
    pub created_ms: i64,
    pub last_activity_ms: i64,
    pub idle_deadline_ms: i64,
    pub max_deadline_ms: i64,
    pub context: serde_json::Value,
    pub ended: Option<String>,
}

pub struct Registry {
    limits: SessionLimits,
    max: usize,
    pub sessions: BTreeMap<String, Session>,
}

impl Registry {
    pub fn new(limits: SessionLimits, max: usize) -> Self {
        Registry {
            limits,
            max,
            sessions: BTreeMap::new(),
        }
    }

    pub fn create(&mut self, run_id: &str, uid: u32, read_only: bool) -> Result<Session, String> {
        self.expire();
        if self.sessions.values().filter(|s| s.ended.is_none()).count() >= self.max {
            return Err("too many frontend sessions".into());
        }
        let now = now_ms();
        let s = Session {
            session_id: new_id("fs"),
            run_id: run_id.into(),
            principal_uid: uid,
            read_only,
            created_ms: now,
            last_activity_ms: now,
            idle_deadline_ms: now + self.limits.idle_timeout.0 as i64,
            max_deadline_ms: now + self.limits.max_lifetime.0 as i64,
            context: serde_json::Value::Null,
            ended: None,
        };
        self.sessions.insert(s.session_id.clone(), s.clone());
        Ok(s)
    }

    /// Resume: same principal, same run, not expired. Capability is the intersection.
    pub fn resume(&mut self, id: &str, uid: u32, conn_read_only: bool) -> Result<Session, String> {
        self.expire();
        let s = self.sessions.get_mut(id).ok_or("unknown session")?;
        if s.ended.is_some() {
            return Err(format!("session ended: {}", s.ended.clone().unwrap_or_default()));
        }
        if s.principal_uid != uid {
            return Err("session belongs to another principal".into());
        }
        let mut out = s.clone();
        out.read_only = s.read_only || conn_read_only;
        Ok(out)
    }

    /// Explicit user activity extends the idle deadline (never the max lifetime).
    pub fn activity(&mut self, id: &str, uid: u32, context: Option<serde_json::Value>) -> Result<Session, String> {
        // Activity after a deadline must not revive an expired session between sweeps.
        self.expire();
        let idle = self.limits.idle_timeout.0 as i64;
        let s = self.sessions.get_mut(id).ok_or("unknown session")?;
        if s.principal_uid != uid || s.ended.is_some() {
            return Err("session not available".into());
        }
        s.last_activity_ms = now_ms();
        s.idle_deadline_ms = (s.last_activity_ms + idle).min(s.max_deadline_ms);
        if let Some(c) = context {
            s.context = c;
        }
        Ok(s.clone())
    }

    pub fn end(&mut self, id: &str, uid: u32) -> Result<(), String> {
        let s = self.sessions.get_mut(id).ok_or("unknown session")?;
        if s.principal_uid != uid {
            return Err("session belongs to another principal".into());
        }
        s.ended = Some("ended by user".into());
        Ok(())
    }

    pub fn is_valid(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .map(|s| s.ended.is_none() && now_ms() < s.idle_deadline_ms && now_ms() < s.max_deadline_ms)
            .unwrap_or(false)
    }

    /// Authorize the session itself as well as the connecting principal.
    pub fn can_control(&self, id: &str, uid: u32) -> bool {
        self.is_valid(id) && self.sessions.get(id).is_some_and(|s| s.principal_uid == uid && !s.read_only)
    }

    pub fn expire(&mut self) -> Vec<String> {
        let now = now_ms();
        let mut ended = vec![];
        for s in self.sessions.values_mut() {
            if s.ended.is_none() {
                if now >= s.max_deadline_ms {
                    s.ended = Some("max lifetime reached".into());
                    ended.push(s.session_id.clone());
                } else if now >= s.idle_deadline_ms {
                    s.ended = Some("idle timeout".into());
                    ended.push(s.session_id.clone());
                }
            }
        }
        // bounded history of ended sessions
        let ended_ids: Vec<String> = self.sessions.values().filter(|s| s.ended.is_some()).map(|s| s.session_id.clone()).collect();
        if ended_ids.len() > 200 {
            for id in ended_ids.iter().take(ended_ids.len() - 200) {
                self.sessions.remove(id);
            }
        }
        ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Millis;

    #[test]
    fn lifecycle() {
        let mut r = Registry::new(
            SessionLimits {
                idle_timeout: Millis(60_000),
                max_lifetime: Millis(120_000),
            },
            2,
        );
        let s = r.create("run-1", 501, false).unwrap();
        assert!(r.resume(&s.session_id, 502, false).is_err());
        assert!(r.resume(&s.session_id, 501, true).unwrap().read_only);
        r.create("run-1", 501, true).unwrap();
        assert!(r.create("run-1", 501, true).is_err());
        r.end(&s.session_id, 501).unwrap();
        assert!(!r.is_valid(&s.session_id));
    }

    #[test]
    fn activity_cannot_revive_expired_sessions_or_cross_principals() {
        let mut r = Registry::new(
            SessionLimits {
                idle_timeout: Millis(60_000),
                max_lifetime: Millis(120_000),
            },
            4,
        );
        let s = r.create("run", 501, false).unwrap();
        assert!(r.activity(&s.session_id, 502, Some(serde_json::json!({"selected":"wrong"}))).is_err());
        let updated = r.activity(&s.session_id, 501, Some(serde_json::json!({"selected":"api"}))).unwrap();
        assert_eq!(r.resume(&s.session_id, 501, false).unwrap().context, updated.context);
        assert!(r.can_control(&s.session_id, 501));
        assert!(!r.can_control(&s.session_id, 502));
        r.sessions.get_mut(&s.session_id).unwrap().idle_deadline_ms = now_ms() - 1;
        assert!(!r.can_control(&s.session_id, 501));
        assert!(r.activity(&s.session_id, 501, None).is_err());
        assert!(r.resume(&s.session_id, 501, false).is_err());
    }

    #[test]
    fn readonly_session_stays_readonly_on_control_connection_and_activity_caps_lifetime() {
        let mut r = Registry::new(
            SessionLimits {
                idle_timeout: Millis(60_000),
                max_lifetime: Millis(120_000),
            },
            4,
        );
        let s = r.create("run", 501, true).unwrap();
        assert!(r.resume(&s.session_id, 501, false).unwrap().read_only);
        assert!(!r.can_control(&s.session_id, 501));
        let deadline = now_ms() + 1000;
        r.sessions.get_mut(&s.session_id).unwrap().max_deadline_ms = deadline;
        assert_eq!(r.activity(&s.session_id, 501, None).unwrap().idle_deadline_ms, deadline);
        r.sessions.get_mut(&s.session_id).unwrap().max_deadline_ms = now_ms() - 1;
        assert!(r.activity(&s.session_id, 501, None).is_err());
    }
}
