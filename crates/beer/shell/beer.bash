# Beer shell integration for bash.
#
# Beer starts bash as `bash --posix` with $ENV pointing here, because a login
# shell ignores --rcfile. Undo that, then read the startup files bash would
# have read on its own.

if [[ -n ${BEER_BASH_ENV+x} ]]; then
  ENV=$BEER_BASH_ENV
else
  unset ENV
fi
unset BEER_BASH_ENV
set +o posix

if [[ -n $BEER_BASH_LOGIN ]]; then
  unset BEER_BASH_LOGIN
  [[ -r /etc/profile ]] && source /etc/profile
  for rc in ~/.bash_profile ~/.bash_login ~/.profile; do
    if [[ -r $rc ]]; then
      source "$rc"
      break
    fi
  done
  unset rc
elif [[ -r ~/.bashrc ]]; then
  source ~/.bashrc
fi

__beer_prompt() {
  local ret=$?
  if [[ -n $__beer_ran ]]; then
    printf '\e]133;D;%s\e\\' "$ret"
  fi
  __beer_ran=1
  printf '\e]133;A\e\\\e]7;file://%s%s\e\\' "$HOSTNAME" "$PWD"
  # Hand the status on to whatever else is in PROMPT_COMMAND.
  return "$ret"
}

PROMPT_COMMAND="__beer_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
PS0="${PS0}\e]133;C\e\\\\"

if [[ -n ${BEER_SSH_TERMINFO:-} ]]; then
  __beer_ssh_terminfo=$BEER_SSH_TERMINFO
  function ssh {
    /bin/sh -c "$__beer_ssh_terminfo" beer-ssh "$@"
  }
fi
unset BEER_SSH_TERMINFO
