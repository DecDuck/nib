#!/usr/bin/env bash
# Copy the tablet's shared libraries (Qt, libqsgepaper, and their deps) into a
# local dir used only at link time. These are reMarkable's/third-party
# binaries from YOUR device: never commit or redistribute them.
# Env: RMPP_HOST (default root@10.11.99.1), RMPP_LIBS (default ~/rmpp-libs), SSH (default ssh)
set -euo pipefail
HOST=${RMPP_HOST:-root@10.11.99.1}
OUT=${RMPP_LIBS:-$HOME/rmpp-libs}
SSH=${SSH:-ssh}

mkdir -p "$OUT"
$SSH "$HOST" 'cd /usr/lib && tar cf - plugins/scenegraph/libqsgepaper.so *.so*' | tar xf - -C "$OUT"
mv -f "$OUT/plugins/scenegraph/libqsgepaper.so" "$OUT/"
rm -rf "$OUT/plugins"
echo "pulled $(ls "$OUT" | wc -l) libraries into $OUT"
