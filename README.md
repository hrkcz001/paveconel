<img src="docs/images/icon.png" alt="Paveconel icon" width="64" height="64">

# Paveconel

[![Scoop version](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fraw.githubusercontent.com%2Fhrkcz001%2Fscoop_bucket%2Fmaster%2Fbucket%2Fpaveconel.json&query=%24.version&label=Scoop&color=b6a16b&style=flat-square)](https://github.com/hrkcz001/scoop_bucket/blob/master/bucket/paveconel.json) [![Release](https://img.shields.io/github/v/release/hrkcz001/paveconel?style=flat-square&label=release)](https://github.com/hrkcz001/paveconel/releases) [![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-555555?style=flat-square)](LICENSE)

Embedded-controller fan curves for the HP Pavilion Gaming 15-ec1xxx, Quanta G35D mainboard, BIOS F.35. A Windows service owns the EC; a tray client edits settings. Released builds also include a separate STATUS-only telemetry viewer.

In development. The interface and behavior are still changing.

Register maps are board- and BIOS-specific. This is not a general-purpose HP fan utility. Read the [controller safety notes](docs/controller.md#safety) before enabling hardware control. The instructions below target the published 0.1.5 package. The default branch includes that implementation plus subsequent fixes.

## Installation

```powershell
scoop bucket add hrkcz001 https://github.com/hrkcz001/scoop_bucket
scoop install hrkcz001/paveconel
```

Scoop installs files and persists `paveconel.toml`. It does not install, restart, repoint or remove the service/driver, or enable tray startup.

For first controller setup on the supported hardware, run these separately from an elevated shell:

```powershell
paveconel.exe install-service
sc.exe start paveconel
```

The release includes WinRing0; NBFC is not required. Windows can block this vulnerable driver. Do not disable platform protections to make it load. Existing registrations are repointed without restarting them; a loaded driver adopts its new backing path at next boot. Never delete a directory still backing a registered service or loaded driver.

## Usage

```powershell
paveconel          # Full tray client
paveconel-view     # Separate read-only telemetry client
paveconel status   # One-shot status through the service pipe
```

The full client edits curves, fan coupling, mode and ramp-down. Apply curve edits before Save settings. Unsaved live changes are temporary. Ramp-down limits decreases only; heating and emergency cooling remain immediate. The viewer cannot configure cooling, the service, driver or startup.

Post-0.1.5 source builds require an elevated full client for edits, saving, service STOP and register requests. An ordinary tray, including a UAC-filtered administrator's tray, can monitor only. This does not retroactively secure an already running 0.1.5 service.

Tray startup is opt-in through Autostart or `paveconel install-tray`; `paveconel uninstall-tray` removes it. This is separate from service startup. Use one client at a time with a legacy single-pipe service.

## Notes

- Never run direct EC diagnostics beside the service, NBFC or another controller. The owner mutex does not serialize access with Windows ACPI or firmware.
- A narrowly classified missing read response skips the sample and holds the last request. Continued misses can leave insufficient cooling; late bytes can be misassociated. Other incomplete handshakes latch a fault and prohibit further I/O. Do not blindly restart or send maximum-fan writes as recovery.
- Healthy graceful exit follows `auto`, `max_fans` or `keep`, with `max_fans` the default. Hard kills cannot run that policy. Updating the client does not change a running legacy service.
- Published 0.1.5 IPC is permissive. Subsequent source builds enforce per-request SYSTEM/elevated-administrator authorization and a local-only pipe ACL. Requested duty/mode are not physical RPM or effective override-mode guarantees. Transport stability and reported touchpad/power-loss incidents remain unresolved.
- Close the tray before package removal and remove its optional startup entry. Deliberately migrate service/driver paths before cleaning old versions. `scoop uninstall paveconel` is not controller uninstallation.

[Controller reference](docs/controller.md) covers configuration, diagnostics, service lifecycle and all safety limits. [NBFC profiles](nbfc/README.md) are optional legacy alternatives, not dependencies. The telemetry overlay is a native topmost window; exclusive fullscreen and anti-cheat compatibility are not certified.

## Development

The default branch includes the 0.1.5 implementation; [v0.1.5](https://github.com/hrkcz001/paveconel/tree/v0.1.5) identifies the published release. Use Rust MSVC, Visual Studio C++ tools and the Windows SDK:

```powershell
cargo build --release --bin paveconel
cargo build --release --bin paveconel-view
```

Run from an initialized MSVC developer shell. `build.bat` contains a host-specific Visual Studio path. The build embeds the required Common Controls v6 manifest in both clients and their test executables, even when `rc.exe` is unavailable. The SDK resource compiler is still required for the application icon and its resource tests. Neither `--help` nor `--version` is an inert check in this program; leading flags can launch the tray.

For hardware-free verification, set both `TEMP` and `TMP` to a disposable directory, then run:

```powershell
cargo test --locked --all-targets -- --test-threads=1 --skip service::tests::querying_a_unique_missing_service_does_not_install_or_start_it
python tools/check_windows_manifest.py target/release/paveconel.exe target/release/paveconel-view.exe
```

The skipped test queries the real Windows Service Control Manager. The other tests use isolated pipes and configuration files; do not substitute live service checks or direct EC commands. The manifest checker reads PE resources without running either application entrypoint.

## License

[Apache License 2.0](LICENSE). The bundled driver has [its own notice](driver/LICENSE-WinRing0.txt).

Documentation edited with help from [Hermes Agent](https://github.com/NousResearch/hermes-agent).
