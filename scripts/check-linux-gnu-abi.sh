#!/bin/sh
# Verify the direct ELF requirements of the x86_64 GNU production binary.
set -eu
export LC_ALL=C

if [ "$#" -ne 1 ]; then
    printf 'usage: %s <dw-linux-x86_64>\n' "$0" >&2
    exit 2
fi
case $1 in
    /*) binary=$1 ;;
    *) binary=./$1 ;;
esac
readelf_bin=${READELF:-readelf}
fail() { printf '%s: %s\n' "$binary" "$*" >&2; exit 1; }

header=$("$readelf_bin" -W -h "$binary")
printf '%s\n' "$header" | awk '
    $1 == "Class:" && $2 == "ELF64" { bits = 1 }
    $1 == "Machine:" && $0 ~ /Advanced Micro Devices X86-64/ { machine = 1 }
    END { exit !(bits && machine) }
' || fail 'expected x86_64 ELF'
segments=$("$readelf_bin" -W -l "$binary")
printf '%s\n' "$segments" | awk '
    /Requesting program interpreter: \/lib64\/ld-linux-x86-64\.so\.2\]/ { gnu = 1 }
    END { exit !gnu }
' || fail 'expected the system x86_64 GNU loader'

versions=$("$readelf_bin" -W -V "$binary")
printf '%s\n' "$versions" | awk '
    /^Version needs section / { needs = 1; next }
    /^Version [[:alpha:]]+ section / { needs = 0 }
    needs {
        for (i = 1; i < NF; ++i) {
            if ($i != "Name:" || $(i+1) !~ /^GLIBC_/) continue
            tag = $(i+1)
            found = 1
            if (tag !~ /^GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?$/) {
                print "unsupported glibc ABI: " tag
                bad = 1
                continue
            }
            n = split(substr(tag, 7), parts, ".")
            major = parts[1] + 0; minor = parts[2] + 0
            patch = n == 3 ? parts[3] + 0 : 0
            if (major > 2 || (major == 2 && (minor > 17 || (minor == 17 && patch > 0)))) {
                print "glibc ABI newer than 2.17: " tag
                bad = 1
            }
        }
    }
    END {
        if (!found) print "no dynamic glibc version requirements found"
        exit (!found || bad)
    }
' >&2 || fail 'incompatible glibc ABI'

printf '%s: x86_64 GNU, all required glibc versions <= 2.17\n' "$binary"
