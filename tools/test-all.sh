#!/usr/bin/env bash
# Every check the project has, as fast as this machine can run them: every core, the fastest linker on hand, the
# decoding crates lightly optimised for the tests (their multi-day decodes run several times faster for a few seconds
# more of building), and the tests of every binary run at once (cargo-nextest when installed).
#
# Linux only (on Windows: inside WSL2, in the Linux home folder). Changes nothing in the repository.
#
#   tools/test-all.sh            formatting, lint, every Rust test, the UI checks
#   tools/test-all.sh --slow     the same, and the slow tests the weekly run has (#[ignore]d ones)
#   tools/test-all.sh --rust     only the Rust part        tools/test-all.sh --ui     only the UI part
#
# Optional speed-ups it uses when present: mold (sudo apt-get install mold), cargo-nextest
# (cargo install cargo-nextest --locked), Playwright's Chromium (npx playwright install chromium) for the page checks.
set -uo pipefail
cd "$(dirname "$0")/.."

slow=0 rust=1 ui=1
for a in "$@"; do
  case "$a" in
    --slow) slow=1 ;;
    --rust) ui=0 ;;
    --ui) rust=0 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

cores=$(nproc 2>/dev/null || echo 4)
export CARGO_BUILD_JOBS=$cores
# the fasttest profile (Cargo.toml): no debug info, the decoding crates at opt-level 1
cfg=(--profile fasttest)
if command -v mold >/dev/null 2>&1; then
  export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-fuse-ld=mold"
fi

failed=()
step() { # name, command...
  local name=$1; shift
  local t0=$SECONDS
  echo "== $name"
  if "$@"; then echo "   ok ($((SECONDS - t0)) s)"; else echo "   FAILED ($((SECONDS - t0)) s)"; failed+=("$name"); fi
}

start=$SECONDS
echo "cores: $cores; linker: $(command -v mold >/dev/null && echo mold || echo default); nextest: $(cargo nextest --version >/dev/null 2>&1 && echo yes || echo no)"

if [ $rust = 1 ]; then
  step "cargo fmt" cargo fmt --all --check
  step "clippy" cargo clippy "${cfg[@]}" --workspace --all-targets --locked -- -D warnings
  step "clippy (dev-seed)" cargo clippy "${cfg[@]}" -p sentry-mate --all-targets --features dev-seed --locked -- -D warnings
  ignored=()
  [ $slow = 1 ] && ignored=(--run-ignored all)
  if cargo nextest --version >/dev/null 2>&1; then
    # every test of every binary as its own process, all cores busy until the last one ends
    step "rust tests (nextest)" cargo nextest run --cargo-profile fasttest --workspace --locked --no-fail-fast -j "$cores" \
      --failure-output final "${ignored[@]}"
    step "doc tests" cargo test "${cfg[@]}" --workspace --locked --doc
  else
    extra=()
    [ $slow = 1 ] && extra=(-- --include-ignored)
    step "rust tests" cargo test "${cfg[@]}" --workspace --locked --no-fail-fast "${extra[@]}"
  fi
fi

if [ $ui = 1 ]; then
  ui_jobs=$(( cores / 2 > 1 ? cores / 2 : 1 ))
  step "shared copies" python3 ui/tools/sync_shared.py --check
  step "shared UI tests" node --test ui/shared/tests
  step "Stream Deck tests" node --test ui/streamdeck/tests
  step "dev server tests" bash -c 'cd ui/devserver && python3 -m unittest discover -s tests -q'
  if node -e "require('playwright')" >/dev/null 2>&1 || [ -d node_modules/playwright ]; then
    step "page checks (pixel)" node ui/tools/check.js --pack instrument --pixel
    step "UI tests" node --test --test-concurrency="$ui_jobs" ui/tools/*.test.js
  else
    echo "== page checks and UI tests skipped: Playwright is not installed (npm i -g playwright && npx playwright install chromium)"
  fi
fi

echo
echo "took $((SECONDS - start)) s on $cores cores"
if [ ${#failed[@]} -gt 0 ]; then
  printf 'FAILED: %s\n' "${failed[@]}"
  exit 1
fi
echo "all passed"
