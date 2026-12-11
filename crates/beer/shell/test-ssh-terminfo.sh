# No connections: run OpenSSH's real config parser, then stand in for transport.
set -eu
wrapper=$1
SSH_REAL=$(command -v ssh) || {
    echo 'OpenSSH (ssh) is required for the terminfo regression' >&2
    exit 1
}
work=$(mktemp -d)
trap 'rm -f "$work/ssh" "$work/calls" "$work/config" "$work/route-changed"; rmdir "$work"' EXIT
export SSH_REAL CALLS="$work/calls" PATH="$work:$PATH" TERM=beer

cat > "$work/ssh" <<'EOF'
#!/bin/sh
set -eu
if [ "$1" = -G ]; then
    exec "$SSH_REAL" "$@"
fi
cfg=$("$SSH_REAL" -G "$@")
no_control_socket() {
    ! printf '%s\n' "$cfg" | grep -Ev '^controlpath none$' | grep -q '^controlpath '
}
case $* in
    *'/bin/sh -c '*)
        printf '%s\n' "$cfg" | grep -Eq '^requesttty (false|no)$'
        printf '%s\n' "$cfg" | grep -qx 'permitlocalcommand no'
        no_control_socket
        if [ "${CHECK_TERM_ROUTE-}" = yes ]; then
            printf '%s\n' "$cfg" | grep -Fxq 'proxycommand proxy-one %h %p'
        fi
        if [ -n "${ROUTE_SWITCH-}" ]; then
            touch "$ROUTE_SWITCH"
        fi
        echo probe >> "$CALLS"
        printf '%s\n' "${REPLY:-beer-terminfo-ok}" ;;
    *)
        if [ "${CHECK_LOCAL_HOOK-}" = yes ]; then
            printf '%s\n' "$cfg" | grep -qx 'permitlocalcommand yes'
        fi
        if [ -n "${EXPECTED_SOCKET-}" ]; then
            printf '%s\n' "$cfg" | grep -Fxq "controlpath $EXPECTED_SOCKET"
        else
            no_control_socket
        fi
        if [ -n "${EXPECTED_HOST-}" ]; then
            printf '%s\n' "$cfg" | grep -Fxq "hostname $EXPECTED_HOST"
        fi
        if [ "${CHECK_TERM_ROUTE-}" = yes ]; then
            printf '%s\n' "$cfg" | grep -Fxq 'proxycommand proxy-two %h %p'
        fi
        printf 'session %s\n' "$TERM" >> "$CALLS" ;;
esac
EOF
chmod +x "$work/ssh"

pty_login() {
    : > "$CALLS"
    sh "$wrapper" -F /dev/null "$@" </dev/null
    test "$(cat "$CALLS")" = "probe
session ${EXPECT_TERM:-beer}"
}

pty_login -tt example.invalid
pty_login example.invalid -tt
pty_login -vtt -- example.invalid
pty_login -o RequestTTY=force example.invalid --
CHECK_LOCAL_HOOK=yes EXPECTED_SOCKET="$work/user-socket" pty_login \
    -o PermitLocalCommand=yes -o 'LocalCommand=echo hook' -S "$work/user-socket" -tt -- example.invalid
EXPECTED_SOCKET="$work/user-socket" pty_login -S "$work/user-socket" -tt example.invalid
REPLY=unrelated EXPECT_TERM=xterm-256color pty_login -tt example.invalid

: > "$CALLS"
sh "$wrapper" -F /dev/null -tt example.invalid vim </dev/null
test "$(cat "$CALLS")" = 'session xterm-256color'
: > "$CALLS"
sh "$wrapper" -F /dev/null example.invalid </dev/null
test "$(cat "$CALLS")" = 'session beer'

# Match command is unavailable on older OpenSSH; the other cases still run.
cat > "$work/config" <<'EOF'
Match command *
    HostName probe.invalid
    User probe-user
Host *
    HostName login.invalid
    User login-user
EOF
if "$SSH_REAL" -G -F "$work/config" -tt example.invalid >/dev/null 2>&1; then
    : > "$CALLS"
    EXPECTED_HOST=login.invalid sh "$wrapper" -F "$work/config" -tt example.invalid </dev/null
    test "$(cat "$CALLS")" = 'session xterm-256color'
fi

cat > "$work/config" <<'EOF'
Match exec "test x$TERM = xbeer && test ! -f \"$ROUTE_SWITCH\""
    ProxyCommand proxy-one %h %p
Host *
    ProxyCommand proxy-two %h %p
EOF
: > "$CALLS"
CHECK_TERM_ROUTE=yes ROUTE_SWITCH="$work/route-changed" REPLY=unrelated \
    sh "$wrapper" -F "$work/config" -tt example.invalid </dev/null
test "$(cat "$CALLS")" = 'probe
session xterm-256color'

: > "$CALLS"
rm "$work/route-changed"
CHECK_TERM_ROUTE=yes ROUTE_SWITCH="$work/route-changed" \
    sh "$wrapper" -F "$work/config" -tt example.invalid </dev/null
test "$(cat "$CALLS")" = 'probe
session beer'
