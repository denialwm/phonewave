/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host ASan/UBSan test of the Goodix GF3626 QSEE file service (0x0a), GPFS
 * handler (0x7000), Milan 64-byte header packing, ELF32 check, fid==0 delete
 * rejection, and fids.list persistence failure rollback. Made-up bytes only. */
#include "gf3626-qsee-files.h"
#include "gf3626-qsee-gpfs.h"
#include "gf3626-qsee-proto.h"
#include <stdlib.h>

#define check(x) do { if (!(x)) { \
	fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); exit(1); } } while (0)

static uint8_t b[GF_FS_BUF];
static struct gf3626_qsee_files f;
static char dir[] = "/tmp/gf3626-qsee-files.XXXXXX";

static int32_t fs_name(uint32_t cmd, const char *path, uint32_t flags)
{
	memset(b, 0xa5, sizeof(b));
	gf_fs_put(b, 0, cmd);
	snprintf((char *)b + 4, GF_FS_NAME, "%s", path);
	gf_fs_put(b, 4 + GF_FS_NAME, flags);
	gf3626_qsee_files_serve(&f, b);
	return (int32_t)gf_fs_get(b, 4);
}

static int32_t fs_child(uint32_t cmd, const char *leaf, uint32_t flags)
{
	char path[GF_FS_NAME];
	snprintf(path, sizeof(path), "%s/%s", GF_FS_VIRTUAL_DIR, leaf);
	return fs_name(cmd, path, flags);
}

static int32_t fs_handle(uint32_t cmd, uint32_t h, uint32_t a, uint32_t c,
			 size_t at)
{
	gf_fs_put(b, 0, cmd);
	gf_fs_put(b, 4, h);
	gf_fs_put(b, 8, a);
	gf_fs_put(b, 12, c);
	gf3626_qsee_files_serve(&f, b);
	return (int32_t)gf_fs_get(b, at);
}

static int32_t fs_put_data(uint32_t h, const void *data, uint32_t n,
			   uint32_t claim)
{
	gf_fs_put(b, 0, GF_FS_WRITE);
	gf_fs_put(b, 4, h);
	memcpy(b + 8, data, n);
	gf_fs_put(b, 8 + GF_FS_DATA, claim);
	gf3626_qsee_files_serve(&f, b);
	return (int32_t)gf_fs_get(b, 4);
}

static uint8_t g[GPFILE_SERVICE_BUF_LEN];
static uint32_t moved;

static int gp(uint32_t cmd, const char *path, int32_t offset, uint32_t count,
	      uint32_t backup, uint8_t fill)
{
	tz_gpfile_write_req_t *w = (void *)g;

	memset(g, fill, sizeof(g));
	memset(g, 0, offsetof(tz_gpfile_write_req_t, buf));
	w->cmd_id = cmd;
	snprintf(w->pathname, sizeof(w->pathname), "%s", path);
	w->offset = offset;
	w->count = count;
	w->backup = backup;
	int error = gf3626_qsee_gp_serve(f.dir, g, sizeof(g), &moved);
	check(gf_fs_get(g, 0) == cmd && (int)gf_fs_get(g, 4) == error &&
	      gf_fs_get(g, 8) == moved);
	return error;
}

static bool claimed(uint32_t cmd, const char *path)
{
	memset(g, 0, sizeof(g));
	gf_fs_put(g, 0, cmd);
	snprintf((char *)g + 4, 256, "%s", path);
	return gf3626_qsee_gp_request(g);
}

#define FP_PATH		"/data/vendor_de/0/fpdata/finger_0_0.so"
#define FP_TZ_PATH	"/data/vendor/tzstorage/data/vendor_de/0/fpdata/finger_0_0.so"

static void test_gpfs(void)
{
	const uint32_t most = sizeof(g) - offsetof(tz_gpfile_write_req_t, buf);
	struct stat st;

	check(claimed(0, FP_PATH));
	check(claimed(1, FP_TZ_PATH));
	check(claimed(4, FP_PATH));
	check(claimed(5, "data/vendor_de/0/fpdata/auth_token.so"));
	check(claimed(6, "vendor/tzstorage/data/vendor_de/0/fpdata/finger_0_1.so"));
	check(claimed(7, FP_PATH));
	/* Persist, version, chipone, and traversal stay unclaimed */
	check(!claimed(8, FP_PATH) && !claimed(12, FP_PATH));
	check(!claimed(0, "/persist/data/gxfp/x"));
	check(!claimed(0, "/var/lib/phonewave-fingerprint/chipone/user_data"));
	check(!claimed(1, "/data/vendor_de/0/fpdata/../evil"));
	check(!claimed(1, "/data/vendor_de/0/fpdata/.hidden"));
	check(!claimed(1, "/data/vendor_de/0/fpdata/sub/file"));
	check(!claimed(1, "/data/vendor_de/0/fpdata/"));
	check(!claimed(1, "/etc/passwd"));

	/* Missing read returns ENOENT; missing delete returns 0 (TA pre-save) */
	check(gp(0, FP_PATH, 0, 10, 0, 0) == ENOENT);
	check(gp(2, FP_PATH, 0, 0, 0, 0) == 0);

	/* Write whole, append, read back, truncate on offset 0 */
	check(!gp(1, FP_PATH, 0, most, 0, 7) && moved == most);
	check(!g[offsetof(tz_gpfile_write_req_t, buf)]);
	check(!gp(5, FP_TZ_PATH, (int32_t)most, 64, 0, 8) && moved == 64);
	check(!fstatat(f.dir, "finger_0_0.so", &st, 0) &&
	      st.st_size == most + 64 && (st.st_mode & 0777) == 0600);
	check(!gp(4, FP_PATH, (int32_t)most - 1, 100, 0, 0) && moved == 65);
	check(g[12] == 7 && g[13] == 8 && g[12 + 64] == 8 && !g[12 + 65]);

	/* Backup flag creates .bak before overwrite */
	check(!gp(1, FP_PATH, 0, 5, 1, 9) && moved == 5);
	check(!fstatat(f.dir, "finger_0_0.so", &st, 0) && st.st_size == 5);
	check(!fstatat(f.dir, "finger_0_0.so.bak", &st, 0) &&
	      st.st_size == most + 64);

	/* Bounds & escape rejection */
	check(gp(1, FP_PATH, -1, 5, 0, 0) == EINVAL);
	check(gp(1, FP_PATH, 0, most + 1, 0, 0) == EINVAL);
	check(gp(1, FP_PATH, GF3626_QSEE_GP_LIMIT, 1, 0, 0) == EINVAL);
	check(gp(0, FP_PATH, 0, UINT32_MAX, 0, 0) == EINVAL);
	check(gp(1, "/etc/x", 0, 1, 0, 0) == EACCES);
	check(gp(1, "/data/vendor_de/0/fpdata/a..b", 0, 1, 0, 0) == EACCES);

	/* Symlink rejected */
	check(!unlinkat(f.dir, "finger_0_0.so.bak", 0));
	check(!symlinkat("finger_0_0.so", f.dir, "finger_0_0.so.bak"));
	check(gp(1, FP_PATH ".bak", 0, 1, 0, 0) == ELOOP);
	check(!gp(2, FP_PATH ".bak", 0, 0, 0, 0));

	/* Rename validation */
	memset(g, 0, sizeof(g));
	tz_gpfile_rename_req_t *r = (void *)g;
	r->cmd_id = 3;
	strcpy(r->from, FP_PATH);
	strcpy(r->to, "/etc/x");
	check(gf3626_qsee_gp_serve(f.dir, g, sizeof(g), &moved) == EACCES);
	memset(g, 0, sizeof(g));
	r->cmd_id = 7;
	strcpy(r->from, FP_PATH);
	strcpy(r->to, FP_PATH ".bak");
	check(!gf3626_qsee_gp_serve(f.dir, g, sizeof(g), &moved));
	check(!gp(6, FP_PATH ".bak", 0, 0, 0, 0));
	/* Negative dir fd fails cleanly */
	errno = EACCES;
	memset(g, 0, sizeof(g));
	strcpy((char *)g + 4, FP_PATH);
	check(gf3626_qsee_gp_serve(-1, g, sizeof(g), &moved) == EACCES);
}

static void test_proto(void)
{
	uint8_t hdr[GF_MILAN_HDR];
	uint8_t buf[GF_QSEE_LEN_REMOVE];
	uint8_t mdt[52] = { 0 };
	unsigned phnum = 0;

	/* Milan 64-byte header packing */
	check(gf_milan_pack_hdr(hdr, GF_ENTRY_INVOKE, GF_CMD_AUTHENTICATE,
				42u, 0x1122334455667788ULL, GF_LEN_AUTHENTICATE));
	check(gf_get32(hdr + 0x00) == 0u);
	check(gf_get32(hdr + 0x04) == GF_LEN_AUTHENTICATE);
	check(gf_get32(hdr + 0x08) == 42u);
	check(gf_get32(hdr + 0x0c) == GF_ENTRY_INVOKE);
	check(gf_get64(hdr + 0x10) == 0x1122334455667788ULL);
	check(gf_get32(hdr + 0x20) == GF_CMD_AUTHENTICATE);
	check(gf_get32(hdr + 0x24) == GF_LEN_AUTHENTICATE);

	/* Entry-2 HMAC key relay allowed; 1079/1080/1018 rejected */
	check(gf_milan_pack_hdr(hdr, GF_ENTRY_USER_CMD, GF_HMAC_KEY_RELAY,
				1u, 100u, GF_QSEE_LEN_HMAC_RELAY));
	check(!gf_milan_pack_hdr(hdr, GF_ENTRY_INVOKE, 1079u, 1u, 1u, 0x84000u));
	check(!gf_milan_pack_hdr(hdr, 4u, 1079u, 1u, 1u, 0x84000u));
	check(!gf_milan_pack_hdr(hdr, GF_ENTRY_INVOKE, 1080u, 1u, 1u, 0x100u));
	check(!gf_milan_pack_hdr(hdr, GF_ENTRY_INVOKE, GF_CMD_SCREEN_OFF, 1u, 1u, 0x64u));
	check(!gf_milan_pack_hdr(hdr, GF_ENTRY_INVOKE, GF_CMD_INIT, 1u, 1u, 0x40u));

	/* fid == 0 delete strictly rejected */
	check(!gf_milan_build_remove(buf, 0u, 0u));
	check(gf_milan_build_remove(buf, 0u, 0x1234u));
	check(gf_get32(buf + 0x60) == 0u && gf_get32(buf + 0x64) == 0x1234u);

	/* ELF32 header check (e_phnum @ offset 44) */
	memcpy(mdt, "\177ELF\1", 5);
	mdt[44] = 8;
	mdt[45] = 0;
	check(gf_milan_elf32_phnum(mdt, sizeof(mdt), &phnum) && phnum == 8u);
	mdt[4] = 2; /* ELF64 rejected */
	check(!gf_milan_elf32_phnum(mdt, sizeof(mdt), &phnum));

	/* Enroll HAT layout */
	uint8_t hat[GF_HAT_SIZE];
	uint8_t ebuf[GF_LEN_ENROLL];
	memset(hat, 0x42, sizeof(hat));
	hat[0] = 0;
	gf_milan_build_enroll(ebuf, 0u, hat);
	check(ebuf[0x69] == 0 && ebuf[0x6a] == 0 && ebuf[0x6b] == 0x42 &&
	      ebuf[0x6a + GF_HAT_SIZE - 1] == 0x42);

	/* Auth layout (shared gf_build_authenticate) */
	uint8_t abuf[GF_LEN_AUTHENTICATE];
	gf_build_authenticate(abuf, 0u, 99ULL);
	check(gf_get32(abuf + 0x60) == 0u && gf_get64(abuf + 0x68) == 99ULL &&
	      gf_get32(abuf + 0x70) == 0xFFFFFFFFu);

	/* HMAC relay rejects oversize blob */
	uint8_t rbuf[GF_QSEE_LEN_HMAC_RELAY];
	uint8_t big[GF_QSEE_LEN_HMAC_RELAY];
	memset(big, 1, sizeof(big));
	check(!gf_milan_build_hmac_relay(rbuf, big, GF_QSEE_LEN_HMAC_RELAY - 0x0bu));
	check(gf_milan_build_hmac_relay(rbuf, big, 152u));
	check(gf_get32(rbuf + 0x00) == 0u && gf_get32(rbuf + 0x04) == 0x0cu &&
	      gf_get32(rbuf + 0x08) == 152u && rbuf[0x0c] == 1u);

	/* Persistent capture buffer unaligned offset helper */
	uint8_t *cap = calloc(1, GF_CAP_LEN);
	check(cap != NULL);
	gf_milan_stage_cap_cfg(cap);
	check(cap[GF_CAP_CFG_ZERO] == 0 &&
	      gf_get32(cap + GF_CAP_CFG_FLAG) == GF_IRQ_MAGIC_VAL &&
	      gf_get32(cap + GF_CAP_CFG_VAL) == 0x200u);
	free(cap);
}

static void test_fids_persistence(void)
{
	struct gf_fid_list list = { 0 };

	/* Failing save (bad dir fd) must fail and roll back in-memory list. */
	check(gf_fid_add(-1, &list, 1001u) == -EBADF);
	check(list.count == 0u && !gf_fid_known(&list, 1001u));

	/* Invalid fid == 0 rejected. */
	check(gf_fid_add(f.dir, &list, 0u) == -EINVAL);

	/* Successful save persists across reload. */
	check(gf_fid_add(f.dir, &list, 101u) == 0);
	check(gf_fid_add(f.dir, &list, 202u) == 0);
	check(list.count == 2u && gf_fid_known(&list, 101u) && gf_fid_known(&list, 202u));

	struct gf_fid_list reloaded = { 0 };
	gf_fids_load(f.dir, &reloaded);
	check(reloaded.count == 2u && gf_fid_known(&reloaded, 101u) &&
	      gf_fid_known(&reloaded, 202u));

	/* Unwritable directory (when not root) must fail and roll back. */
	if (geteuid() != 0) {
		check(fchmod(f.dir, 0500) == 0);
		check(gf_fid_add(f.dir, &list, 303u) < 0);
		check(list.count == 2u && !gf_fid_known(&list, 303u));
		check(fchmod(f.dir, 0700) == 0);
	}

	/* Fill up to GF_FIDS_MAX and verify overflow returns -ENOSPC. */
	check(gf_fid_add(f.dir, &list, 303u) == 0);
	check(gf_fid_add(f.dir, &list, 404u) == 0);
	check(gf_fid_add(f.dir, &list, 505u) == 0);
	check(gf_fid_add(f.dir, &list, 606u) == -ENOSPC);
	check(list.count == GF_FIDS_MAX && !gf_fid_known(&list, 606u));

	/* Remove persists and cleans up. */
	check(gf_fid_remove(f.dir, &list, 202u) == 0);
	check(list.count == GF_FIDS_MAX - 1u && !gf_fid_known(&list, 202u));
	check(unlinkat(f.dir, GF_FIDS_FILE, 0) == 0);
}

int main(void)
{
	struct gf_fs_stat st;
	int h;

	check(sizeof(struct gf_fs_stat) == 96);
	check(mkdtemp(dir));
	f.path = GF_FS_VIRTUAL_DIR;
	f.dir = open(dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	check(f.dir >= 0);

	/* Missing file sets errno */
	check(fs_child(GF_FS_OPEN, "finger_0_0.so", O_RDONLY) == -1);
	check(fs_handle(GF_FS_ERRNO, 0, 0, 0, 4) == ENOENT);

	/* Create, write, read, fstat, sync, close */
	h = fs_child(GF_FS_OPEN, "auth_token.so", O_RDWR | O_CREAT);
	check(h >= 3);
	check(fs_put_data((uint32_t)h, "hello", 5, 5) == 5);
	check(fs_handle(GF_FS_LSEEK, (uint32_t)h, 0, SEEK_SET, 4) == 0);
	check(fs_handle(GF_FS_READ, (uint32_t)h, 100, 0, 4 + GF_FS_DATA) == 5);
	check(!memcmp(b + 4, "hello", 5) && !b[9]);
	check(fs_handle(GF_FS_FSTAT, (uint32_t)h, 0, 0, 4 + sizeof(st)) == 0);
	memcpy(&st, b + 4, sizeof(st));
	check(st.size == 5 && (st.mode & 0777) == 0600);
	check(fs_handle(GF_FS_SYNC, (uint32_t)h, 0, 0, 4) == 0);
	/* Clamping */
	check(fs_put_data((uint32_t)h, "x", 1, UINT32_MAX) == (int32_t)GF_FS_DATA);
	check(fs_handle(GF_FS_READ, (uint32_t)h, UINT32_MAX, 0, 4 + GF_FS_DATA) == 0);
	check(fs_handle(GF_FS_LSEEK, (uint32_t)h, 0, 9, 4) == -1);
	/* Max file size guard */
	check(fs_handle(GF_FS_LSEEK, (uint32_t)h, GF_FS_MAX_FILE, SEEK_SET, 4) ==
	      GF_FS_MAX_FILE);
	check(fs_put_data((uint32_t)h, "x", 1, 1) == -1);
	check(fs_handle(GF_FS_CLOSE, (uint32_t)h, 0, 0, 4) == 0);
	check(fs_handle(GF_FS_CLOSE, (uint32_t)h, 0, 0, 4) == -1);

	/* Invalid handles */
	for (uint32_t i = 0; i < 3; i++)
		check(fs_handle(GF_FS_READ, i, 1, 0, 4 + GF_FS_DATA) == -1);
	check(fs_put_data(UINT32_MAX, "x", 1, 1) == -1);

	/* Path confinement & symlink rejection */
	check(fs_name(GF_FS_OPEN, "/etc/passwd", O_RDONLY) == -1);
	check(fs_name(GF_FS_OPEN, "/persist/data/gxfp/x", O_RDONLY) == -1);
	check(fs_child(GF_FS_OPEN, "../passwd", O_RDONLY) == -1);
	check(fs_child(GF_FS_OPEN, "a/b", O_RDWR | O_CREAT) == -1);
	check(fs_child(GF_FS_OPEN, ".hidden", O_RDWR | O_CREAT) == -1);
	check(fs_child(GF_FS_OPEN, "a..b", O_RDWR | O_CREAT) == -1);
	check(fs_name(GF_FS_OPEN, GF_FS_VIRTUAL_DIR, O_RDONLY) == -1);
	check(!symlinkat("/etc/passwd", f.dir, "link"));
	check(fs_child(GF_FS_OPEN, "link", O_RDONLY) == -1);
	check(fs_child(GF_FS_REMOVE, "link", 0) == 0);

	/* Non-terminated buffer */
	memset(b, 'a', sizeof(b));
	gf_fs_put(b, 0, GF_FS_OPEN);
	gf3626_qsee_files_serve(&f, b);
	check((int32_t)gf_fs_get(b, 4) == -1);

	/* Directory checks & virtual parent lstat */
	check(fs_name(GF_FS_TESTDIR, GF_FS_VIRTUAL_DIR, 0) == 0);
	check(fs_name(GF_FS_MKDIR, GF_FS_VIRTUAL_DIR, 0700) == 0);
	check(fs_name(GF_FS_TESTDIR, "/data", 0) == -1);
	fs_name(GF_FS_LSTAT, "/data/vendor_de", 0);
	memcpy(&st, b + 4, sizeof(st));
	check(!gf_fs_get(b, 4 + sizeof(st)) && (st.mode & S_IFMT) == S_IFDIR);
	fs_name(GF_FS_LSTAT, "/", 0);
	check(!gf_fs_get(b, 4 + sizeof(st)));
	fs_name(GF_FS_LSTAT, "/etc", 0);
	check((int32_t)gf_fs_get(b, 4 + sizeof(st)) == -1);

	/* Rename */
	memset(b, 0, sizeof(b));
	gf_fs_put(b, 0, GF_FS_RENAME);
	snprintf((char *)b + 4, GF_FS_NAME, "%s/auth_token.so", GF_FS_VIRTUAL_DIR);
	snprintf((char *)b + 4 + GF_FS_NAME, GF_FS_NAME,
		 "%s/auth_token.so.bak", GF_FS_VIRTUAL_DIR);
	gf3626_qsee_files_serve(&f, b);
	check(gf_fs_get(b, 4) == 0);

	/* Handle exhaustion & cleanup */
	for (int i = 0; i < GF_FS_HANDLES; i++)
		check(fs_child(GF_FS_OPEN, "auth_token.so.bak", O_RDONLY) == i + 3);
	check(fs_child(GF_FS_OPEN, "auth_token.so.bak", O_RDONLY) == -1);
	gf3626_qsee_files_close(&f);
	check(fs_child(GF_FS_UNLINK, "auth_token.so.bak", 0) == 0);

	check(fs_handle(0x999, 0, 0, 0, 4) == -1);
	test_gpfs();
	test_proto();
	test_fids_persistence();
	close(f.dir);
	check(!rmdir(dir));
	puts("gf3626-qsee files/gpfs/proto/fids: ok");
	return 0;
}
