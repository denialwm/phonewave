// SPDX-License-Identifier: MIT
// Local compatibility helper for the unmodified XQ-DQ72 ARM64 audio effect.
typedef unsigned long usize;
extern void __libc_init(void *, void *, int (*)(int, char **, char **), void *);
extern int dprintf(int, const char *, ...);
extern long read(int, void *, usize), write(int, const void *, usize);
extern void construct(void *, int, int, int, const char *) asm("_ZN5dolby11Dap2ProcessC1EbbbPKc");
extern int license_load(void *) asm("_ZN5dolby11Dap2Process11loadLicenseEv");
extern int license_validate(void *) asm("_ZN5dolby11Dap2Process15validateLicenseEv");
extern int
configure(void *, int, int, int, int,
          int) asm("_ZN5dolby11Dap2Process9configureEii14audio_format_t20audio_channel_mask_tS2_");
extern int initialize(void *) asm("_ZN5dolby11Dap2Process4initEv");
extern int process(void *, void *,
                   void *) asm("_ZN5dolby11Dap2Process7processEPNS_14BufferProviderES2_");
extern void make_buffer(void *) asm("_ZN5dolby14BufferProviderC1Ev");
extern int
format(void *, int,
       int) asm("_ZN5dolby14BufferProvider9configureE14audio_format_t20audio_channel_mask_t");
extern void assign(void *, void *) asm("_ZN5dolby14BufferProvider9setBufferEPv");
static unsigned long obj[128], in[64], out[64];
static short src[8192], dst[8192];
#include "preset.h"
static int run(int argc, char **argv, char **env) {
    dprintf(2, "Sony DAP setup\n");
    construct(obj, 1, 0, 0, "Xperia");
    if (license_load(obj) || license_validate(obj))
        return 2;
    dprintf(2, "validated\n");
    int rc = initialize(obj);
    dprintf(2, "init %d\n", rc);
    if (rc)
        return 3;
    rc = configure(obj, 48000, 48000, 1, 3, 3);
    dprintf(2, "configure %d\n", rc);
    if (rc)
        return 4;
    make_buffer(in);
    make_buffer(out);
    format(in, 1, 3);
    format(out, 1, 3);
    assign(in, src);
    assign(out, dst);
    if (!obj[6] || in[1] != 2 || out[1] != 2 || in[2] != 2 || out[2] != 2)
        return 5;
    in[5] = out[5] = (4UL << 32) | 256;
    if (argc == 1)
        profile((void *)obj[6]);
    for (;;) {
        long got = 0;
        while (got < 1024) {
            long n = read(0, (char *)src + got, 1024 - got);
            if (n <= 0)
                return got ? 6 : 0;
            got += n;
        }
        rc = process(obj, in, out);
        if (rc) {
            dprintf(2, "process %d\n", rc);
            return 7;
        }
        if (write(1, dst, 1024) != 1024)
            return 8;
    }
    return 0;
}
__attribute__((used)) static void entry(void *arg) {
    static void *arrays[8];
    __libc_init(arg, 0, run, arrays);
}
asm(".global _start\n_start:\nmov x0,sp\nb entry\n");
