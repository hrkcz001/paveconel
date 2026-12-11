# Candidate transaction wire contract v1

## Scope

`crates/ec-transport/src/wire.rs` is an executable, hardware-free dispatcher over
one injected `Engine`. `include/paveconel_ec_wire.h` describes its fixed-width C
layout. It does not open a Windows device, load a driver, query caller tokens,
change the application, or implement KMDF. No live transport uses this ABI yet.
Do not treat the portable dispatcher as an authorization boundary.

The prototype uses `std::sync::Mutex` and a bounded `Vec` trace. These are not a
kernel implementation. The caller creating a `Device` must retain one instance
for the device lifetime; creating a second instance does not inherit its latch
and is not a recovery operation. A future driver must put the equivalent queue
and state in device context, not file-handle context.

## Framing and control code

All integers are unsigned and little-endian. No Rust enum representation,
pointer, `size_t`, user address, caller timeout, port list, or reset opcode is
part of the contract. The Rust codec reads byte offsets explicitly; it does not
cast untrusted bytes to a struct. The C header fixes packing at 8 and restores
the previous packing afterward. Its layout is checked separately by native C.

The candidate control is:

    CTL_CODE(0x8000, 0x800, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)
    0x8000E000

Both read and write operations require the same read/write handle access. Reading
telemetry still sends EC command/address bytes. These IOCTL bits do not replace
device ACLs or requestor-token validation, which remain unimplemented.

The dispatcher requires exactly 24 input bytes and an output capacity of exactly
64 bytes. Unknown controls, incorrect sizes, versions, reserved fields, opcodes,
nonzero read values, and non-allowlisted operations fail before any engine or
clock call. Rejection returns no fabricated transaction response and does not
latch an otherwise healthy engine. A future OS adapter must map these rejections
to explicit failure status with zero returned bytes. On a valid transaction it
must preserve the response even when the response reports an EC/backend failure.

With Windows buffered I/O, the system buffer is shared by request and response.
The OS adapter must validate and snapshot the complete request before writing the
response, honor both actual buffer lengths, initialize every returned byte, and
return exactly 64 bytes on the response path. No such OS adapter exists here.

## Request: 24 bytes

| Offset | Width | Field | Rule |
| --- | --- | --- | --- |
| 0 | 4 | size | 24 |
| 4 | 2 | version | 1 |
| 6 | 1 | opcode | 1 read, 2 write |
| 7 | 1 | register | Existing checked `Operation` allowlist |
| 8 | 1 | value | Zero for read; checked fan value for write |
| 9 | 7 | reserved | All zero |
| 16 | 8 | cookie | Opaque correlation only, never authorization or deduplication |

Duplicate cookies execute independent transactions. No replay cache or implicit
retry exists. The allowlist is board-specific; byte validation does not establish
that a firmware version supports the operation.

## Response: 64 bytes

| Offset | Width | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 4 | size | 64 |
| 4 | 2 | version | 1 |
| 6 | 1 | result | Result code below |
| 7 | 1 | phase | Explicit phase code below |
| 8 | 1 | progress | Confirmed progress code below |
| 9 | 1 | flags | Bit 0 status valid; bit 1 read value valid; bit 2 faulted |
| 10 | 1 | status | Last observed status, zero when invalid |
| 11 | 1 | value | Read value only on successful read, otherwise zero |
| 12 | 4 | backend_error | Original injected `u32` only for backend result |
| 16 | 8 | cookie | Exact request cookie |
| 24 | 8 | transaction_id | Current engine attempt, zero when none started |
| 32 | 8 | monotonic_us | Last successful clock observation, not wall time |
| 40 | 8 | polls | Successful status reads in reported phase |
| 48 | 16 | reserved | All zero |

Results: 0 success, 1 backend error, 2 protocol deadline, 3 backward clock,
4 existing latch, 5 counter exhausted, 6 unexpected initial output. A backend
error code is not converted to a protocol deadline even if its numeric value
means an OS timeout. All transaction failures set the faulted flag. A successful
write has no read value. The cookie is always echoed, but result 4 (existing latch) and result 5 (counter
exhausted) start no attempt: their phase/progress/status/value/backend error,
transaction ID, time and polls are zero, and only the faulted flag is set. Prior
execution is available only through diagnostics, not repackaged as this request's
progress. Validation/cancellation/poison rejections return no response bytes.

Phases: 0 no attempt, 1 before command, 2 command, 3 before address, 4 address, 5 address
acknowledgement, 6 awaiting data, 7 data, 8 value, 9 completion.

Progress: 0 not started, 1 command sent, 2 address sent, 3 address acknowledged,
4 value sent, 5 complete. These describe backend-confirmed progress, not proof
that the intended firmware field changed or that ACPI stayed out.

## Serialization, cancellation, diagnostics, and failure

Each borrowed handle locks the same device-wide engine for the entire transaction.
Dropping/reopening a handle does not clear the fault. A caught adapter panic
poisons the mutex; future handles fail closed rather than recovering its engine.
The underlying engine also sets its latch before adapter calls.

The trusted host's cancellation flag is sampled under that mutex immediately
before entering `Engine::execute`. This check is the execution boundary. A request
cancelled before the boundary produces no I/O and consumes no transaction ID.
Cancellation racing after that check does not interrupt the transaction or erase
partial progress: the host receives the truthful completion/failure response.
This is a portable scheduling policy, not Windows IRP cancellation ownership.
Waiting on the mutex and diagnostic snapshot is blocking and has no separate
queue deadline. A blocked backend or nonadvancing clock cannot be bounded by
this layer; adapter assumptions from `ec-transport.md` still apply.

`diagnostics()` copies at most the existing 128 trace events under the same mutex.
It calls neither the backend nor the clock. It is a typed in-process API, not a
second wire IOCTL or a kernel-safe preallocated diagnostics design. Trace loss
accounting, kernel authorization, power/unload lifetime, and actual queue/IRP
cancellation remain later driver work.

## Verification

Run the Rust replay and wire suites from an initialized Rust/MSVC environment:

    cargo test --locked --offline --manifest-path crates/ec-transport/Cargo.toml
    cargo build --locked --offline --release --manifest-path crates/ec-transport/Cargo.toml

Compile and run `crates/ec-transport/tests/wire_layout.c` with MSVC C11, `/W4 /WX`,
and executable/object output paths in scratch. It checks both struct sizes, every
field offset, the IOCTL value, and the same little-endian request vector used by
Rust. No kernel library or driver device is involved.

Behavioral RED/GREEN was observed for dispatching the first complete read,
reporting a shared fault flag, and returning actual diagnostic events. Additional
framing, allowlist, serialization, cancellation and panic tests characterize the
implemented path; a passing synthetic test is not live hardware acceptance.

Primary buffering and IOCTL references:

- https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/defining-i-o-control-codes
- https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/buffer-descriptions-for-i-o-control-codes
