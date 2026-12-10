#!/bin/sh
# ON THE TABLET: run nib-tablet with the panel to itself, and ALWAYS bring
# xochitl back afterwards (normal exit, crash, timeout or signal).
# Usage: run-nib.sh [seconds]   (default 30; 0 = until killed)
# Adapted from quill's scripts/takeover.sh.

DIR=$(cd "$(dirname "$0")" && pwd)
SECONDS_TO_RUN=${1:-30}
LOG=${NIB_LOG:-$DIR/nib-tablet.log}

restore() {
    rm -f /tmp/epframebuffer.lock
    systemctl start xochitl
    echo nib-takeover > /sys/power/wake_unlock 2>/dev/null
}
trap restore EXIT INT TERM

# Autosleep is active; without our own wakelock a mid-session suspend resumes
# into a second xochitl that fights the app for the panel.
echo nib-takeover > /sys/power/wake_lock 2>/dev/null
systemctl stop xochitl
rm -f /tmp/epframebuffer.lock
sleep 1

export LD_LIBRARY_PATH="$DIR:/usr/lib/plugins/scenegraph"
cd "$DIR"
if [ "$SECONDS_TO_RUN" -gt 0 ]; then
    timeout -s TERM "$SECONDS_TO_RUN" ./nib-tablet >"$LOG" 2>&1
else
    ./nib-tablet >"$LOG" 2>&1
fi
status=$?
echo "run-nib: nib-tablet exited ($status), restoring xochitl" >>"$LOG"
exit "$status"
