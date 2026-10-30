# borgport activation (optional) — source this file, don't execute it:
#
#     source /media/you/STICK/borgport/activate.sh
#
# borgport works without it (just run <stick>/borgport/borgport). Sourcing it
# puts borgport on PATH for this shell and enables tab completion (bash, zsh)
# for commands, project names and PC names.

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

if [ -n "${BASH_SOURCE:-}" ]; then
    _bp_src="${BASH_SOURCE[0]}"
elif [ -n "${ZSH_VERSION:-}" ]; then
    _bp_src="${(%):-%x}"
else
    echo "borgport: activate.sh supports bash and zsh; without it, run <stick>/borgport/borgport directly." >&2
    return 1 2>/dev/null || exit 1
fi
BORGPORT_ROOT="$(cd "$(dirname "$_bp_src")" >/dev/null 2>&1 && pwd -P)"
export BORGPORT_ROOT
unset _bp_src

case ":$PATH:" in
    *":$BORGPORT_ROOT:"*) ;;
    *) export PATH="$BORGPORT_ROOT:$BORGPORT_ROOT/bin:$PATH" ;;
esac

if [ -n "${ZSH_VERSION:-}" ]; then
    autoload -Uz compinit && compinit -C >/dev/null 2>&1
    source <(COMPLETE=zsh borgport) 2>/dev/null
elif [ -n "${BASH_VERSION:-}" ]; then
    source <(COMPLETE=bash borgport) 2>/dev/null
fi

echo "borgport ready ($BORGPORT_ROOT) — run \`borgport\` for an overview"
