// SPDX-License-Identifier: LGPL-2.1-or-later
// QTEE virtual filenames only. No Android or client-provided filesystem paths
// are opened. One preopened Egis directory private to this device.
#define EGIS_ROOT "/data/vendor_de/0/fpdata/"
static int egis_name(const char *path, char name[TZ_CM_MAX_NAME_LEN])
{
    size_t len=strnlen(path,TZ_CM_MAX_NAME_LEN);
    const size_t root=sizeof(EGIS_ROOT)-1;
    if (len==TZ_CM_MAX_NAME_LEN || len<=root || memcmp(path,EGIS_ROOT,root)) return -1;
    const char *base=path+root;
    size_t n=len-root,start=0;
    // Encode a hierarchy as one component. '@' cannot occur in the input.
    for (size_t i=0;i<=n;i++) {
        unsigned char c=base[i];
        if (!c || c=='/') {
            if (i==start || (i-start==1 && base[start]=='.') ||
                (i-start==2 && base[start]=='.' && base[start+1]=='.')) return -1;
            start=i+1;
            name[i]=c?'@':0;
        } else {
            if (!((c>='A'&&c<='Z') || (c>='a'&&c<='z') ||
                (c>='0'&&c<='9') || c=='.' || c=='_' || c=='-'))return -1;
            name[i]=c;
        }
    }
    if(name[0]=='.')return -1;
    return 1;
}
