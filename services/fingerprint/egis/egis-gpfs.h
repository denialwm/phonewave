/* SPDX-License-Identifier: LGPL-2.1-or-later */
#ifndef EGIS_GPFS_H
#define EGIS_GPFS_H
#include <stddef.h>
#include <stdint.h>
/* The Egis app's file requests on GP listener 0x7000: commands 0 read,
 * 1 write, 2 remove, 3 rename, for files under /data/vendor_de/0/fpdata/
 * only, kept by base name in the directory store. Newer GPFS commands
 * (4 and up) are not this protocol. Always writes a reply into m. */
#define EGIS_GPFS_LAST_CMD 3u
int egis_gpfs(int store, uint8_t *m, size_t size, int verbose);
#endif
