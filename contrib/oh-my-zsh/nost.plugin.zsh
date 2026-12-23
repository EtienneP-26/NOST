# NOST plugin for Oh My Zsh: completion and a prompt helper. Optional.
#
# Install on the machine that runs nost:
#   mkdir -p "${ZSH_CUSTOM:-$HOME/.oh-my-zsh/custom}/plugins/nost"
#   cp nost.plugin.zsh "${ZSH_CUSTOM:-$HOME/.oh-my-zsh/custom}/plugins/nost/"
# Then add nost to plugins=(...) in ~/.zshrc.
#
# Prompt: add $(nost_prompt_info) to PROMPT, for example
#   PROMPT='$(nost_prompt_info)'$PROMPT
# Change the look with ZSH_THEME_NOST_PROMPT_PREFIX and _SUFFIX.

# Print the current session name, or nothing outside a session.
# After 'nost rename', a running shell still shows the old name.
function nost_prompt_info() {
  [[ -n $NOST_SESSION ]] || return 0
  print -rn -- "${ZSH_THEME_NOST_PROMPT_PREFIX-[}${NOST_SESSION//\%/%%}${ZSH_THEME_NOST_PROMPT_SUFFIX-] }"
}

setopt prompt_subst

if (( $+commands[nost] )); then
  () {
    local dir="${ZSH_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/zsh}/completions"
    [[ -d $dir ]] || mkdir -p "$dir" || return
    (( ${fpath[(Ie)$dir]} )) || fpath=("$dir" $fpath)

    # Refreshed at each start, so it follows upgrades.
    nost completions zsh >| "$dir/_nost" 2>/dev/null || return

    # If compinit already ran, register the completion now.
    if (( $+functions[compdef] )); then
      autoload -Uz _nost
      compdef _nost nost
    fi
  }
fi
