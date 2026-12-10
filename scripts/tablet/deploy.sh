#!/usr/bin/env bash
# Copy a build from scripts/tablet/build.sh to the tablet and optionally run it.
# Usage: deploy.sh [--run SECONDS]
# Env: RMPP_HOST (default root@10.11.99.1), DIST (default target/tablet-dist),
#      SSH (default ssh), RMPP_DIR (default /home/root/nib)
#
# Files are streamed gzip-compressed over ssh (no scp/sftp-server needed) and
# checked with sha256 on the device. Unchanged files are skipped.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
HOST=${RMPP_HOST:-root@10.11.99.1}
DIST=${DIST:-${CARGO_TARGET_DIR:-$ROOT/target}/tablet-dist}
REMOTE=${RMPP_DIR:-/home/root/nib}
SSH=${SSH:-ssh}

$SSH "$HOST" "mkdir -p $REMOTE"
for f in nib-tablet libquill.so run-nib.sh; do
    [ -f "$DIST/$f" ] || { echo "missing $DIST/$f; run build.sh first" >&2; exit 1; }
    want=$(sha256sum "$DIST/$f" | cut -d' ' -f1)
    have=$($SSH "$HOST" "sha256sum $REMOTE/$f 2>/dev/null | cut -d' ' -f1" || true)
    if [ "$want" = "$have" ]; then
        echo "unchanged  $f"
        continue
    fi
    echo "uploading  $f ($(gzip -9c "$DIST/$f" | wc -c) bytes compressed)"
    gzip -9c "$DIST/$f" | $SSH "$HOST" "gunzip -c > $REMOTE/$f.part && mv $REMOTE/$f.part $REMOTE/$f && chmod +x $REMOTE/$f"
    have=$($SSH "$HOST" "sha256sum $REMOTE/$f | cut -d' ' -f1")
    [ "$want" = "$have" ] || { echo "checksum mismatch for $f" >&2; exit 1; }
done

if [ "${1:-}" = "--run" ]; then
    secs=${2:-30}
    echo "==> running for ${secs}s (xochitl restored afterwards)"
    $SSH "$HOST" "$REMOTE/run-nib.sh $secs; echo exit=\$?; cat $REMOTE/nib-tablet.log"
fi
