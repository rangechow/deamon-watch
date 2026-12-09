# Linux 部署与发布

## 兼容基线

生产目标为 **Tencent Linux x86_64，内核 3.10，glibc 2.17，systemd 219**。Rust 1.89 或更新仅用于构建，生产机不需要安装 Rust。部署使用本地、持久且可写的文件系统，要求支持 Unix Socket、`flock`、文件与父目录 `fsync`；交互工具还需要 PTY。进程观测要求 `/proc` 对管理器所用的 PID 命名空间和目标进程可见，并能读取启动标识 `boot_id`。不要将网络文件系统、受限 `/proc` 或 `dw` 直接作为容器 PID 1 视为已验收组合。

## 构建与发布验证

使用专用测试 VM，匹配生产内核、glibc、架构和 systemd；该 VM 可兼作构建机。也可在其他机器使用等效的 glibc 2.17 sysroot 链接，但最终发布的同一二进制必须在基线 VM 实跑。单独指定 `x86_64-unknown-linux-gnu` 并不会设置 glibc 符号上限。

```sh
rustup toolchain install 1.89.0 --profile minimal
sh scripts/verify-tencent-linux.sh
```

该入口检查内核和 glibc，执行 release 测试（强制真实 PTY），再构建 `target/release/dw`、检查 x86_64 GNU 产物的 glibc 版本依赖不超过 2.17，并执行 `dw --version`。需要自定义并行度时可在命令末尾加 `-j 4`。只检查已有产物时执行 `sh scripts/check-linux-gnu-abi.sh /path/to/dw`；这不能代替旧内核实跑。测试环境另外需要 POSIX shell、Python 3.6+、Perl 和 GNU binutils。未找到 `getrandom(2)` 的内核也要覆盖真实的 `deployment init`、状态写入与服务启停，而不只检查版本。

每次发布（尤其是更新 Rust 或依赖后），由专用基线 VM 重跑上述检查并记录版本、内核、glibc 和结果。仓库当前提供发布验证脚本；现代 Linux 容器与 macOS 的本轮结果见 [PRD 验收矩阵](PRD-ACCEPTANCE.md)，不替代旧内核发布门槛。不要把现网机器注册成运行外部贡献代码的 CI runner。

## 权限与部署目录

- 建议用固定的非 root 服务账号管理项目，并由该账号在独立目录运行 `dw --root /path/to/deployment deployment init`。如用默认的 `/var/lib/deamon-watch`，先由运维准备适当的所有权和权限；客户端使用相同根目录并应能穿过路径中的目录到达套接字。Linux 文件型 Unix Socket 路径最多 107 字节（含根目录与 `/run/control.sock`，不含末尾 NUL），尽量使用短路径。
- UID 0、管理器 UID 和显式 `access.read_uids` / `access.control_uids` 的授权不依赖组查询。`access.read_gids` / `access.control_gids` 使用 Unix Socket 连接凭据的有效组；只有支持 `SO_PEERGROUPS` 的内核才计入该连接的附加组。**Tencent Linux 3.10 上，只有附加组匹配不会获权。** 迁移时为这些调用者配置对应权限的显式 UID，或让客户端用授权组作为有效 GID；不会用账号数据库或 `/proc` 补授 Linux 组权限。
- 进程身份不能核实时不要把状态当成 `absent`。僵尸进程需要由它的父进程或接管它的 init 回收，`SIGKILL` 不是回收方法。旧内核没有 pidfd；数字 PID 的发信号与身份检查不是一个原子操作，不应依赖不稳定的外部 PID 文件或错误的进程可见性。

## systemd 219 运行边界

在 systemd 下用 `Type=simple` 和 `dw --root /path/to/deployment run -f /path/to/dw.yaml`，不要在 unit 中调用 `dw start` 再套一层后台驻留。以 `User=` 选择负责部署目录的账号，使用 `TimeoutStopSec=` 为业务停止超时及状态收尾留出时间。`Type=simple` 启动不等于业务已就绪，可再用 `dw wait` 核实目标状态。

systemd 默认 `KillMode=control-group`：停止 unit 可能同时终止该 cgroup 内的 daemon，即使它已经 `setsid`。`dw` 正常退出“不主动停止未选中的 daemon”并不保证它跨 unit 停止存活。若有保留要求，建议由独立 unit 或独立监督器管理该 daemon 的进程，再通过 dw 适配器接入；不要为保留一个 daemon 而把整个管理单元的兜底回收关掉。上线前在专用 VM 用实际 unit 验证 `systemctl stop`、SIGTERM、退出超时、前台清理、后台保留边界和重新接管。仅跑 `dw run` 的信号测试不等于已经通过 systemd unit 验收。
