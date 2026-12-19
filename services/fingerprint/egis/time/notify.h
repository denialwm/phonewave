// SPDX-License-Identifier: LGPL-2.1-or-later
#include <stddef.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <sys/un.h>
static int notify_ready(void) {
    const char *p=getenv("NOTIFY_SOCKET");
    struct sockaddr_un dst={.sun_family=AF_UNIX};
    if(!p || (*p!='/' && *p!='@') || strlen(p)>=sizeof dst.sun_path)return -1;
    size_t n=strlen(p);
    memcpy(dst.sun_path,p,n);
    if(*p=='@')dst.sun_path[0]=0;
    int fd=socket(AF_UNIX,SOCK_DGRAM|SOCK_CLOEXEC,0);
    if(fd<0)return -1;
    int ok=sendto(fd,"READY=1",7,MSG_NOSIGNAL,(struct sockaddr*)&dst,
                  offsetof(struct sockaddr_un,sun_path)+n)==7;
    close(fd);
    return ok?0:-1;
}
