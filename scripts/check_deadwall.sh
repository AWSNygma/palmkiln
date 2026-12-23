#!/bin/zsh
# Run Deadwall's tests and iOS build against this engine checkout (working tree, committed or not).
# Deadwall's repository is private, so this runs here instead of in public CI. Run it before
# pushing any engine change to main; Deadwall pulls main.
#   scripts/check_deadwall.sh [branch]     (default: the branch ~/swarmfall has checked out)
# Uses a throwaway clone of ~/swarmfall's committed state; never touches ~/swarmfall itself.
set -euo pipefail
ENGINE="${0:A:h}/.."
GAME="${DEADWALL_DIR:-$HOME/swarmfall}"
REF="${1:-$(git -C "$GAME" rev-parse --abbrev-ref HEAD)}"
WORK="${TMPDIR:-/tmp}/palmkiln-deadwall"
if [[ -d $WORK/.git ]]; then
  git -C "$WORK" fetch -q origin && git -C "$WORK" checkout -q --force "origin/$REF" && git -C "$WORK" clean -qfd -e target
else
  git clone -q --no-hardlinks "$GAME" "$WORK" && git -C "$WORK" checkout -q --force "origin/$REF"
fi
echo "Deadwall $REF ($(git -C "$WORK" rev-parse --short HEAD)) on engine $(git -C "$ENGINE" rev-parse --short HEAD)$( [[ -n $(git -C "$ENGINE" status --porcelain -- crates) ]] && echo ' + uncommitted changes')"
mkdir -p "$WORK/.cargo"
printf '[patch."https://github.com/AWSNygma/palmkiln"]\npalmkiln = { path = "%s/crates/palmkiln" }\n' "${ENGINE:A}" > "$WORK/.cargo/config.toml"
cd "$WORK"
LOG="$WORK/check.log"
SF_MUTE=1 SF_NOCLOUD=1 cargo test --release -p sf_game -p swarmfall > "$LOG" 2>&1 || { tail -40 "$LOG"; echo "Deadwall tests FAIL on this engine"; exit 1; }
grep -E "^test result: ok. [1-9]" "$LOG"
IPHONEOS_DEPLOYMENT_TARGET=16.0 cargo build --release -p swarmfall --lib --target aarch64-apple-ios > "$LOG" 2>&1 || { grep -E "^error" -A8 "$LOG"; echo "Deadwall iOS build FAILS on this engine"; exit 1; }
echo "Deadwall builds and passes on this engine."
