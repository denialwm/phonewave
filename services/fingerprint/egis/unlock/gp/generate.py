from pathlib import Path
import sys

src, out = map(Path, sys.argv[1:])
s = (src / "goodix-storage.h").read_text()


def cut(a, b, new=""):
    global s
    assert s.count(a) == 1 and s.count(b) == 1, (a, b)
    s = s[: s.index(a)] + new + s[s.index(b) :]


def edit(a, b):
    global s
    assert s.count(a) == 1, a
    s = s.replace(a, b)


# The main service only includes GPFS. Drop the unused standalone FS listener.
edit('#include "fs_msg.h"', "")
cut("static int storage_fd(", "static int storage_unlink(")
cut("static int storage_fs(", "static int storage_backup(")
cut("static qcomtee_result_t storage_dispatch(", "static int storage_open_dir(")
s = s[: s.index("static int storage_start(")]
s = s.replace("[80]", "[TZ_CM_MAX_NAME_LEN]")
cut(
    "    size_t n=strlen(GOODIX_TEMPLATE_ROOT);",
    "static int storage_check(",
    """    if (egis_name(path,name)>0) return 1;
    errno=EACCES;
    return -1;
}
static void storage_log(uint32_t id,uint32_t cmd,const char *path)
{
    (void)id;(void)path;(void)cmd;
}
""",
)
edit("static int storage_name(", '#include "names.h"\nstatic int storage_name(')
edit(
    "if (where && st.st_nlink!=1)",
    "if (where && (st.st_nlink!=1 || st.st_uid!=geteuid() || (st.st_mode&077)))",
)
(out / "goodix-storage.h").write_text(s)
s = (src / "secure-storage-service.c").read_text()
edit("char name[80];", "char name[TZ_CM_MAX_NAME_LEN];")
(out / "service.c").write_text(s)
