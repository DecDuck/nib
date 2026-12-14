#!/bin/sh
# ON THE TABLET: run nib-tablet with the panel to itself, and ALWAYS bring
# xochitl back afterwards (normal exit, crash, timeout or signal).
# Usage: run-nib.sh [seconds]   (default 30; 0 = until killed)
# Adapted from quill's scripts/takeover.sh.
#
# An update installed from Settings > About (src/update.rs) exits with 75:
# nib starts again, now the new build, without xochitl in between. If the new
# build then dies within a minute, the files it replaced (.previous/) go back
# and the old build starts instead.
#
# At boot, nib.service runs this with 0 (boot.sh installs it), before /home
# is unlocked: nib asks for the passcode first (src/unlock.rs). When xochitl
# has to unlock instead (no passcode set, the key store locked, or "Unlock with
# xochitl"), nib exits with 76: xochitl starts, and once /home is mounted it
# stops again and nib starts. A crash after nib has run a while starts it
# again (up to 5 times); one at startup, or quitting (a long power press),
# brings xochitl back. Shutting down doesn't.
#
# While nib.service runs, /run/nib/screen keeps xochitl from starting
# (xochitl-nib.conf): it goes before every start of xochitl here.

DIR=$(cd "$(dirname "$0")" && pwd)
SECONDS_TO_RUN=${1:-30}
LOG=${NIB_LOG:-$DIR/nib-tablet.log}

# One takeover at a time: a second run would restart xochitl under the first
# (seen as "Failed to initialize SWTCON"). Checked before any trap is set.
if pgrep nib-tablet >/dev/null; then
    echo "run-nib: nib-tablet is already running; stop it first" >&2
    exit 1
fi

restore() {
    trap - EXIT INT TERM HUP
    stopping=1
    # Never hand the panel back while the app still holds it.
    kill $(pgrep nib-tablet) 2>/dev/null
    sleep 1
    rm -f /tmp/epframebuffer.lock /run/nib/screen
    # Not while the system shuts down (nib turned it off, or a reboot): the
    # start would be refused, or hold the shutdown up. --no-block: when
    # nib.service is being stopped, its stop mustn't wait for xochitl.
    case $(systemctl is-system-running 2>/dev/null) in
        stopping) ;;
        *) systemctl start --no-block xochitl ;;
    esac
    echo nib-takeover > /sys/power/wake_unlock 2>/dev/null
}
stopping=
# HUP: the ssh session that started us dropped (e.g. Wi-Fi off during suspend).
trap restore EXIT INT TERM HUP

# Autosleep is active; without our own wakelock a mid-session suspend resumes
# into a second xochitl that fights the app for the panel.
echo nib-takeover > /sys/power/wake_lock 2>/dev/null
systemctl stop xochitl
rm -f /tmp/epframebuffer.lock
sleep 1

export LD_LIBRARY_PATH="$DIR:/usr/lib/plugins/scenegraph"
cd "$DIR"
# Keep the previous run's log: after a crash or reboot it is the evidence.
[ -f "$LOG" ] && mv "$LOG" "$LOG.1"
echo "run-nib: start $(date -u '+%F %T') boot=$(cat /proc/sys/kernel/random/boot_id)" >"$LOG"
RESTART=75
XOCHITL_UNLOCKS=76
HEARTBEAT_MAX=1048576
updated=
crashes=0
while :; do
    started=$(date +%s)
    if [ "$SECONDS_TO_RUN" -gt 0 ]; then
        timeout -s TERM "$SECONDS_TO_RUN" ./nib-tablet >>"$LOG" 2>&1 &
    else
        ./nib-tablet >>"$LOG" 2>&1 &
    fi
    app=$!
    # Heartbeat every 30 s, synced to disk, so a hang, leak or reboot leaves a
    # trail: last line = last moment we know the device was alive.
    (
        while kill -0 "$app" 2>/dev/null; do
            # /data is small: keep the last megabyte or two.
            hb="$DIR/heartbeat.log"
            [ -f "$hb" ] && [ "$(wc -c <"$hb")" -gt "$HEARTBEAT_MAX" ] && mv -f "$hb" "$hb.1"
            pid=$(pgrep -n nib-tablet)
            rss=$(grep VmRSS "/proc/$pid/status" 2>/dev/null | tr -s ' ')
            echo "hb $(date -u +%T) up=$(cut -d' ' -f1 /proc/uptime) load=$(cut -d' ' -f1-3 /proc/loadavg) $rss memfree=$(grep MemAvailable /proc/meminfo | tr -s ' ' | cut -d' ' -f2)kB" >>"$DIR/heartbeat.log"
            sync
            sleep 30
        done
    ) &
    wait "$app"
    status=$?
    # Stopped (a signal ran restore): xochitl is on its way back.
    [ -n "$stopping" ] && break
    if [ "$status" -eq "$XOCHITL_UNLOCKS" ]; then
        echo "run-nib: xochitl unlocks /home at $(date -u '+%T'); nib comes back after" >>"$LOG"
        rm -f /tmp/epframebuffer.lock /run/nib/screen
        systemctl start --no-block xochitl
        until grep -q " /home " /proc/mounts || [ -n "$stopping" ]; do
            sleep 1
        done
        [ -n "$stopping" ] && break
        # Let xochitl finish opening before it is stopped.
        sleep 5
        [ -n "$stopping" ] && break
        echo "run-nib: /home is unlocked; nib again at $(date -u '+%T')" >>"$LOG"
        [ -d /run/nib ] && touch /run/nib/screen
        systemctl stop xochitl
        rm -f /tmp/epframebuffer.lock
        sleep 1
        continue
    fi
    if [ "$status" -eq "$RESTART" ]; then
        echo "run-nib: update installed; starting $(cat "$DIR/version" 2>/dev/null || echo it) at $(date -u '+%T')" >>"$LOG"
        updated=1
        rm -f /tmp/epframebuffer.lock
        continue
    fi
    # 124/143: timed out or stopped, not a broken build.
    if [ -n "$updated" ] && [ "$status" -ne 0 ] && [ "$status" -ne 124 ] && [ "$status" -ne 143 ] \
        && [ $(($(date +%s) - started)) -lt 60 ] && [ -d "$DIR/.previous" ]; then
        echo "run-nib: the update died at once ($status); going back to the previous build" >>"$LOG"
        for f in "$DIR"/.previous/*; do
            [ -e "$f" ] && mv -f "$f" "$DIR/"
        done
        rm -rf "$DIR/.previous"
        updated=
        rm -f /tmp/epframebuffer.lock
        continue
    fi
    # A crash after a good while (not quitting, a timeout or a stop): nib
    # again rather than xochitl, a few times. One at startup is a broken
    # build: xochitl.
    if [ "$status" -ne 0 ] && [ "$status" -ne 124 ] && [ "$status" -ne 143 ] \
        && [ $(($(date +%s) - started)) -ge 60 ] && [ "$crashes" -lt 5 ]; then
        crashes=$((crashes + 1))
        echo "run-nib: nib-tablet crashed ($status) at $(date -u '+%T'); starting it again ($crashes/5)" >>"$LOG"
        rm -f /tmp/epframebuffer.lock
        sleep 2
        continue
    fi
    break
done
echo "run-nib: nib-tablet exited ($status), restoring xochitl" >>"$LOG"
exit "$status"
