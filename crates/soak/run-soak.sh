#!/usr/bin/env bash
# Runs a soak (or any command) with its output both shown and kept in a file, and exits with the command's own
# exit code: 0 passed, 1 a stall counted, 3 a check failed, 2 the run itself failed (its report.json then says
# `setup_failed`). A plain `soak ... | tee file` exits with tee's code, 0, whatever the soak gave.
#
# usage: run-soak.sh <log file> <command> [args...]
#   e.g. run-soak.sh runs/s256.out systemd-run --scope -q -p MemoryMax=14G -p MemorySwapMax=0 \
#          timeout -k 120 7h target/release/soak --cars 256 --minutes 15 --out runs/s256
set -u -o pipefail
if [ $# -lt 2 ]; then
  echo "usage: $0 <log file> <command> [args...]" >&2
  exit 2
fi
log=$1
shift
# The log must open before the soak starts: a tee that cannot write it would leave the soak killed by SIGPIPE (141)
# and its exit line lost.
mkdir -p -- "$(dirname -- "$log")" && : >"$log" || {
  echo "$0: cannot write the log $log" >&2
  exit 2
}
"$@" </dev/null 2>&1 | tee "$log"
code=${PIPESTATUS[0]}
echo "soak exit $code" | tee -a "$log"
exit "$code"
