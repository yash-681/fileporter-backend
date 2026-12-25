#!/usr/bin/env bash
# Sandbox harness for the junk cleanup (development only).
#
#   scripts/sandbox.sh all            automated: user flow + stub tools + release check
#   scripts/sandbox.sh user           cleanup pipeline in a throwaway home folder
#   scripts/sandbox.sh tools          every tool rule against stub programs
#   scripts/sandbox.sh real-npm       real `npm cache clean` against a throwaway cache
#   scripts/sandbox.sh check-release  the app must never enable the sandbox feature
#
# D3, a real administrator cleanup, macOS, aimed ONLY at one dedicated folder
# (/Library/Caches/FilePorterSandbox), never at a real system cache:
#   scripts/sandbox.sh admin-setup     (sudo) make root-owned fake entries
#   scripts/sandbox.sh admin-status    what the sandbox rule would remove
#   scripts/sandbox.sh admin-run       the real password prompt + removal
#   scripts/sandbox.sh admin-verify    old entries gone; decoys and /etc/hosts intact
#   scripts/sandbox.sh admin-teardown  (sudo) remove the dedicated folder
#
# Not isolatable (they act on the real Homebrew Cellar, simulators and Docker
# daemon): brew, simctl and docker cleanups. Try those on your own machine.
# Windows: `cargo run -p fp-organize --features sandbox --example sandbox -- admin-run`
# works the same against %ProgramData%\FilePorterSandbox (create it yourself
# with a few files older than a day); the script helpers here are macOS only.
set -euo pipefail
cd "$(dirname "$0")/.."

DIR="/Library/Caches/FilePorterSandbox"
run() { cargo run -q -p fp-organize --features sandbox --example sandbox -- "$@"; }

need_mac() { [ "$(uname -s)" = "Darwin" ] || { echo "This step is macOS only." >&2; exit 2; }; }

check_release() {
  local bad=0
  if grep -n 'sandbox' src-tauri/Cargo.toml | grep -v '^\s*#' | grep -q .; then
    echo "FAIL: src-tauri/Cargo.toml mentions the sandbox feature"; bad=1
  fi
  # Positive control first: the same query must see the feature when it IS on,
  # otherwise a silent change in cargo's output would make this check pass for nothing.
  if ! cargo tree -p fp-organize --features sandbox -e features -i fp-fs 2>/dev/null | grep -q 'feature "sandbox"'; then
    echo "FAIL: release check cannot see the sandbox feature even when enabled (cargo output changed?)"; bad=1
  fi
  for crate in fp-fs fp-organize; do
    if cargo tree -p fileporter -e features -i "$crate" 2>/dev/null | grep -q 'feature "sandbox"'; then
      echo "FAIL: the app build enables the sandbox feature of $crate"; bad=1
    fi
  done
  [ "$bad" = 0 ] && echo "release check: the app does not enable the sandbox feature"
  return "$bad"
}

case "${1:-}" in
  all) run user; echo; run tools; echo; check_release ;;
  user|tools|real-npm|admin-status|admin-run) run "$1" ;;
  check-release) check_release ;;
  admin-setup)
    need_mac
    echo "Creating root-owned fake entries in $DIR (asks for your password)."
    sudo mkdir -p "$DIR"
    for n in a b c; do
      sudo sh -c "mkdir -p '$DIR/fake.$n' && head -c 20000 /dev/zero > '$DIR/fake.$n/data.bin'"
    done
    sudo ln -sfn /etc/hosts "$DIR/link-to-etc-hosts"
    sudo chown -R root:wheel "$DIR"
    sudo chmod 755 "$DIR"
    old=$(date -v-3d +%Y%m%d%H%M)
    sudo find "$DIR" -name 'fake.*' -exec touch -t "$old" {} +
    sudo sh -c "mkdir -p '$DIR/too-new' && echo new > '$DIR/too-new/x' && chown -R root:wheel '$DIR/too-new'"
    echo "Ready: fake.a/b/c are 3 days old (should be removed); too-new is fresh and"
    echo "link-to-etc-hosts is a symlink (both should be skipped)."
    ;;
  admin-verify)
    need_mac
    ok=1
    for n in a b c; do [ -e "$DIR/fake.$n" ] && { echo "FAIL: fake.$n still exists"; ok=0; }; done
    [ -e "$DIR/too-new" ] || { echo "FAIL: too-new was removed (it is newer than the minimum age)"; ok=0; }
    [ -L "$DIR/link-to-etc-hosts" ] || { echo "FAIL: the symlink was removed"; ok=0; }
    [ -f /etc/hosts ] || { echo "FAIL: /etc/hosts is gone"; ok=0; }
    [ "$ok" = 1 ] && echo "PASS: old entries removed; too-new, the symlink and /etc/hosts are intact"
    [ "$ok" = 1 ]
    ;;
  admin-teardown)
    need_mac
    [ "$DIR" = "/Library/Caches/FilePorterSandbox" ] || exit 2
    sudo rm -rf "$DIR" && echo "Removed $DIR"
    ;;
  *) sed -n '2,24p' "$0"; exit 2 ;;
esac
