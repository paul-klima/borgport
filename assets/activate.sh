# borgport activation — source this file, don't execute it:
#
#     source /path/to/BACKUP/activate.sh
#
# Works in bash and zsh. (fish gets a separate activate.fish later.)
# It locates its own directory as the stick root, puts bin/ on PATH, points
# borg's state at the stick, and loads shell completion.

# --- refuse to run when executed instead of sourced ----------------------
# (the PATH/BORG_* exports and completion only affect the *current* shell)
_bp_executed=0
if [ -n "${BASH_VERSION:-}" ]; then
    [ "${BASH_SOURCE[0]}" = "$0" ] && _bp_executed=1
elif [ -n "${ZSH_VERSION:-}" ]; then
    case "$ZSH_EVAL_CONTEXT" in *:file*) ;; *) _bp_executed=1 ;; esac
fi
if [ "$_bp_executed" = 1 ]; then
    echo "borgport: activate.sh must be SOURCED, not executed." >&2
    echo "  run:  source \"$0\"" >&2
    exit 1
fi
unset _bp_executed

# --- locate this script's directory (bash + zsh) --------------------------
if [ -n "${BASH_SOURCE:-}" ]; then
    _bp_src="${BASH_SOURCE[0]}"
elif [ -n "${ZSH_VERSION:-}" ]; then
    _bp_src="${(%):-%x}"
else
    _bp_src="$0"
fi
BORGPORT_ROOT="$(cd "$(dirname "$_bp_src")" >/dev/null 2>&1 && pwd)"
export BORGPORT_ROOT
unset _bp_src

# --- PATH: portable binaries on the stick ---------------------------------
case ":$PATH:" in
    *":$BORGPORT_ROOT/bin:"*) ;;
    *) export PATH="$BORGPORT_ROOT/bin:$PATH" ;;
esac

# --- borg state travels with the stick ------------------------------------
# The security dir is persistent (rollback protection); the cache location is
# chosen per config by borgport at borg-invocation time.
export BORG_BASE_DIR="$BORGPORT_ROOT/state/borg-base"
export BORG_SECURITY_DIR="$BORGPORT_ROOT/state/borg-security"

# --- shell completion -----------------------------------------------------
# Dynamic completion (COMPLETE=… borgport) so that project names are offered
# live from config/projects.toml — e.g. `borgport edit-project <TAB>`.
if command -v borgport >/dev/null 2>&1; then
    if [ -n "${ZSH_VERSION:-}" ]; then
        autoload -Uz compinit && compinit -C >/dev/null 2>&1
        source <(COMPLETE=zsh borgport) 2>/dev/null
    elif [ -n "${BASH_VERSION:-}" ]; then
        source <(COMPLETE=bash borgport) 2>/dev/null
    fi
fi

echo "borgport activated: $BORGPORT_ROOT"
