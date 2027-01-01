#!/usr/bin/env bash
# Hermetic installer regression. The builder stub stages real executables,
# but this test does not claim a source compilation or native package run.
set -euo pipefail
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export CARGO_TARGET_DIR="$scratch/test target"
mkdir -p "$scratch/bin"
cat > "$scratch/bin/cargo" <<'CARGO'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == build ]]
[[ "$*" == *" --locked --release --bins "* ]]
output="$CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release"
mkdir -p "$output"
install -m755 /usr/bin/true "$output/rit"
install -m755 /usr/bin/true "$output/rithost"
CARGO
chmod 700 "$scratch/bin/cargo"
export PATH="$scratch/bin:$PATH"
prefix="$scratch/install prefix"
"$repo/install.sh" --prefix "$prefix"
"$prefix/bin/rit"
"$prefix/bin/rithost"
cmp "$repo/packaging/arch/git-mode.sh" "$prefix/share/rit/git-mode.sh"
test ! -e "$prefix/bin/git"
"$repo/install.sh" --prefix "$prefix"

chmod a-x "$prefix/bin/rit"
if "$repo/install.sh" --prefix "$prefix"; then
    printf 'unexpected success reusing non-executable binary\n' >&2
    exit 1
fi
test ! -x "$prefix/bin/rit"
chmod u+x "$prefix/bin/rit"

conflict="$scratch/conflict"
mkdir -p "$conflict/bin"
printf 'preserve this file\n' > "$conflict/bin/rithost"
if "$repo/install.sh" --prefix "$conflict"; then
    printf 'unexpected success overwriting foreign file\n' >&2
    exit 1
fi
test "$(cat "$conflict/bin/rithost")" = 'preserve this file'
test ! -e "$conflict/bin/rit"
test ! -e "$conflict/share/rit/git-mode.sh"
# Stop exactly after the hard link and before its caller can continue.
cat > "$scratch/bin/ln" <<'LINK'
#!/usr/bin/env bash
set -euo pipefail
/usr/bin/ln "$@"
kill -TERM "$PPID"
LINK
chmod 700 "$scratch/bin/ln"
interrupted="$scratch/interrupted"
if "$repo/install.sh" --prefix "$interrupted"; then
    printf 'unexpected success after interrupt\n' >&2
    exit 1
fi
test ! -e "$interrupted/bin/rit"
test ! -e "$interrupted/bin/rithost"
test ! -e "$interrupted/share/rit/git-mode.sh"
test -z "$(find "$scratch" -name '.rit-install.*' -print -quit)"
printf 'PASS: install, repeat, executable mode, foreign file, interrupt cleanup\n'
