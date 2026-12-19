// SPDX-License-Identifier: LGPL-2.1-or-later
#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#define qcomtee_memory_object_addr(m) ((void *)(m))
#include "fs-ops.h"
int main(int argc,char **argv) {
    assert(argc==2 && !chdir(argv[1]));
    umask(077);
    struct goodix_storage s={.store=open(".",O_DIRECTORY|O_RDONLY),.calibration=-1};
    assert(s.store>=0);
    for(int i=0;i<8;i++)s.files[i]=-1;
    void *buf=calloc(1,FILE_SERVICE_BUF_LEN);assert(buf);
    struct goodix_listener l={.storage=&s,.size=FILE_SERVICE_BUF_LEN,.id=FILE_SERVICE_ID,.memory=buf};
    tz_file_open_req_t *q=buf;
    for(int write_op=1;write_op>=0;write_op--) {
        q->cmd_id=TZ_FS_MSG_CMD_FILE_OPEN;
        strcpy(q->pathname,EGIS_ROOT "0/item.dat");
        q->flags=write_op ? O_CREAT|O_WRONLY : O_RDONLY;
        assert(!storage_fs(&l)&&((tz_file_open_rsp_t *)buf)->ret==100);
        if(write_op) {
            tz_file_write_req_t *w=buf;
            w->cmd_id=TZ_FS_MSG_CMD_FILE_WRITE; w->fd=100;w->count=5;
            memcpy(w->buf,"dummy",5);
            assert(!storage_fs(&l)&&((tz_file_write_rsp_t *)buf)->ret==5);
        } else {
            tz_file_read_req_t *r=buf;
            r->cmd_id=TZ_FS_MSG_CMD_FILE_READ;r->fd=100;r->count=5;
            assert(!storage_fs(&l)&&((tz_file_read_rsp_t *)buf)->ret==5);
            assert(!memcmp(((tz_file_read_rsp_t *)buf)->buf,"dummy",5));
        }
        tz_file_close_req_t *c=buf;
        c->cmd_id=TZ_FS_MSG_CMD_FILE_CLOSE;c->fd=100;
        assert(!storage_fs(&l)&&((tz_file_close_rsp_t *)buf)->ret==0);
    }
    q->cmd_id=TZ_FS_MSG_CMD_FILE_OPEN;q->flags=O_WRONLY|O_CREAT;
    strcpy(q->pathname,EGIS_ROOT "../file");
    assert(!storage_fs(&l)&&((tz_file_open_rsp_t *)buf)->ret==-1 && s.last_errno==EACCES);
    assert(!close(s.store));free(buf);
    puts("FS synthetic save, reopen, reject traversal passed");
}
