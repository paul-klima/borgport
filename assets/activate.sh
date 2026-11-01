# borgport activation (optional) — source this file, don't execute it:
#
#     source /media/you/STICK/borgport/activate.sh
#
# borgport works without it (just run <stick>/borgport/borgport). Sourcing it
# for this shell (bash or zsh):
#   - puts `borgport` and `bp` on PATH,
#   - enables tab completion for both (commands, project and PC names),
#   - shows the stick in your prompt: "bp unlocked" / "bp locked" /
#     "bp: stick gone" — checked on every prompt without starting a program.
#
# Prompt integration:
#   powerlevel10k   a `borgport` segment is added to the left prompt
#                   (or place it yourself in POWERLEVEL9K_*_PROMPT_ELEMENTS)
#   anything else   a prefix in front of your prompt, like a Python venv
#   oh-my-zsh theme / own PROMPT: BORGPORT_PROMPT=manual, then put
#                   $(borgport_prompt_info) where you want it
#   starship        BORGPORT_PROMPT=manual and add to starship.toml:
#                     [custom.borgport]
#                     when = 'test -n "$BORGPORT_ROOT"'
#                     command = 'test -S "$BORGPORT_AGENT_SOCK" && echo unlocked || echo locked'
#                     format = '[bp $output]($style) '
#   none            BORGPORT_PROMPT=0
# Texts: BORGPORT_PROMPT_UNLOCKED, BORGPORT_PROMPT_LOCKED, BORGPORT_PROMPT_GONE.
# Undo all of it in this shell: borgport_deactivate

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
export BORGPORT_ACTIVE=1
unset _bp_src

case ":$PATH:" in
    *":$BORGPORT_ROOT:"*) ;;
    *) export PATH="$BORGPORT_ROOT:$BORGPORT_ROOT/bin:$PATH" ;;
esac

# --- completion (borgport and bp) -----------------------------------------
if [ -n "${ZSH_VERSION:-}" ]; then
    # oh-my-zsh & co. already ran compinit; only do it in a bare zsh.
    if ! (( $+functions[compdef] )); then
        autoload -Uz compinit && compinit -C >/dev/null 2>&1
    fi
    source <(COMPLETE=zsh "$BORGPORT_ROOT/borgport") 2>/dev/null
    compdef _clap_dynamic_completer_borgport bp 2>/dev/null
elif [ -n "${BASH_VERSION:-}" ]; then
    source <(COMPLETE=bash "$BORGPORT_ROOT/borgport") 2>/dev/null
    complete -o nospace -o bashdefault -o nosort -F _clap_complete_borgport bp 2>/dev/null ||
        complete -o nospace -o bashdefault -F _clap_complete_borgport bp
fi

# --- prompt ----------------------------------------------------------------
# The session agent listens on a socket that exists exactly while the stick
# is unlocked, so a file test is enough (no process start per prompt).
_bp_set_id="$(sed -n 's/^set_id *= *"\(.*\)"$/\1/p' "$BORGPORT_ROOT/stick.toml" 2>/dev/null)"
if [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -d "$XDG_RUNTIME_DIR" ]; then
    export BORGPORT_AGENT_SOCK="$XDG_RUNTIME_DIR/borgport/agent-$_bp_set_id.sock"
else
    export BORGPORT_AGENT_SOCK="/dev/shm/borgport-$(id -u)/agent-$_bp_set_id.sock"
fi
unset _bp_set_id

# Sets _bp_state to unlocked | locked | gone.
_bp_state_now() {
    if [ ! -f "$BORGPORT_ROOT/stick.toml" ]; then
        _bp_state=gone
    elif [ -S "$BORGPORT_AGENT_SOCK" ]; then
        _bp_state=unlocked
    else
        _bp_state=locked
    fi
}

# Sets _bp_txt (no subshell: this runs on every prompt).
_bp_text() {
    case "$_bp_state" in
        unlocked) _bp_txt="${BORGPORT_PROMPT_UNLOCKED:-bp unlocked}" ;;
        locked) _bp_txt="${BORGPORT_PROMPT_LOCKED:-bp locked}" ;;
        *) _bp_txt="${BORGPORT_PROMPT_GONE:-bp: stick gone}" ;;
    esac
}

# For themes and own prompts: PROMPT='$(borgport_prompt_info) …'
borgport_prompt_info() {
    _bp_state_now
    _bp_text
    printf '%s' "$_bp_txt"
}

if [ -n "${ZSH_VERSION:-}" ]; then
    # powerlevel10k segment (used automatically when p10k is loaded).
    prompt_borgport() {
        _bp_state_now
        _bp_text
        case "$_bp_state" in
            unlocked) p10k segment -f 2 -t "$_bp_txt" ;;
            locked) p10k segment -f 3 -t "$_bp_txt" ;;
            *) p10k segment -f 1 -t "$_bp_txt" ;;
        esac
    }
    _bp_zsh_precmd() {
        _bp_state_now
        local c
        case "$_bp_state" in unlocked) c=green ;; locked) c=yellow ;; *) c=red ;; esac
        _bp_text
        local seg="%F{$c}${_bp_txt//\%/%%}%f "
        PROMPT="${PROMPT#"$_bp_prefix"}"
        _bp_prefix="$seg"
        PROMPT="$seg$PROMPT"
    }
    case "${BORGPORT_PROMPT:-auto}" in
        0 | manual) ;;
        *)
            if (( $+functions[p10k] )); then
                if (( ! ${POWERLEVEL9K_LEFT_PROMPT_ELEMENTS[(Ie)borgport]} &&
                      ! ${POWERLEVEL9K_RIGHT_PROMPT_ELEMENTS[(Ie)borgport]} )); then
                    typeset -g POWERLEVEL9K_LEFT_PROMPT_ELEMENTS=(borgport $POWERLEVEL9K_LEFT_PROMPT_ELEMENTS)
                    _bp_added_p10k=1
                fi
                p10k reload 2>/dev/null
            else
                autoload -Uz add-zsh-hook
                add-zsh-hook precmd _bp_zsh_precmd
            fi
            ;;
    esac
elif [ -n "${BASH_VERSION:-}" ]; then
    _bp_bash_prompt() {
        _bp_state_now
        local c
        case "$_bp_state" in unlocked) c=32 ;; locked) c=33 ;; *) c=31 ;; esac
        _bp_text
        local seg="\[\e[${c}m\]${_bp_txt}\[\e[0m\] "
        PS1="${PS1#"$_bp_prefix"}"
        _bp_prefix="$seg"
        PS1="$seg$PS1"
    }
    case "${BORGPORT_PROMPT:-auto}" in
        0 | manual) ;;
        *)
            if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
                PROMPT_COMMAND+=(_bp_bash_prompt)
            else
                PROMPT_COMMAND="${PROMPT_COMMAND:+$PROMPT_COMMAND;}_bp_bash_prompt"
            fi
            ;;
    esac
fi

borgport_deactivate() {
    PATH=":$PATH:"
    PATH="${PATH//:$BORGPORT_ROOT:/:}"
    PATH="${PATH//:$BORGPORT_ROOT\/bin:/:}"
    PATH="${PATH#:}"
    PATH="${PATH%:}"
    export PATH
    if [ -n "${ZSH_VERSION:-}" ]; then
        add-zsh-hook -d precmd _bp_zsh_precmd 2>/dev/null
        PROMPT="${PROMPT#"${_bp_prefix:-}"}"
        if [ -n "${_bp_added_p10k:-}" ]; then
            POWERLEVEL9K_LEFT_PROMPT_ELEMENTS=(${POWERLEVEL9K_LEFT_PROMPT_ELEMENTS:#borgport})
            p10k reload 2>/dev/null
        fi
        compdef -d borgport bp 2>/dev/null
    else
        PROMPT_COMMAND="${PROMPT_COMMAND//;_bp_bash_prompt/}"
        PROMPT_COMMAND="${PROMPT_COMMAND//_bp_bash_prompt/}"
        PS1="${PS1#"${_bp_prefix:-}"}"
        complete -r borgport bp 2>/dev/null
    fi
    unset BORGPORT_ROOT BORGPORT_ACTIVE BORGPORT_AGENT_SOCK _bp_prefix _bp_state _bp_txt _bp_added_p10k
    unset -f _bp_state_now _bp_text borgport_prompt_info prompt_borgport _bp_zsh_precmd \
        _bp_bash_prompt borgport_deactivate 2>/dev/null
}

echo "borgport ready ($BORGPORT_ROOT) — run \`borgport\` (or \`bp\`) for an overview"
