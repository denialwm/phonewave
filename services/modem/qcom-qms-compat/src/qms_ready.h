// A single read-only Bionic property area in a private ramdisk.
// Publish the real readiness state only after both managers enter their loops.
static int qready(void)
{
    struct record {
        unsigned length, prop, left, right, children;
    };
    struct area {
        unsigned used, serial, magic, version, reserved[28];
        struct record root, manager;
        char component[16];
        struct record ready;
        char field[8];
        unsigned valueserial;
        char value[92], key[24];
    };
    struct area p = {.used = sizeof(struct area) - 128,
                     .serial = 1,
                     .magic = 0x504f5250,
                     .version = 0xfc6ed0ab,
                     .root = {.children = 20},
                     .manager = {.length = 14, .children = 56},
                     .component = "servicemanager",
                     .ready = {.length = 5, .prop = 84},
                     .field = "ready",
                     .valueserial = 4u << 24,
                     .value = "true",
                     .key = "servicemanager.ready"};
    _Static_assert(__builtin_offsetof(struct area, valueserial) == 128 + 84, "layout");
    int fd = open("/dev/__properties__", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0444);
    if (fd < 0)
        return -1;
    int ok = !ftruncate(fd, 128 * 1024) && write(fd, &p, sizeof p) == sizeof p;
    close(fd);
    return ok ? 0 : -1;
}
