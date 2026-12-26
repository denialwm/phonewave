// SPDX-License-Identifier: MIT
// Xperia modem adapter. Read-only, private, no exported data.
#include <endian.h>
#include <errno.h>
#include <linux/qrtr.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

extern int *__errno(void);
static int publish(unsigned int service)
{
    struct sockaddr_qrtr ns = {.sq_family = AF_QIPCRTR, .sq_node = 1, .sq_port = QRTR_PORT_CTRL};
    struct qrtr_ctrl_pkt msg = { .cmd = htole32(QRTR_TYPE_NEW_SERVER) };
    int fd = socket(AF_QIPCRTR, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return -1;
    msg.server.service = htole32(service);
    msg.server.instance = htole32(1); // v1, instance 0
    if (sendto(fd, &msg, sizeof(msg), 0, (void *)&ns, sizeof(ns)) != sizeof(msg)) {
        close(fd);
        return -1;
    }
    return fd;
}

extern int miscta_get_unit_size(unsigned, unsigned *);
extern int miscta_read_unit(unsigned, void *, unsigned *);
#include "allow.h"

#define UNIT_MAX 4096

// Sony's MiscTA IDL uses TLV 1 for the service result, and optional TLV 16
// for a 32-bit size (message 1) or a length-prefixed byte string (message 2).
// Only forward actual factory responses to the local modem. No write API.
static int factory(unsigned id, unsigned msg, uint8_t *res)
{
    unsigned size=UNIT_MAX, result;
    if (msg==1) result=miscta_get_unit_size(id,&size);
    else result=miscta_read_unit(id,res+19,&size);
    if (result>7 || size>UNIT_MAX) return 0;
    res[7]=1;
    memcpy(res+10,&result,4);
    if (result) return 14;
    res[14]=16;
    uint16_t bytes=(msg==1 ? 4 : size+2);
    memcpy(res+15,&bytes,2);
    if (msg==1) memcpy(res+17,&size,4);
    else memcpy(res+17,&size,2);
    return 17+bytes;
}

// Sony mlog v1 message 1 returns 32-bit status zero. Message 2
// returns the default filter (1) in TLV 1 and zero in TLV 2. This receiver has
// no log sink: only the seven-byte header is ever copied to userspace.
static int mlog_reply(const uint8_t *req, uint8_t *res)
{
    unsigned bytes = req[5] | ((unsigned)req[6] << 8);
    if (req[0] || req[4]) return 0;
    if (req[3] == 1 && bytes >= 14 && bytes <= 0x543) {
        const uint8_t ok[] = {1,4,0,0,0,0,0};
        memcpy(res+7, ok, sizeof(ok));
        return 14;
    }
    if (req[3] == 2 && !bytes) {
        const uint8_t filter[] = {1,4,0,1,0,0,0, 2,4,0,0,0,0,0};
        memcpy(res+7, filter, sizeof(filter));
        return 21;
    }
    return 0;
}

static int answer(int fd, unsigned int service)
{
    struct sockaddr_qrtr peer = {0};
    socklen_t len = sizeof(peer);
    uint8_t req[14];
    // QMI response, standard result TLV: FAILURE, NOT_SUPPORTED.
    uint8_t res[UNIT_MAX+19] = {2,0,0,0,0,7,0, 2,4,0,1,0,94,0};
    // Peek at the header. For MiscTA size/read only, also accept the unit selector.
    ssize_t n = recvfrom(fd, req, 7, MSG_PEEK, (void *)&peer, &len);
    if (n < 0) return *__errno() == EINTR ? 0 : -1;
    int query = n==7 && service==0xe4 && req[0]==0 && req[4]==0 &&
                (req[3]==1 || req[3]==2) && req[5]==7 && req[6]==0;
    n = recvfrom(fd, req, query ? sizeof(req) : 7, 0, (void *)&peer, &len);
    if (len != sizeof(peer) || peer.sq_family != AF_QIPCRTR || peer.sq_node != 0 ||
        peer.sq_port == QRTR_PORT_CTRL || n < 7 ||
        req[0] != 0) return 0;
    int total=14;
    if (service==0xe6 && n==7) {
        int count=mlog_reply(req,res);
        if (count) {
            total=count;
            res[5]=total-7;
        }
    }
    if (query && n==14 && req[7]==1 && req[8]==4 && req[9]==0) {
        uint32_t unit;
        memcpy(&unit,req+10,sizeof(unit));
        if (allowed(le32toh(unit))) {
            int count=factory(le32toh(unit),req[3],res);
            if (count) {
                total=count;
                res[5]=(total-7)&255;
                res[6]=(total-7)>>8;
            }
        }
    }
    memcpy(res+1, req+1, 4);
    (void)sendto(fd,res,total,MSG_DONTWAIT,(void *)&peer,len);
    for (unsigned i=0;i<sizeof(res);i++) ((volatile uint8_t *)res)[i]=0;
    return 0;
}

static int run(int argc, char **argv, char **envp)
{
    (void)argc;(void)argv;(void)envp;
    const unsigned int services[] = {0xe3,0xe4,0xe6};
    struct pollfd fds[3] = {0};
    for (int i = 0; i < 3; i++) {
        fds[i].fd = publish(services[i]);
        if (fds[i].fd < 0) {perror("publish");return EXIT_FAILURE;}
        fds[i].events = POLLIN;
    }
    for (;;) {
        if (poll(fds, 3, -1) < 0) {
            if (*__errno() == EINTR) continue;
            return EXIT_FAILURE;
        }
        for (int i=0; i<3; i++) {
            if (fds[i].revents & (POLLERR|POLLHUP|POLLNVAL)) return EXIT_FAILURE;
            if ((fds[i].revents & POLLIN) && answer(fds[i].fd,services[i])<0)
                return EXIT_FAILURE;
        }
    }
}
extern void __libc_init(void *,void*,int(*)(int,char**,char**),void*);
__attribute__((used)) static void entry(void* arg){
    static void *arrays[8];
    __libc_init(arg,0,run,arrays);
}
asm(".global _start\n_start:\nmov x0,sp\nb entry\n");
