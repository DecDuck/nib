#!/bin/sh
# ON THE TABLET (pipe in: ssh host 'sh -s' < postmortem.sh): what happened to
# the last nib run? Previous boot's journal, kernel resets, our logs.
D=/home/root/nib
echo "== now: $(date -u '+%F %T') up $(cut -d' ' -f1 /proc/uptime)s boot=$(cat /proc/sys/kernel/random/boot_id)"
echo "== boots"; journalctl --list-boots 2>/dev/null | tail -n 4
echo "== reset reason"
for f in /sys/devices/soc0/reset_reason /proc/device-tree/chosen/reset-reason; do [ -r "$f" ] && echo "$f: $(tr -d '\0' < "$f")"; done
dmesg 2>/dev/null | grep -iE "watchdog|wdog|reset cause|panic|oom" | head -n 10
echo "== previous boot: last 60 lines"
journalctl -b -1 --no-pager 2>/dev/null | tail -n 60
echo "== previous boot: watchdog / oom / panic / nib"
journalctl -b -1 --no-pager 2>/dev/null | grep -iE "watchdog|oom|panic|killed|nib|xochitl.*(start|stop)|reboot|swupdate|update" | tail -n 40
for f in nib-tablet.log nib-tablet.log.1; do
    echo "== $f (non-input lines, tail)"; grep -v ": input " "$D/$f" 2>/dev/null | tail -n 15
done
echo "== heartbeat tail"; tail -n 8 "$D/heartbeat.log" 2>/dev/null
