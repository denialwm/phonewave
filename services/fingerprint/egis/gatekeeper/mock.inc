// SPDX-License-Identifier: LGPL-2.1-or-later
// Host test. A private fake transport is linked instead of any TEE library.
static struct qcomtee_object mock_app;
static unsigned failure, calls;
int qcomtee_object_invoke(struct qcomtee_object *app,qcomtee_op_t op,
                          struct qcomtee_param *p,int count,qcomtee_result_t *service)
{
    assert(app==&mock_app && op==0 && count==10);
    for(int i=0;i<4;i++)assert(p[i].attr==QCOMTEE_UBUF_INPUT);
    for(int i=4;i<6;i++)assert(p[i].attr==QCOMTEE_UBUF_OUTPUT);
    for(int i=6;i<10;i++)assert(p[i].attr==QCOMTEE_OBJREF_INPUT && !p[i].object);
    assert(p[0].ubuf.size==p[4].ubuf.size && p[0].ubuf.addr!=p[4].ubuf.addr);
    assert(p[1].ubuf.addr==p[5].ubuf.addr && p[1].ubuf.size==p[5].ubuf.size);
    assert(p[2].ubuf.size==16 && p[3].ubuf.size==4);
    uint32_t zero[4]={0};
    assert(!memcmp(p[2].ubuf.addr,zero,sizeof(zero)) && le32_get(p[3].ubuf.addr)==1);
    calls++;
    *service=0;
    if(failure) {
        memset(p[5].ubuf.addr,0xa5,p[5].ubuf.size);
        if(failure==1)return -1;
        if(failure==2)*service=1;
        if(failure==3)p[5].ubuf.size++;
        if(failure==4)p[5].ubuf.size=7;
        if(failure==5)p[4].ubuf.size++;
        return 0;
    }
    assert(p[0].ubuf.size<=sizeof(sent) && answer_size<=p[5].ubuf.size);
    memcpy(sent,p[0].ubuf.addr,p[0].ubuf.size);
    sent_size=p[0].ubuf.size;
    memcpy(p[5].ubuf.addr,answer,answer_size);
    p[5].ubuf.size=answer_size;
    return 0;
}
static void transport_errors(struct gatekeeper_backend *b)
{
    uint8_t request[5]={0};
    uint8_t reply[QSEECOM_GK_REPLY_CAP]={0};
    size_t size=sizeof(reply);
    assert(sony_exchange(b,request,5,reply,&size)==-EPERM && !calls);
    le32_put(request,QSEECOM_GK_VERIFY);
    assert(sony_exchange(b,request,4,reply,&size)==-EINVAL && !calls);
    for(failure=1;failure<=5;failure++) {
        size=sizeof(reply);
        assert(sony_exchange(b,request,sizeof(request),reply,&size)<0);
        assert(!size && calls==failure);
        for(size_t i=0;i<sizeof(reply);i++)assert(!reply[i]);
    }
    failure=0;
}
