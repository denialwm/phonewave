// SPDX-License-Identifier: MIT
// Observe only the board's gpio-keys device. Never grab, log or inject input.
#include <fcntl.h>
#include <glob.h>
#include <linux/input.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>
static int match(int fd) {
    char name[128] = {0};
    unsigned char bits[KEY_MAX/8+1] = {0};
    return ioctl(fd, EVIOCGNAME(sizeof(name)-1), name) > 0 &&
        !strcmp(name,"gpio-keys") &&
        ioctl(fd, EVIOCGBIT(EV_KEY,sizeof(bits)), bits) > 0 &&
        (bits[KEY_CAMERA/8] & (1u << (KEY_CAMERA%8))) &&
        (bits[KEY_CAMERA_FOCUS/8] & (1u << (KEY_CAMERA_FOCUS%8)));
}
static int trigger(struct input_event ev) {
    return ev.type == EV_KEY && ev.code == KEY_CAMERA && ev.value == 1;
}
#ifdef TEST
#include <assert.h>
int main(void) {
    (void)match;
    struct input_event ev = {.type=EV_KEY, .code=KEY_CAMERA, .value=1};
    assert(trigger(ev));
    ev.value=0; assert(!trigger(ev));
    ev.value=2; assert(!trigger(ev));
    ev.value=1; ev.code=KEY_CAMERA_FOCUS; assert(!trigger(ev));
    ev.code=KEY_VOLUMEDOWN; assert(!trigger(ev));
    ev.type=EV_SYN; ev.code=KEY_CAMERA; assert(!trigger(ev));
}
#else
int main(int argc, char **argv) {
    if (argc!=2 || argv[1][0]!='/') return 2;
    signal(SIGCHLD,SIG_IGN);
    for (;;) {
        glob_t paths = {0};
        int fd=-1;
        if (!glob("/dev/input/event*",0,NULL,&paths)) {
            for (size_t i=0; i<paths.gl_pathc; i++) {
                fd=open(paths.gl_pathv[i],O_CLOEXEC|O_RDONLY);
                if (fd<0) continue;
                if (match(fd)) break;
                close(fd); fd=-1;
            }
        }
        globfree(&paths);
        if (fd<0) { sleep(3); continue; }
        puts("Xperia two-stage shutter ready"); fflush(stdout);
        struct input_event ev;
        int64_t last=-2000;
        while (read(fd,&ev,sizeof(ev))==sizeof(ev)) {
            if (!trigger(ev)) continue;
            struct timespec ts;
            if (clock_gettime(CLOCK_MONOTONIC,&ts)<0) continue;
            int64_t now=ts.tv_sec*1000 + ts.tv_nsec/1000000;
            if (now-last < 1200) continue;
            last=now;
            if (!fork()) { execl(argv[1],argv[1],(char *)0); _exit(127); }
        }
        close(fd);
    }
}
#endif
