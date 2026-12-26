#include <stddef.h>
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>
#include "qms_registry.h"
int main(void)
{
    (void)qmanager;
    unsigned char le[] = {3, 0, 0, 0, 65, 0, 66, 0, 67, 0, 0, 0};
    size_t off = 0;
    char v[4];
    assert(!qstr(le, sizeof le, &off, v, sizeof v) && off == 12 && !strcmp(v, "ABC"));
    for (size_t n = 0; n < sizeof le; n++) {
        off = 0;
        assert(qstr(le, n, &off, v, sizeof v) == -1);
    }
    off = 0;
    assert(qstr(le, sizeof le, &off, v, 3) == -1);
    le[10] = 1;
    off = 0;
    assert(qstr(le, sizeof le, &off, v, sizeof v) == -1);
    le[0] = 255;
    off = 0;
    assert(qstr(le, sizeof le, &off, v, sizeof v) == -1);
    puts("Binder registry UTF16 bounds OK");
}
