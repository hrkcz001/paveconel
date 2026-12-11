# Transaction-level EC transport

## Status and scope

This is an isolated, hardware-free research checkpoint on
`feat/ec-transaction-transport`, based on `9260bfad92ecf0ff3de9a48fd1afbc9b9501bdcd`.
It is not a kernel driver, a replacement controller, a recovery mechanism, or a
published release. The application Cargo manifest and production EC backend are
unchanged. No device, service, boot configuration, or driver registration is
modified by the prototype or its tests.

The executable implementation is the standalone Rust library in
`crates/ec-transport`. Its only inputs are injected `PortIo` and `Clock` adapters.
It has no dependencies, no OS I/O implementation, no unsafe code, and no link to
the application. Its public Rust types are not a stable wire ABI.

The diagnostic baseline deliberately latches every transaction failure. This is
NOT a change to the existing application's separately approved missing-response
compatibility policy. That policy skips a qualifying sample and continues next
cycle while accepting the late-byte risk. Connecting this stricter prototype to
the controller would require a separate availability and cooling decision.

## Why move the transaction boundary

A transaction-level device request would move the command, address, status waits,
and final byte into one driver-owned request instead of one user/kernel roundtrip
per port access. It can reduce those transitions and serialize callers of that
driver. It does not acquire ownership against Windows ACPI, firmware, other raw
port drivers, or old controller binaries. Moving raw I/O to kernel mode alone is
not evidence that missing responses or misassociated bytes are fixed.

One `&mut Engine` serializes access to that engine in the prototype. It does not
prevent another engine from using the same fake or real hardware. A future driver
must keep one device-wide engine, queue, and fault state across handles. Closing
and reopening a handle must not clear an unresolved transaction.

## Implemented operation boundary

Private `Operation` fields can only be constructed through checked factories:

- Read bytes at `0x5A`, `0xB7`, `0x2E`, `0x2F`, `0xB0` through `0xB3`, and `0x62`.
- Write fan duty at `0x2C` or `0x2D`: `0..=100` or the explicit auto value `255`.
- Write mode at `0x62`: `0` or `6`.
- Reject every other register/value pair before accessing the backend.

These are board-specific F.35 operations, not a generic EC editor. No port number,
command byte, memory address, PCI operation, or arbitrary IOCTL is supplied by an
operation. Only the implementation chooses status port `0x66`, data port `0x62`,
RD_EC `0x80`, and WR_EC `0x81`.

A read executes:

1. Observe IBF clear before command; reject already-pending OBF without draining.
2. Write RD_EC to the status/command port.
3. Observe IBF clear before address.
4. Write the register to the data port.
5. Observe IBF clear and retain acknowledged-address progress.
6. Wait for OBF set.
7. Read exactly one data byte.

A write follows steps 1 through 5 with WR_EC, then writes the value and waits for
IBF clear again before reporting completion. A successful backend write records
only backend-reported progress, not proof that the intended register was changed
or that another owner stayed out.

## Deadlines, failures, and trace

Each wait uses elapsed injected monotonic microseconds. Readiness observed at or
after the phase deadline fails; a fixed poll count is not used as elapsed time.
The tests use a short synthetic deadline and the reference candidate uses
250,000 microseconds per phase. A backward clock fails closed, including between
phases. The adapter contract requires advancing monotonic time and returning
backend calls. A blocked backend call or a clock that never advances cannot be
bounded by this implementation; it is not a hard-real-time execution guarantee.

`Failure<E>` preserves:

- Typed cause: backend error with its original value, protocol deadline, clock
  regression, unexpected initial output, exhausted counter, or existing latch.
- Exact phase and last backend-confirmed command/address/value progress.
- Last observed status and successful status-poll count in the failing phase.

An OS/backend timeout remains `Backend(error)`, never a protocol response deadline.
A failed write does not advance confirmed progress even though its hardware
outcome can be ambiguous. Every failure keeps the engine latched; later reads,
writes, exit recipes, and destructor cleanup perform no additional backend I/O.
No drain, replay, inline retry, or reset method exists. Extracting the fake parts
or constructing a new engine is a test/host operation, not verified recovery.

The last 128 phase events are retained in memory, oldest first, with transaction
ID, logical operation, last monotonic timestamp, status, poll count, confirmed
progress, outcome, and failure class. Waits are summarized rather than logging
every poll. Raw backend error details are returned in `Failure<E>`; the trace
retains their class, not a generic backend's payload. On backend-call failure the
timestamp is the last successful clock observation, not an exact failure time.
The bounded `Vec` is a user-mode prototype choice, not a kernel allocation design.
An adapter panic unwinds without appending a `Failed` event; the pre-set latch
still blocks subsequent backend and clock calls if the host catches the panic.
The trace prefix is not proof that the interrupted operation completed.

## What the fixtures establish

Run from a configured Rust/MSVC environment:

    cargo test --locked --offline --manifest-path crates/ec-transport/Cargo.toml
    cargo build --locked --offline --release --manifest-path crates/ec-transport/Cargo.toml

The replay suite exercises production library code with scripted ports and
injected time. It covers exact successful port order, exhaustive allowlists,
delayed readiness, strict elapsed deadline boundaries, backward time, every
read/write backend failure boundary, every wait's partial progress, bounded trace
retention, late pending output, and a synthetic competing response consumer.

These are synthetic scenarios, not recordings of the firmware or Windows kernel.
The competing-consumer fixture shows that an absent response is returned as a
failure rather than a zero temperature; it cannot identify who consumed a real
byte. A separate passing limitation test shows that a plausible foreign byte
arriving after an address can satisfy OBF and be returned as that operation's
value. No status bit tags a response with a register or owner. Rejecting initial
OBF and latching a timeout do not eliminate that limitation.

## Offline ACPI feasibility gate

An ACPI-managed backend must call suitable existing board firmware methods through
the appropriate device stack. `IOCTL_ACPI_EVAL_METHOD_EX` evaluates supported
methods; it is not an arbitrary register/AML-field read-write interface. A bridge
cannot invent absent fan-control methods. Named application mutexes and ACPI
burst mode are not ownership against `acpi.sys`.

The offline inventory tool in `tools/acpi_inventory.py` reads an existing registry
export, validates binary table headers, declared lengths, checksums, and hashes,
and inventories DSDT/SSDT payloads by their headers rather than registry labels.
Its output must distinguish valid data, invalid data, duplicate payloads, and
incomplete coverage. It never exports the live registry or evaluates AML.

Run the tool and its synthetic tests with Python 3.11 or newer:

    python -B tools/test_acpi_inventory.py -v
    python -B tools/acpi_inventory.py <offline.reg> --output <scratch-directory>

Use a dedicated output directory. An existing hash-named table must match the
source bytes exactly; a conflict fails rather than silently trusting or replacing
the file. The tool does not remove unrelated or obsolete output files. Manifest
entries, not a directory-wide file count, define the current inventory. Validation
counts apply only to recognized DSDT/SSDT binary candidates in the supplied file;
they do not certify that an export is complete or captures the current machine.

### Verified archive checkpoint

The existing local `curreg.reg` archive has SHA-256
`a908fa94bd38e732a0053859f8c480655f2c572a0c477558901e7696570345e7`.
Extraction and an independent readback established 13 candidates, all valid and
unique: one DSDT and twelve SSDTs. Every extracted file matched its manifest hash,
declared length, and zero checksum modulo 256.

The archive's `HARDWARE\\DESCRIPTION\\System\\BIOS` evidence says `F.20`, and
historical hardware configuration records also include `F.13`. Table headers
identify `HPQOEM` / `87B3`. This does not establish that the archive represents the
F.35 / Quanta G35D target; do not transfer its table coverage or method conclusions
to that target. The raw registry export, extracted AML, local paths, and hardware
configuration identifiers are not published in the repository.

A table inventory is not AML method analysis. Keep ACPI backend selection open
until all available DSDT/SSDT tables have been decompiled with cross-table external
resolution and their exact method paths, arguments, locking, side effects, and
caller/device-stack requirements are established. Unresolved signatures and
missing tables remain explicit blockers. Do not infer the absence of methods from
a string scan, one SSDT, or an inventory count. Opaque SMM behavior remains outside
this evidence.

### Current Windows-reported F.35 boot-table snapshot

A later read-only registry observation returned BIOSVersion `F.35` and
BaseBoardProduct `87B3` from `HKLM\\HARDWARE\\DESCRIPTION\\System\\BIOS`.
Exporting only `HKLM\\HARDWARE\\ACPI` to local scratch produced source SHA-256
`fee094ea5c2ddde0b3ed3538a9e69feacb4d9d506325f610556dc825129a9bcc`.
The inventory tool and independent byte readback validated 13 unique candidates:
one DSDT and twelve SSDTs, with exact lengths, zero checksums and matching hashes.
This is evidence for the current Windows-published boot tables on the reported
F.35/87B3 system, not a transfer of the older F.20 archive's applicability.
No AML method was executed, and no EC port, controller pipe or installed service
was accessed to obtain this snapshot. The raw export and tables remain local.

### Verified F.35 offline method analysis

All 13 supplied tables were decompiled in separate ACPICA iASL `20260408`
processes, each with the other twelve tables passed through `-e`. Every process
returned zero and produced a DSL. An independent second run repeated all thirteen
commands: every DSL body after its generated header matched, and warning counts
were identical. Source export, original/extracted AML, DSL and log hashes were
checked separately; this is not a claim based only on a successful process exit.

The portable tool came from the official release asset:

    https://github.com/open-acpica/acpica/releases/download/20260408/iasl-win-20260408.zip

Its ZIP SHA-256 is
`121f5e4f30b1df63d09052294e4a605d4dee2dfb9599fa24af4ac6015df02b70`,
matching the published GitHub asset digest. The `iasl.exe` SHA-256 is
`739c597bcee4563f18d13e73b2051bb661707713e6154cf5712a1b7eef4a5df9`.
No global installation or AML execution was required.

Output coverage is not full namespace resolution:

| Registry label | External methods | Resolved | Unresolved / guessed |
| --- | ---: | ---: | ---: |
| SSD6 | 34 | 14 | 20 |
| SSD9 | 19 | 1 | 18 |

The other eleven tables emitted no control-method warning. The 38 guessed
signatures remain unverified; no fabricated `-fe` definitions were supplied.
Unknown-object externals, runtime-loaded tables and opaque SMM behavior are also
outside any complete-resolution claim. Full per-table commands, input/output
hashes, raw warning logs and the exact guessed declarations remain local with the
firmware evidence. The local analysis manifest SHA-256 is
`809076a572f6612723a62649fae8621a479ddc45a50a50926f67f362054092d5`.

The DSDT identifies `\_SB.PCI0.SBRG.EC0`, `PNP0C09`, with ports `0x62/0x66`,
`OperationRegion (ERAM, EmbeddedControl, Zero, 0xFF)` and
`Field (ERAM, ByteAcc, Lock, Preserve)`. Explicit declarations include
`RTMP=0x58`, `TRTM=0x59`, `SPLV=0x62`, `SPLD=0x63`, byte fields
`RPM1=0xB2` / `RPM2=0xB3`, and `GTMP=0xB7`. These names do not supersede
measured sensor/register semantics. In particular, `RTMP` is not the historically
validated CPU register `0x5A`, and the two named RPM bytes are not declarations of
two independent 16-bit tachometers. The main ERAM field and its six mailbox
overlays do not explicitly name `0x2C..0x2F` or `0x5A`; this does not prove those
hardware registers or indirect methods absent.

Useful inspected paths and limits, not approved runtime probes:

| Path | Arguments / serialization | Locking and visible behavior |
| --- | --- | --- |
| `\_TZ.THRM._TMP` | 0 / NotSerialized | Reads `EC0.RTMP`, mutates thermal state, may sleep `0xC8` and reread up to five times; not a validated CPU-temperature replacement. |
| `\_SB.PCI0.SBRG.EC0.SMRD` | 4 / NotSerialized | Acquires `MUT1`; writes SMBus/mailbox command fields and polls status; reissues after `0x32` polls with no finite total bound in the inner wait. Not a generic ERAM read. |
| `\_SB.PCI0.SBRG.EC0.SMWR` | 4 / NotSerialized | Same mailbox lock and unbounded inner wait, with hardware-facing payload writes and replay ambiguity. Not a raw fan-offset setter. |
| `\_SB.PCI0.ACEL.ALRD` / `ALWR` | 1 / 2, both Serialized | Wrap `SMRD(0xC7,0x50,...)` / `SMWR(0xC6,0x50,...)`; slave-command access, not arbitrary EC offsets. |
| `\_SB.WSMI` | 5 / NotSerialized | Acquires `MUTS` and optionally `_GL`; mutates shared buffers/register fields and triggers SystemIO SMI up to three times. This does not bound SMM execution. |
| `\_SB.WMID.WMAA` | 3 / Serialized | Acquires `MUTZ`, calls `\HWMC(Arg1,Arg2)`; broad platform WMI command dispatcher, not an ordinary user-mode EC interface. |
| `\_SB.WMID.GFCS` / `SFCS`, `GPES` / `SPES` | 0 / 1 per pair | BIOS read/write wrappers through `WSMI` subcommands `0x29` / `0x2A`; getter names do not remove SMI/shared-buffer side effects or establish fan semantics. |

The inspected WMI `GM01..GM05` bodies return zero/stub packages rather than
implementing the required fan writes. This supports a limitation of these
particular branches, not a claim that every firmware fan function is absent.
`EC0.RSPS` and `PWLC` reach power/SMI/notification paths; neither is a verified
response-recovery or reset primitive. `Serialized` and AML field `Lock` are not
ownership for an unrelated raw-port driver. Existing-method evaluation would
still require the documented caller and ACPI-device-stack integration; paths and
argument counts alone do not establish an invocable application API.

Backend verdict: this snapshot has not established an existing-method interface
for the controller's required fan-duty/readback/register contract. An ACPI bridge
alone cannot supply operations not established in that contract. Keep this route
unvalidated rather than implement guessed mailbox/SMI calls or infer universal
method absence. A raw transaction driver would still have the separately stated
Windows ACPI ownership limitation. No runtime probe, firmware override or service
handoff follows from these offline findings.

## Executable wire-boundary stage

The portable device-wide dispatcher and candidate fixed-width C ABI are now
implemented in `src/wire.rs` and `include/paveconel_ec_wire.h` within the standalone
crate. See [the wire contract](ec-wire.md) for exact layouts, IOCTL bits, shared
handle/fault behavior, cancellation boundary, native C checks, and limitations.
This remains hardware-free: it is not a KMDF binding or an authorization layer.

## Verified portable kernel-build tooling

A scratch-only native compile/link smoke passed with the official
`Microsoft.Windows.WDK.x64` NuGet package `10.0.26100.6584`, installed SDK
`10.0.26100.0`, MSVC `14.51.36231` and KMDF `1.35`. The SDK and WDK build numbers
match; the newer WDK `28000` package could not be paired with the installed SDK
`26100`. No global WDK/SDK or Visual Studio component installation was performed.

Package provenance:

    https://api.nuget.org/v3-flatcontainer/microsoft.windows.wdk.x64/10.0.26100.6584/microsoft.windows.wdk.x64.10.0.26100.6584.nupkg

The archive contains 110,872,506 bytes, SHA-256
`c393d03dfb640b5c92f546b32f6770ef68cd3aaf691956e7d66d8e2c28a1b55e`.
Its CRC was checked, and an independent readback compared all 1,714 extracted
WDK header/library files with their archive members. Required installed SDK
headers/libraries were hash-checked separately. The nuspec dependency is
`Microsoft.Windows.SDK.cpp.x64` version range `[10.0.26100, 10.0.26101)`;
using installed SDK files for this smoke is not a NuGet dependency restore.
The package's `.signature.p7s` entry is present, but its cryptographic signature
was not verified. Official download provenance and byte integrity are not a
substitute for that missing trust check.

The fixture includes `ntddk.h` / `wdf.h`, checks the x64 target and kernel driver
types, and defines `DriverEntry` returning `STATUS_NOT_SUPPORTED`. Compilation
used `cl /kernel /W4 /WX`, with warning C4324 suppressed only around the vendor
`wdf.h` include after the initial alignment-padding warning was retained in the
local evidence. Linking used `/driver /subsystem:native /machine:x64`,
`/entry:FxDriverEntry`, `/nodefaultlib`, `WdfDriverEntry.lib`, `WdfLdr.lib`,
`ntoskrnl.lib` and `BufferOverflowK.lib`. Compile, link, `dumpbin /headers` and
`dumpbin /imports` each returned zero in both the initial successful run and an
independent second output directory. The unsigned result is PE32+ x64 Native,
importing `WDFLDR.SYS` and `ntoskrnl.exe`, not user-mode Win32 libraries.
Exact executed command arrays, hashes and logs remain in local tooling evidence;
the fixture is not a repository driver target or a release artifact.

This closes native compiler/linker availability only. It does not establish
supported MSBuild/WDK project integration, driver packaging, authorization,
cancellation, lifecycle correctness, hardware operation or ACPI ownership. No
`.sys` was loaded, executed, registered, signed or installed. The next real build
requires an implemented and independently tested kernel adapter/project; the
portable Rust prototype currently uses `std`, a host mutex and dynamic trace
storage, so it cannot simply be linked into this KMDF fixture unchanged.

## Proposed KMDF contract, not implemented

The next driver stage should keep the following boundaries:

- One device-wide sequential queue and one engine/fault latch; do not create
  independent queues per open handle. Sequential delivery is not serialization
  against another driver or ACPI.
- A versioned fixed-width buffered request/response, exact lengths and reserved
  fields checked, explicit opcode/register/value validation before any I/O, and
  no pointers, variable port lists, user-selected kernel addresses, or caller-
  controlled polling duration. Define and test a C ABI separately from Rust enums.
- Restrictive SYSTEM/elevated-administrator access, checked requestor identity,
  integrity/restriction/package exclusions, and explicit read/write IOCTL access
  requirements. Device ACLs and IOCTL access bits are complementary checks, not
  authorization based on a caller-supplied PID or executable path.
- Passive-level execution with bounded resource use and cancellation before the
  first byte. Once a byte is sent, cancellation/cleanup must retain truthful
  partial progress and the shared fault state, not report an untouched device.
  Do not hold high IRQL or disable interrupts for a 250 ms polling interval.
- Preallocated bounded diagnostics with transaction IDs, exact phase/status/result,
  loss accounting, and a read-only diagnostics path that never accesses EC ports.
- Device/handle close, failed requests, power transitions, unload and controller
  exit must not issue hidden auto/max-fan/reset writes after an unresolved fault.
- No release package or production fallback change until the adapter, IOCTL ABI,
  authorization, cancellation, device lifecycle and error paths pass their own
  hardware-free tests and independent review.

A live pilot is a separate authorized operation: durable staging, test signing,
explicit installation/boot changes, one controller owner, a single bounded start,
phase trace correlated with ACPI Event 15, and a cooling/recovery decision for any
partial transaction. Kernel mode is not itself a supported ACPI ownership plan.
No such pilot has been performed for this prototype.

## Primary references

- ACPI EC protocol and burst semantics:
  https://uefi.org/specs/ACPI/6.6/12_Embedded_Controller_Interface_Specification.html
- Microsoft ACPI method evaluation:
  https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/acpiioct/ni-acpiioct-ioctl_acpi_eval_method_ex
- Microsoft reserved global-lock request:
  https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/acpiioct/ni-acpiioct-ioctl_acpi_acquire_global_lock
- KMDF sequential dispatch:
  https://learn.microsoft.com/en-us/windows-hardware/drivers/wdf/dispatching-methods-for-i-o-requests
- IOCTL access and buffering:
  https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/defining-i-o-control-codes
