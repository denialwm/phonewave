/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Native NX809J Goodix diagnostics. No Android libraries are loaded.
 * These operations provide no filesystem callbacks or template commands.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/qcom_qseecom.h>
#include <linux/tee_fp.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#include "keymaster-shared-secret.h"
#include "keymaster-wrapped-key.h"
#include "keymaster-qti.h"

/* The trusted app's packet header: the NX809J's 32 bytes by default. */
#ifndef GOODIX_HEADER_SIZE
#define GOODIX_HEADER_SIZE 32
#endif
/* The signed trusted app name registered with QSEECom: goodixfp64 by default. */
#ifndef GOODIX_TA_NAME
#define GOODIX_TA_NAME "goodixfp64"
#endif
/* Total size of FingerprintCore::setAuthTokenKey (1000/10) packet: stock G7
 * CaEntry::startTap sends 0x1b0 bytes (48-byte header + 256-byte Keymaster
 * reply + 128-byte tail); earlier apps send header + 256 bytes. */
#ifndef GOODIX_AUTH_PACKET_SIZE
#ifdef GOODIX_ENVELOPE_32
#define GOODIX_AUTH_PACKET_SIZE 0x1b0u
#else
#define GOODIX_AUTH_PACKET_SIZE (GOODIX_HEADER_SIZE + 256u)
#endif
#endif

static struct qcomtee_param in(void *p, size_t n)
{ return (struct qcomtee_param){.attr=QCOMTEE_UBUF_INPUT,.ubuf={p,n}}; }
static struct qcomtee_param out(void *p, size_t n)
{ return (struct qcomtee_param){.attr=QCOMTEE_UBUF_OUTPUT,.ubuf={p,n}}; }
static struct qcomtee_param obj(struct qcomtee_object *p)
{ return (struct qcomtee_param){.attr=QCOMTEE_OBJREF_INPUT,.object=p}; }
static struct qcomtee_param newobj(void)
{ return (struct qcomtee_param){.attr=QCOMTEE_OBJREF_OUTPUT}; }
static int tee_call(int fd, unsigned long op, ...)
{
    va_list ap; va_start(ap,op); void *p=va_arg(ap,void *); va_end(ap);
#ifdef GOODIX_PROBE_LIBRARY
    int old; pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, &old);
    int ret = ioctl(fd, op, p), saved = errno;
    pthread_setcanceltype(old, NULL); errno = saved;
    return ret;
#else
    return ioctl(fd,op,p);
#endif
}
static int invoke(struct qcomtee_object *o, const char *name, uint32_t op,
                  struct qcomtee_param *p, int count)
{
    qcomtee_result_t result=UINT32_MAX;
    int ret=qcomtee_object_invoke(o,op,p,count,&result);
    fprintf(stderr,"%s: transport=%d service=%d\n",name,ret,(int32_t)result);
    return ret ? -1 : (int32_t)result;
}
/* Any phone whose kernel bound the shared TEE sensor driver; the Goodix app
 * itself tells whether the sensor is its own. */
static int identity(void)
{
    struct stat driver;
    return !stat("/sys/bus/platform/drivers/tee-fp",&driver) && S_ISDIR(driver.st_mode) ? 0:-1;
}
static struct qcomtee_object *load(struct qcomtee_object *root,
                                  struct qcomtee_object *loader, const char *path)
{
    struct qcomtee_object *memory=NULL,*app=NULL;
    struct stat st;
    int fd=open(path,O_RDONLY|O_CLOEXEC|O_NOFOLLOW);
    if (fd<0) { perror(path); return NULL; }
    if (fstat(fd,&st) || !S_ISREG(st.st_mode) || st.st_size<64 || st.st_size>32*1024*1024)
        goto done;
    size_t size=(size_t)st.st_size,offset=0;
    if (qcomtee_memory_object_alloc(size,root,&memory)) goto done;
    unsigned char *bytes=qcomtee_memory_object_addr(memory);
    while (offset<size) {
        ssize_t n=read(fd,bytes+offset,size-offset);
        if (n<0 && errno==EINTR) continue;
        if (n<=0) goto done;
        offset+=(size_t)n;
    }
    if (memcmp(bytes,"\177ELF\002\001",6)) goto done;
    char name[]=GOODIX_TA_NAME;
    struct qcomtee_param p[]={in(name,sizeof(name)-1),obj(memory),newobj()};
    if (!invoke(loader,"load " GOODIX_TA_NAME,0,p,3)) app=p[2].object;
 done:
    if (memory) qcomtee_memory_object_release(memory);
    close(fd);
    return app;
}
#ifndef GOODIX_PROBE_LIBRARY
static void version_string(const char *label,const unsigned char *p,size_t n)
{
    printf("%s: ",label);
    for (size_t i=0;i<n && p[i];i++) {
        unsigned char c=p[i];
        if (c>=32 && c<=126) putchar(c); else printf("\\x%02x",c);
    }
    putchar('\n');
}
#endif
static int command_with_carveout(struct qcomtee_object *root,struct qcomtee_object *app,
                                 struct qcomtee_object *shared_carveout,
                                 uint32_t *packet,size_t size)
{
    struct qcomtee_object *memory=NULL;
#ifdef GOODIX_ENVELOPE_32
    struct qcomtee_object *carveout=shared_carveout;
    bool owned_carveout=false;
#else
    (void)shared_carveout;
#endif
    uint32_t request[16]={0},request_out[16]={0},response[16]={0};
    int ret=-1;
    if (size<(size_t)GOODIX_HEADER_SIZE || size>4096 || size%4) return -1;
#ifdef GOODIX_ENVELOPE_32
    size_t alloc_size = 4u * 1024u * 1024u + 4096u;
#else
    size_t alloc_size = 4096u;
#endif
    if (qcomtee_memory_object_alloc(alloc_size,root,&memory)) return -1;
    void *mapping=qcomtee_memory_object_addr(memory);
    memset(mapping,0,4096);memcpy(mapping,packet,size);
#ifdef GOODIX_ENVELOPE_32
    if (!carveout) {
        if (qcomtee_memory_object_alloc(alloc_size,root,&carveout)) goto done;
        memset(qcomtee_memory_object_addr(carveout),0,4u * 1024u * 1024u);
        owned_carveout=true;
    }
    /* G7 / Delmar TA (QSEECom_send_modified_cmd, 32-bit addresses at +0x00 and +0x20). */
    uint32_t offsets[4]={0x00u,0x20u,0,0},is64=0;
    request[1]=(uint32_t)size;request[2]=1;request[9]=4u * 1024u * 1024u;
    struct timespec ts;struct tm date;
    if (clock_gettime(CLOCK_REALTIME,&ts) || !localtime_r(&ts.tv_sec,&date)) goto done;
    uint64_t ms=((uint64_t)(date.tm_hour*60+date.tm_min)*60+(uint64_t)date.tm_sec)*1000u+
        (uint64_t)(ts.tv_nsec/1000000);
    memcpy(request+4,&ms,sizeof(ms));
    struct qcomtee_param p[]={in(request,64),in(response,64),in(offsets,16),in(&is64,4),
        out(request_out,64),out(response,64),obj(memory),obj(carveout),obj(NULL),obj(NULL)};
#else
    /* IQSEEComCompatApp's architecture argument must select ELF64.
     * A zero here returns service error 1 on this signed application. */
    uint32_t offsets[4]={0,0,0,0},is64=1;
    request[2]=(uint32_t)size;request[3]=1;
    uint64_t ms=(uint64_t)time(NULL)*1000;
    memcpy(request+4,&ms,sizeof(ms));
    struct qcomtee_param p[]={in(request,64),in(response,64),in(offsets,16),in(&is64,4),
        out(request_out,64),out(response,64),obj(memory),obj(NULL),obj(NULL),obj(NULL)};
#endif
    printf("Goodix target=%u command=%u bytes=%zu\n",packet[1],packet[2],size);
    if (invoke(app,"Goodix command",0,p,10)) goto done;
    if (p[5].ubuf.size<32) { fputs("Short response envelope\n",stderr); goto done; }
    memcpy(packet,mapping,size);
    printf("Goodix envelope_status=%d packet_status=%d\n",(int32_t)response[7],(int32_t)packet[3]);
    ret=response[7] ? (int32_t)response[7]:(int32_t)packet[3];
 done:
    explicit_bzero(mapping,4096);
    qcomtee_memory_object_release(memory);
#ifdef GOODIX_ENVELOPE_32
    if (owned_carveout && carveout) {
        explicit_bzero(qcomtee_memory_object_addr(carveout),4u * 1024u * 1024u);
        qcomtee_memory_object_release(carveout);
    }
#endif
    return ret;
}
#ifndef GOODIX_PROBE_LIBRARY
static int command(struct qcomtee_object *root,struct qcomtee_object *app,
                   uint32_t *packet,size_t size)
{
    return command_with_carveout(root,app,NULL,packet,size);
}
#endif
#ifndef GOODIX_PROBE_LIBRARY
static int version(struct qcomtee_object *root,struct qcomtee_object *app)
{
    /* UsDebugTools::getVersion: target 1010, command 105, 496 bytes. */
    uint32_t packet[0x1f0/4]={0,1010,105};
    if (command(root,app,packet,sizeof(packet))) return 1;
    const unsigned char *b=(const unsigned char *)packet;
    /* Labels and offsets from UsDebugTools::getVersion in the stock HAL. */
    version_string("algorithm",b+0x20,0x40);
    version_string("preprocess",b+0x60,0x40);
    version_string("factory",b+0xe0,0x40);
    version_string("TEE",b+0x120,0x48);
    version_string("TA",b+0x168,0x40);
    version_string("package",b+0x1a8,0x40);
    printf("chip_id=%#x sensor_version=%#x\n",packet[0x1e8/4],packet[0x1ec/4]);
    /* Zero statuses alone are insufficient: require a returned version. */
    if (!memchr(b+0xe0,0,0x40) || !b[0xe0]) {
        fputs("Missing or unterminated factory version\n",stderr);
        return 1;
    }
    return 0;
}
static int identify(struct qcomtee_object *root,struct qcomtee_object *app)
{
    /* SensorDetector::detectSensor: the last 16 bytes are gf_sensor_info.
     * Do not guess its fields until the hardware response is established.
     */
    uint32_t packet[0x30/4]={0,1002,1};
    if (command(root,app,packet,sizeof(packet))) return 1;
    printf("Goodix sensor_info=%08x %08x %08x %08x\n",
           packet[8],packet[9],packet[10],packet[11]);
    if (!(packet[8]|packet[9]|packet[10]|packet[11])) {
        fputs("Empty sensor identification\n",stderr);
        return 1;
    }
    return 0;
}
#endif
/* Keymaster takes plain buffers, not the Goodix envelope. */
static int keymaster_exchange(void *context, const void *request,
                              size_t request_size, void *response,
                              size_t *response_size)
{
    unsigned char request_out[KEYMASTER_REQUEST_CAPACITY] = {0};
    uint32_t offsets[4] = {0}, is64 = 1;
    if (request_size > sizeof(request_out) || *response_size > KEYMASTER_REPLY_CAPACITY)
        return -EMSGSIZE;
    struct qcomtee_param p[] = {
        in((void *)request, request_size), in(response, *response_size),
        in(offsets, sizeof(offsets)), in(&is64, sizeof(is64)),
        out(request_out, request_size), out(response, *response_size),
        obj(NULL), obj(NULL), obj(NULL), obj(NULL)
    };
    int ret = invoke(context, "Keymaster command", 0, p, 10);
    *response_size = p[5].ubuf.size;
    explicit_bzero(request_out, sizeof(request_out));
    return ret;
}

static struct qcomtee_object *borrow_keymaster(struct qcomtee_object *loader)
{
    char name[] = "keymaster64";
    uint32_t architecture = 0;
    struct qcomtee_param find[] = {in(name, sizeof(name) - 1),
                                   out(&architecture, sizeof(architecture)), newobj()};
    if (invoke(loader, "lookup keymaster64", 2, find, 3)) return NULL;
    struct qcomtee_object *app = find[2].object;
    if (architecture == 2) return app;
    fputs("Expected ELF64 Keymaster service\n", stderr);
    qcomtee_object_refs_dec(app);
    return NULL;
}

static void keymaster_result(int status, const struct keymaster_agreement_result *result)
{
    printf("Keymaster stage=%s result=%d exchange=%d keymint=%d already_ready=%u\n",
           result->stage, status, result->exchange_status, result->keymint_status,
           (unsigned)result->already_ready);
}

#ifndef GOODIX_PROBE_LIBRARY
static int keymaster(struct qcomtee_object *loader, int agree)
{
    struct qcomtee_object *app = borrow_keymaster(loader);
    if (!app) return 1;
    struct keymaster_agreement_result result;
    int status = agree ? keymaster_shared_secret_agree_single_tee(keymaster_exchange, app, &result)
                       : keymaster_shared_secret_ready(keymaster_exchange, app, &result);
    keymaster_result(status, &result);
    if (!status) puts("Keymaster shared-secret signing is ready");
    /* The app was borrowed by lookup. Never unload it. */
    qcomtee_object_refs_dec(app);
    return status ? 1 : 0;
}

#endif
struct qseecom_keymaster {
    int fd;
    uint32_t app_id;
};

static int qseecom_keymaster_open(struct qseecom_keymaster *q)
{
    q->fd = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC);
    if (q->fd < 0) return -errno;
    struct qcom_qseecom_lookup lk = {0};
    static const char name[] = "keymaster64";
    memcpy(lk.name, name, sizeof(name));
    if (ioctl(q->fd, QCOM_QSEECOM_IOC_LOOKUP, &lk) < 0 || !lk.app_id) {
        int err = errno ? -errno : -ENOENT;
        close(q->fd);
        q->fd = -1;
        return err;
    }
    q->app_id = lk.app_id;
    return 0;
}

static int qseecom_keymaster_exchange(void *context, const void *request,
                                      size_t request_size, void *response,
                                      size_t *response_size)
{
    struct qseecom_keymaster *q = context;
    if (request_size > KEYMASTER_REQUEST_CAPACITY ||
        *response_size > KEYMASTER_REPLY_CAPACITY)
        return -EMSGSIZE;
    struct qcom_qseecom_send send = {
        .app_id = q->app_id,
        .req_len = (uint32_t)request_size,
        .rsp_len = (uint32_t)*response_size,
        .req_ptr = (uintptr_t)request,
        .rsp_ptr = (uintptr_t)response,
    };
    if (ioctl(q->fd, QCOM_QSEECOM_IOC_SEND, &send) < 0) return -errno;
    return 0;
}

static int authentication_setup_with_carveout(struct qcomtee_object *root,
                                              struct qcomtee_object *loader,
                                              struct qcomtee_object *goodix,
                                              struct qcomtee_object *carveout)
{
    /* Goodix must already be loaded: the wrapper resolves the recipient TA.
     * Hold that app through delivery, using the real probe identity. */
    uint8_t reply[KEYMASTER_WRAPPED_KEY_SIZE] = {0};
    /* The key follows the app's packet header: 32 bytes, 28 in the optical SZ
     * app, or 48 in the optical G7 app (0x1b0 total packet size). */
    uint32_t packet[GOODIX_AUTH_PACKET_SIZE / 4] = {0, 1000, 10};
    struct qcomtee_object *km = borrow_keymaster(loader);
    struct qseecom_keymaster qkm = {.fd = -1};
    keymaster_exchange_fn exchange = NULL;
    void *km_ctx = NULL;
    int status = -1;

    if (km) {
        exchange = keymaster_exchange;
        km_ctx = km;
        struct keymaster_agreement_result agreement;
        status = keymaster_shared_secret_agree_single_tee(exchange, km_ctx, &agreement);
        keymaster_result(status, &agreement);
        /* Not OneKeyMint at all: Qualcomm's numbered dialect (keymaster-qti.h). */
        if (status == -EPROTO && !agreement.exchange_status &&
            !strcmp(agreement.stage, "check readiness")) {
            status = keymaster_qti_shared_secret(exchange, km_ctx);
            printf("Keymaster Qualcomm dialect agreement: result=%d\n", status);
        }
        if (status) goto done;
        struct keymaster_wrapped_key_result wrapped;
        status = keymaster_fingerprint_wrapped_key(exchange, km_ctx, reply, &wrapped);
        printf("Fingerprint wrapped key: result=%d exchange=%d status=%d offset=%u length=%u\n",
               status, wrapped.exchange_status, wrapped.status, wrapped.offset, wrapped.length);
        if (status) goto done;
    } else if (!qseecom_keymaster_open(&qkm)) {
        /* Legacy QSEECOM keymaster64 (SM8350/SM8450) over /dev/qseecom_app. */
        exchange = qseecom_keymaster_exchange;
        km_ctx = &qkm;
        struct keymaster_wrapped_key_result wrapped;
        status = keymaster_fingerprint_wrapped_key(exchange, km_ctx, reply, &wrapped);
        if (status) {
            int agree = keymaster_qti_shared_secret(exchange, km_ctx);
            printf("QSEECOM Keymaster Qualcomm dialect agreement: result=%d\n", agree);
            if (!agree)
                status = keymaster_fingerprint_wrapped_key(exchange, km_ctx, reply, &wrapped);
        }
        printf("Fingerprint wrapped key (QSEECOM): result=%d exchange=%d status=%d offset=%u length=%u\n",
               status, wrapped.exchange_status, wrapped.status, wrapped.offset, wrapped.length);
        if (status) goto done;
    } else {
        fprintf(stderr, "Keymaster unavailable over both QTEE MinkIPC and /dev/qseecom_app\n");
        goto done;
    }

    memcpy((uint8_t *)packet + GOODIX_HEADER_SIZE, reply, sizeof(reply));
    explicit_bzero(reply, sizeof(reply));
    status = command_with_carveout(root, goodix, carveout, packet, sizeof(packet));
    if (!status) puts("Goodix authentication-key setup accepted");
 done:
    explicit_bzero(reply, sizeof(reply));
    explicit_bzero(packet, sizeof(packet));
    if (km) qcomtee_object_refs_dec(km);
    if (qkm.fd >= 0) close(qkm.fd);
    return status ? 1 : 0;
}

#ifndef GOODIX_PROBE_LIBRARY
static int authentication_setup(struct qcomtee_object *root,
                                struct qcomtee_object *loader,
                                struct qcomtee_object *goodix)
{
    return authentication_setup_with_carveout(root, loader, goodix, NULL);
}
#endif

#ifndef GOODIX_PROBE_LIBRARY
int main(int argc,char **argv)
{
    int transport=argc==2 && !strcmp(argv[1],"--transport");
    int km_status=argc==2 && !strcmp(argv[1],"--keymaster-status");
    int km_agree=argc==2 && !strcmp(argv[1],"--keymaster-agree");
    int load_only=argc==3 && !strcmp(argv[1],"--load");
    int query=argc==3 && !strcmp(argv[1],"--version");
    int detect=argc==3 && !strcmp(argv[1],"--identify");
    int auth=argc==3 && !strcmp(argv[1],"--auth-setup");
    if (!transport && !load_only && !query && !detect && !auth && !km_status && !km_agree) {
        fprintf(stderr,"Usage: %s --transport | --keymaster-status | --keymaster-agree | --auth-setup goodixfp64.elf | --load goodixfp64.elf | --version goodixfp64.elf | --identify goodixfp64.elf\n",argv[0]);
        return 2;
    }
    if (identity()) { fputs("No TEE fingerprint driver\n",stderr); return 1; }
    setvbuf(stdout,NULL,_IONBF,0);
    int ret=1,control=-1;
    struct qcomtee_object *root=NULL,*env=NULL,*loader=NULL,*app=NULL;
    root=qcomtee_object_root_init("/dev/tee0",tee_call,NULL,NULL);
    if (!root) goto done;
    uint32_t uid=geteuid();
    unsigned char credentials[]={0xa2,1,0x1a,uid>>24,uid>>16,uid>>8,uid,3,0x6c,
        'g','o','o','d','i','x','-','p','r','o','b','e'};
    struct qcomtee_param reg[]={in(credentials,sizeof(credentials)),newobj()};
    if (invoke(root,"registerLegacy",1,reg,2)) goto done;
    env=reg[1].object;
    uint32_t id=122;
    struct qcomtee_param open_args[]={in(&id,4),newobj()};
    if (invoke(env,"open IQSEEComCompatAppLoader",0,open_args,2)) goto done;
    loader=open_args[1].object;
    if (km_status || km_agree) { ret=keymaster(loader,km_agree); goto done; }
    char name[]=GOODIX_TA_NAME; uint32_t arch=0;
    struct qcomtee_param find[]={in(name,sizeof(name)-1),out(&arch,4),newobj()};
    int status=invoke(loader,"lookup " GOODIX_TA_NAME,2,find,3);
    if (!status) {
        printf("%s already loaded, ELF class=%u\n",GOODIX_TA_NAME,arch);
        qcomtee_object_refs_dec(find[2].object);
        if (!transport) { fputs("Existing fingerprint session; refusing to change it\n",stderr); goto done; }
    } else if (status==23) printf("%s not loaded\n",GOODIX_TA_NAME);
    else goto done;
    if (transport) { ret=0; goto done; }
    if (detect) {
        control=open("/dev/tee_fp",O_RDWR|O_CLOEXEC|O_NOFOLLOW);
        if (control<0) { perror("Goodix control"); goto done; }
        struct tee_fp_state state;
        if (ioctl(control,TEE_FP_IOC_GET_STATE,&state) || state.version!=1 || state.powered) {
            fputs("Expected idle Goodix native control interface v1\n",stderr); goto done;
        }
        if (ioctl(control,TEE_FP_IOC_ENABLE_POWER)) { perror("Goodix power on"); goto done; }
    }
    app=load(root,loader,argv[2]);
    if (!app) goto done;
    ret=auth ? authentication_setup(root,loader,app):detect ? identify(root,app):query ? version(root,app):0;
    if (invoke(app,"unload owned goodixfp64",2,NULL,0)) ret=1;
 done:
    if (app) qcomtee_object_refs_dec(app);
    if (control>=0) {
        if (ioctl(control,TEE_FP_IOC_DISABLE_POWER)) { perror("Goodix power off"); ret=1; }
        close(control);
    }
    if (loader) qcomtee_object_refs_dec(loader);
    if (env) qcomtee_object_refs_dec(env);
    if (root) qcomtee_object_refs_dec(root);
    return ret;
}

#endif
