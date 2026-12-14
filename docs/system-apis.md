# Paper Pro system APIs

Surveyed on the dev tablet on 2026-12-10: Codex Linux 6.0.112, kernel 6.12.49, i.MX8M Mini.
Tags: **[tested]** = written to on the device and checked, **[observed]** = read from the device only,
**[unverified]** = inferred; check on hardware before relying on it.

Everything we need is a standard Linux interface (sysfs, evdev, IIO, systemd/logind,
NetworkManager). The proprietary pieces are libqsgepaper (display, via quill) and a few
reMarkable D-Bus services that we can read but don't need.

## Summary

| Area | Interface | Write access | Rust approach |
|---|---|---|---|
| Frontlight | sysfs `backlight/rm_frontlight` | yes [tested] | `std::fs` |
| Battery / charger | sysfs `power_supply/max1726x_battery`, `max77963-charger` | read-only | `std::fs` |
| Wi-Fi | NetworkManager D-Bus (`org.freedesktop.NetworkManager`) | reads [tested], writes [unverified] | `zbus` (`NmWifi`) |
| Suspend / power off / reboot | logind D-Bus (`org.freedesktop.login1`) | yes [observed: Can* = yes] | `zbus` |
| Autosleep guard | `/sys/power/wake_lock` | yes [tested by run-nib.sh] | `std::fs` |
| Power key | evdev `snvs-powerkey` | n/a | existing `evdev.rs` |
| Cover / pen dock | evdev `Hall effect sensors` (EV_SW) | n/a | `evdev.rs` |
| Orientation / tap | IIO `lis2dw12_*` | n/a | sysfs + IIO events |
| Pen battery / info | D-Bus `no.remarkable.marker` | read-only props | `zbus` |
| Temperatures | sysfs `thermal_zone*` | read-only | `std::fs` |
| CPU frequency | sysfs `cpufreq` (schedutil) | yes [unverified] | `std::fs` |
| Clock | chronyd NTP, timedated (activatable) | | |

## Frontlight [tested]

`/sys/class/backlight/rm_frontlight/`
- `brightness` 0..=`max_brightness` (2047). Writing 0 turns it off, 2047 is full. Was 1734 when surveyed.
- `scale` = `non-linear`, `linear_mapping` = `no`: raw values aren't perceptually linear. Map a
  0..100 % slider through a curve; the curve needs tuning by eye.
- `bl_power` (0 = on), plus `full_scale_current` / `max_full_scale_current` (0 / 9): a
  current-limit knob. Leave it alone.
- `rm_keyboard_backlight` (0..255) is for the Type Folio keyboard.

The light must go off on suspend and back to its previous level on resume. xochitl does this itself;
once xochitl is gone, it's our job.

## Battery and charging [observed]

`/sys/class/power_supply/max1726x_battery/uevent` (fuel gauge). The useful fields:
`CAPACITY` (%), `CAPACITY_HIRES`, `STATUS` (Charging/Discharging/Full), `HEALTH`, `TEMP` (0.1 °C),
`VOLTAGE_NOW` (µV), `CURRENT_NOW` / `CURRENT_AVG` (µA), `POWER_NOW` (µW), `TIME_TO_EMPTY_AVG` /
`TIME_TO_FULL_NOW` (s), `CYCLE_COUNT`, `CAPACITY_ALERT_MIN` (10 %).

`max77963-charger`: `ONLINE` (cable in), `STATUS`, `CHARGE_TYPE` (Fast/…), input current.
2S pack (6.0–8.8 V). Poll every 30–60 s, or listen to udev `power_supply` change events.

## Pen (Marker) [observed]

D-Bus `no.remarkable.marker`, object `/no/remarkable/marker`, interface `no.remarkable.marker`,
properties with change signals: `BatteryCapacity`, `RealBatteryCapacity`, `IsCharging`, `Docked`,
`MarkerProductName` ("reMarkable Marker Plus"), `SerialNumber`, firmware versions.
Served by `marker-manager.service`, which is independent of xochitl, so keep it running.
Also exposed as `power_supply/elants-marker-battery`.

## Wi-Fi: NetworkManager [observed]

`NetworkManager.service` on top of `wpa_supplicant`. xochitl drives it over D-Bus
(`/org/freedesktop/NetworkManager`, `.../Settings`). `nmcli` is present for debugging.
Saved connections persist in NetworkManager, so the networks xochitl knows keep working for us.

The parts of the standard NetworkManager D-Bus API we need: `GetDevices` → the wlan0 device, `RequestScan` + `GetAllAccessPoints`,
`AddAndActivateConnection` (new network + PSK), `ActivateConnection`, `DeactivateConnection`,
`WirelessEnabled` (radio on/off), plus the `State` / `StateChanged` and `PropertiesChanged` signals.
rfkill: `phy31` (wlan) soft=0. Use NetworkManager's `WirelessEnabled` rather than rfkill directly.

## Power, sleep, power key [observed]

- logind: `CanSuspend`, `CanPowerOff`, `CanReboot` all return `yes`. Call `Suspend(false)`,
  `PowerOff(false)` or `Reboot(false)` on `org.freedesktop.login1.Manager`.
- `/etc/systemd/logind.conf.d/`: `HandlePowerKey=ignore` and `HandleLidSwitch=ignore`, so the
  UI owns both. We already read the power key over evdev.
- `/sys/power/mem_sleep` = `[deep]`; `autosleep` = `mem`. The kernel suspends whenever no
  wakelock is held. xochitl holds one while awake; run-nib.sh holds `nib-takeover`.
- Suspend flow for our UI [unverified]: draw the sleep screen (full refresh) → frontlight off →
  release the wakelock (or call logind `Suspend`) → on resume (power key) re-take the wakelock, restore
  the frontlight, full refresh. Use a logind `Inhibit("sleep", …, "delay")` lock to finish drawing
  before sleep, as xochitl's `SlumberInhibit` does.
- The e-paper PMIC (`g2194-regulator`, `/sys/bus/i2c/devices/1-0048`) refuses suspend while its VPDD
  timer runs: `vpdd_length` = 30000 ms after each refresh, `vpdd_timeout_ms` = time left (read-only).
  The kernel logs "Can't suspend, vpdd timer running" and the suspend fails with -EAGAIN; logind still
  sends `PrepareForSleep(false)`. xochitl reads `vpdd_timeout_ms` before sleeping. The
  `/sys/power/suspend_stats/success` counter only goes up for a real suspend [observed 2026-12-10].
- Enabled wake sources: power key, Hall sensors, pen, touch, RTC/alarmtimer, USB. The RTC
  alarm (`timerfd` with `CLOCK_REALTIME_ALARM` or `CLOCK_BOOTTIME_ALARM`, needs `CAP_WAKE_ALARM`) can wake
  the device for periodic sync. nib uses a `CLOCK_BOOTTIME_ALARM` timerfd to wake and check the battery while
  asleep (`nib-system` `logind.rs`) [unverified on the tablet].
  Check whether pen/touch wake is wanted, or should be disabled while the cover is shut.

## Sensors [observed]

- Hall sensors (evdev, EV_SW bits 0x8001): `SW_LID` (folio cover) and `SW_PEN_INSERTED`
  (0x0f, pen docked) [unverified mapping; check by closing the cover and docking the pen].
- Accelerometer LIS2DW12 (IIO): `iio:device0` raw x/y/z with a mount matrix; `device5`
  `lis2dw12_orientation` raises IIO events on rotation (`in_rot0_change_either_en`); `device2/3`
  are tap/double-tap; `device4` is wake-up. Use for auto-rotate (with Slint `RenderingRotation`).
- Temperatures: `thermal_zone1` cpu-thermal, `zone0/2` battery NTCs, in milli-°C. E-paper waveforms
  depend on temperature, but the vendor engine handles that.

## CPU and clock [observed]

cpufreq governor `schedutil`, steps 600 / 1200 / 1800 MHz, 4 cores. Could pin to performance
while drawing for latency [unverified benefit]. NTP via chronyd (synced); timezone UTC.

## Services that matter once xochitl is gone [observed]

Keep: `NetworkManager`, `wpa_supplicant`, `systemd-logind`, `systemd-resolved`, `chronyd`,
`marker-manager`, `dbus`, dropbear (SSH), `usb-ethernet-udhcpd-*` (USB networking, 10.11.99.1).

reMarkable cloud / telemetry, which we don't need (decide before stopping any; not changed):
`rm-sync` (cloud sync, D-Bus `no.remarkable.sync`), `memfaultd` + `crashuploader` (crash/telemetry
upload), `mdm-agent` (device policy, `com.remarkable.devicepolicy`), `nm-metrics`,
`slumber-metrics`, `remarkable-counter-metrics`, `update-engine` / `swupdate` (OS updates).
Stopping updates protects the quill ABI, but you'd lose security fixes.

## Suggested crate shape

A `nib-system` crate behind the same `Display`-style trait boundary, with a fake for the simulator:
`frontlight.rs`, `battery.rs` (sysfs), `power.rs` (logind + wakelock), `wifi.rs` (NetworkManager via
`zbus`, pure Rust, cross-compiles cleanly), `sensors.rs` (Hall + IIO), `pen.rs` (marker D-Bus).
Each file is one concern and under ~200 lines.
