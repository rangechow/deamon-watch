use super::{OsIdentity, ProcInfo, ProcLookup};

#[repr(C)]
struct NativeInfo {
    pid: i32,
    ppid: i32,
    pgid: i32,
    uid: u32,
    start_sec: i64,
    start_usec: i64,
    zombie: i32,
    comm: [libc::c_char; 32],
}

unsafe extern "C" {
    fn dw_macos_proc_lookup(pid: i32, info: *mut NativeInfo) -> i32;
}

pub(super) fn lookup(pid: i32) -> ProcLookup {
    let mut info: NativeInfo = unsafe { std::mem::zeroed() };
    match unsafe { dw_macos_proc_lookup(pid, &mut info) } {
        0 => ProcLookup::Absent,
        1 => {
            let Some((boot_sec, boot_usec)) = super::boot_time() else {
                return ProcLookup::Unknown("boot time unavailable".into());
            };
            ProcLookup::Found(ProcInfo {
                pid,
                ppid: info.ppid,
                pgid: info.pgid,
                uid: info.uid,
                zombie: info.zombie != 0,
                identity: OsIdentity::Macos {
                    boot_sec: boot_sec.to_string(),
                    boot_usec: boot_usec.to_string(),
                    start_sec: info.start_sec.to_string(),
                    start_usec: info.start_usec.to_string(),
                },
                comm: unsafe { std::ffi::CStr::from_ptr(info.comm.as_ptr()) }.to_string_lossy().into_owned(),
            })
        }
        error => ProcLookup::Unknown(format!("KERN_PROC_PID: {}", std::io::Error::from_raw_os_error(-error))),
    }
}
