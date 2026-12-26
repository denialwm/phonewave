// SPDX-License-Identifier: LGPL-2.1-or-later
// The Phonewave libqcomtee listener lifecycle, limited to upstream atime.
// No secure storage, no control socket, no caller-provided time or data.
#include <signal.h>
#include <stdbool.h>
#include <string.h>
#include <unistd.h>
#ifdef PDX_NOTIFY
#include "notify.h"
#endif
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#undef MSGD
#include "time_msg.h"
int smci_dispatch(void *,size_t);
typedef struct qcomtee_object Obj;
typedef struct qcomtee_param Param;
static Obj cb,*mem;
static volatile sig_atomic_t stop;
static void terminate(int sig){(void)sig; stop=1;}
static Param input(void *v,size_t n){return (Param){.attr=QCOMTEE_UBUF_INPUT,.ubuf={v,n}};}
static Param pass(Obj *v){return (Param){.attr=QCOMTEE_OBJREF_INPUT,.object=v};}
static Param output(void){return (Param){.attr=QCOMTEE_OBJREF_OUTPUT};}
static int request(Obj *o,unsigned op,Param *p,int n){
    qcomtee_result_t r=UINT32_MAX;
    return qcomtee_object_invoke(o,op,p,n,&r) || r;
}
static int supported(qcomtee_op_t op){return op<=1 || op==QCOMTEE_OBJREF_OP_RELEASE;}
static qcomtee_result_t dispatch(Obj *obj,qcomtee_op_t op,Param *p,int n){
    static uint32_t is64=1;
    if(obj!=&cb)return 2;
    if(op==1 && n==0)return 0;
    if(op || n!=6 || p[0].attr!=QCOMTEE_UBUF_OUTPUT ||
       p[1].attr!=QCOMTEE_UBUF_OUTPUT || p[1].ubuf.size<4)return 2;
    for(int i=2;i<6;i++)if(p[i].attr!=QCOMTEE_OBJREF_OUTPUT)return 2;
    if(!mem || qcomtee_memory_object_size(mem)<TIME_SERVICE_BUF_LEN)return 2;
    int rc=smci_dispatch(qcomtee_memory_object_addr(mem),TIME_SERVICE_BUF_LEN);
    p[0].ubuf.addr=NULL;p[0].ubuf.size=0;
    p[1].ubuf.addr=&is64;p[1].ubuf.size=4;
    for(int i=2;i<6;i++)p[i].object=NULL;
    fputs(rc?"FAIL\n":"TIME\n",stderr);
    return rc?2:0;
}
static void release(Obj *obj){
    (void)obj;
    if(mem){qcomtee_memory_object_release(mem);mem=NULL;}
}
static struct qcomtee_object_ops ops={.release=release,.dispatch=dispatch,.supported=supported};
int main(int argc,char **argv){
    (void)argv;
    const struct rlimit limit={0,0};
    if(argc!=1 || getuid() || geteuid() || setrlimit(RLIMIT_CORE,&limit) ||
       prctl(PR_SET_DUMPABLE,0) || prctl(PR_SET_NO_NEW_PRIVS,1,0,0,0) ||
       close_range(3,~0U,0))return 2;
    struct sigaction act={.sa_handler=terminate};
    sigemptyset(&act.sa_mask);
    sigaction(SIGTERM,&act,NULL);sigaction(SIGALRM,&act,NULL);
#ifndef PDX_NOTIFY
    alarm(10);
#endif
    Obj *root=qcomtee_object_root_init("/dev/tee0",ioctl,NULL,NULL), *env=NULL,*manager=NULL;
    if(!root)return 3;
    int rc=4;
    bool initialized=false;
    unsigned char id[]={0xa2,1,0,3,0x69,'e','g','i','s','-','w','a','l','l'};
    Param reg[]={input(id,sizeof id),output()};
    if(request(root,1,reg,2) || !(env=reg[1].object))goto out;
    uint32_t service=87;
    Param open[]={input(&service,sizeof service),output()};
    if(request(env,0,open,2) || !(manager=open[1].object))goto out;
    if(qcomtee_object_cb_init(&cb,&ops,root))goto out;
    initialized=true;
    if(qcomtee_memory_object_alloc(TIME_SERVICE_BUF_LEN,root,&mem) || !mem)goto out;
    memset(qcomtee_memory_object_addr(mem),0,TIME_SERVICE_BUF_LEN);
    uint32_t atime=TIME_SERVICE_ID;
    Param args[]={input(&atime,sizeof atime),pass(&cb),pass(mem)};
    if(qcomtee_object_refs_inc(&cb))goto out;
    qcomtee_result_t status=UINT32_MAX;
    int err=qcomtee_object_invoke(manager,0,args,3,&status);
    if(err)qcomtee_object_refs_dec(&cb);
    if(err || status)goto out;
#ifdef PDX_NOTIFY
    if(notify_ready())goto out;
#else
    fputs("READY\n",stderr);
#endif
    while(!stop && !qcomtee_object_process_one(root)){}
    rc=stop?0:5;
out:
    if(manager)qcomtee_object_refs_dec(manager);
    if(initialized)qcomtee_object_refs_dec(&cb);
    if(env)qcomtee_object_refs_dec(env);
    qcomtee_object_refs_dec(root);
    return rc;
}
