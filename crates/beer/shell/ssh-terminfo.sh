# Probe only PTY logins. ssh -G also accepts operations like -N and -O
# that would never execute a remote terminfo command.
case ${TERM-} in
    beer|beer-256color) ;;
    *) exec ssh "$@" ;;
esac

session_args() {
    position=0
    delimiter=0
    destination_seen=no
    while [ "$#" -gt 0 ]; do
        arg=$1
        shift
        position=$((position + 1))
        case $arg in
            --)
                delimiter=$position
                if [ "$destination_seen" = no ]; then
                    [ "$#" -gt 0 ] || return 1
                    destination_seen=yes
                    shift
                fi
                break ;;
            -?*)
                flags=${arg#-}
                while [ -n "$flags" ]; do
                    rest=${flags#?}
                    flag=${flags%"$rest"}
                    flags=$rest
                    case $flag in
                        [46AaCqtTvXxY]) ;;
                        [BbceFIiJlmopPS])
                            if [ -n "$flags" ]; then
                                value=$flags
                            else
                                [ "$#" -gt 0 ] || return 1
                                value=$1
                                shift
                                position=$((position + 1))
                            fi
                            [ "$flag" != F ] || [ "$value" != - ] || return 1
                            break ;;
                        *) return 1 ;;
                    esac
                done ;;
            *)
                if [ "$destination_seen" = yes ]; then
                    set -- "$arg" "$@"
                    break
                fi
                destination_seen=yes ;;
        esac
    done
    [ "$destination_seen" = yes ] || return 1
    command_args=$#
}

if ! session_args "$@" || ! cfg=$(ssh -G "$@" 2>/dev/null); then
    exec ssh "$@"
fi
if printf '%s\n' "$cfg" | grep -Eq \
    -e '^(sessiontype (none|subsystem)|requesttty (no|false)|stdinnull yes|forkafterauthentication yes|tunnel (point-to-point|ethernet))$' \
    -e '^(local|remote|dynamic)forward '; then
    exec ssh "$@"
fi

request_tty=$(printf '%s\n' "$cfg" | sed -n 's/^requesttty //p')
if [ "$request_tty" != force ] && ! [ -t 0 ]; then
    exec ssh "$@"
fi
if [ "$command_args" -gt 0 ] || printf '%s\n' "$cfg" | grep -q '^remotecommand '; then
    case $request_tty in
        yes|true|force) TERM=xterm-256color exec ssh "$@" ;;
        *) exec ssh "$@" ;;
    esac
fi

probe_ssh() {
    mode=$1
    shift
    # -T must follow any user -t flags but precede an explicit --.
    # Iterate over the original argv while building the probe's argv.
    if [ "$delimiter" -eq 0 ]; then
        set -- "$@" -T -S none
    else
        position=0
        for arg do
            shift
            position=$((position + 1))
            if [ "$position" -eq "$delimiter" ]; then
                set -- "$@" -T -S none
            fi
            set -- "$@" "$arg"
        done
    fi
    # Run the probe without a control socket: the login must resolve and
    # use its own route, even if Match exec changes while the probe runs.
    # The positional command avoids OpenSSH token expansion, and /bin/sh
    # handles the script regardless of the remote account's shell.
    set -- -o PermitLocalCommand=no "$@" \
        "/bin/sh -c '(infocmp -x $TERM || (tic -x - && infocmp -x $TERM)) >/dev/null && echo beer-terminfo-ok'"
    if [ "$mode" = config ]; then
        ssh -G "$@"
    else
        exec ssh "$@"
    fi
}

comparable_config() {
    # Ignore only the options this wrapper intentionally changes.
    sed '/^requesttty /d; /^permitlocalcommand /d; /^controlpath /d'
}

# A positional command can change the effective ssh config (Match command).
# Don't probe or install if it changes the config.
if ! probe_cfg=$(probe_ssh config "$@" 2>/dev/null) ||
    [ "$(printf '%s\n' "$cfg" | comparable_config)" != "$(printf '%s\n' "$probe_cfg" | comparable_config)" ]; then
    TERM=xterm-256color exec ssh "$@"
fi

if result=$(infocmp -x "$TERM" 2>/dev/null | probe_ssh connect "$@" 2>/dev/null) &&
    printf '%s\n' "$result" | grep -Fxq 'beer-terminfo-ok'; then
    exec ssh "$@"
else
    TERM=xterm-256color exec ssh "$@"
fi
