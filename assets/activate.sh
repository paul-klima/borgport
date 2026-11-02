# borgport shell integration (optional) — source this file, don't execute it.
#
# Two ways to use it (bash or zsh):
#
#   source /media/you/STICK/borgport/activate.sh
#       for this shell only.
#
#   borgport shell install      (once per PC — recommended)
#       copies this file to ~/.config/borgport/ and sources it from your
#       ~/.zshrc / ~/.bashrc. Then `bp` appears by itself when one of YOUR
#       sticks is plugged in, and disappears when it is removed. Nothing
#       from the stick runs on its own: only sticks registered on this PC
#       and owned by you are recognised, and the stick's binary only runs
#       when you type `bp` or press TAB. Undo: borgport shell uninstall
#
# While active:
#   - `borgport` and `bp` are on PATH, with tab completion for both,
#   - once you used bp/borgport in a shell, its prompt shows "bp unlocked"
#     (green) / "bp locked" (yellow) — other shells stay as they are
#     (BORGPORT_PROMPT_WHEN=always: show it in every shell),
#   - when the stick goes away (eject, unplugged) all of it is removed
#     again by itself.
#
# Prompt integration:
#   powerlevel10k   a `borgport` segment is added to the left prompt
#                   (or place it yourself in POWERLEVEL9K_*_PROMPT_ELEMENTS)
#   anything else   a prefix in front of your prompt, like a Python venv
#   own placement   BORGPORT_PROMPT=manual, then $(borgport_prompt_info)
#                   wherever you want it in PROMPT / PS1
#   starship        BORGPORT_PROMPT=manual and add to starship.toml:
#                     [custom.borgport]
#                     when = 'test -n "$BORGPORT_ROOT"'
#                     command = 'test -S "$BORGPORT_AGENT_SOCK" && echo unlocked || echo locked'
#                     format = '[bp $output]($style) '
#   none            BORGPORT_PROMPT=0
# Texts: BORGPORT_PROMPT_UNLOCKED, BORGPORT_PROMPT_LOCKED.
# Extra places to look for sticks (auto mode): BORGPORT_SEARCH="/srv/*/borgport".
# Remove everything from this shell: borgport_deactivate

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
_bp_here="$(cd "$(dirname "$_bp_src")" >/dev/null 2>&1 && pwd -P)"
unset _bp_src
# On the stick (next to stick.toml): activate that stick now.
# Anywhere else (~/.config/borgport): auto mode, look for registered sticks.
if [ -f "$_bp_here/stick.toml" ]; then _bp_auto=0; else _bp_auto=1; fi
_bp_known="${HOME}/.config/borgport/sticks"

# --- helpers -----------------------------------------------------------

# _bp_sid ← set_id of the stick at $1 (no subshell: runs at prompt time)
_bp_read_sid() {
    _bp_sid=
    local l
    while IFS= read -r l; do
        case "$l" in
            'set_id = "'*) _bp_sid="${l#set_id = \"}"; _bp_sid="${_bp_sid%\"}" ;;
        esac
    done < "$1/stick.toml"
}

_bp_is_known() {
    [ -f "$_bp_known" ] || return 1
    local l
    while IFS= read -r l; do
        [ "$l" = "$1" ] && return 0
    done < "$_bp_known"
    return 1
}

# _bp_found ← first registered stick found in the usual mount places.
_bp_find() {
    # zsh: no error for unmatched globs; split + glob $BORGPORT_SEARCH
    [ -n "${ZSH_VERSION:-}" ] && setopt local_options null_glob glob_subst sh_word_split
    local d
    for d in /run/media/"$USER"/*/borgport /media/"$USER"/*/borgport /media/*/borgport \
        /mnt/*/borgport ${BORGPORT_SEARCH:-}; do
        [ -f "$d/stick.toml" ] && [ -O "$d/stick.toml" ] || continue
        _bp_read_sid "$d"
        if _bp_is_known "$_bp_sid"; then
            _bp_found="$d"
            return 0
        fi
    done
    return 1
}

_bp_on() { # $1 = stick folder, $2 = eager | lazy (completion)
    BORGPORT_ROOT="$1"
    export BORGPORT_ROOT BORGPORT_ACTIVE=1
    case ":$PATH:" in
        *":$BORGPORT_ROOT:"*) ;;
        *) export PATH="$BORGPORT_ROOT:$BORGPORT_ROOT/bin:$PATH" ;;
    esac
    _bp_read_sid "$BORGPORT_ROOT"
    # The session agent's socket exists exactly while the stick is unlocked.
    if [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -d "$XDG_RUNTIME_DIR" ]; then
        export BORGPORT_AGENT_SOCK="$XDG_RUNTIME_DIR/borgport/agent-$_bp_sid.sock"
    else
        export BORGPORT_AGENT_SOCK="/dev/shm/borgport-$(id -u)/agent-$_bp_sid.sock"
    fi
    if [ -n "${ZSH_VERSION:-}" ]; then
        # oh-my-zsh & co. already ran compinit; only do it in a bare zsh.
        if ! (( $+functions[compdef] )); then
            autoload -Uz compinit && compinit -C >/dev/null 2>&1
        fi
        if [ "$2" = eager ]; then
            source <(COMPLETE=zsh "$BORGPORT_ROOT/borgport") 2>/dev/null
            compdef _clap_dynamic_completer_borgport borgport bp 2>/dev/null
        else
            compdef _bp_lazy_zsh borgport bp 2>/dev/null
        fi
    elif [ -n "${BASH_VERSION:-}" ]; then
        if [ "$2" = eager ]; then
            source <(COMPLETE=bash "$BORGPORT_ROOT/borgport") 2>/dev/null
            complete -o nospace -o bashdefault -F _bp_complete_bash borgport bp 2>/dev/null
        else
            complete -o nospace -o bashdefault -F _bp_lazy_bash borgport bp
        fi
    fi
}

# Auto mode: the stick's completer is loaded on the first TAB only.
_bp_lazy_zsh() {
    source <(COMPLETE=zsh "$BORGPORT_ROOT/borgport") 2>/dev/null
    compdef _clap_dynamic_completer_borgport borgport bp 2>/dev/null
    _clap_dynamic_completer_borgport "$@"
}
_bp_lazy_bash() {
    source <(COMPLETE=bash "$BORGPORT_ROOT/borgport") 2>/dev/null
    complete -o nospace -o bashdefault -F _bp_complete_bash borgport bp
    _bp_complete_bash "$@"
}

# bash: clap's completer inserts candidates verbatim, so a folder like
# "Juni 2026/" would become two words. Unquote what was typed, quote what
# comes back (like bash's own file completion; ~/ stays expandable).
_bp_complete_bash() {
    local cur="$2" quoted=
    case "$cur" in \"* | \'*) quoted=1 cur="${cur:1}" ;; esac
    cur="${cur//\\/}"
    _clap_complete_borgport "$1" "$cur" "$3"
    [ -n "$quoted" ] && return 0
    local i v sp tilde
    for i in "${!COMPREPLY[@]}"; do
        v="${COMPREPLY[i]}" sp= tilde=
        [[ $v == *" " ]] && v="${v% }" sp=" "
        [[ $v == "~/"* ]] && v="${v#\~/}" tilde="~/"
        printf -v v '%q' "$v"
        COMPREPLY[i]="$tilde$v$sp"
    done
}

_bp_off() {
    if [ -n "${BORGPORT_ROOT:-}" ]; then
        PATH=":$PATH:"
        PATH="${PATH//:$BORGPORT_ROOT:/:}"
        PATH="${PATH//:$BORGPORT_ROOT\/bin:/:}"
        PATH="${PATH#:}"
        PATH="${PATH%:}"
        export PATH
    fi
    if [ -n "${ZSH_VERSION:-}" ]; then
        compdef -d borgport bp 2>/dev/null
    else
        complete -r borgport bp 2>/dev/null
    fi
    unset BORGPORT_ROOT BORGPORT_ACTIVE BORGPORT_AGENT_SOCK
}

# bp / borgport as functions, to know this shell uses borgport (the prompt
# segment and messages only appear in such shells).
bp() { _bp_used=1; command bp "$@"; }
borgport() { _bp_used=1; command borgport "$@"; }

# Every prompt: notice a removed stick (eject / unplugged) or, in auto
# mode, a newly plugged one. File tests only — no programs are started.
_bp_tick() {
    # The first prompt of a new shell stays silent: powerlevel10k's instant
    # prompt counts it as start-up, and the prompt segment shows it anyway.
    local quiet="${_bp_starting:-}"
    _bp_starting=
    [ -n "${_bp_used:-}" ] || [ "${BORGPORT_PROMPT_WHEN:-used}" = always ] || quiet=1
    if [ -n "${BORGPORT_ROOT:-}" ] && [ ! -f "$BORGPORT_ROOT/stick.toml" ]; then
        _bp_off
        [ -n "$quiet" ] || echo "borgport: stick removed — bp is gone from this shell"
    fi
    if [ "$_bp_auto" = 1 ] && [ -z "${BORGPORT_ROOT:-}" ] && _bp_find; then
        _bp_on "$_bp_found" lazy
        [ -n "$quiet" ] || echo "borgport: stick found at $BORGPORT_ROOT — bp is ready"
    fi
}

# _bp_state / _bp_txt for the prompt (empty when not active).
_bp_text() {
    _bp_txt=
    _bp_state=
    [ -n "${BORGPORT_ROOT:-}" ] || return 0
    [ -n "${_bp_used:-}" ] || [ "${BORGPORT_PROMPT_WHEN:-used}" = always ] || return 0
    if [ -S "$BORGPORT_AGENT_SOCK" ]; then
        _bp_state=unlocked
        _bp_txt="${BORGPORT_PROMPT_UNLOCKED:-bp unlocked}"
    else
        _bp_state=locked
        _bp_txt="${BORGPORT_PROMPT_LOCKED:-bp locked}"
    fi
}

# For themes and own prompts: PROMPT='$(borgport_prompt_info) …'
borgport_prompt_info() {
    _bp_text
    printf '%s' "$_bp_txt"
}

if [ -n "${ZSH_VERSION:-}" ]; then
    # powerlevel10k segment (prints nothing while no stick is active).
    prompt_borgport() {
        _bp_text
        case "$_bp_state" in
            unlocked) p10k segment -f 2 -t "$_bp_txt" ;;
            locked) p10k segment -f 3 -t "$_bp_txt" ;;
        esac
    }
    _bp_zsh_prefix() {
        PROMPT="${PROMPT#"${_bp_prefix:-}"}"
        _bp_prefix=
        _bp_text
        [ -n "$_bp_state" ] || return 0
        local c=yellow
        [ "$_bp_state" = unlocked ] && c=green
        _bp_prefix="%F{$c}${_bp_txt//\%/%%}%f "
        PROMPT="$_bp_prefix$PROMPT"
    }
    autoload -Uz add-zsh-hook
    # Detection first (before the theme draws), the prefix last.
    precmd_functions=(_bp_tick ${precmd_functions:#_bp_tick})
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
                add-zsh-hook precmd _bp_zsh_prefix
            fi
            ;;
    esac
elif [ -n "${BASH_VERSION:-}" ]; then
    _bp_bash_prompt() {
        _bp_tick
        PS1="${PS1#"${_bp_prefix:-}"}"
        _bp_prefix=
        case "${BORGPORT_PROMPT:-auto}" in 0 | manual) return 0 ;; esac
        _bp_text
        [ -n "$_bp_state" ] || return 0
        local c=33
        [ "$_bp_state" = unlocked ] && c=32
        _bp_prefix="\[\e[${c}m\]${_bp_txt}\[\e[0m\] "
        PS1="$_bp_prefix$PS1"
    }
    case ";${PROMPT_COMMAND[*]:-};" in
        *";_bp_bash_prompt;"*) ;;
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
    _bp_off
    if [ -n "${ZSH_VERSION:-}" ]; then
        add-zsh-hook -d precmd _bp_tick 2>/dev/null
        add-zsh-hook -d precmd _bp_zsh_prefix 2>/dev/null
        PROMPT="${PROMPT#"${_bp_prefix:-}"}"
        if [ -n "${_bp_added_p10k:-}" ]; then
            POWERLEVEL9K_LEFT_PROMPT_ELEMENTS=(${POWERLEVEL9K_LEFT_PROMPT_ELEMENTS:#borgport})
            p10k reload 2>/dev/null
        fi
    else
        PROMPT_COMMAND="${PROMPT_COMMAND//;_bp_bash_prompt/}"
        PROMPT_COMMAND="${PROMPT_COMMAND//_bp_bash_prompt/}"
        PS1="${PS1#"${_bp_prefix:-}"}"
    fi
    [ "$_bp_auto" = 1 ] && echo "borgport: off for this shell (new shells pick up the stick again; stop that: borgport shell uninstall)"
    unset _bp_prefix _bp_state _bp_txt _bp_added_p10k _bp_found _bp_sid _bp_here _bp_auto _bp_known _bp_starting _bp_used
    unset -f _bp_read_sid _bp_is_known _bp_find _bp_on _bp_off _bp_tick _bp_text _bp_lazy_zsh \
        _bp_lazy_bash prompt_borgport _bp_zsh_prefix _bp_bash_prompt borgport_deactivate bp borgport 2>/dev/null
    # keep $(borgport_prompt_info) in a custom PROMPT working
    borgport_prompt_info() { :; }
}

if [ "$_bp_auto" = 0 ]; then
    _bp_used=1 # sourced by hand: show it right away
    _bp_on "$_bp_here" eager
    echo "borgport ready ($BORGPORT_ROOT) — run \`bp\` for an overview (it switches off by itself when the stick is removed)"
fi
# Auto mode: nothing is printed while the rc file loads or at the first
# prompt (powerlevel10k's instant prompt would complain); the first prompt
# picks up the stick silently.
_bp_starting=1
