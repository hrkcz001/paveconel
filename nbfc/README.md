# NoteBook FanControl profiles

Optional legacy profiles for the HP Pavilion Gaming 15-ec1xxx, Quanta G35D, BIOS F.35. Paveconel ships its own driver and does not need NBFC. Do not run both controllers together.

## Installation

With Paveconel and other EC controllers stopped, copy the required XML profile to `C:\Program Files (x86)\NoteBook FanControl\Configs\`. NBFC updates can replace that directory.

## Usage

The profiles use duty values 0-100, independent readback bounds and reset value 255. Initialization enables manual control with `0x62 = 6`; stopping NBFC requests automatic control with `0x62 = 0`. No display-only pseudo-fan writes to register zero are included.

## Notes

These settings do not certify safe behavior on another board or BIOS. They also do not solve Windows ACPI/firmware interference. Stopping a process forcibly cannot guarantee its reset sequence runs.

| Register | Meaning |
| --- | --- |
| `0x2C` / `0x2D` | CPU-side / GPU-side duty request, 0-100; 255 selects EC automatic |
| `0x2E` / `0x2F` | Duty readback, observed saturation around 73-74 |
| `0xB0:B1` / `0xB2:B3` | Fan tacho, 16-bit little-endian |
| `0x62` | Manual fan control, 6 on and 0 automatic |
| `0x5A` | CPU temperature |
| `0xB7` | GPU temperature, zero while dGPU sleeps |

About 3650 RPM was the observed maximum on the tested board, not a universal limit. See the [controller safety reference](../docs/controller.md#safety).

## License

[Apache License 2.0](../LICENSE).

Documentation edited with help from [Hermes Agent](https://github.com/NousResearch/hermes-agent).
