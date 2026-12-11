/* Hardware-free C ABI layout regression; no Windows device APIs. */
#include "../include/paveconel_ec_wire.h"
#include <stddef.h>
#include <stdio.h>
#include <string.h>

#define CHECK_OFFSET(type, member, offset) _Static_assert(offsetof(type, member) == offset, #member " offset")
_Static_assert(sizeof(PAVECONEL_EC_REQUEST_V1) == 24, "request size");
_Static_assert(sizeof(PAVECONEL_EC_RESPONSE_V1) == 64, "response size");
CHECK_OFFSET(PAVECONEL_EC_REQUEST_V1, size, 0);
CHECK_OFFSET(PAVECONEL_EC_REQUEST_V1, version, 4);
CHECK_OFFSET(PAVECONEL_EC_REQUEST_V1, opcode, 6);
CHECK_OFFSET(PAVECONEL_EC_REQUEST_V1, reg, 7);
CHECK_OFFSET(PAVECONEL_EC_REQUEST_V1, value, 8);
CHECK_OFFSET(PAVECONEL_EC_REQUEST_V1, reserved, 9);
CHECK_OFFSET(PAVECONEL_EC_REQUEST_V1, cookie, 16);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, size, 0);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, version, 4);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, result, 6);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, phase, 7);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, progress, 8);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, flags, 9);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, status, 10);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, value, 11);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, backend_error, 12);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, cookie, 16);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, transaction_id, 24);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, monotonic_us, 32);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, polls, 40);
CHECK_OFFSET(PAVECONEL_EC_RESPONSE_V1, reserved, 48);
_Static_assert(PAVECONEL_EC_IOCTL_TRANSACTION == 0x8000e000u, "IOCTL bits");

int main(void) {
    const PAVECONEL_EC_REQUEST_V1 request = {
        24, 1, PAVECONEL_EC_OP_READ, 0x5a, 0, {0}, UINT64_C(0x1020304050607080)
    };
    unsigned char bytes[sizeof(request)];
    const unsigned char expected[24] = {
        24,0,0,0,1,0,1,0x5a,0,0,0,0,0,0,0,0,0x80,0x70,0x60,0x50,0x40,0x30,0x20,0x10
    };
    memcpy(bytes, &request, sizeof(bytes));
    if (memcmp(bytes, expected, sizeof(bytes)) != 0) return 1;
    puts("PASS C ABI sizes, all field offsets, IOCTL bits, and little-endian request vector");
    return 0;
}
