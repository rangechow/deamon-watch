/* libproc omits unreaped zombies. KERN_PROC_PID retains their birth identity.
 * Compile against the target SDK instead of duplicating kinfo_proc's ABI in Rust. */
#include <sys/types.h>
#include <sys/sysctl.h>
#include <sys/proc.h>
#include <errno.h>
#include <stdint.h>
#include <string.h>

struct dw_proc_info {
    int32_t pid, ppid, pgid;
    uint32_t uid;
    int64_t start_sec, start_usec;
    int32_t zombie;
    char comm[32];
};

int dw_macos_proc_lookup(int pid, struct dw_proc_info *out) {
    struct kinfo_proc info;
    memset(&info, 0, sizeof(info));
    size_t size = sizeof(info);
    int mib[] = { CTL_KERN, KERN_PROC, KERN_PROC_PID, pid };
    if (sysctl(mib, 4, &info, &size, NULL, 0) != 0) return -errno;
    if (size == 0) return 0;
    if (size != sizeof(info) || info.kp_proc.p_pid != pid) return -EIO;
    out->pid = pid;
    out->ppid = info.kp_eproc.e_ppid;
    out->pgid = info.kp_eproc.e_pgid;
    out->uid = info.kp_eproc.e_ucred.cr_uid;
    out->start_sec = info.kp_proc.p_starttime.tv_sec;
    out->start_usec = info.kp_proc.p_starttime.tv_usec;
    out->zombie = info.kp_proc.p_stat == SZOMB;
    memset(out->comm, 0, sizeof(out->comm));
    memcpy(out->comm, info.kp_proc.p_comm, sizeof(info.kp_proc.p_comm));
    return 1;
}
