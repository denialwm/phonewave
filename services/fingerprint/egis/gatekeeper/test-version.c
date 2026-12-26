// SPDX-License-Identifier: LGPL-2.1-or-later
#include "version.h"
#include <assert.h>
#include <stdio.h>
static unsigned failure;
static struct qcomtee_object app;
int qcomtee_object_invoke(struct qcomtee_object *obj, qcomtee_op_t op,struct qcomtee_param *args,int count,qcomtee_result_t *service)
{
    assert(obj==&app && !op && count==10);
    assert(args[0].ubuf.size==4 && *(uint32_t *)args[0].ubuf.addr==0x200);
    assert(args[1].ubuf.size==40956 && args[5].ubuf.size==40956);
    uint32_t *reply=args[5].ubuf.addr;
    reply[1]=4;reply[2]=1;reply[3]=4;reply[4]=540;
    *service=failure==1;
    if(failure==2)args[5].ubuf.size=19;
    if(failure==3)args[5].ubuf.size++;
    if(failure==4)reply[0]=(uint32_t)-64;
    if(failure==5)reply[1]=0;
    if(failure==6)reply[2]=UINT32_MAX;
    if(failure==7)reply[3]=0;
    if(failure==8)reply[4]=UINT32_MAX;
    return failure==9?-1:0;
}
int main(void) {
    struct sony_version v;
    assert(!sony_version_check(&app,&v));
    assert(v.api_major==4 && v.api_minor==1 && v.ta_major==4 && v.ta_minor==540);
    for(failure=1;failure<=9;failure++) {
        memset(&v,0xff,sizeof v);
        assert(sony_version_check(&app,&v)<0);
        assert(!v.api_major && !v.api_minor && !v.ta_major && !v.ta_minor);
    }
    puts("PASS version, 9 failure paths, no credential requests");
}
