/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The G6 packets against the stock HAL's trace (stock/trace/summary.txt on
 * a Pixel 6) and the runs that enrolled and matched on the port. */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include "g6-packets.h"

static uint32_t w(const uint8_t *p, size_t o) { return g6_get32(p + o); }

int main(void)
{
    uint8_t p[G6_COMPARE_SIZE];

    /* T 186: (1002, 3) 0x24 1, 0x30 1, 0x44 1, 0x4c 0x10. */
    g6_capture_packet(p, 1, 16);
    assert(w(p, 4) == 1002 && w(p, 8) == 3 && w(p, 0x24) == 1 && g6_get64(p + 0x30) == 1);
    assert(w(p, 0x44) == 1 && w(p, 0x4c) == 16);
    g6_capture_packet(p, 2, 16);
    assert(w(p, 0x24) == 2 && !w(p, 0x4c));

    /* T 187: (1002, 101) 0x20 1, 0x28 00000100, 0x34 0x21c, 0x38 0x6e9. */
    g6_read_packet(p);
    assert(w(p, 8) == 101 && g6_get64(p + 0x20) == 1 && w(p, 0x28) == 0x10000);
    assert(w(p, 0x34) == 0x21c && w(p, 0x38) == 0x6e9 && w(p, 0x3c) == 0x40b00000);
    assert(w(p, 0x44) == 164 && w(p, 0x48) == 148);

    /* T 177: (1001, 1) 0x2c 0x28, 0x30 1, 0x38 1, 0x3c 0x19; R 177: 0x24 id, 0x2c 19. */
    g6_add_packet(p);
    assert(w(p, 4) == 1001 && w(p, 8) == 1 && w(p, 0x2c) == 0x28 && w(p, 0x30) == 1);
    assert(w(p, 0x38) == 1 && w(p, 0x3c) == 0x19 && !w(p, 0x24));
    g6_put32(p + 0x24, 0x2eb2c1c1); g6_put32(p + 0x2c, 19);
    uint32_t remaining, id;
    assert(!g6_added(p, &remaining, &id) && remaining == 19 && id == 0x2eb2c1c1);
    g6_put32(p + 0x2c, 101);
    assert(g6_added(p, &remaining, &id) == -EPROTO);

    uint8_t fin[G6_END_SIZE], reply[G7_ADD_SIZE] = {0};
    g6_put32(reply + 0x20, 1);
    g6_put32(reply + 0x24, 0xdcc7c0f2u);
    g6_add_finish_packet(fin, reply, 1);
    assert(w(fin, 4) == 1001 && w(fin, 8) == 24 && w(fin, 0x20) == 1);
    assert(w(fin, 0x24) == 0xdcc7c0f2u && w(fin, 0x28) == 1);

    /* T 377 and the port's matcher: (1001, 2) 0x28 1, 0x5c 2, 0x90 1, 0x98 1, 0x9c 0x19. */
    g6_compare_packet(p);
    assert(w(p, 8) == 2 && w(p, 0x28) == 1 && w(p, 0x5c) == 2 && w(p, 0x90) == 1);
    assert(w(p, 0x98) == 1 && w(p, 0x9c) == 0x19);
    assert(g6_compare_code(1014) == 1 && g6_compare_code(1137) == 3 && g6_compare_code(1066) == 3);

    /* 1000/7 on the port: 0x20 2, 0x4c 0x5ce72fa0, 0x50 0x5ce72fa8. */
    uint8_t l[G6_LIST_SIZE] = {0}; uint32_t ids[G6_MAX_IDS], n;
    g6_put32(l + 0x20, 2); g6_put32(l + 0x4c, 0x5ce72fa0); g6_put32(l + 0x50, 0x5ce72fa8);
    assert(!g6_list_ids(l, ids, &n) && n == 2 && ids[0] == 0x5ce72fa0 && ids[1] == 0x5ce72fa8);
    g6_put32(l + 0x50, 0x5ce72fa0); assert(g6_list_ids(l, ids, &n) == -EPROTO);
    g6_put32(l + 0x50, 0); assert(g6_list_ids(l, ids, &n) == -EPROTO);
    g6_put32(l + 0x20, G6_MAX_IDS + 1); assert(g6_list_ids(l, ids, &n) == -EPROTO);
    g6_put32(l + 0x20, 0); assert(!g6_list_ids(l, ids, &n) && !n);

    /* mfg_data: magic, version 1, size at 0x6c, the name at 0x4c. */
    uint8_t h[G6_CALI_HEADER] = {0}; uint32_t size;
    g6_put32(h, G6_CALI_MAGIC); g6_put32(h + 4, 1); g6_put32(h + 0x6c, 1000);
    memcpy(h + 0x4c, "GF_G6_CALI", 10);
    assert(!g6_calibration_size(h, &size) && size == 1000);
    g6_put32(h + 0x6c, G6_CALI_MAX); assert(g6_calibration_size(h, &size) == -ENODATA);
    g6_put32(h + 0x6c, 1000); g6_put32(h + 4, 2); assert(g6_calibration_size(h, &size) == -ENODATA);
    g6_put32(h + 4, 1);
    uint8_t payload[G6_CALI_DATA] = {0};
    g6_calibration_payload(payload, h);
    assert(!memcmp(payload, "GF_G6_CALI", 10) && !payload[10]);
    assert(g6_get32(payload + 0x100) == G6_CALI_MAGIC && payload[0x109] == 1 && !h[9]);

    uint8_t *inject = calloc(1, G6_INJECT_PACKET), data[3] = {7, 8, 9};
    assert(inject);
    g6_inject_packet(inject, G6_INJECT_KIND_CALIBRATION, 1, data, 3, 0x64003, 0x64000);
    assert(g6_get32(inject + 4) == 1012 && g6_get32(inject + 8) == 2 && inject[0x20] == 1);
    assert(inject[0x21] == 7 && inject[0x23] == 9 && !inject[0x24]);
    assert(g6_get32(inject + 0x64024) == 3 && g6_get32(inject + 0x64028) == 0x64003);
    assert(g6_get32(inject + 0x6402c) == 0x64000);
    free(inject);

    puts("test-packets: ok");
    return 0;
}
