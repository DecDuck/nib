#!/bin/sh
# ON THE TABLET: run nib-tablet with the panel to itself, and ALWAYS bring
# xochitl back afterwards (normal exit, crash, timeout or signal).
# Usage: run-nib.sh [seconds]   (default 30; 0 = until killed)
# Adapted from quill's scripts/takeover.sh.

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
    # Never hand the panel back while the app still holds it.
    kill $(pgrep nib-tablet) 2>/dev/null
    sleep 1
    rm -f /tmp/epframebuffer.lock
    systemctl start xochitl
    echo nib-takeover > /sys/power/wake_unlock 2>/dev/null
}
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
        pid=$(pgrep -n nib-tablet)
        rss=$(grep VmRSS "/proc/$pid/status" 2>/dev/null | tr -s ' ')
        echo "hb $(date -u +%T) up=$(cut -d' ' -f1 /proc/uptime) load=$(cut -d' ' -f1-3 /proc/loadavg) $rss memfree=$(grep MemAvailable /proc/meminfo | tr -s ' ' | cut -d' ' -f2)kB" >>"$DIR/heartbeat.log"
        sync
        sleep 30
    done
) &
wait "$app"
status=$?
echo "run-nib: nib-tablet exited ($status), restoring xochitl" >>"$LOG"
exit "$status"
