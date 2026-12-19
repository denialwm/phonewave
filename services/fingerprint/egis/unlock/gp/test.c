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
#include "goodix-storage.h"
static void transact(struct goodix_listener *l, const char *path, int write_op, int expected) {
    tz_gpfile_write_req_t *q=(void*)l->memory;
    memset(q,0,l->size);
    q->cmd_id=write_op?5:4;
    strcpy(q->pathname,path);
    q->count=5;
    if(write_op)memcpy(q->buf,"dummy",5);
    assert(storage_gp(l)==0);
    tz_gpfile_read_rsp_t *reply=(void *)q;
    assert(reply->err==expected);
    if(!expected && !write_op)assert(reply->num_bytes_read==5&&!memcmp(reply->buf,"dummy",5));
}
int main(int argc,char **argv){
    assert(argc==2 && !chdir(argv[1]));
    umask(077);
    assert(mkdir("store",0700)==0);
    struct goodix_storage s={.store=storage_open_dir("store",0),.calibration=-1};
    assert(s.store>=0);
    struct goodix_listener l={.storage=&s,.size=GPFILE_SERVICE_BUF_LEN,.id=0x7000};
    l.memory=calloc(l.size,1);assert(l.memory);
    const char *paths[]={EGIS_ROOT "aid", EGIS_ROOT "0/group/a/0.bin",EGIS_ROOT "123_egis.dat"};
    for(int i=0;i<3;i++)transact(&l,paths[i],1,0);
    assert(!close(s.store));
    s.store=storage_open_dir("store",0);
    assert(s.store>=0);
    for(int i=0;i<3;i++)transact(&l,paths[i],0,0);
    assert(storage_count(&s)==3);
    const char *bad[]={EGIS_ROOT "..",EGIS_ROOT "a/../b", EGIS_ROOT "/x",
        EGIS_ROOT "x@b", EGIS_ROOT ".hidden", EGIS_ROOT "x/", "/etc/passwd",
        "/data/vendor_de/1/fpdata/aid", "/sdcard/x", "/data/vendor/goodix/aid"};
    for(size_t j=0;j<sizeof(bad)/sizeof(*bad);j++)transact(&l,bad[j],1,EACCES);
    char name[TZ_CM_MAX_NAME_LEN],over[TZ_CM_MAX_NAME_LEN];
    memset(over,'x',sizeof(over));assert(storage_name(over,name)<0);
    assert(!symlinkat("aid",s.store,"link"));
    transact(&l,EGIS_ROOT "link",1,ELOOP);
    assert(!close(s.store));free(l.memory);
    puts("GPFS mock write, close, reopen, read and boundary checks passed");
}
