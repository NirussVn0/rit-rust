# Source in Bash or Zsh. Sourcing alone does not remap anything.
# Only the current shell's function is changed; no PATH, file, or Git changes.

_rit_git_dispatch() {
    if [ -z "${_rit_git_executable-}" ] || [ ! -x "$_rit_git_executable" ]; then
        printf '%s\n' 'RIT executable is unavailable. Run rit_git_disable or use command git.' >&2
        return 127
    fi
    "$_rit_git_executable" "$@"
}

rit_git_status() {
    local current
    current=$(\typeset -f git 2>/dev/null) || current=
    if \alias git >/dev/null 2>&1; then
        printf '%s\n' 'disabled: another git alias is configured'
    elif [ -n "${_rit_git_function-}" ] && [ "$current" = "$_rit_git_function" ]; then
        printf '%s\n' 'enabled: git → rit in this shell; command git uses stock Git'
    else
        printf '%s\n' 'disabled: no RIT git function in this shell'
    fi
}

rit_git_enable() {
    local current git_path rit_path
    if \alias git >/dev/null 2>&1; then
        printf '%s\n' 'Refusing to replace an existing git alias.' >&2
        return 1
    fi
    current=$(\typeset -f git 2>/dev/null) || current=
    if [ -n "$current" ]; then
        if [ -n "${_rit_git_function-}" ] && [ "$current" = "$_rit_git_function" ]; then
            return 0
        fi
        printf '%s\n' 'Refusing to replace an existing git function.' >&2
        return 1
    fi
    git_path=$(\command -v git 2>/dev/null) || git_path=
    case "$git_path" in
        /*|'') ;;
        *) printf '%s\n' 'Refusing to hide a Git builtin or relative PATH entry.' >&2; return 1 ;;
    esac
    rit_path=$(\command -v rit 2>/dev/null) || rit_path=
    case "$rit_path" in
        /*) [ -f "$rit_path" ] && [ -x "$rit_path" ] || return 1 ;;
        *) printf '%s\n' 'Install the rit executable and put its absolute directory on PATH first.' >&2; return 1 ;;
    esac
    _rit_git_executable=$rit_path
    function git { _rit_git_dispatch "$@"; }
    _rit_git_function=$(\typeset -f git)
}

rit_git_disable() {
    local current
    current=$(\typeset -f git 2>/dev/null) || current=
    if [ -n "${_rit_git_function-}" ] && [ "$current" = "$_rit_git_function" ]; then
        \unset -f git || return 1
    elif [ -n "$current" ]; then
        printf '%s\n' 'Leaving the unrelated git function unchanged.'
    fi
    unset _rit_git_function _rit_git_executable
}
