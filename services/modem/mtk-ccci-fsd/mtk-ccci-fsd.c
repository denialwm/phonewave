// SPDX-License-Identifier: GPL-3.0-or-later
/*
 * mtk-ccci-fsd: Userspace NVRAM filesystem and RPC proxy for MediaTek CCCI
 * modems (MT6877 / MD6297 and compatible).
 *
 * Serves /dev/ccci_fs (FAT-style TLV filesystem requests from MD1) and
 * /dev/ccci_rpc (userspace RPC queries) over /run/mtk-ccci-fsd/merged/,
 * mounting the phone's nvdata, nvcfg, protect1, and protect2 partitions
 * read-only with a tmpfs overlayfs upperdir so flash NVRAM is never modified.
 */

#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <fnmatch.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#define CCCI_FS_TX			15
#define CCCI_RPC_TX			33
#define FS_API_RESP_ID			0xFFFF0000U

#define FS_MAX_FRAG_PAYLOAD		3456
#define FS_MAX_STREAM_BUF		20480
#define FS_MAX_READ_LEN			16384
#define FS_MAX_PKTS			12
#define FS_MAX_FILES			256
#define FS_MAX_FINDS			64
#define FS_MAX_REASM			16

/* FS opcodes */
#define FS_CCCI_OP_OPEN			0x1001
#define FS_CCCI_OP_SEEK			0x1002
#define FS_CCCI_OP_READ			0x1003
#define FS_CCCI_OP_WRITE		0x1004
#define FS_CCCI_OP_CLOSE		0x1005
#define FS_CCCI_OP_CLOSEALL		0x1006
#define FS_CCCI_OP_CREATEDIR		0x1007
#define FS_CCCI_OP_REMOVEDIR		0x1008
#define FS_CCCI_OP_GETFILESIZE		0x1009
#define FS_CCCI_OP_RENAME		0x100B
#define FS_CCCI_OP_COUNT		0x100D
#define FS_CCCI_OP_GETDISKINFO		0x100E
#define FS_CCCI_OP_DELETE		0x100F
#define FS_CCCI_OP_GETATTRIBUTES	0x1010
#define FS_CCCI_OP_OPENHINT		0x1011
#define FS_CCCI_OP_FINDFIRST		0x1012
#define FS_CCCI_OP_FINDNEXT		0x1013
#define FS_CCCI_OP_FINDCLOSE		0x1014
#define FS_CCCI_OP_LOCK_FAT		0x1015
#define FS_CCCI_OP_UNLOCK_ALL		0x1016
#define FS_CCCI_OP_CLEARDISKFLAG	0x1019
#define FS_CCCI_OP_GETDRIVE		0x101A
#define FS_CCCI_OP_GETCLUSTERSIZE	0x101B
#define FS_CCCI_OP_SETDISKFLAG		0x101C
#define FS_CCCI_OP_RESTORE		0x1021
#define FS_CCCI_OP_CMPT_READ		0x1022
#define FS_CCCI_OP_BIN_REGION_ACCESS	0x1023
#define FS_CCCI_OP_CMPT_WRITE		0x1024
#define FS_CCCI_OP_STAT			0x1025

/* RPC opcodes handled in userspace */
#define RPC_OP_QUERY_AP_SYS_PROP	0x400F
#define RPC_OP_SAR_TABLE_IDX		0x4010

/* MediaTek FATFS error codes */
#define FS_NO_ERROR			0
#define FS_DRIVE_NOT_FOUND		(-4)
#define FS_TOO_MANY_FILES		(-5)
#define FS_NO_MORE_FILES		(-6)
#define FS_FILE_NOT_FOUND		(-9)
#define FS_INVALID_FILE_HANDLE		(-10)
#define FS_UNSUPPORTED_DRIVER_FUNCTION	(-12)
#define FS_INVALID_FILE_POS		(-15)
#define FS_GENERAL_FAILURE		(-18)
#define FS_PATH_NOT_FOUND		(-19)
#define FS_FILE_EXISTS			(-36)

/* Open flags */
#define FS_READ_ONLY			0x00000100U
#define FS_OPEN_DIR			0x00000800U
#define FS_CREATE			0x00010000U
#define FS_CREATE_ALWAYS		0x00020000U

/* FAT attributes */
#define FS_ATTR_DIR			0x10
#define FS_ATTR_ARCHIVE			0x20

#define RUN_BASE			"/run/mtk-ccci-fsd"

struct ccci_hdr {
	uint32_t data[2];
	uint16_t channel;
	uint16_t seq;
	uint32_t reserved;
} __attribute__((packed));

struct tlv_pkt {
	const uint8_t *data;
	uint32_t len;
};

struct open_file {
	bool used;
	int fd;
	char path[PATH_MAX];
};

struct find_slot {
	bool used;
	char dir[PATH_MAX];
	char **names;
	size_t count;
	size_t idx;
};

struct reasm_slot {
	bool used;
	uint32_t resv;
	uint8_t buf[FS_MAX_STREAM_BUF];
	size_t len;
};

static volatile sig_atomic_t g_running = 1;
static bool g_verbose = false;
static struct open_file g_files[FS_MAX_FILES];
static struct find_slot g_finds[FS_MAX_FINDS];
static struct reasm_slot g_reasm[FS_MAX_REASM];

static void handle_sig(int sig)
{
	(void)sig;
	g_running = 0;
}

static void log_dbg(const char *fmt, ...)
{
	if (!g_verbose)
		return;
	va_list ap;
	va_start(ap, fmt);
	fprintf(stderr, "[mtk-ccci-fsd] ");
	vfprintf(stderr, fmt, ap);
	fprintf(stderr, "\n");
	va_end(ap);
}

static int mkdir_p(const char *path, mode_t mode)
{
	char tmp[PATH_MAX];
	char *p;
	size_t len;

	len = strlen(path);
	if (len == 0 || len >= sizeof(tmp))
		return -1;
	memcpy(tmp, path, len + 1);
	if (tmp[len - 1] == '/')
		tmp[len - 1] = '\0';

	for (p = tmp + 1; *p; p++) {
		if (*p == '/') {
			*p = '\0';
			if (mkdir(tmp, mode) && errno != EEXIST)
				return -1;
			*p = '/';
		}
	}
	if (mkdir(tmp, mode) && errno != EEXIST)
		return -1;
	return 0;
}

static bool is_mounted(const char *target)
{
	FILE *f = fopen("/proc/mounts", "r");
	char line[1024];
	bool found = false;

	if (!f)
		return false;
	while (fgets(line, sizeof(line), f)) {
		char dev[256], mp[512];
		if (sscanf(line, "%255s %511s", dev, mp) == 2 &&
		    strcmp(mp, target) == 0) {
			found = true;
			break;
		}
	}
	fclose(f);
	return found;
}

static int join_path(char *dst, size_t dst_sz, const char *a, const char *b)
{
	int n = snprintf(dst, dst_sz, "%s/%s", a, b);
	return (n < 0 || (size_t)n >= dst_sz) ? -1 : 0;
}

static int setup_nvram_mounts(void)
{
	static const char *const parts[] = { "nvdata", "nvcfg", "protect1", "protect2" };
	size_t i;

	if (mkdir_p(RUN_BASE "/ro", 0755) ||
	    mkdir_p(RUN_BASE "/ovl", 0755) ||
	    mkdir_p(RUN_BASE "/merged", 0755)) {
		perror("mkdir_p " RUN_BASE);
		return -1;
	}

	if (!is_mounted(RUN_BASE "/ovl")) {
		if (mount("tmpfs", RUN_BASE "/ovl", "tmpfs", 0, "size=32m,mode=0755")) {
			perror("mount tmpfs " RUN_BASE "/ovl");
			return -1;
		}
	}

	for (i = 0; i < sizeof(parts) / sizeof(parts[0]); i++) {
		char dev[128], ro[128], up[128], wk[128], mg[128];
		char opts[512];

		snprintf(dev, sizeof(dev), "/dev/disk/by-partlabel/%s", parts[i]);
		snprintf(ro, sizeof(ro), RUN_BASE "/ro/%s", parts[i]);
		snprintf(up, sizeof(up), RUN_BASE "/ovl/upper_%s", parts[i]);
		snprintf(wk, sizeof(wk), RUN_BASE "/ovl/work_%s", parts[i]);
		snprintf(mg, sizeof(mg), RUN_BASE "/merged/%s", parts[i]);

		mkdir_p(ro, 0755);
		mkdir_p(up, 0755);
		mkdir_p(wk, 0755);
		mkdir_p(mg, 0755);

		if (access(dev, F_OK) != 0) {
			fprintf(stderr, "[mtk-ccci-fsd] warning: %s not present\n", dev);
			continue;
		}

		if (!is_mounted(ro)) {
			if (mount(dev, ro, "ext4", MS_RDONLY | MS_NOATIME, "noload")) {
				fprintf(stderr, "[mtk-ccci-fsd] mount ro %s -> %s failed: %s\n",
					dev, ro, strerror(errno));
				return -1;
			}
		}

		if (!is_mounted(mg)) {
			snprintf(opts, sizeof(opts), "lowerdir=%s,upperdir=%s,workdir=%s",
				 ro, up, wk);
			if (mount("overlay", mg, "overlay", 0, opts)) {
				fprintf(stderr, "[mtk-ccci-fsd] mount overlay %s failed: %s\n",
					mg, strerror(errno));
				return -1;
			}
		}
	}

	return 0;
}

static size_t decode_utf16le(const uint8_t *in, size_t in_len, char *out, size_t out_sz)
{
	size_t i, o = 0;

	for (i = 0; i + 1 < in_len && o + 1 < out_sz; i += 2) {
		uint16_t ch = (uint16_t)in[i] | ((uint16_t)in[i + 1] << 8);
		if (ch == 0)
			break;
		out[o++] = (ch < 0x80) ? (char)ch : '_';
	}
	out[o] = '\0';
	return o;
}

static size_t encode_utf16le(const char *in, uint8_t *out, size_t out_sz)
{
	size_t i, o = 0;

	for (i = 0; in[i] && o + 4 <= out_sz; i++) {
		out[o++] = (uint8_t)in[i];
		out[o++] = 0;
	}
	if (o + 2 <= out_sz) {
		out[o++] = 0;
		out[o++] = 0;
	}
	return o;
}

static const char *drive_to_base(char drv)
{
	switch (toupper((unsigned char)drv)) {
	case 'Z': return RUN_BASE "/merged/nvdata/md";
	case 'X': return RUN_BASE "/merged/protect1/md";
	case 'Y': return RUN_BASE "/merged/protect2/md";
	case 'W': return RUN_BASE "/merged/nvdata/md_cmn";
	case 'V':
	case 'U':
	case 'T':
	case 'S':
	case 'R':
	case 'Q': return RUN_BASE "/merged/nvcfg/mdota";
	default:  return NULL;
	}
}

/* Resolve MD FAT path case-insensitively under drive base */
static int md_path_to_linux(const char *md_path, char *out, size_t out_sz)
{
	char drv = 'Z';
	const char *rest = md_path;
	const char *base;
	char work[PATH_MAX];
	char cur[PATH_MAX];
	char *saveptr = NULL, *tok;

	while (*rest == ' ')
		rest++;
	if (rest[0] && rest[1] == ':') {
		drv = rest[0];
		rest += 2;
	}
	base = drive_to_base(drv);
	if (!base)
		return FS_DRIVE_NOT_FOUND;

	snprintf(cur, sizeof(cur), "%s", base);
	snprintf(work, sizeof(work), "%s", rest);
	for (char *p = work; *p; p++) {
		if (*p == '\\')
			*p = '/';
	}

	tok = strtok_r(work, "/", &saveptr);
	while (tok) {
		char cand[PATH_MAX];

		if (strcmp(tok, ".") == 0 || tok[0] == '\0') {
			tok = strtok_r(NULL, "/", &saveptr);
			continue;
		}
		if (strcmp(tok, "..") == 0) {
			/* Reject escaping base */
			tok = strtok_r(NULL, "/", &saveptr);
			continue;
		}

		if (join_path(cand, sizeof(cand), cur, tok) < 0)
			return FS_PATH_NOT_FOUND;
		if (access(cand, F_OK) == 0) {
			snprintf(cur, sizeof(cur), "%s", cand);
		} else {
			DIR *d = opendir(cur);
			bool matched = false;
			if (d) {
				struct dirent *de;
				while ((de = readdir(d)) != NULL) {
					if (strcasecmp(de->d_name, tok) == 0) {
						if (join_path(cand, sizeof(cand), cur, de->d_name) == 0) {
							snprintf(cur, sizeof(cur), "%s", cand);
							matched = true;
						}
						break;
					}
				}
				closedir(d);
			}
			if (!matched)
				snprintf(cur, sizeof(cur), "%s", cand);
		}
		tok = strtok_r(NULL, "/", &saveptr);
	}

	snprintf(out, out_sz, "%s", cur);
	return FS_NO_ERROR;
}

static bool parent_dir_exists(const char *path)
{
	char tmp[PATH_MAX];
	char *slash;
	struct stat st;

	snprintf(tmp, sizeof(tmp), "%s", path);
	slash = strrchr(tmp, '/');
	if (!slash)
		return true;
	*slash = '\0';
	return (stat(tmp, &st) == 0 && S_ISDIR(st.st_mode));
}

static int ensure_parent_dir(const char *path)
{
	char tmp[PATH_MAX];
	char *slash;

	snprintf(tmp, sizeof(tmp), "%s", path);
	slash = strrchr(tmp, '/');
	if (!slash)
		return 0;
	*slash = '\0';
	return mkdir_p(tmp, 0770);
}

static int alloc_fh(int fd, const char *path)
{
	int i;

	for (i = 1; i < FS_MAX_FILES; i++) {
		if (!g_files[i].used) {
			g_files[i].used = true;
			g_files[i].fd = fd;
			snprintf(g_files[i].path, sizeof(g_files[i].path), "%s", path);
			return i;
		}
	}
	return FS_TOO_MANY_FILES;
}

static void close_all_files(void)
{
	int i;

	for (i = 1; i < FS_MAX_FILES; i++) {
		if (g_files[i].used) {
			close(g_files[i].fd);
			g_files[i].used = false;
		}
	}
	for (i = 1; i < FS_MAX_FINDS; i++) {
		if (g_finds[i].used) {
			for (size_t j = 0; j < g_finds[i].count; j++)
				free(g_finds[i].names[j]);
			free(g_finds[i].names);
			g_finds[i].used = false;
		}
	}
}

static void fill_dos_dirent(uint8_t out[52], const char *name, const char *full)
{
	struct stat st;
	uint8_t attr = FS_ATTR_ARCHIVE;
	uint32_t size = 0;
	const char *dot;
	size_t blen, i;

	memset(out, 0, 52);
	memset(out, ' ', 11);

	if (stat(full, &st) == 0) {
		if (S_ISDIR(st.st_mode)) {
			attr = FS_ATTR_DIR;
		} else {
			size = (st.st_size > 0xFFFFFFFFLL) ? 0xFFFFFFFFU : (uint32_t)st.st_size;
		}
	}

	dot = strrchr(name, '.');
	blen = dot ? (size_t)(dot - name) : strlen(name);
	if (blen > 8)
		blen = 8;
	for (i = 0; i < blen; i++)
		out[i] = (uint8_t)toupper((unsigned char)name[i]);
	if (dot && dot[1]) {
		for (i = 0; i < 3 && dot[1 + i]; i++)
			out[8 + i] = (uint8_t)toupper((unsigned char)dot[1 + i]);
	}

	out[11] = attr;
	/* FileSize at byte offset 28 (8+3+1+1+1+4+2+2+4+2 = 28) */
	memcpy(out + 28, &size, 4);
}

static int cmp_strptr(const void *a, const void *b)
{
	const char *sa = *(const char *const *)a;
	const char *sb = *(const char *const *)b;
	return strcmp(sa, sb);
}

static int write_ccci_reply(int fd, uint16_t ch, uint32_t resv, uint32_t op_id,
			    const struct tlv_pkt *pkts, uint32_t num_pkts)
{
	static uint8_t payload[FS_MAX_STREAM_BUF];
	static uint8_t pkt_buf[20 + FS_MAX_FRAG_PAYLOAD];
	size_t plen = 0;
	uint32_t i, resp_op = op_id | FS_API_RESP_ID;
	size_t off = 0;

	memcpy(payload + plen, &num_pkts, 4);
	plen += 4;
	for (i = 0; i < num_pkts; i++) {
		uint32_t l = pkts[i].len;
		size_t pad = (-l) & 3U;

		if (plen + 4 + l + pad > sizeof(payload))
			return -ENOSPC;
		memcpy(payload + plen, &l, 4);
		plen += 4;
		if (l) {
			memcpy(payload + plen, pkts[i].data, l);
			plen += l;
		}
		if (pad) {
			memset(payload + plen, 0, pad);
			plen += pad;
		}
	}

	do {
		size_t rem = plen - off;
		size_t chunk = (rem > FS_MAX_FRAG_PAYLOAD) ? FS_MAX_FRAG_PAYLOAD : rem;
		bool more = (rem > FS_MAX_FRAG_PAYLOAD);
		struct ccci_hdr hdr;
		ssize_t wr;
		int tries;

		hdr.data[0] = more ? 0x80000000U : 0U;
		hdr.data[1] = (uint32_t)(20 + chunk);
		hdr.channel = ch;
		hdr.seq = 0;
		hdr.reserved = resv;

		memcpy(pkt_buf, &hdr, 16);
		memcpy(pkt_buf + 16, &resp_op, 4);
		if (chunk)
			memcpy(pkt_buf + 20, payload + off, chunk);

		for (tries = 0; tries < 50; tries++) {
			wr = write(fd, pkt_buf, 20 + chunk);
			if (wr >= 0)
				break;
			if (errno == ENOSPC || errno == EAGAIN || errno == EBUSY) {
				usleep(2000);
				continue;
			}
			perror("write ccci reply");
			return -1;
		}
		off += chunk;
	} while (off < plen);

	return 0;
}

static int parse_req(const uint8_t *buf, size_t len, uint32_t *out_resv,
		     uint32_t *out_op, struct tlv_pkt pkts[FS_MAX_PKTS],
		     uint32_t *out_npkts)
{
	uint32_t para_num, i;
	size_t off = 24;

	if (len < 24)
		return -1;
	memcpy(out_resv, buf + 12, 4);
	memcpy(out_op, buf + 16, 4);
	memcpy(&para_num, buf + 20, 4);

	if (para_num > FS_MAX_PKTS)
		para_num = FS_MAX_PKTS;

	*out_npkts = 0;
	for (i = 0; i < para_num; i++) {
		uint32_t plen;
		if (off + 4 > len)
			break;
		memcpy(&plen, buf + off, 4);
		off += 4;
		if (off + plen > len)
			plen = (uint32_t)(len - off);
		pkts[i].data = buf + off;
		pkts[i].len = plen;
		off += (plen + 3U) & ~3U;
		(*out_npkts)++;
	}
	return 0;
}

static void handle_fs_req(int fs_fd, uint32_t resv, uint32_t op_id,
			  const struct tlv_pkt *pkts, uint32_t npkts)
{
	static uint8_t rw_buf[FS_MAX_READ_LEN];
	struct tlv_pkt out[4];
	int32_t ret = FS_NO_ERROR;
	uint32_t uval1 = 0, uval2 = 0;
	char md_path[PATH_MAX], lpath[PATH_MAX];

	switch (op_id) {
	case FS_CCCI_OP_OPEN:
	case FS_CCCI_OP_OPENHINT: {
		uint32_t flags = 0;
		int oflags, fd, fh;

		if (npkts < 1) {
			ret = FS_GENERAL_FAILURE;
			goto reply_i32;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		if (npkts > 1 && pkts[1].len >= 4)
			memcpy(&flags, pkts[1].data, 4);

		ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
		if (ret < 0)
			goto reply_i32;

		if (flags & FS_OPEN_DIR) {
			struct stat st;
			if (stat(lpath, &st) == 0 && S_ISDIR(st.st_mode)) {
				fd = open(lpath, O_RDONLY | O_DIRECTORY);
				if (fd >= 0) {
					fh = alloc_fh(fd, lpath);
					if (fh < 0)
						close(fd);
					ret = fh;
					goto reply_i32;
				}
			}
			ret = FS_PATH_NOT_FOUND;
			goto reply_i32;
		}

		oflags = (flags & FS_READ_ONLY) ? O_RDONLY : O_RDWR;
		if (flags & FS_CREATE_ALWAYS)
			oflags = O_RDWR | O_CREAT | O_TRUNC;
		else if (flags & FS_CREATE)
			oflags = O_RDWR | O_CREAT;

		if (oflags & O_CREAT)
			ensure_parent_dir(lpath);

		fd = open(lpath, oflags, 0660);
		if (fd < 0) {
			if (errno == ENOENT)
				ret = parent_dir_exists(lpath) ? FS_FILE_NOT_FOUND : FS_PATH_NOT_FOUND;
			else
				ret = FS_GENERAL_FAILURE;
			goto reply_i32;
		}
		fh = alloc_fh(fd, lpath);
		if (fh < 0)
			close(fd);
		ret = fh;
		log_dbg("OPEN '%s' flags=0x%x -> %d", md_path, flags, ret);
		goto reply_i32;
	}

	case FS_CCCI_OP_SEEK: {
		int32_t fh = 0, offset = 0, whence = 0;
		off_t pos;

		if (npkts >= 3 && pkts[0].len >= 4 && pkts[1].len >= 4 && pkts[2].len >= 4) {
			memcpy(&fh, pkts[0].data, 4);
			memcpy(&offset, pkts[1].data, 4);
			memcpy(&whence, pkts[2].data, 4);
		}
		if (fh <= 0 || fh >= FS_MAX_FILES || !g_files[fh].used) {
			ret = FS_INVALID_FILE_HANDLE;
			goto reply_i32;
		}
		pos = lseek(g_files[fh].fd, offset, whence);
		ret = (pos < 0) ? FS_INVALID_FILE_POS : (int32_t)pos;
		goto reply_i32;
	}

	case FS_CCCI_OP_READ: {
		int32_t fh = 0;
		uint32_t req_len = 0;
		ssize_t n;

		if (npkts >= 2 && pkts[0].len >= 4 && pkts[1].len >= 4) {
			memcpy(&fh, pkts[0].data, 4);
			memcpy(&req_len, pkts[1].data, 4);
		}
		if (fh <= 0 || fh >= FS_MAX_FILES || !g_files[fh].used) {
			ret = FS_INVALID_FILE_HANDLE;
			uval1 = 0;
			out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
			out[1] = (struct tlv_pkt){ (const uint8_t *)&uval1, 4 };
			out[2] = (struct tlv_pkt){ rw_buf, 0 };
			write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 3);
			return;
		}
		if (req_len > FS_MAX_READ_LEN)
			req_len = FS_MAX_READ_LEN;
		n = read(g_files[fh].fd, rw_buf, req_len);
		if (n < 0) {
			ret = FS_GENERAL_FAILURE;
			uval1 = 0;
		} else {
			ret = FS_NO_ERROR;
			uval1 = (uint32_t)n;
		}
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ (const uint8_t *)&uval1, 4 };
		out[2] = (struct tlv_pkt){ rw_buf, uval1 };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 3);
		return;
	}

	case FS_CCCI_OP_WRITE: {
		int32_t fh = 0;
		uint32_t wlen = 0;
		ssize_t n;

		if (npkts < 2 || pkts[0].len < 4) {
			ret = FS_NO_ERROR;
			uval1 = 0;
		} else {
			memcpy(&fh, pkts[0].data, 4);
			wlen = pkts[1].len;
			if (npkts > 2 && pkts[2].len >= 4) {
				uint32_t want;
				memcpy(&want, pkts[2].data, 4);
				if (want < wlen)
					wlen = want;
			}
			if (fh <= 0 || fh >= FS_MAX_FILES || !g_files[fh].used) {
				ret = FS_INVALID_FILE_HANDLE;
				uval1 = 0;
			} else {
				n = write(g_files[fh].fd, pkts[1].data, wlen);
				if (n < 0) {
					ret = FS_GENERAL_FAILURE;
					uval1 = 0;
				} else {
					ret = FS_NO_ERROR;
					uval1 = (uint32_t)n;
				}
			}
		}
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ (const uint8_t *)&uval1, 4 };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 2);
		return;
	}

	case FS_CCCI_OP_CLOSE: {
		int32_t fh = 0;
		if (npkts >= 1 && pkts[0].len >= 4)
			memcpy(&fh, pkts[0].data, 4);
		if (fh > 0 && fh < FS_MAX_FILES && g_files[fh].used) {
			close(g_files[fh].fd);
			g_files[fh].used = false;
			ret = FS_NO_ERROR;
		} else {
			ret = FS_INVALID_FILE_HANDLE;
		}
		goto reply_i32;
	}

	case FS_CCCI_OP_CLOSEALL:
		close_all_files();
		ret = FS_NO_ERROR;
		goto reply_i32;

	case FS_CCCI_OP_CREATEDIR: {
		struct stat st;
		if (npkts < 1) {
			ret = FS_GENERAL_FAILURE;
			goto reply_i32;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
		if (ret < 0)
			goto reply_i32;
		if (stat(lpath, &st) == 0 && S_ISDIR(st.st_mode)) {
			ret = FS_FILE_EXISTS;
			goto reply_i32;
		}
		ret = (mkdir_p(lpath, 0770) == 0) ? FS_NO_ERROR : FS_GENERAL_FAILURE;
		goto reply_i32;
	}

	case FS_CCCI_OP_REMOVEDIR:
		if (npkts < 1) {
			ret = FS_PATH_NOT_FOUND;
			goto reply_i32;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
		if (ret < 0)
			goto reply_i32;
		ret = (rmdir(lpath) == 0) ? FS_NO_ERROR : FS_PATH_NOT_FOUND;
		goto reply_i32;

	case FS_CCCI_OP_GETFILESIZE: {
		int32_t fh = 0;
		struct stat st;
		if (npkts >= 1 && pkts[0].len >= 4)
			memcpy(&fh, pkts[0].data, 4);
		if (fh <= 0 || fh >= FS_MAX_FILES || !g_files[fh].used) {
			ret = FS_INVALID_FILE_HANDLE;
			uval1 = 0;
		} else if (fstat(g_files[fh].fd, &st) == 0) {
			ret = FS_NO_ERROR;
			uval1 = (uint32_t)st.st_size;
		} else {
			ret = FS_GENERAL_FAILURE;
			uval1 = 0;
		}
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ (const uint8_t *)&uval1, 4 };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 2);
		return;
	}

	case FS_CCCI_OP_GETATTRIBUTES: {
		struct stat st;
		if (npkts < 1) {
			ret = FS_FILE_NOT_FOUND;
			goto reply_i32;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
		if (ret < 0)
			goto reply_i32;
		if (stat(lpath, &st) != 0)
			ret = FS_FILE_NOT_FOUND;
		else
			ret = S_ISDIR(st.st_mode) ? FS_ATTR_DIR : FS_ATTR_ARCHIVE;
		goto reply_i32;
	}

	case FS_CCCI_OP_DELETE:
		if (npkts < 1) {
			ret = FS_FILE_NOT_FOUND;
			goto reply_i32;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
		if (ret < 0)
			goto reply_i32;
		ret = (unlink(lpath) == 0) ? FS_NO_ERROR :
		      (errno == ENOENT ? FS_FILE_NOT_FOUND : FS_GENERAL_FAILURE);
		goto reply_i32;

	case FS_CCCI_OP_RENAME: {
		char md_new[PATH_MAX], lnew[PATH_MAX];
		if (npkts < 2) {
			ret = FS_FILE_NOT_FOUND;
			goto reply_i32;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		decode_utf16le(pkts[1].data, pkts[1].len, md_new, sizeof(md_new));
		if (md_path_to_linux(md_path, lpath, sizeof(lpath)) < 0 ||
		    md_path_to_linux(md_new, lnew, sizeof(lnew)) < 0) {
			ret = FS_DRIVE_NOT_FOUND;
			goto reply_i32;
		}
		ensure_parent_dir(lnew);
		ret = (rename(lpath, lnew) == 0) ? FS_NO_ERROR : FS_FILE_NOT_FOUND;
		goto reply_i32;
	}

	case FS_CCCI_OP_FINDFIRST: {
		uint8_t dirent_buf[52] = {0};
		uint8_t name_u16[512];
		size_t name_u16_len;
		uint8_t attr = (npkts > 1 && pkts[1].len >= 1) ? pkts[1].data[0] : 0;
		uint8_t attr_mask = (npkts > 2 && pkts[2].len >= 1) ? pkts[2].data[0] : 0;
		char pattern[PATH_MAX], dir_part[PATH_MAX], glob_part[256];
		char *slash;
		DIR *d;
		struct dirent *de;
		char **list = NULL;
		size_t cap = 0, cnt = 0;
		int slot = -1;

		name_u16_len = encode_utf16le("", name_u16, sizeof(name_u16));
		if (npkts < 1) {
			ret = FS_PATH_NOT_FOUND;
			goto reply_find;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, pattern, sizeof(pattern));
		for (char *p = pattern; *p; p++)
			if (*p == '\\')
				*p = '/';
		slash = strrchr(pattern, '/');
		if (slash) {
			size_t dlen = (size_t)(slash - pattern);
			if (dlen >= sizeof(dir_part))
				dlen = sizeof(dir_part) - 1;
			memcpy(dir_part, pattern, dlen);
			dir_part[dlen] = '\0';
			snprintf(glob_part, sizeof(glob_part), "%s", slash + 1);
		} else {
			snprintf(dir_part, sizeof(dir_part), "%.2s", pattern);
			snprintf(glob_part, sizeof(glob_part), "%s", pattern + (strlen(pattern) >= 2 ? 2 : 0));
		}
		if (strcmp(glob_part, "*.*") == 0 || glob_part[0] == '\0')
			strcpy(glob_part, "*");

		if (md_path_to_linux(dir_part, lpath, sizeof(lpath)) < 0 ||
		    !(d = opendir(lpath))) {
			ret = FS_PATH_NOT_FOUND;
			goto reply_find;
		}

		while ((de = readdir(d)) != NULL) {
			char full[PATH_MAX];
			struct stat st;
			uint8_t eattr;

			if (strcmp(de->d_name, ".") == 0 || strcmp(de->d_name, "..") == 0)
				continue;
			if (fnmatch(glob_part, de->d_name, FNM_CASEFOLD) != 0)
				continue;
			if (join_path(full, sizeof(full), lpath, de->d_name) < 0)
				continue;
			if (stat(full, &st) != 0)
				continue;
			eattr = S_ISDIR(st.st_mode) ? FS_ATTR_DIR : FS_ATTR_ARCHIVE;
			if (attr && !(eattr & attr))
				continue;
			if (attr_mask && (eattr & attr_mask))
				continue;
			if (cnt == cap) {
				size_t ncap = cap ? cap * 2 : 32;
				char **nl = realloc(list, ncap * sizeof(*nl));
				if (!nl)
					break;
				list = nl;
				cap = ncap;
			}
			list[cnt++] = strdup(de->d_name);
		}
		closedir(d);

		if (cnt == 0) {
			free(list);
			ret = FS_NO_MORE_FILES;
			goto reply_find;
		}
		qsort(list, cnt, sizeof(*list), cmp_strptr);

		for (int i = 1; i < FS_MAX_FINDS; i++) {
			if (!g_finds[i].used) {
				slot = i;
				break;
			}
		}
		if (slot < 0) {
			for (size_t j = 0; j < cnt; j++)
				free(list[j]);
			free(list);
			ret = FS_TOO_MANY_FILES;
			goto reply_find;
		}

		g_finds[slot].used = true;
		snprintf(g_finds[slot].dir, sizeof(g_finds[slot].dir), "%s", lpath);
		g_finds[slot].names = list;
		g_finds[slot].count = cnt;
		g_finds[slot].idx = 1;

		{
			char full[PATH_MAX];
			if (join_path(full, sizeof(full), lpath, list[0]) == 0)
				fill_dos_dirent(dirent_buf, list[0], full);
			name_u16_len = encode_utf16le(list[0], name_u16, sizeof(name_u16));
			ret = slot;
		}
reply_find:
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ dirent_buf, 52 };
		out[2] = (struct tlv_pkt){ name_u16, (uint32_t)name_u16_len };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 3);
		return;
	}

	case FS_CCCI_OP_FINDNEXT: {
		uint8_t dirent_buf[52] = {0};
		uint8_t name_u16[512];
		size_t name_u16_len = encode_utf16le("", name_u16, sizeof(name_u16));
		int32_t fh = 0;

		if (npkts >= 1 && pkts[0].len >= 4)
			memcpy(&fh, pkts[0].data, 4);
		if (fh <= 0 || fh >= FS_MAX_FINDS || !g_finds[fh].used) {
			ret = FS_INVALID_FILE_HANDLE;
		} else if (g_finds[fh].idx >= g_finds[fh].count) {
			ret = FS_NO_MORE_FILES;
		} else {
			const char *nm = g_finds[fh].names[g_finds[fh].idx++];
			char full[PATH_MAX];
			snprintf(full, sizeof(full), "%s/%s", g_finds[fh].dir, nm);
			fill_dos_dirent(dirent_buf, nm, full);
			name_u16_len = encode_utf16le(nm, name_u16, sizeof(name_u16));
			ret = FS_NO_ERROR;
		}
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ dirent_buf, 52 };
		out[2] = (struct tlv_pkt){ name_u16, (uint32_t)name_u16_len };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 3);
		return;
	}

	case FS_CCCI_OP_FINDCLOSE: {
		int32_t fh = 0;
		if (npkts >= 1 && pkts[0].len >= 4)
			memcpy(&fh, pkts[0].data, 4);
		if (fh > 0 && fh < FS_MAX_FINDS && g_finds[fh].used) {
			for (size_t j = 0; j < g_finds[fh].count; j++)
				free(g_finds[fh].names[j]);
			free(g_finds[fh].names);
			g_finds[fh].used = false;
		}
		ret = FS_NO_ERROR;
		goto reply_i32;
	}

	case FS_CCCI_OP_GETDISKINFO: {
		uint8_t info[84] = {0};
		uint32_t vals[14] = {
			0x12345678U, 0, 32, 2, 512, 512, 8,
			16384, 0, 8192, 100, 100, 1, 8192
		};
		char drv = 'Z';
		if (npkts >= 1) {
			decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
			if (md_path[0])
				drv = (char)toupper((unsigned char)md_path[0]);
		}
		memcpy(info, "NVRAM", 5);
		info[24] = (uint8_t)drv;
		memcpy(info + 28, vals, sizeof(vals));
		ret = FS_NO_ERROR;
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ info, 84 };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 2);
		return;
	}

	case FS_CCCI_OP_GETDRIVE: {
		uint32_t type = 0;
		if (npkts >= 1 && pkts[0].len >= 4)
			memcpy(&type, pkts[0].data, 4);
		ret = (type & 0x04) ? 'Z' : 'X';
		goto reply_i32;
	}

	case FS_CCCI_OP_GETCLUSTERSIZE:
		ret = 4096;
		goto reply_i32;

	case FS_CCCI_OP_COUNT: {
		char pattern[PATH_MAX], dir_part[PATH_MAX], glob_part[256];
		char *slash;
		DIR *d;
		struct dirent *de;
		int32_t cnt = 0;

		if (npkts >= 1) {
			decode_utf16le(pkts[0].data, pkts[0].len, pattern, sizeof(pattern));
			for (char *p = pattern; *p; p++)
				if (*p == '\\')
					*p = '/';
			slash = strrchr(pattern, '/');
			if (slash) {
				size_t dlen = (size_t)(slash - pattern);
				if (dlen >= sizeof(dir_part))
					dlen = sizeof(dir_part) - 1;
				memcpy(dir_part, pattern, dlen);
				dir_part[dlen] = '\0';
				snprintf(glob_part, sizeof(glob_part), "%s", slash + 1);
			} else {
				snprintf(dir_part, sizeof(dir_part), "%.2s", pattern);
				strcpy(glob_part, "*");
			}
			if (strcmp(glob_part, "*.*") == 0 || glob_part[0] == '\0')
				strcpy(glob_part, "*");
			if (md_path_to_linux(dir_part, lpath, sizeof(lpath)) == 0 &&
			    (d = opendir(lpath)) != NULL) {
				while ((de = readdir(d)) != NULL) {
					if (strcmp(de->d_name, ".") == 0 || strcmp(de->d_name, "..") == 0)
						continue;
					if (fnmatch(glob_part, de->d_name, FNM_CASEFOLD) == 0)
						cnt++;
				}
				closedir(d);
			}
		}
		ret = cnt;
		goto reply_i32;
	}

	case FS_CCCI_OP_LOCK_FAT:
	case FS_CCCI_OP_UNLOCK_ALL:
	case FS_CCCI_OP_CLEARDISKFLAG:
	case FS_CCCI_OP_SETDISKFLAG:
	case FS_CCCI_OP_BIN_REGION_ACCESS:
		ret = FS_NO_ERROR;
		goto reply_i32;

	case FS_CCCI_OP_CMPT_READ: {
		struct {
			uint32_t ret_bmp;
			int32_t ret_err;
		} __attribute__((packed)) hdr_ret = { 0, FS_NO_ERROR };
		int32_t vals[10] = {0};
		uint32_t op_bmp, read_len;
		int32_t seek_off, seek_whence;
		struct stat st;
		int fd;

		uval1 = 0; /* file_size */
		uval2 = 0; /* actual_read */
		if (npkts < 2 || pkts[1].len < 40) {
			hdr_ret.ret_err = FS_GENERAL_FAILURE;
			goto reply_cmpt_read;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		memcpy(vals, pkts[1].data, 40);
		op_bmp = (uint32_t)vals[0];
		seek_off = vals[5];
		seek_whence = vals[6];
		read_len = (uint32_t)vals[8];

		ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
		if (ret < 0) {
			hdr_ret.ret_err = ret;
			goto reply_cmpt_read;
		}
		if (stat(lpath, &st) != 0 || !S_ISREG(st.st_mode)) {
			hdr_ret.ret_err = parent_dir_exists(lpath) ? FS_FILE_NOT_FOUND : FS_PATH_NOT_FOUND;
			goto reply_cmpt_read;
		}

		fd = open(lpath, O_RDONLY);
		if (fd < 0) {
			hdr_ret.ret_err = FS_GENERAL_FAILURE;
			goto reply_cmpt_read;
		}
		if (op_bmp & 0x01)
			hdr_ret.ret_bmp |= 0x01;
		if (op_bmp & 0x02) {
			uval1 = (uint32_t)st.st_size;
			hdr_ret.ret_bmp |= 0x02;
		}
		if (op_bmp & 0x04) {
			lseek(fd, seek_off, seek_whence);
			hdr_ret.ret_bmp |= 0x04;
		}
		if (op_bmp & 0x08) {
			ssize_t n;
			if (read_len > FS_MAX_READ_LEN)
				read_len = FS_MAX_READ_LEN;
			n = read(fd, rw_buf, read_len);
			if (n > 0)
				uval2 = (uint32_t)n;
			hdr_ret.ret_bmp |= 0x08;
		}
		close(fd);
		if (op_bmp & 0x10)
			hdr_ret.ret_bmp |= 0x10;

reply_cmpt_read:
		out[0] = (struct tlv_pkt){ (const uint8_t *)&hdr_ret, 8 };
		out[1] = (struct tlv_pkt){ (const uint8_t *)&uval1, 4 };
		out[2] = (struct tlv_pkt){ (const uint8_t *)&uval2, 4 };
		out[3] = (struct tlv_pkt){ rw_buf, uval2 };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 4);
		return;
	}

	case FS_CCCI_OP_CMPT_WRITE: {
		struct {
			uint32_t ret_bmp;
			int32_t ret_err;
		} __attribute__((packed)) hdr_ret = { 0, FS_NO_ERROR };
		int32_t vals[11] = {0};
		uint32_t op_bmp, open_flag, write_len;
		int32_t seek_off, seek_whence, fh = -1;

		uval2 = 0; /* written */
		if (npkts < 2 || pkts[1].len < 44) {
			hdr_ret.ret_err = FS_GENERAL_FAILURE;
			goto reply_cmpt_write;
		}
		decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
		memcpy(vals, pkts[1].data, 44);
		op_bmp = (uint32_t)vals[0];
		open_flag = (uint32_t)vals[3];
		seek_off = vals[4];
		seek_whence = vals[5];
		write_len = (uint32_t)vals[7];
		fh = vals[9];

		ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
		if (ret < 0) {
			hdr_ret.ret_err = ret;
			goto reply_cmpt_write;
		}
		if (op_bmp & 0x01) {
			int oflags = O_RDWR;
			int fd;
			if (open_flag & FS_CREATE_ALWAYS)
				oflags = O_RDWR | O_CREAT | O_TRUNC;
			else if (open_flag & FS_CREATE)
				oflags = O_RDWR | O_CREAT;
			ensure_parent_dir(lpath);
			fd = open(lpath, oflags, 0660);
			if (fd < 0) {
				hdr_ret.ret_err = FS_GENERAL_FAILURE;
				goto reply_cmpt_write;
			}
			fh = alloc_fh(fd, lpath);
			if (fh < 0) {
				close(fd);
				hdr_ret.ret_err = fh;
				goto reply_cmpt_write;
			}
			hdr_ret.ret_bmp |= 0x01;
		}
		if (fh <= 0 || fh >= FS_MAX_FILES || !g_files[fh].used) {
			hdr_ret.ret_err = FS_INVALID_FILE_HANDLE;
			goto reply_cmpt_write;
		}
		if (op_bmp & 0x04) {
			lseek(g_files[fh].fd, seek_off, seek_whence);
			hdr_ret.ret_bmp |= 0x04;
		}
		if ((op_bmp & 0x08) && npkts > 2) {
			uint32_t nlen = (write_len < pkts[2].len) ? write_len : pkts[2].len;
			ssize_t n = write(g_files[fh].fd, pkts[2].data, nlen);
			if (n > 0)
				uval2 = (uint32_t)n;
			hdr_ret.ret_bmp |= 0x08;
		}
		if (op_bmp & 0x10) {
			close(g_files[fh].fd);
			g_files[fh].used = false;
			hdr_ret.ret_bmp |= 0x10;
		}

reply_cmpt_write:
		out[0] = (struct tlv_pkt){ (const uint8_t *)&hdr_ret, 8 };
		out[1] = (struct tlv_pkt){ (const uint8_t *)&fh, 4 };
		out[2] = (struct tlv_pkt){ (const uint8_t *)&uval2, 4 };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 3);
		return;
	}

	case FS_CCCI_OP_STAT: {
		uint32_t info[6] = {0};
		struct stat st;

		if (npkts < 1) {
			ret = FS_FILE_NOT_FOUND;
		} else {
			decode_utf16le(pkts[0].data, pkts[0].len, md_path, sizeof(md_path));
			ret = md_path_to_linux(md_path, lpath, sizeof(lpath));
			if (ret == 0) {
				if (stat(lpath, &st) == 0) {
					info[0] = (uint32_t)st.st_size;
					info[2] = (uint32_t)st.st_mtime;
					ret = FS_NO_ERROR;
				} else {
					ret = FS_FILE_NOT_FOUND;
				}
			}
		}
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ (const uint8_t *)info, sizeof(info) };
		write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 2);
		return;
	}

	case FS_CCCI_OP_RESTORE:
		ret = FS_FILE_NOT_FOUND;
		goto reply_i32;

	default:
		fprintf(stderr, "[mtk-ccci-fsd] unhandled FS op=0x%04x npkts=%u\n", op_id, npkts);
		ret = FS_UNSUPPORTED_DRIVER_FUNCTION;
		goto reply_i32;
	}

reply_i32:
	out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
	write_ccci_reply(fs_fd, CCCI_FS_TX, resv, op_id, out, 1);
}

static void handle_rpc_req(int rpc_fd, uint32_t resv, uint32_t op_id,
			   const struct tlv_pkt *pkts, uint32_t npkts)
{
	struct tlv_pkt out[2];
	int32_t ret = 0;

	(void)pkts;
	(void)npkts;

	if (op_id == RPC_OP_QUERY_AP_SYS_PROP) {
		uint8_t empty[64] = {0};
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ empty, sizeof(empty) };
		write_ccci_reply(rpc_fd, CCCI_RPC_TX, resv, op_id, out, 2);
		return;
	}
	if (op_id == RPC_OP_SAR_TABLE_IDX) {
		uint32_t idx = 0;
		out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
		out[1] = (struct tlv_pkt){ (const uint8_t *)&idx, 4 };
		write_ccci_reply(rpc_fd, CCCI_RPC_TX, resv, op_id, out, 2);
		return;
	}

	ret = -1;
	out[0] = (struct tlv_pkt){ (const uint8_t *)&ret, 4 };
	write_ccci_reply(rpc_fd, CCCI_RPC_TX, resv, op_id, out, 1);
}

static struct reasm_slot *find_reasm(uint32_t resv, bool create)
{
	int i, free_idx = -1;

	for (i = 0; i < FS_MAX_REASM; i++) {
		if (g_reasm[i].used && g_reasm[i].resv == resv)
			return &g_reasm[i];
		if (!g_reasm[i].used && free_idx < 0)
			free_idx = i;
	}
	if (create && free_idx >= 0) {
		g_reasm[free_idx].used = true;
		g_reasm[free_idx].resv = resv;
		g_reasm[free_idx].len = 0;
		return &g_reasm[free_idx];
	}
	return NULL;
}

static void process_fs_frame(int fs_fd, const uint8_t *buf, size_t len)
{
	uint32_t d0, resv, op_id, npkts;
	struct tlv_pkt pkts[FS_MAX_PKTS];
	struct reasm_slot *slot;
	bool more;

	if (len < 24)
		return;
	memcpy(&d0, buf, 4);
	memcpy(&resv, buf + 12, 4);
	more = (d0 & 0x80000000U) != 0;

	if (more) {
		slot = find_reasm(resv, true);
		if (!slot)
			return;
		if (slot->len == 0) {
			size_t cp = (len <= sizeof(slot->buf)) ? len : sizeof(slot->buf);
			memcpy(slot->buf, buf, cp);
			slot->len = cp;
		} else if (len > 20) {
			size_t add = len - 20;
			if (slot->len + add > sizeof(slot->buf))
				add = sizeof(slot->buf) - slot->len;
			memcpy(slot->buf + slot->len, buf + 20, add);
			slot->len += add;
		}
		return;
	}

	slot = find_reasm(resv, false);
	if (slot) {
		if (len > 20) {
			size_t add = len - 20;
			if (slot->len + add > sizeof(slot->buf))
				add = sizeof(slot->buf) - slot->len;
			memcpy(slot->buf + slot->len, buf + 20, add);
			slot->len += add;
		}
		if (parse_req(slot->buf, slot->len, &resv, &op_id, pkts, &npkts) == 0)
			handle_fs_req(fs_fd, resv, op_id, pkts, npkts);
		slot->used = false;
		slot->len = 0;
		return;
	}

	if (parse_req(buf, len, &resv, &op_id, pkts, &npkts) == 0)
		handle_fs_req(fs_fd, resv, op_id, pkts, npkts);
}

int main(int argc, char **argv)
{
	static uint8_t rx_buf[FS_MAX_STREAM_BUF];
	struct pollfd pfds[2];
	int fs_fd, rpc_fd, i;

	for (i = 1; i < argc; i++) {
		if (strcmp(argv[i], "-v") == 0 || strcmp(argv[i], "--verbose") == 0)
			g_verbose = true;
	}

	signal(SIGINT, handle_sig);
	signal(SIGTERM, handle_sig);
	signal(SIGPIPE, SIG_IGN);

	if (setup_nvram_mounts() < 0)
		return 1;

	/* Wait briefly for /dev/ccci_fs if kernel module is still probing */
	for (i = 0; i < 50 && g_running; i++) {
		fs_fd = open("/dev/ccci_fs", O_RDWR);
		if (fs_fd >= 0)
			break;
		usleep(100000);
	}
	if (fs_fd < 0) {
		perror("open /dev/ccci_fs");
		return 1;
	}

	rpc_fd = open("/dev/ccci_rpc", O_RDWR);
	if (rpc_fd < 0) {
		perror("open /dev/ccci_rpc");
		close(fs_fd);
		return 1;
	}

	fprintf(stderr, "[mtk-ccci-fsd] serving /dev/ccci_fs and /dev/ccci_rpc (overlayfs RO flash)\n");

	pfds[0].fd = fs_fd;
	pfds[0].events = POLLIN;
	pfds[1].fd = rpc_fd;
	pfds[1].events = POLLIN;

	while (g_running) {
		int pr = poll(pfds, 2, 500);
		if (pr < 0) {
			if (errno == EINTR)
				continue;
			perror("poll");
			break;
		}
		if (pr == 0)
			continue;

		if (pfds[0].revents & POLLIN) {
			ssize_t n = read(fs_fd, rx_buf, sizeof(rx_buf));
			if (n > 0)
				process_fs_frame(fs_fd, rx_buf, (size_t)n);
		}
		if (pfds[1].revents & POLLIN) {
			ssize_t n = read(rpc_fd, rx_buf, sizeof(rx_buf));
			if (n > 0) {
				uint32_t resv, op_id, npkts;
				struct tlv_pkt pkts[FS_MAX_PKTS];
				if (parse_req(rx_buf, (size_t)n, &resv, &op_id, pkts, &npkts) == 0)
					handle_rpc_req(rpc_fd, resv, op_id, pkts, npkts);
			}
		}
	}

	close_all_files();
	close(rpc_fd);
	close(fs_fd);
	return 0;
}
