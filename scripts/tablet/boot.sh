#!/bin/sh
# ON THE TABLET: start nib at boot instead of xochitl, or stop doing so.
# Usage: boot.sh install | remove | status
#
# nib goes to /data/nib: unencrypted, so it can start before /home is
# unlocked (its passcode screen unlocks it), and kept by OS updates (they
# replace the root filesystem). install copies the build there from wherever
# this runs (e.g. an older install in /home/root/nib).
#
# The units go on the root filesystem itself: it is read-only, and /etc is an
# overlay whose changes live in /var/volatile (tmpfs) and are gone after a
# reboot. So it is remounted read-write for a moment, reached through a bind
# mount (the overlay hides its /etc), then made read-only again. They are also
# written to the live /etc, so they apply without a reboot.
#   nib.service                         starts nib (run-nib.sh), early
#   xochitl.service.d/zz-nib.conf       xochitl waits, and stays off while nib runs
#
# An OS update replaces the root filesystem and drops the units: xochitl
# comes back. Run `/data/nib/boot.sh install` again.
#
# Back to xochitl for the next boots without removing anything:
#   touch /data/nib/USE_XOCHITL
set -eu

DIR=$(cd "$(dirname "$0")" && pwd)
HOME_DIR=/data/nib
UNIT=nib.service
DROPIN=xochitl-nib.conf
DROPIN_AS=xochitl.service.d/zz-nib.conf
WANTS=multi-user.target.wants
# Where the first version (started once /home was ready) put its link.
OLD_WANTS=xochitl-home-ready.target.wants
ROOT=/run/nib-root
FILES="nib-tablet libquill.so run-nib.sh boot.sh nib.service xochitl-nib.conf version"

usage() { echo "usage: boot.sh install | remove | status" >&2; exit 2; }

# Run "$@" with $ROOT the root filesystem, writable; always read-only after.
with_root() {
    mount -o remount,rw /
    mkdir -p "$ROOT"
    mount --bind / "$ROOT"
    status=0
    "$@" || status=$?
    sync
    umount "$ROOT"
    rmdir "$ROOT" 2>/dev/null || true
    mount -o remount,ro / || echo "boot.sh: couldn't make / read-only again; it will be after a reboot" >&2
    return "$status"
}

# Put the units under $1/etc/systemd/system.
place() {
    etc=$1/etc/systemd/system
    rm -f "$etc/$OLD_WANTS/$UNIT"
    mkdir -p "$etc/$WANTS" "$etc/xochitl.service.d"
    cp "$HOME_DIR/$UNIT" "$etc/$UNIT"
    cp "$HOME_DIR/$DROPIN" "$etc/$DROPIN_AS"
    chmod 644 "$etc/$UNIT" "$etc/$DROPIN_AS"
    ln -sf "../$UNIT" "$etc/$WANTS/$UNIT"
}

unplace() {
    etc=$1/etc/systemd/system
    rm -f "$etc/$WANTS/$UNIT" "$etc/$OLD_WANTS/$UNIT" "$etc/$UNIT" "$etc/$DROPIN_AS"
    rmdir "$etc/xochitl.service.d" 2>/dev/null || true
}

# The build into /data/nib, unless it runs from there.
copy_home() {
    [ "$DIR" = "$HOME_DIR" ] && return 0
    mkdir -p "$HOME_DIR"
    need=0
    for f in $FILES; do
        [ -f "$DIR/$f" ] && need=$((need + $(wc -c <"$DIR/$f")))
    done
    free=$(df -k "$HOME_DIR" | awk 'NR == 2 { print $4 * 1024 }')
    if [ "$need" -gt "$free" ]; then
        echo "boot.sh: /data has $((free >> 20)) MB free; nib needs $((need >> 20)) MB" >&2
        exit 1
    fi
    for f in $FILES; do
        [ -f "$DIR/$f" ] || continue
        cp "$DIR/$f" "$HOME_DIR/.$f.new"
        mv -f "$HOME_DIR/.$f.new" "$HOME_DIR/$f"
    done
    sync
    echo "nib copied to $HOME_DIR (the copy in $DIR isn't used any more)."
}

case "${1:-}" in
    install)
        for f in nib-tablet "$UNIT" "$DROPIN"; do
            [ -f "$DIR/$f" ] || { echo "boot.sh: no $f beside it (deploy a newer nib first)" >&2; exit 1; }
        done
        copy_home
        with_root place "$ROOT"
        place ""
        systemctl daemon-reload
        echo "nib starts at boot now, and asks for the passcode itself."
        echo "Back to xochitl: $HOME_DIR/boot.sh remove, or touch $HOME_DIR/USE_XOCHITL for the next boots."
        ;;
    remove)
        with_root unplace "$ROOT"
        unplace ""
        systemctl daemon-reload
        echo "xochitl starts at boot again (nib keeps running until it quits)."
        ;;
    status)
        if [ -L "/etc/systemd/system/$WANTS/$UNIT" ]; then echo "installed ($HOME_DIR)"; else echo "not installed"; fi
        [ -L "/etc/systemd/system/$OLD_WANTS/$UNIT" ] && echo "the first version is installed: run install again"
        [ -e "$HOME_DIR/USE_XOCHITL" ] && echo "skipped: $HOME_DIR/USE_XOCHITL exists"
        systemctl is-active "$UNIT" >/dev/null 2>&1 && echo "nib.service is running"
        true
        ;;
    *) usage ;;
esac
