/* SPDX-License-Identifier: LGPL-2.1-or-later */
static int gp_name(const char *path,char name[80])
{
    const char prefix[]="/denial-fingerprint/uff/";
    /* The OnePlus 15's TA keeps its sensor state here and rebuilds it when
     * missing; it is not calibration. */
    static const char *const cache[]={"cali_0_0.so","cali_0_1.so","cali_0_2.so","cali_0_3.so",
        "cali_2.so","cali_3.so","cali_4.so","sys_cached_params_0.so","sys_cached_f_params_0.so"};
    const char cache_prefix[]="/data/vendor/persist/data/";
    if (memchr(path,0,256) && !strncmp(path,cache_prefix,sizeof(cache_prefix)-1))
        for (size_t i=0;i<sizeof(cache)/sizeof(cache[0]);i++)
            if (!strcmp(path+sizeof(cache_prefix)-1,cache[i])) {snprintf(name,80,"cache-%s",cache[i]);return 0;}
    if (!memchr(path,0,256) || strncmp(path,prefix,sizeof(prefix)-1)) {errno=EACCES;return -1;}
    const char *id=path+sizeof(prefix)-1;
    if (!strcmp(id,"global_finger.db") || !strcmp(id,"global_finger.db.bak") || !strcmp(id,"global_finger.db.bak.bak")) {
        snprintf(name,80,"uff-%s",id);return 0;
    }
    const char *p=id;uint64_t number=0;
    while (*p>='0' && *p<='9') {
        number=number*10+*p++-'0';
        if (number>UINT32_MAX || p-id>10) {errno=EACCES;return -1;}
    }
    if (!number || id[0]=='0' || (*p && strcmp(p,".bak") && strcmp(p,".bak.bak"))) {errno=EACCES;return -1;}
    snprintf(name,80,"uff-template-%s",id);return 0;
}
