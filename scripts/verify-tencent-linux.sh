#!/bin/sh
# Run on a dedicated Tencent Linux compatibility VM; never install into production.
set -eu
export LC_ALL=C

if [ "$(uname -s)/$(uname -m)" != Linux/x86_64 ] || [ "$(getconf GNU_LIBC_VERSION)" != 'glibc 2.17' ]; then
    printf '%s\n' 'expected x86_64 Linux and glibc 2.17' >&2
    exit 1
fi
case $(uname -r) in
    3.10.*) ;;
    *) printf '%s\n' 'expected a Linux 3.10 kernel' >&2; exit 1 ;;
esac

cd "$(dirname "$0")/.."
toolchain=${DW_RUST_TOOLCHAIN:-1.89.0}
target_dir=${CARGO_TARGET_DIR:-target}
# Force an explicit target directory (including for Cargo configurations that set another).
export CARGO_TARGET_DIR="$target_dir"
export DW_TEST_REQUIRE_PTY=1
cargo "+$toolchain" test --release --locked "$@"
cargo "+$toolchain" build --release --locked "$@"
# Respect an explicitly set CARGO_BUILD_TARGET, which changes Cargo's output path.
# Other CLI arguments must not override --target or --target-dir.
if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
    target_dir="$target_dir/$CARGO_BUILD_TARGET"
fi
sh scripts/check-linux-gnu-abi.sh "$target_dir/release/dw"
"$target_dir/release/dw" --version
