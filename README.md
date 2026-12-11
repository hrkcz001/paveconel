# pavEConel

**Pav**ilion **EC** Control Panel — direct embedded-controller control for HP Pavilion Gaming
laptops. Rust, Windows.

Written by **Hermes Agent** (Nous Research) at the direction of **hrkcz001**, who specified,
tested and debugged it.

## What it is

pavEConel talks to the laptop's embedded controller directly and drives the cooling fans from
temperature curves. It runs in two halves joined by a local named pipe:

- a **Windows service** that owns the EC and runs the control loop, started at boot;
- a **tray client** in the user session that shows state and changes settings, and never
  touches the EC itself.

The EC exposes more than fan control. This is a personal tool — features get added as they are
needed, not against a roadmap.

## Read-only companion

The release also includes `paveconel-view.exe`, a separate telemetry client.
It is not a renamed controller: its entrypoint excludes the EC driver, control loop,
register map, ownership layer and service installer/dispatcher. The companion sends
only `STATUS` over the existing service pipe; compatibility methods for fan settings,
register access and service stop reject locally without sending a request.

- Warm amber native Win32 panel with independent CPU/GPU temperature colors.
- Separate requested duty and EC readback columns. Their difference is not itself a fault.
- Brief telemetry gaps retain the last display without enabling control commands.
  Sustained outages explicitly mark retained readings as the last sample, not live data.
- Optional click-through, non-activating telemetry overlay; closing the panel keeps it
  running, while `Exit tray` closes both the panel and overlay.
- No service/driver installation, config migration, autostart registration or hardware
  commands. The existing cooling service continues to own cooling.

Build from an MSVC developer shell:

```text
cargo build --release --bin paveconel-view
target\release\paveconel-view.exe
```

The overlay is a native topmost window. Exclusive DirectX/Vulkan fullscreen, secure
screens, anti-cheat compatibility, mixed-monitor DPI and games are not certified.
An RTSS backend is research only, not implemented; RTSS's in-game renderer uses hooks
and would require a separate opt-in dependency.

Both clients are included in the ZIP and Scoop package. Installing or updating the
package does not install, repoint or restart the cooling service or kernel driver,
and does not opt into tray startup. Run only one client against a legacy service,
whose single pipe instance can be occupied by another GUI.

Updating the client is not a service upgrade. The safety behavior below describes
the 0.1.4 service; a still-running legacy service keeps its old behavior. In particular,
the legacy 0.1.2 `STOP` path forces EC auto and does not honor `on_exit.policy`.
Read the local IPC and missing-response limitations under Safety before service use.

## Target hardware

Developed and tested on the **HP Pavilion Gaming 15-ec1xxx** (Quanta G35D mainboard) running
**BIOS F.35**. Register offsets, fan limits and part of the EC behaviour are board- and
BIOS-specific, so a different model or BIOS revision needs its own register map; that lives in
`src/regs.rs`.

Porting in principle is not hard. I/O-port access sits behind a trait, the curve evaluation
and control loop are generic, and the handshake is the standard ACPI EC one:

```
read:  wait IBF=0 ; write 0x80 -> 0x66 ; wait IBF=0 ; write reg -> 0x62 ; wait OBF=1 ; read 0x62
write: wait IBF=0 ; write 0x81 -> 0x66 ; wait IBF=0 ; write reg -> 0x62 ; wait IBF=0 ; write val -> 0x62
```

Privileged port access comes from **WinRing0** (`\\.\WinRing0_1_2_0`) today; a different
kernel driver drops in behind the same trait.

## Features

- Fan curves as functions of temperature, evaluated with `evalexpr`.
- **Unified fans by default:** both follow the hotter sensor through the CPU curve.
  Disable the checkbox for independent CPU/GPU curves.
- Curve mode and EC auto mode, switchable while running.
- Optional fractional ramp-down with short repeating whole-second steps; cooling demand increases immediately.
- Explicit `Save settings` for the active mode, curves, fan coupling and ramp-down.
- A configured exit policy on graceful exit/unwind with healthy transport; default MaxFans.
- Tray icon: an emoji picked by the hottest sensor — snowflake, steam or fire — with a live
  tooltip showing temperatures and fan speeds. Left click opens the panel; right click
  toggles the read-only overlay. Exit the tray from the panel.
- Local `Autostart` checkbox for the full tray client, independent of service state.
- Control window: live status, curve editor, EC register prober, service lifecycle buttons.
- CLI for diagnostics and scripted setup.

## Build

Requires the MSVC toolchain. `build.bat` sets up the Visual Studio environment and then calls
cargo — needed because Rust is installed outside rustup here, so `cargo` alone cannot find the
linker.

```
build.bat              # debug
build.bat --release    # release
```

The executable's icon is compiled from `assets/paveconel.ico` by `build.rs` through the SDK's
`rc.exe`. Without `rc.exe` on PATH the build still succeeds, just without the icon.

## Install

paveconel ships its own copy of the WinRing0 kernel driver, so NoteBook FanControl is not
required. Run these from an **elevated** shell:

```
paveconel.exe install-service    # WinRing0 driver + the service (start= auto)
sc start paveconel               # or reboot: it comes up on its own
paveconel.exe install-tray       # optional: start the tray automatically at logon
```

`install-service` registers the bundled driver as the `WinRing0_1_2_0` kernel service,
pointed at the driver sitting next to the executable. Existing registrations are
repointed without deleting or restarting them; an already-loaded driver changes its
backing path at the next boot. The cooling service is not started by installation.
Do not use installation or a restart as recovery from a partial EC transaction.
`uninstall-service` explicitly requests service/driver removal and is not part of
ordinary package updates or removal.

Tray startup is opt-in: check `Autostart` in the full client or run `install-tray`
without elevation. Unchecking it or running `uninstall-tray` removes only the
current user's `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\paveconel` value.
The quoted executable runs with `--hidden`; a verified Scoop `current` path is used
when available so an upgrade does not leave a version-pinned startup target. The
checkbox reads back the actual registration and works even while cooling is offline.
It never installs, starts, stops or changes the cooling service or kernel driver.
Windows Task Manager startup restrictions are reported, not silently overwritten.
The read-only companion has no startup checkbox or registration capability.

The tray starts at sign-in, not in service session 0, because a Windows service
cannot own a notification-area icon.

> WinRing0 is on Microsoft's vulnerable-driver blocklist, so on a system where that list is
> enforced the driver will not load. It works on the target machine.

### Scoop

```
scoop bucket add hrkcz001 https://github.com/hrkcz001/scoop_bucket
scoop install hrkcz001/paveconel
sudo paveconel install-service   # driver + service, needs admin once
paveconel install-tray            # optional; or use the Autostart checkbox
```

Scoop installs the files per-user; the kernel driver and the service need one elevated run.
The archive includes a real default `paveconel.toml`; Scoop retains it under
`~/scoop/persist/paveconel/paveconel.toml` across upgrades. Existing configuration
is not replaced by the example. Launch `paveconel` or `paveconel-view` from the
shell or their Start Menu shortcuts. To update or remove only the package:

```text
scoop update
scoop update paveconel
scoop uninstall paveconel
```

Package removal retains persisted configuration unless `--purge` is explicitly used.
Exit the tray first. Before removing or cleaning a version that backs a registered
service or driver, migrate those registrations deliberately; package removal is not
controller uninstallation. GUI startup is opt-in and should be unchecked before
removing a registered tray client.

## Usage

```
paveconel                      # tray client (default)
paveconel --hidden             # tray client, window hidden (what autostart runs)
paveconel status               # one-shot status from the running service

paveconel dump                 # dump all 256 EC bytes      [service stopped]
paveconel read  0x5A           # read one register          [service stopped]
paveconel write 0x2C 64        # fan register only; hex 64=100% [service stopped]
paveconel raw   0x66           # raw I/O-port read          [service stopped]
paveconel restore              # hand fan control to the EC [service stopped]
paveconel maxfans              # latch manual, fans to 100% [service stopped]
paveconel monitor [CONFIG]     # headless control loop      [service stopped]
```

The bare CLI commands drive the EC directly and are meant for diagnostics while the service is
stopped. A global named mutex, held for the entire driver lifetime, refuses a second
cooperating paveconel owner (service or any direct command, including raw reads).
Access-denied opening that mutex also fails closed. This does not coordinate with older
paveconel binaries, NBFC, OmenMon, Windows ACPI, firmware or other port-access tools.
Stop other controllers before use; never run direct dumps alongside the service.
Use `status` over the pipe while the service runs.

## Configuration

Copy `config.example.toml` to `paveconel.toml` next to the executable and edit it. The service
resolves the file relative to the binary, not the working directory.

The full client has a `Ramp-down` knob measured in average percentage points per second.
Its finite range is 0.01–50 pp/s, rounded to two decimal places, followed by a separate
Unlim detent. The continuous scale is `r(x) = x²(250/3 - 60x + 80x²/3)`: half of the
finite arc gives 15, three quarters give 30, and its end gives 50. Small angular changes
start at hundredths and increase in effect with the selected rate. Stored zero remains
the Unlim sentinel, meaning immediate reductions.

Each rate defines an immutable repeating sequence of integer reductions, one entry per
complete monotonic second. Examples: 0.25 → `[0 0 0 1]`, 0.5 → `[0 1]`, 1.25 →
`[1 1 1 2]`, and 2.5 → `[2 3]`. At 0.01, the request drops one point every 100 seconds.
A cycle lasts at most 100 seconds, has the exact selected mean, and keeps cumulative
rounding error below one percentage point. The UI shows only the rate and direction.
Polling faster does not accelerate the sequence or lose fractional time; a delayed healthy
poll applies the elapsed entries together. Missing samples hold the last request and pause
the sequence clock without adding unavailable time. The target clamps the final reduction.
A live rate change keeps the outstanding request and restarts the new cycle with no old
time credit. Auto discards that history; finite curve entry starts conservatively at 100%.

Only reductions in requested duty are limited. Heating, critical temperature and fail-safe
cooling raise the request immediately. This does not guarantee physical fan RPM; EC readback
is separate. Arrow keys and wheel notches move equal small angular steps; Page Up/Down
move a larger angle. Home selects 0.01 and End selects Unlim. Increasing past 50 selects the
separate Unlim detent; decreasing from Unlim returns to 50. Keyboard and wheel adjustments
apply immediately; dragging applies on release. Startup config and IPC retain the legacy upper
bound of 300 pp/s. Old positive off-grid config values are rounded to the nearest hundredth,
with a 0.01 minimum, not silently reinterpreted as Unlim. New IPC changes require hundredths.

Press `Apply` for curve edits before `Save settings`. The ramp-down knob applies to the
running service without saving. `Save settings` saves the service's complete active mode,
both curves, coupling and ramp-down rate directly, without a confirmation dialog. These
controls are restored at the next service startup. A settings change or reconnection
invalidates the snapshot: click `Save settings` again to retry. If settings change during
the file write, the captured snapshot may already be on disk and the client reports the
conflict instead of claiming success. This conditional save requires `SETTINGS_V1` and
`SAVE_V1`; an older service is never silently saved through the unguarded legacy command.
Saving does not restart the service. Unsaved live adjustments remain temporary. A failed
save reports its cause instead of claiming the settings were kept. Existing safety limits,
polling, driver selection and exit policy are preserved. A directory or malformed existing
configuration is an error, not an excuse to replace it with defaults.

These controls require the updated full service and are disabled when its `SETTINGS`
capability is unavailable; transient capability-query failures are retried. The STATUS-only companion neither exposes them nor reads or
writes configuration. No installed service is updated as part of trying the new UI.

```toml
[fan]
unify = true             # default: both follow the hotter sensor through the CPU curve
ramp_down_percent_per_second = 0.0   # 0 = immediate; otherwise average pp/s, max 2 decimals

[fan.cpu]
function = "(T - 45) * (T - 45) / 12"
min_duty = 25
max_duty = 100

[control]
mode = "curve"          # curve | auto; restored at service startup

[on_exit]
policy = "max_fans"      # auto | max_fans | keep
```

## Safety

- Manual mode is latched for as long as the loop drives the fans. An `ExitGuard` applies the
  configured exit policy on graceful return/panic unwind only while transport is healthy.
  The service STOP command preserves that policy; it no longer forces EC auto.
- `on_exit.policy`:
  - `auto` — hand the fans back to the EC's own control.
  - `max_fans` — leave both fans at 100 %. The default, because this board's automatic control
    is not dependable.
  - `keep` — leave whatever the loop last wrote.
- `critical_temp` and `max_safe_temp` force 100 %.
- A missing read response after the address was acknowledged is a narrowly classified
  exception: only our response deadline with IBF/OBF clear qualifies, not a driver timeout.
  The loop skips the entire sample, marks STATUS unavailable, holds the last fan request
  and samples again on the next cycle. It never substitutes zero or publishes cached data
  as fresh, and unavailable time does not accumulate ramp-down credit. Diagnostic read
  timeouts follow the same policy. No inline replay, output drain or OBF bypass is used.
  This compatibility compromise accepts that an untagged late response might be mistaken
  for another register's value; empty buffers do not prove cancellation or ACPI ownership.
  Continued missing samples can leave insufficient cooling at the last requested duty.
- I/O errors, malformed WinRing0 read lengths and other incomplete handshakes still latch
  a transport fault, including an unacknowledged read address or incomplete write.
  The loop then stops without further transactions or exit-policy writes; maximum-cooling
  writes are not transport recovery. Do not blindly restart after such a fault;
  investigate/recover the EC and cooling safely first. ACPI burst mode leaves IBF/OBF
  interrupts enabled and does not serialize raw-port access with Windows.
- Implausible telemetry forces manual maximum cooling, never a lower curve duty. CPU
  bounds are 10–115 C, GPU 10–110 C (zero permitted for sleeping dGPU), duty 0–100,
  RPM <=10,000 and mode auto/manual. These broad board-specific checks cannot detect
  every plausible-but-wrong byte. Firmware/Windows ACPI access can still interleave with
  our multi-byte protocol; the mutex is NOT an ACPI lock or a fix for that race.
- Named-pipe raw register writes are disabled (the old prober write action is rejected).
  Direct CLI writes allow only fan duty registers 0x2C/0x2D (0–100 or 0xFF) and mode
  0x62 (0 or 6). The existing permissive pipe still allows local unprivileged clients to
  change and save fan settings and stop the service; it is not an authorization boundary.
- STATUS reports the requested mode, not the effective mode. Safety overrides can command
  maximum cooling even when EC auto was requested; the legacy protocol cannot report the
  effective control mode or distinguish pending transitions.
- Hard kills/power loss cannot run the exit guard. Touchpad/power-loss incidents reported
  alongside garbage EC temperatures have not been root-caused; no hardware cure is claimed.
- A fan commanded at 30 % or more whose tacho reads 0 RPM is reported as stalled.

## License

Apache License 2.0 — see [LICENSE](LICENSE). Copyright 2026 hrkcz001.