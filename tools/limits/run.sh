#!/bin/bash
# Builds the harness once per allocator (each installed as the real global
# allocator, in its own process) and prints the median of N runs per workload.
#   ./run.sh                -> the full matrix used for docs/LIMITS.md
#   ./run.sh scale 16 5     -> one workload, one argument, 5 runs
set -e
cd "$(dirname "$0")"
for a in fslabs jemalloc system; do
  cargo build -q --release --features "$a" --target-dir "target-$a"
done
med() {
  for a in fslabs jemalloc system; do
    vals=$(for _ in $(seq "${3:-5}"); do "./target-$a/release/limits" "$1" "$2" | tail -1 | grep -oE "^[0-9.]+"; done | sort -n | tr '\n' ' ')
    printf "%-10s %-5s %-9s median %8s ms   (runs: %s)\n" "$1" "$2" "$a" "$(echo $vals | awk '{print $((NF+1)/2)}')" "$vals"
  done
}
once() {
  for a in fslabs jemalloc system; do
    printf "%-12s %-6s %-9s %s\n" "$1" "$2" "$a" "$("./target-$a/release/limits" "$1" "$2" | tail -1)"
  done
}
if [ $# -gt 0 ]; then med "$@"; exit; fi
for t in 1 4 16 64; do med scale $t; done
for t in 1 4 16; do med contend $t; done
for t in 1 4 16; do med large $t; done
med huge 0; med bigalign 0; med spawn 5000
once retain 0; once frag 0; once threads_mem 1000; once bigheap 4; once oom 0
