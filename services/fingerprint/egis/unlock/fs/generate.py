from pathlib import Path
import sys

src, out = map(Path, sys.argv[1:])
s = (src / "goodix-storage.h").read_text()


def cut(a, b, new=""):
    global s
    assert s.count(a) == 1 and s.count(b) == 1, (a, b)
    s = s[: s.index(a)] + new + s[s.index(b) :]


s = (
    s[
        : s.index(
            "    explicit_bzero(req,",
            s.index('    if (ret<0) fprintf(stderr,"storage FS'),
        )
    ]
    + """
    explicit_bzero(req,sizeof(req));
    return 0;
}
"""
)
s = s.replace("[80]", "[TZ_CM_MAX_NAME_LEN]").replace(
    '"/data/vendor/goodix/"', "EGIS_ROOT"
)
cut(
    "static int storage_name(",
    "static int storage_check(",
    """#include "names.h"
static int storage_name(const char *path,char name[TZ_CM_MAX_NAME_LEN])
{
    if(egis_name(path,name)>0) return 1;
    errno=EACCES;
    return -1;
}
static void storage_log(uint32_t id,uint32_t cmd,const char *path)
{
    (void)id;(void)cmd;(void)path;
}
""",
)
s = s.replace(
    "if (where && st.st_nlink!=1)",
    "if (where && (st.st_nlink!=1 || st.st_uid!=geteuid() || (st.st_mode&077)))",
)
s = s.replace(
    "if (r->count>sizeof(r->buf) || pos+",
    "if (pos>GOODIX_STORE_LIMIT || r->count>sizeof(r->buf) || pos+",
)
s = s.replace(
    "if (close(fd) && !ret)",
    "if (!ret && s->writable[r->fd-100] && fsync(s->store)) {ret=-1;e=errno;}\n        if (close(fd) && !ret)",
)
(out / "fs-ops.h").write_text(s)
s = (Path(__file__).resolve().parents[2] / "time/wall.c").read_text()
s = s.replace("limited to upstream atime.", "limited to Egis FS.").replace(
    "0x69,'e','g','i','s','-','w','a','l','l'", "0x67,'e','g','i','s','-','f','s'"
)
s = s.replace("TIME_SERVICE", "FILE_SERVICE").replace(
    '#include "time_msg.h"\nint smci_dispatch(void *,size_t);',
    """#include <fcntl.h>
#include <sys/stat.h>
#include <stdlib.h>
#include <errno.h>
#include "fs-ops.h"
static struct goodix_storage files;
""",
)
s = s.replace(
    "    int rc=smci_dispatch(qcomtee_memory_object_addr(mem),FILE_SERVICE_BUF_LEN);",
    """    struct goodix_listener fs={.storage=&files,.id=FILE_SERVICE_ID,.memory=mem,.size=FILE_SERVICE_BUF_LEN};
    int rc=storage_fs(&fs);""",
)
s = s.replace('    fputs(rc?"FAIL\\n":"TIME\\n",stderr);', "")
s = s.replace(
    "    struct sigaction act=",
    """    umask(077);
    files.calibration=-1;
    for(unsigned int i=0;i<8;i++)files.files[i]=-1;
    files.store=open("/var/lib/phonewave-fingerprint/egis-941003",O_RDONLY|O_DIRECTORY|O_CLOEXEC|O_NOFOLLOW);
    struct stat st;
    if(files.store<0 || fstat(files.store,&st) || st.st_uid || (st.st_mode&07777)!=0700)return 12;
    struct sigaction act=""",
)
s = s.replace(
    "    if(err || status)goto out;",
    """    if(err || status)goto out;
    fputs("egis-fs ready\\n",stderr);""",
)
s = s.replace(
    "if(mem){qcomtee_memory_object_release(mem);",
    "if(mem){explicit_bzero(qcomtee_memory_object_addr(mem),FILE_SERVICE_BUF_LEN);qcomtee_memory_object_release(mem);",
)
(out / "fs.c").write_text(s)
