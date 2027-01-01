#!/usr/bin/env bash
# Disposable exact binary + stock Git smoke. No profile files or live repos.
set -euo pipefail
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
rit=$(realpath -- "${1:?pass path to built rit}")
helper=$(realpath -- "${2:-$repo/packaging/arch/git-mode.sh}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
bin="$scratch/a path with ' quotes"
mkdir -- "$bin"
ln -s -- "$rit" "$bin/rit"
export PATH="$bin:$PATH"
export RIT_TEST_HELPER=$helper
export RIT_TEST_DIR="$scratch/repo with spaces"
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL=/dev/null

cat > "$scratch/check.sh" <<'CHECK'
set -eu
if [ -n "${BASH_VERSION-}" ]; then shopt -s expand_aliases; fi
. "$RIT_TEST_HELPER"
test "$(git --version)" = "$(command git --version)"
case "$(rit_git_status)" in disabled:*) ;; *) exit 11 ;; esac

alias git='printf preserved'
if rit_git_enable 2>/dev/null; then exit 12; fi
test "$(git)" = preserved
rit_git_disable >/dev/null
test "$(git)" = preserved
unalias git

git() { printf '%s' function-preserved; }
if rit_git_enable 2>/dev/null; then exit 13; fi
test "$(git)" = function-preserved
unset -f git

rit_git_enable
rit_git_enable
. "$RIT_TEST_HELPER"
case "$(rit_git_status)" in enabled:*) ;; *) exit 14 ;; esac
test "$(git --version)" = "$(rit --version)"
case "$(command git --version)" in 'git version '*) ;; *) exit 15 ;; esac
# Child processes still resolve the binary from unchanged PATH.
test "$(sh -c 'git --version')" = "$(command git --version)"
git init "$RIT_TEST_DIR" >/dev/null
test "$(command git -C "$RIT_TEST_DIR" symbolic-ref HEAD)" = refs/heads/main
# Unsupported CLI flags fail, with no retry via stock Git.
if git -C "$RIT_TEST_DIR" status --short >/dev/null 2>&1; then exit 16; fi
command git -C "$RIT_TEST_DIR" status --short
rit_git_disable
rit_git_disable
test "$(git --version)" = "$(command git --version)"

rit_git_enable
alias git='printf changed'
rit_git_disable >/dev/null
test "$(git)" = changed
unalias git
CHECK

bash --noprofile --norc "$scratch/check.sh"
printf '%s\n' 'PASS: Bash mode, Git escape and independent child'
if command -v zsh >/dev/null; then
    rm -rf -- "$RIT_TEST_DIR"
    zsh -f "$scratch/check.sh"
    printf '%s\n' 'PASS: Zsh mode, Git escape and independent child'
else
    printf '%s\n' 'SKIP: Zsh executable not installed'
fi
