# Beer shell integration for fish, passed in with --init-command.

function __beer_prompt --on-event fish_prompt
    set -l last_status $status
    if set -q __beer_ran
        printf '\e]133;D;%s\e\\\\' $last_status
    end
    set -g __beer_ran 1
    printf '\e]133;A\e\\\\'
    printf '\e]7;file://%s%s\e\\\\' (hostname) $PWD
end

function __beer_preexec --on-event fish_preexec
    printf '\e]133;C\e\\\\'
end
