#!/usr/bin/env bash
# Interactive configuration wizard: writes .env for the delivery target and
# optionally starts the docker compose stack.
set -euo pipefail

ENV_FILE=${ENV_FILE:-.env}
TEMPLATE=${TEMPLATE:-.env.example}

say() { printf '%s\n' "$*"; }
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

[ -f "$TEMPLATE" ] || die "missing $TEMPLATE; run this script from the repository root"

encode_value() {
    case "$1" in
        *[[:space:]\#\"\'\\]*)
            local escaped
            escaped=$(printf '%s' "$1" | sed 's/[\\"]/\\&/g')
            printf '"%s"' "$escaped"
            ;;
        *) printf '%s' "$1" ;;
    esac
}

set_env() {
    local key=$1 value=$2 tmp="$ENV_FILE.tmp"
    awk -v key="$key" -v value="$(encode_value "$value")" '
        BEGIN { replaced = 0 }
        index($0, key "=") == 1 { print key "=" value; replaced = 1; next }
        { print }
        END { if (!replaced) print key "=" value }
    ' "$ENV_FILE" >"$tmp"
    mv "$tmp" "$ENV_FILE"
}

ask() {
    local prompt=$1 default=${2:-} answer
    if [ -n "$default" ]; then
        read -rp "$prompt [$default]: " answer || true
        printf '%s' "${answer:-$default}"
    else
        read -rp "$prompt: " answer || true
        printf '%s' "$answer"
    fi
}

ask_secret() {
    local prompt=$1 answer
    read -rsp "$prompt: " answer || true
    printf '\n' >&2
    printf '%s' "$answer"
}

say "SMTP client configuration"
say "  1) Local mock server (no real delivery)"
say "  2) Gmail (App Password)"
say "  3) Another SMTP server"
choice=$(ask "Delivery target" "1")

host=""
port=""
tls=""
auth=""
username=""
password=""
token=""

case "$choice" in
    1)
        host=mock
        port=2525
        tls=PLAIN
        auth=NONE
        ;;
    2)
        host=smtp.gmail.com
        username=$(ask "Gmail address")
        [ -n "$username" ] || die "the Gmail address is required"
        case "$username" in
            *@*) ;;
            *) die "'$username' does not look like an email address" ;;
        esac
        password=$(ask_secret "App Password (16 characters)")
        password=${password// /}
        [ -n "$password" ] || die "the App Password is required"
        if [ "${#password}" -ne 16 ]; then
            say "warning: an App Password has 16 characters, got ${#password}"
        fi
        port=$(ask "Port (587 STARTTLS, 465 implicit TLS)" "587")
        if [ "$port" = "465" ]; then
            tls=IMPLICIT_TLS
        else
            tls=STARTTLS
        fi
        auth=PLAIN
        ;;
    3)
        host=$(ask "SMTP host")
        [ -n "$host" ] || die "the SMTP host is required"
        port=$(ask "Port" "587")
        tls=$(ask "TLS mode (STARTTLS, IMPLICIT_TLS or PLAIN)" "STARTTLS")
        auth=$(ask "Authentication (PLAIN, LOGIN, XOAUTH2 or NONE)" "PLAIN")
        if [ "$auth" != "NONE" ]; then
            username=$(ask "Username")
            if [ "$auth" = "XOAUTH2" ]; then
                token=$(ask_secret "OAuth2 access token")
            else
                password=$(ask_secret "Password")
            fi
        fi
        ;;
    *)
        die "unknown choice '$choice'"
        ;;
esac

case "$tls" in
    STARTTLS | IMPLICIT_TLS | PLAIN) ;;
    *) die "unsupported TLS mode '$tls'" ;;
esac
case "$auth" in
    PLAIN | LOGIN | XOAUTH2 | NONE) ;;
    *) die "unsupported authentication '$auth'" ;;
esac

if [ -f "$ENV_FILE" ]; then
    backup="$ENV_FILE.bak.$(date +%Y%m%d_%H%M%S)_$$"
    cp "$ENV_FILE" "$backup"
    say "previous configuration saved to $backup"
fi

cp "$TEMPLATE" "$ENV_FILE"
set_env SMTP_HOST "$host"
set_env SMTP_PORT "$port"
set_env SMTP_TLS_MODE "$tls"
set_env SMTP_AUTH_METHOD "$auth"
set_env SMTP_USERNAME "$username"
set_env SMTP_PASSWORD "$password"
set_env SMTP_OAUTH2_TOKEN "$token"
chmod 600 "$ENV_FILE"

say ""
say "wrote $ENV_FILE"
say "  target:  $host:$port ($tls)"
say "  auth:    $auth"
[ -n "$username" ] && say "  user:    $username"
if [ -n "$password" ] || [ -n "$token" ]; then
    say "  secret:  ******** (stored in $ENV_FILE, mode 600)"
fi

if command -v docker >/dev/null 2>&1; then
    answer=$(ask "Start the docker compose stack now (build included)? (y/n)" "y")
    case "$answer" in
        y | Y | yes) docker compose up -d --build ;;
        *) say "start it later with: docker compose up -d --build" ;;
    esac
else
    say "docker not found; start the services with cargo instead:"
    say "  cargo run -p web-server   # and cargo run -p worker"
fi
