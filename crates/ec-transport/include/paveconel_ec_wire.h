/* Candidate v1 ABI for a future METHOD_BUFFERED Windows adapter.
 * Not a device implementation. This header grants no access or authorization.
 * All integers are little-endian on the wire. Never copy unvalidated buffers
 * into native types on an incompatible host or rely on Rust enum layout.
 */
#ifndef PAVECONEL_EC_WIRE_H
#define PAVECONEL_EC_WIRE_H
#include <stdint.h>

#define PAVECONEL_EC_WIRE_VERSION 1u
#define PAVECONEL_EC_REQUEST_SIZE 24u
#define PAVECONEL_EC_RESPONSE_SIZE 64u
/* CTL_CODE(0x8000, 0x800, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS) */
#define PAVECONEL_EC_IOCTL_TRANSACTION UINT32_C(0x8000e000)
#define PAVECONEL_EC_OP_READ 1u
#define PAVECONEL_EC_OP_WRITE 2u
#define PAVECONEL_EC_RESULT_OK 0u
#define PAVECONEL_EC_RESULT_BACKEND 1u
#define PAVECONEL_EC_RESULT_DEADLINE 2u
#define PAVECONEL_EC_RESULT_CLOCK_REGRESSION 3u
#define PAVECONEL_EC_RESULT_LATCHED 4u
#define PAVECONEL_EC_RESULT_COUNTER_EXHAUSTED 5u
#define PAVECONEL_EC_RESULT_UNEXPECTED_OUTPUT 6u
#define PAVECONEL_EC_FLAG_STATUS 1u
#define PAVECONEL_EC_FLAG_VALUE 2u
#define PAVECONEL_EC_FLAG_FAULTED 4u
#define PAVECONEL_EC_PHASE_NOT_STARTED 0u
#define PAVECONEL_EC_PHASE_BEFORE_COMMAND 1u
#define PAVECONEL_EC_PHASE_COMMAND 2u
#define PAVECONEL_EC_PHASE_BEFORE_ADDRESS 3u
#define PAVECONEL_EC_PHASE_ADDRESS 4u
#define PAVECONEL_EC_PHASE_ADDRESS_ACK 5u
#define PAVECONEL_EC_PHASE_AWAIT_DATA 6u
#define PAVECONEL_EC_PHASE_DATA 7u
#define PAVECONEL_EC_PHASE_VALUE 8u
#define PAVECONEL_EC_PHASE_COMPLETION 9u
#define PAVECONEL_EC_PROGRESS_NOT_STARTED 0u
#define PAVECONEL_EC_PROGRESS_COMMAND_SENT 1u
#define PAVECONEL_EC_PROGRESS_ADDRESS_SENT 2u
#define PAVECONEL_EC_PROGRESS_ADDRESS_ACK 3u
#define PAVECONEL_EC_PROGRESS_VALUE_SENT 4u
#define PAVECONEL_EC_PROGRESS_COMPLETE 5u

#pragma pack(push, 8)
typedef struct PAVECONEL_EC_REQUEST_V1 {
    uint32_t size;
    uint16_t version;
    uint8_t opcode;
    uint8_t reg;
    uint8_t value;
    uint8_t reserved[7];
    uint64_t cookie;
} PAVECONEL_EC_REQUEST_V1;

typedef struct PAVECONEL_EC_RESPONSE_V1 {
    uint32_t size;
    uint16_t version;
    uint8_t result;
    uint8_t phase;
    uint8_t progress;
    uint8_t flags;
    uint8_t status;
    uint8_t value;
    uint32_t backend_error;
    uint64_t cookie;
    uint64_t transaction_id;
    uint64_t monotonic_us;
    uint64_t polls;
    uint8_t reserved[16];
} PAVECONEL_EC_RESPONSE_V1;
#pragma pack(pop)
#endif
