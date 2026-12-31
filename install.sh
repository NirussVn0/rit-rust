#!/usr/bin/env bash
# User-local source install on Linux x86_64. Does not change shell settings.
set -euo pipefail

die() { printf 'rit install: %s\n' "$*" >&2; exit 1; }
usage() {
    printf '%s\n' 'Usage: ./install.sh [--prefix /absolute/path]' \
        'Install rit and rithost from this trusted checkout (Linux x86_64 only).' \
        'Default: $HOME/.local. Does not change Git, PATH, or shell startup files.'
}

prefix=${HOME:?HOME must be set}/.local
while (($#)); do
    case "$1" in
        --prefix) (($# >= 2)) || die 'missing prefix'; prefix=$2; shift 2 ;;
        --help|-h) usage; exit 0 ;;
        *) die 'unrecognized argument (see --help)' ;;
    esac
done
[[ "$(uname -s)/$(uname -m)" == Linux/x86_64 ]] || die 'requires Linux x86_64'
(( EUID != 0 )) || die 'do not run this user-local installer as root'
[[ "$prefix" = /* && "$prefix" != / ]] || die 'choose a non-root absolute prefix'
[[ ! -L "$prefix" ]] || die 'prefix must not be a symbolic link'
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
command -v cargo >/dev/null || die 'install Rust/Cargo first (CI toolchain: 1.101.0)'
mkdir -p -- "$prefix"
prefix=$(cd -- "$prefix" && pwd -P)
[[ "$prefix" != / && -O "$prefix" && -w "$prefix" ]] || die 'prefix must be owned and writable by the current user'

for dir in bin share share/rit; do
    path=$prefix/$dir
    [[ ! -L "$path" ]] || die 'refusing a symbolic-link install directory'
    mkdir -p -- "$path"
    [[ -O "$path" && -w "$path" ]] || die 'install directories must be owned and writable by the current user'
done

# Stage on the destination filesystem for no-clobber hard-link publication.
# Keep caller-owned CARGO_HOME and caches; no implicit package manager or sudo.
stage=$(mktemp -d "$prefix/.rit-install.XXXXXXXX")
files=(bin/rit bin/rithost share/rit/git-mode.sh)
published=()
cleanup() {
    local result=$? file dest src
    trap - EXIT
    if (( result != 0 )); then
        for file in "${published[@]}"; do
            dest=$prefix/$file
            src=$stage/files/$file
            if [[ ! -L "$dest" && "$dest" -ef "$src" ]]; then
                rm -f -- "$dest" || :
            fi
        done
    fi
    rm -rf -- "$stage" || :
    exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Build on the checkout's Cargo target cache unless CARGO_TARGET_DIR is set.
# cargo metadata is not needed: the explicit --target-dir resolves the layout.
target_dir=${CARGO_TARGET_DIR:-$repo/target}
[[ "$target_dir" = /* ]] || target_dir=$PWD/$target_dir
cargo build --manifest-path "$repo/Cargo.toml" --locked --release --bins \
    --target-dir "$target_dir" --target x86_64-unknown-linux-gnu
out=$target_dir/x86_64-unknown-linux-gnu/release
install -Dm755 -- "$out/rit" "$stage/files/bin/rit"
install -Dm755 -- "$out/rithost" "$stage/files/bin/rithost"
install -Dm644 -- "$repo/packaging/arch/git-mode.sh" "$stage/files/share/rit/git-mode.sh"

matches_installed_file() {
    local file=$1 dest=$prefix/$1
    [[ ! -L "$dest" && -f "$dest" && -O "$dest" ]] || return 1
    case "$file" in
        bin/*) [[ -x "$dest" ]] || return 1 ;;
    esac
    cmp -s -- "$stage/files/$file" "$dest"
}

for file in "${files[@]}"; do
    dest=$prefix/$file
    if [[ -e "$dest" || -L "$dest" ]]; then
        matches_installed_file "$file" ||
            die "refusing to overwrite existing $file; use a fresh prefix"
    fi
done

for file in "${files[@]}"; do
    dest=$prefix/$file
    if matches_installed_file "$file"; then
        continue
    fi
    ln -T -- "$stage/files/$file" "$dest" ||
        die "could not publish $file without replacing another file"
    published+=("$file")
done
printf 'Installed rit and rithost under %s\n' "$prefix/bin"
printf 'Optional Bash/Zsh helper: %s\n' "$prefix/share/rit/git-mode.sh"
