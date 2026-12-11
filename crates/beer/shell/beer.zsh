# Beer shell integration for zsh.
#
# Beer points ZDOTDIR here so zsh reads this as its .zshrc. Put the user's
# ZDOTDIR back first, so .zlogin and nested shells find the real files.

if [[ -n ${BEER_ZDOTDIR+x} ]]; then
  ZDOTDIR=$BEER_ZDOTDIR
else
  unset ZDOTDIR
fi
unset BEER_ZDOTDIR

[[ -r ${ZDOTDIR:-$HOME}/.zshrc ]] && source "${ZDOTDIR:-$HOME}/.zshrc"

autoload -Uz add-zsh-hook

__beer_precmd() {
  local ret=$?
  if (( ${+__beer_ran} )); then
    printf '\e]133;D;%s\e\\' $ret
  fi
  typeset -g __beer_ran=1
  printf '\e]133;A\e\\\e]7;file://%s%s\e\\' "$HOST" "$PWD"
}

__beer_preexec() {
  printf '\e]133;C\e\\'
}

add-zsh-hook precmd __beer_precmd
add-zsh-hook preexec __beer_preexec

if [[ -n ${BEER_SSH_TERMINFO:-} ]]; then
  __beer_ssh_terminfo=$BEER_SSH_TERMINFO
  function ssh {
    /bin/sh -c "$__beer_ssh_terminfo" beer-ssh "$@"
  }
fi
unset BEER_SSH_TERMINFO
