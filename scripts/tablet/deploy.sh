#!/usr/bin/env bash
# Copy a build from scripts/tablet/build.sh to the tablet and optionally run it.
# Usage: deploy.sh [--run SECONDS]
# Env: RMPP_HOST (default root@10.11.99.1), DIST (default target/tablet-dist),
#      SSH (default ssh), RMPP_DIR (default /data/nib, where boot.sh installs),
#      CHUNK (bytes per upload chunk, default 262144), RETRIES (per chunk, default 5)
#
# Each file is gzip-compressed, split into chunks, and the chunks are streamed
# over ssh with per-chunk sha256 checks. Chunks already on the device are
# skipped, so a dropped connection only costs the chunk in flight: re-run to
# resume. Unchanged files are skipped entirely.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
HOST=${RMPP_HOST:-root@10.11.99.1}
DIST=${DIST:-${CARGO_TARGET_DIR:-$ROOT/target}/tablet-dist}
REMOTE=${RMPP_DIR:-/data/nib}
SSH=${SSH:-ssh}
CHUNK=${CHUNK:-262144}
RETRIES=${RETRIES:-5}
SSH_OPTS=(-o ConnectTimeout=15 -o ServerAliveInterval=10 -o ServerAliveCountMax=3)

remote() { $SSH "${SSH_OPTS[@]}" "$HOST" "$@"; }
sha() { sha256sum "$1" | cut -d' ' -f1; }

upload() {
    local f=$1 want=$2 work stage chunk n=0 total
    work=$(mktemp -d)
    gzip -9c "$DIST/$f" > "$work/blob.gz"
    split -b "$CHUNK" -d -a 4 "$work/blob.gz" "$work/c"
    total=$(ls "$work"/c* | wc -l)
    stage="$REMOTE/.upload-$want"
    remote "mkdir -p $stage"
    # One round trip to learn which chunks already arrived intact.
    local have
    have=$(remote "cd $stage && sha256sum c* 2>/dev/null" || true)
    for chunk in "$work"/c*; do
        local name sum
        name=$(basename "$chunk"); sum=$(sha "$chunk"); n=$((n + 1))
        if grep -q "^$sum  $name\$" <<<"$have"; then
            continue
        fi
        local try
        for try in $(seq 1 "$RETRIES"); do
            if remote "cat > $stage/$name.tmp && mv $stage/$name.tmp $stage/$name" < "$chunk"; then
                [ "$(remote "sha256sum $stage/$name | cut -d' ' -f1")" = "$sum" ] && break
            fi
            echo "  chunk $name failed (try $try/$RETRIES), retrying" >&2
            sleep 2
            [ "$try" = "$RETRIES" ] && { rm -rf "$work"; echo "giving up on $f; re-run to resume" >&2; exit 1; }
        done
        printf '  %s: %d/%d chunks\r' "$f" "$n" "$total"
    done
    echo
    # Unique temp name: a writer left over from a dropped connection can never
    # touch the file that gets renamed into place ("Text file busy").
    local tmp="$REMOTE/.$f.$want.$$"
    remote "cat $stage/c* | gunzip -c > $tmp && [ \"\$(sha256sum $tmp | cut -d' ' -f1)\" = $want ] && chmod +x $tmp && mv $tmp $REMOTE/$f && rm -rf $stage"
    rm -rf "$work"
}

remote "mkdir -p $REMOTE"
for f in nib-tablet libquill.so run-nib.sh boot.sh nib.service xochitl-nib.conf version; do
    # The build's name (build.sh), and starting at boot: from newer builds only.
    case $f in version | boot.sh | nib.service | xochitl-nib.conf) [ -f "$DIST/$f" ] || continue ;; esac
    [ -f "$DIST/$f" ] || { echo "missing $DIST/$f; run build.sh first" >&2; exit 1; }
    want=$(sha "$DIST/$f")
    have=$(remote "sha256sum $REMOTE/$f 2>/dev/null | cut -d' ' -f1" || true)
    if [ "$want" = "$have" ]; then
        echo "unchanged  $f"
        continue
    fi
    echo "uploading  $f ($(gzip -9c "$DIST/$f" | wc -c) bytes compressed)"
    upload "$f" "$want"
done

if [ "${1:-}" = "--run" ]; then
    secs=${2:-30}
    echo "==> running for ${secs}s (xochitl restored afterwards)"
    # Detached from this ssh session: suspend turns Wi-Fi off and drops ssh,
    # which must not kill the app or skip restoring xochitl.
    remote "setsid nohup $REMOTE/run-nib.sh $secs >/dev/null 2>&1 < /dev/null &"
    echo "started; log: $REMOTE/nib-tablet.log"
fi
