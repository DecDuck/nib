#!/usr/bin/env bash
# Cross-build libquill.so + nib-tablet (release) for the Paper Pro.
# Runs on Linux/WSL with Debian/Ubuntu cross tools:
#   apt install gcc-aarch64-linux-gnu g++-aarch64-linux-gnu qt6-base-dev:arm64 libclang-dev
#   rustup target add aarch64-unknown-linux-gnu
#
# Env:
#   RMPP_LIBS   dir of shared libs pulled from YOUR tablet (scripts/tablet/pull-libs.sh)
#               default ~/rmpp-libs. Never commit its contents.
#   QUILL_SRC   quill checkout; cloned at QUILL_REV into the target dir if unset.
#   QT_INCLUDE  aarch64 Qt6 headers, default /usr/include/aarch64-linux-gnu/qt6
#   CARGO_TARGET_DIR  optional; keep it on a Linux filesystem under WSL.
#   NIB_VENDOR  optional dir from `cargo vendor --versioned-dirs`: build from it,
#               offline (for a WSL that can't reach crates.io; vendor on Windows).
#   NIB_BUILD   the build's name, shown in Settings > About and used to tell
#               builds apart for updates; default: commit (-dirty) and UTC time.
# Output: $DIST (default target/tablet-dist) with nib-tablet, libquill.so, run-nib.sh,
# boot.sh, nib.service and xochitl-nib.conf (starting nib at boot), version, and the same as one bundle for nib-server (NIB_TABLET_BUNDLE, or
# publish.sh to a running dev server): $CARGO_TARGET_DIR/nib-tablet-bundle.tar.gz
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
TARGET=aarch64-unknown-linux-gnu
RMPP_LIBS=${RMPP_LIBS:-$HOME/rmpp-libs}
QT_INCLUDE=${QT_INCLUDE:-/usr/include/aarch64-linux-gnu/qt6}
QUILL_REV=${QUILL_REV:-39262ee0bef69915e3ead3ac218d5973916f422a}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
WORK=$CARGO_TARGET_DIR/tablet-work
DIST=${DIST:-$CARGO_TARGET_DIR/tablet-dist}
CXX=${CXX_AARCH64:-aarch64-linux-gnu-g++}
CC_LINK=${CC_AARCH64:-aarch64-linux-gnu-gcc}
# Same CPU tuning and errata workarounds as .cargo/config.toml.
CPU_FLAGS="-mcpu=cortex-a53 -mfix-cortex-a53-835769 -mfix-cortex-a53-843419"

[ -f "$RMPP_LIBS/libqsgepaper.so" ] || { echo "missing $RMPP_LIBS/libqsgepaper.so; run pull-libs.sh" >&2; exit 1; }
mkdir -p "$WORK" "$DIST"

# Link dir: only the unversioned names we link against, so -L never shadows
# the cross toolchain's own libc/libstdc++ with the device's copies.
LINK=$WORK/link
mkdir -p "$LINK"
ln -sf "$RMPP_LIBS/libqsgepaper.so" "$LINK/libqsgepaper.so"
ln -sf "$RMPP_LIBS/libQt6Core.so.6" "$LINK/libQt6Core.so"
ln -sf "$RMPP_LIBS/libQt6Gui.so.6" "$LINK/libQt6Gui.so"

if [ -z "${QUILL_SRC:-}" ]; then
    QUILL_SRC=$WORK/quill
    if [ ! -d "$QUILL_SRC/.git" ]; then
        git clone -q https://github.com/MaximeRivest/quill.git "$QUILL_SRC"
    fi
    git -C "$QUILL_SRC" -c advice.detachedHead=false checkout -q -f "$QUILL_REV"
    # Local fixes on top of the pinned revision (see each patch's comments).
    for patch in "$ROOT"/scripts/tablet/quill-patches/*.patch; do
        [ -e "$patch" ] && git -C "$QUILL_SRC" apply "$patch"
    done
fi

echo "==> libquill.so (quill $(git -C "$QUILL_SRC" rev-parse --short HEAD))"
mkdir -p "$WORK/quill-build"
# quill reaches libqsgepaper only via dlsym(RTLD_DEFAULT), so force it to stay
# a DT_NEEDED of libquill (--no-as-needed) or the engine is never loaded.
# shellcheck disable=SC2086
$CXX -fPIC -shared -O2 -std=c++17 $CPU_FLAGS \
    -I "$QT_INCLUDE" -I "$QT_INCLUDE/QtCore" -I "$QT_INCLUDE/QtGui" \
    "$QUILL_SRC/src/vendor_probe.cpp" "$QUILL_SRC/src/quill_c.cpp" \
    -L "$LINK" -Wl,--no-as-needed -lqsgepaper -Wl,--as-needed -lQt6Gui -lQt6Core -ldl \
    -Wl,-rpath-link,"$RMPP_LIBS" -Wl,--fix-cortex-a53-835769 -Wl,--fix-cortex-a53-843419 \
    -o "$WORK/quill-build/libquill.so"

# Linker wrapper: resolve libquill's transitive deps against the device libs.
WRAP=$WORK/link-aarch64.sh
cat > "$WRAP" <<EOF
#!/bin/sh
exec $CC_LINK "\$@" -Wl,-rpath-link,$RMPP_LIBS
EOF
chmod +x "$WRAP"

cd "$ROOT"
if [ -z "${NIB_BUILD:-}" ]; then
    NIB_BUILD="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
    git diff --quiet HEAD 2>/dev/null || NIB_BUILD="$NIB_BUILD-dirty"
    NIB_BUILD="$NIB_BUILD $(date -u '+%Y-%m-%d %H:%M')"
fi
# Read by nib-tablet at compile time (update.rs): the binary knows its build.
export NIB_BUILD
echo "==> nib-tablet $NIB_BUILD (release, $TARGET)"
VENDORED=()
if [ -n "${NIB_VENDOR:-}" ]; then
    VENDORED=(--offline --config 'source.crates-io.replace-with="vendored"' --config "source.vendored.directory=\"$NIB_VENDOR\"")
fi
# MuPDF (the reader feature) is C built by mupdf-sys: cc picks the cross
# compiler from the CC_/CXX_/AR_ target variables, MuPDF's Makefile embeds its
# fonts with $LD, and bindgen (needs libclang-dev) parses headers for the target.
QUILL_LIB_DIR=$WORK/quill-build QSGEPAPER_LIB_DIR=$LINK \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=$WRAP \
CC_aarch64_unknown_linux_gnu=$CC_LINK CXX_aarch64_unknown_linux_gnu=$CXX \
AR_aarch64_unknown_linux_gnu=${AR_AARCH64:-aarch64-linux-gnu-ar} LD=${LD_AARCH64:-aarch64-linux-gnu-ld} \
CFLAGS_aarch64_unknown_linux_gnu="$CPU_FLAGS" CXXFLAGS_aarch64_unknown_linux_gnu="$CPU_FLAGS" \
BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_gnu="--sysroot=${CROSS_SYSROOT:-/usr/aarch64-linux-gnu}" \
    cargo build -p nib-tablet --release --no-default-features --features device,reader --target $TARGET "${VENDORED[@]}"

cp "$CARGO_TARGET_DIR/$TARGET/release/nib-tablet" "$WORK/quill-build/libquill.so" "$DIST/"
cp "$ROOT/scripts/tablet/run-nib.sh" "$ROOT/scripts/tablet/boot.sh" "$ROOT/scripts/tablet/nib.service" "$ROOT/scripts/tablet/xochitl-nib.conf" "$DIST/"
echo "$NIB_BUILD" > "$DIST/version"
ls -la "$DIST"
BUNDLE=$CARGO_TARGET_DIR/nib-tablet-bundle.tar.gz
tar -czf "$BUNDLE" -C "$DIST" nib-tablet libquill.so run-nib.sh boot.sh nib.service xochitl-nib.conf version
echo "==> $BUNDLE ($(du -h "$BUNDLE" | cut -f1)): NIB_TABLET_BUNDLE for nib-server"
