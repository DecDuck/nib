#!/usr/bin/env bash
# Publish a build from scripts/tablet/build.sh to a running nib server, so
# tablets signed in to it can install it from Settings > About (Install).
# The server must run with NIB_DEV_UPDATES=1, and you must be an admin.
#
# Usage: publish.sh [bundle]   (default $CARGO_TARGET_DIR/nib-tablet-bundle.tar.gz)
# Env:
#   NIB_SERVER    the server's address, e.g. http://192.168.1.10:3000 (required)
#   NIB_TOKEN     an admin's token; without one, signs in with NIB_EMAIL and
#                 NIB_PASSWORD (asked for when unset) and prints a token to reuse
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
BUNDLE=${1:-${CARGO_TARGET_DIR:-$ROOT/target}/nib-tablet-bundle.tar.gz}
SERVER=${NIB_SERVER:?set NIB_SERVER to the server address, e.g. http://192.168.1.10:3000}
SERVER=${SERVER%/}
SERVER=${SERVER%/api}
[ -f "$BUNDLE" ] || { echo "no bundle at $BUNDLE: run build.sh first" >&2; exit 1; }

# A JSON string, for the sign-in body.
json() { printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g')"; }

TOKEN=${NIB_TOKEN:-}
if [ -z "$TOKEN" ]; then
    EMAIL=${NIB_EMAIL:-}
    [ -n "$EMAIL" ] || read -rp "admin email: " EMAIL
    PASSWORD=${NIB_PASSWORD:-}
    [ -n "$PASSWORD" ] || { read -rsp "password: " PASSWORD; echo; }
    body="{\"email\":$(json "$EMAIL"),\"password\":$(json "$PASSWORD"),\"label\":\"publish.sh\"}"
    reply=$(curl -fsS -H 'Content-Type: application/json' --data-binary @- "$SERVER/api/auth/login" <<<"$body") \
        || { echo "signing in failed" >&2; exit 1; }
    TOKEN=$(printf '%s' "$reply" | sed -n 's/.*"token":"\([^"]*\)".*/\1/p')
    [ -n "$TOKEN" ] || { echo "signing in failed: $reply" >&2; exit 1; }
    echo "signed in; reuse this sign-in with: export NIB_TOKEN=$TOKEN" >&2
fi

echo "publishing $(cat "$(dirname "$BUNDLE")/tablet-dist/version" 2>/dev/null || basename "$BUNDLE") ($(du -h "$BUNDLE" | cut -f1)) to $SERVER"
# The token goes in through a config on stdin, not the command line (ps).
reply=$(curl -sS -w '\n%{http_code}' -X PUT --data-binary @"$BUNDLE" \
    -H 'Content-Type: application/gzip' -K - "$SERVER/api/updates/tablet" <<<"header = \"Authorization: Bearer $TOKEN\"")
code=${reply##*$'\n'}
reply=${reply%$'\n'*}
if [ "$code" != 200 ]; then
    echo "the server answered $code: $reply" >&2
    exit 1
fi
version=$(printf '%s' "$reply" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')
echo "published $version: on the tablet, open Settings > About and tap Install"
