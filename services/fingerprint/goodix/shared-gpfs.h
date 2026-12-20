/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* While goodix-secure-storage runs, it owns QTEE listener 0x7000 (GPFS) and
 * serves the fingerprint apps' own paths: /denial-fingerprint/uff/ under
 * secure-cache, and JIIOV's calibration and template chunks. A worker then
 * registers only its other listeners. The service holds an exclusive flock on
 * its marker, so a file left by a crash never counts. */
#ifndef PHONEWAVE_SHARED_GPFS_H
#define PHONEWAVE_SHARED_GPFS_H
#include <errno.h>
#include <fcntl.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

static int shared_gpfs_active(void)
{
    int fd=open("/run/goodix-secure-storage/gpfs",O_RDONLY|O_CLOEXEC|O_NOFOLLOW);
    if (fd<0) return 0;
    struct stat st;
    int active=!fstat(fd,&st) && S_ISREG(st.st_mode) && st.st_uid==0 &&
               !(st.st_mode&077) && flock(fd,LOCK_EX|LOCK_NB)<0 &&
               errno==EWOULDBLOCK;
    close(fd);
    return active;
}
#endif
