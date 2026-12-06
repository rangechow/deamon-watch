//! Resource counters for one verified process; never aggregates descendants.

use super::{OsIdentity, ProcLookup, verify};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct ProcessSample {
    pub pid: i32,
    pub identity: OsIdentity,
    pub uid: u32,
    pub name: String,
    pub cpu_time_ns: u64,
    pub rss_bytes: u64,
    pub uptime_ms: u64,
    pub sampled_at_ms: i64,
    pub at: Instant,
}

pub fn sample_process(pid: i32, identity: &OsIdentity) -> Result<ProcessSample, String> {
    let p = match verify(pid, identity) {
        ProcLookup::Found(p) if !p.zombie => p,
        _ => return Err("process is absent, replaced or unverifiable".into()),
    };
    let (cpu_time_ns, rss_bytes, uptime_ms) = counters(pid, identity)?;
    match verify(pid, identity) {
        ProcLookup::Found(after) if !after.zombie && after.uid == p.uid => {}
        _ => return Err("process changed during resource sampling".into()),
    }
    Ok(ProcessSample {
        pid,
        identity: identity.clone(),
        uid: p.uid,
        name: p.comm,
        cpu_time_ns,
        rss_bytes,
        uptime_ms,
        sampled_at_ms: crate::util::now_ms(),
        at: Instant::now(),
    })
}

#[cfg(target_os = "macos")]
fn counters(pid: i32, identity: &OsIdentity) -> Result<(u64, u64, u64), String> {
    let mut task: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&task) as i32;
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, &mut task as *mut _ as *mut libc::c_void, size) };
    if got != size {
        return Err(format!("resource counters: {}", std::io::Error::last_os_error()));
    }
    let OsIdentity::Macos { start_sec, start_usec, .. } = identity else {
        return Err("OS identity mismatch".into());
    };
    let start_ms = start_sec.parse::<u64>().map_err(|e| e.to_string())?.saturating_mul(1000) + start_usec.parse::<u64>().map_err(|e| e.to_string())? / 1000;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as u64;
    Ok((
        task.pti_total_user.saturating_add(task.pti_total_system),
        task.pti_resident_size,
        now.saturating_sub(start_ms),
    ))
}

#[cfg(target_os = "linux")]
fn counters(pid: i32, identity: &OsIdentity) -> Result<(u64, u64, u64), String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|e| e.to_string())?;
    let close = stat.rfind(')').ok_or("invalid process stat")?;
    let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    let number = |index: usize| -> Result<u64, String> {
        fields
            .get(index)
            .ok_or_else(|| "short process stat".to_string())?
            .parse::<u64>()
            .map_err(|e| e.to_string())
    };
    let OsIdentity::Linux { start_ticks, .. } = identity else {
        return Err("OS identity mismatch".into());
    };
    if fields.get(19).copied() != Some(start_ticks.as_str()) {
        return Err("process replaced during sampling".into());
    }
    let ticks_per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if ticks_per_sec <= 0 || page_size <= 0 {
        return Err("system clock/page size unavailable".into());
    }
    let ticks = number(11)?.saturating_add(number(12)?);
    let cpu_ns = ((ticks as u128 * 1_000_000_000) / ticks_per_sec as u128).min(u64::MAX as u128) as u64;
    let rss = number(21)?.saturating_mul(page_size as u64);
    let uptime = std::fs::read_to_string("/proc/uptime").map_err(|e| e.to_string())?;
    let system_secs = uptime
        .split_whitespace()
        .next()
        .ok_or("invalid system uptime")?
        .parse::<f64>()
        .map_err(|e| e.to_string())?;
    let uptime_ms = ((system_secs - number(19)? as f64 / ticks_per_sec as f64).max(0.0) * 1000.0) as u64;
    Ok((cpu_ns, rss, uptime_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_real_process_and_rejects_wrong_birth() {
        let pid = std::process::id() as i32;
        let identity = crate::platform::self_identity().unwrap();
        let sample = sample_process(pid, &identity).unwrap();
        assert_eq!(sample.pid, pid);
        assert!(sample.rss_bytes > 0);
        assert!(!sample.name.is_empty());
        let mut wrong = identity.clone();
        match &mut wrong {
            OsIdentity::Macos { start_sec, .. } => *start_sec = "0".into(),
            OsIdentity::Linux { start_ticks, .. } => *start_ticks = "0".into(),
        }
        assert!(sample_process(pid, &wrong).is_err());
    }
}
