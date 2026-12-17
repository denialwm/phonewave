/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Native UFW1/UFF1 worker for the Goodix GF3626 (Milan) capacitive fingerprint
 * sensor on Microtrust Beanpod iSEE TEE (Lenovo Idea Tab Pro / tb373fu).
 *
 * Talks to the signed Goodix TA (7778c03fc30c4dd0a319ea29643d4d4b.ta) over
 * /dev/tee0, controls power/reset and interrupts via /dev/tee_fp, loads the
 * vendor anti-spoofing and mistouch weights read-only from stock vendor_b's
 * libgf_hal.so, and authorizes enrollment via Denial's root Gatekeeper broker.
 * Templates are stored sealed by the TA via Beanpod's VFS/RPMB storage. */
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/tee.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define GOODIX_NATIVE_GROUP 941003u

static volatile sig_atomic_t worker_stopping;

#include "../goodix/goodix-authorization.h"
#include "gf3626-packets.h"

#define GF_TEE_DEVICE		"/dev/tee0"
#define GF_FP_DEVICE		"/dev/tee_fp"
#define GF_HAL_SO_PATH		"/run/stock-firmware/vendor/lib64/libgf_hal.so"
#define GF_RUNTIME		"/run/phonewave-fingerprint"
#define GF_SOCKET		GF_RUNTIME "/worker.sock"
#define GF_SHM_SIZE		0x80000u

/* Goodix GF3626 TA UUID: 7778c03f-c30c-4dd0-a319-ea29643d4d4b */
static const uint8_t gf_ta_uuid[16] = {
	0x77, 0x78, 0xc0, 0x3f, 0xc3, 0x0c, 0x4d, 0xd0,
	0xa3, 0x19, 0xea, 0x29, 0x64, 0x3d, 0x4d, 0x4b,
};

struct gf_ctx {
	int tee_fd;
	int fp_fd;
	int ctrl_fd;
	uint32_t session;
	bool session_open;
	int shm_fd;
	int32_t shm_id;
	size_t shm_size;
	uint8_t *shm_buf;
	uint8_t *irq_buf;
	bool powered;
	bool initialized;
	bool broken;
	bool resident;
	FILE *records;
};

static int64_t monotonic_ms(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0)
		return 0;
	return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static void resident_notify(const char *msg)
{
	const char *path = getenv("NOTIFY_SOCKET");
	struct sockaddr_un addr = { .sun_family = AF_UNIX };

	if (!path || !*path || strlen(path) >= sizeof(addr.sun_path))
		return;
	size_t len = strlen(path);
	memcpy(addr.sun_path, path, len + 1);
	if (path[0] == '@')
		addr.sun_path[0] = '\0';
	int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
	if (fd >= 0) {
		sendto(fd, msg, strlen(msg), MSG_NOSIGNAL,
		       (const struct sockaddr *)&addr,
		       (socklen_t)(offsetof(struct sockaddr_un, sun_path) + len + 1));
		close(fd);
	}
}

static void on_signal(int sig)
{
	(void)sig;
	worker_stopping = 1;
}

static int emit_line(struct gf_ctx *g, const char *line)
{
	return fprintf(g->records, "%s\n", line) < 0 || fflush(g->records) ? -EPIPE : 0;
}

static int gf_open_session(struct gf_ctx *g)
{
	struct {
		struct tee_ioctl_open_session_arg arg;
		struct tee_ioctl_param params[4];
	} ob = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&ob,
		.buf_len = sizeof(ob),
	};

	memcpy(ob.arg.uuid, gf_ta_uuid, 16);
	ob.arg.clnt_login = TEE_IOCTL_LOGIN_PUBLIC;
	ob.arg.num_params = 4;
	if (ioctl(g->tee_fd, TEE_IOC_OPEN_SESSION, &bd) < 0)
		return -errno;
	if (ob.arg.ret != 0) {
		fprintf(stderr, "gf3626-worker: open_session ret=0x%x orig=%u\n",
			ob.arg.ret, ob.arg.ret_origin);
		return -EIO;
	}
	g->session = ob.arg.session;
	g->session_open = true;

	struct tee_ioctl_shm_alloc_data sd = { .size = GF_SHM_SIZE };
	int shm_fd = ioctl(g->tee_fd, TEE_IOC_SHM_ALLOC, &sd);
	if (shm_fd < 0) {
		int e = errno;
		struct tee_ioctl_close_session_arg cs = { .session = g->session };
		ioctl(g->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		g->session_open = false;
		return -e;
	}
	if (sd.size < GF_SHM_SIZE) {
		close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = g->session };
		ioctl(g->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		g->session_open = false;
		return -ENOMEM;
	}
	uint8_t *buf = mmap(NULL, sd.size, PROT_READ | PROT_WRITE,
			    MAP_SHARED, shm_fd, 0);
	if (buf == MAP_FAILED) {
		int e = errno;
		close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = g->session };
		ioctl(g->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		g->session_open = false;
		return -e;
	}
	g->shm_fd = shm_fd;
	g->shm_id = sd.id;
	g->shm_size = sd.size;
	g->shm_buf = buf;
	return 0;
}

static void gf_close_session(struct gf_ctx *g)
{
	if (g->shm_buf && g->shm_buf != MAP_FAILED) {
		explicit_bzero(g->shm_buf, g->shm_size);
		munmap(g->shm_buf, g->shm_size);
		g->shm_buf = NULL;
	}
	if (g->shm_fd >= 0) {
		close(g->shm_fd);
		g->shm_fd = -1;
	}
	if (g->session_open && g->tee_fd >= 0) {
		struct tee_ioctl_close_session_arg cs = { .session = g->session };
		ioctl(g->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		g->session_open = false;
	}
}

/* Invoke Goodix TA command. Returns >= 0 for GF status code (0 = GF_SUCCESS),
 * or < 0 for transport/ioctl error (marks session broken). */
static int gf_invoke(struct gf_ctx *g, uint32_t cmd_id,
		     void *payload, uint32_t plen)
{
	size_t total = gf_encode_cmd(g->shm_buf, g->shm_size, cmd_id, payload, plen);
	if (!total)
		return -EMSGSIZE;

	struct {
		struct tee_ioctl_invoke_arg arg;
		struct tee_ioctl_param params[4];
	} iv = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&iv,
		.buf_len = sizeof(iv),
	};
	iv.arg.func = 1;
	iv.arg.session = g->session;
	iv.arg.num_params = 4;
	iv.params[0].attr = TEE_IOCTL_PARAM_ATTR_TYPE_MEMREF_INOUT;
	iv.params[0].a = 0;
	iv.params[0].b = total;
	iv.params[0].c = (uint64_t)g->shm_id;

	if (ioctl(g->tee_fd, TEE_IOC_INVOKE, &bd) < 0) {
		int e = errno;
		fprintf(stderr, "gf3626-worker: invoke cmd=0x%x ioctl: %s\n",
			cmd_id, strerror(e));
		g->broken = true;
		return -e;
	}
	if (iv.arg.ret != 0) {
		fprintf(stderr, "gf3626-worker: invoke cmd=0x%x tee_ret=0x%x orig=%u\n",
			cmd_id, iv.arg.ret, iv.arg.ret_origin);
		g->broken = true;
		return -EIO;
	}
	uint32_t status = gf_decode_status(g->shm_buf, total);
	if (payload && plen)
		memcpy(payload, g->shm_buf + GF_CA_HDR_SIZE, plen);
	return (int)status;
}

static int gf_power_on(struct gf_ctx *g)
{
	if (g->powered)
		return 0;
	if (g->fp_fd < 0)
		return -ENODEV;
	if (ioctl(g->fp_fd, TEE_FP_IOC_ENABLE_POWER) < 0)
		return -errno;
	g->powered = true;
	return 0;
}

static void gf_power_off(struct gf_ctx *g)
{
	if (!g->powered || g->fp_fd < 0)
		return;
	if (g->initialized && g->session_open && !g->broken) {
		uint8_t ex[GF_LEN_EXIT] = { 0 };
		(void)gf_invoke(g, GF_CMD_EXIT, ex, sizeof(ex));
	}
	g->initialized = false;
	(void)ioctl(g->fp_fd, TEE_FP_IOC_DISABLE_POWER);
	g->powered = false;
}

static void gf_drain_irq(struct gf_ctx *g)
{
	struct pollfd p = { .fd = g->fp_fd, .events = POLLIN };
	while (poll(&p, 1, 0) > 0 && (p.revents & POLLIN)) {
		uint32_t seq;
		if (read(g->fp_fd, &seq, sizeof(seq)) <= 0)
			break;
	}
}

static int gf_irq_level(struct gf_ctx *g)
{
	struct tee_fp_state st = { 0 };
	if (ioctl(g->fp_fd, TEE_FP_IOC_GET_STATE, &st) < 0)
		return -errno;
	return st.irq_level ? 1 : 0;
}

static int read_elf_symbol(const uint8_t *elf, size_t elen, const char *name,
			   void *dst, size_t want_len)
{
	if (elen < sizeof(Elf64_Ehdr))
		return -EINVAL;
	const Elf64_Ehdr *eh = (const Elf64_Ehdr *)elf;
	if (memcmp(eh->e_ident, ELFMAG, SELFMAG) != 0 ||
	    eh->e_ident[EI_CLASS] != ELFCLASS64 ||
	    eh->e_shoff >= elen || eh->e_phoff >= elen)
		return -EINVAL;
	if ((size_t)eh->e_shnum * sizeof(Elf64_Shdr) > elen - eh->e_shoff ||
	    (size_t)eh->e_phnum * sizeof(Elf64_Phdr) > elen - eh->e_phoff)
		return -EINVAL;

	const Elf64_Shdr *sh = (const Elf64_Shdr *)(elf + eh->e_shoff);
	const Elf64_Phdr *ph = (const Elf64_Phdr *)(elf + eh->e_phoff);

	for (uint16_t i = 0; i < eh->e_shnum; i++) {
		if (sh[i].sh_type != SHT_DYNSYM && sh[i].sh_type != SHT_SYMTAB)
			continue;
		if (sh[i].sh_link >= eh->e_shnum ||
		    sh[i].sh_offset >= elen || sh[i].sh_size > elen - sh[i].sh_offset)
			continue;
		const Elf64_Shdr *strsh = &sh[sh[i].sh_link];
		if (strsh->sh_offset >= elen || strsh->sh_size > elen - strsh->sh_offset)
			continue;
		const Elf64_Sym *syms = (const Elf64_Sym *)(elf + sh[i].sh_offset);
		size_t nsyms = sh[i].sh_size / sizeof(Elf64_Sym);
		const char *strs = (const char *)(elf + strsh->sh_offset);
		size_t str_len = strsh->sh_size;

		for (size_t j = 0; j < nsyms; j++) {
			if (syms[j].st_name >= str_len)
				continue;
			const char *sname = strs + syms[j].st_name;
			size_t maxn = str_len - syms[j].st_name;
			if (strnlen(sname, maxn) == maxn || strcmp(sname, name) != 0)
				continue;
			uint64_t va = syms[j].st_value;
			for (uint16_t k = 0; k < eh->e_phnum; k++) {
				if (ph[k].p_type != PT_LOAD)
					continue;
				if (va < ph[k].p_vaddr ||
				    va - ph[k].p_vaddr > ph[k].p_filesz ||
				    want_len > ph[k].p_filesz - (va - ph[k].p_vaddr))
					continue;
				size_t off = (size_t)(ph[k].p_offset + (va - ph[k].p_vaddr));
				if (off > elen || want_len > elen - off)
					return -EINVAL;
				memcpy(dst, elf + off, want_len);
				return 0;
			}
		}
	}
	return -ENOENT;
}

static int gf_upload_model_buf(struct gf_ctx *g, const uint8_t *model_buf)
{
	uint8_t *pkt = malloc(GF_LEN_MODEL_CHUNK_PKT);
	if (!pkt)
		return -ENOMEM;

	int rc = 0;
	for (uint32_t i = 0; i < GF_MODEL_NUM_CHUNKS; i++) {
		gf_build_model_chunk(pkt, model_buf, i);
		int st = gf_invoke(g, GF_CMD_INIT_MODEL, pkt, GF_LEN_MODEL_CHUNK_PKT);
		if (st != 0) {
			fprintf(stderr, "gf3626-worker: model chunk %u failed: %d\n", i, st);
			rc = st < 0 ? st : -EIO;
			break;
		}
	}
	free(pkt);
	return rc;
}

static int gf_upload_models(struct gf_ctx *g, const uint8_t *cfg)
{
	uint32_t chip = gf_get32(cfg + GF_CFG_CHIP_TYPE_OFF);
	uint32_t mistouch = gf_get32(cfg + GF_CFG_MISTOUCH_OFF);
	uint8_t asp_en = cfg[GF_CFG_ASP_ENABLE_OFF];
	uint8_t asp_b = cfg[GF_CFG_ASP_TYPE_B_OFF];

	if (!asp_en && !mistouch)
		return 0;

	int fd = open(GF_HAL_SO_PATH, O_RDONLY | O_CLOEXEC);
	if (fd < 0) {
		fprintf(stderr, "gf3626-worker: open %s: %s\n",
			GF_HAL_SO_PATH, strerror(errno));
		return -errno;
	}
	struct stat st;
	if (fstat(fd, &st) < 0 || st.st_size <= 0 || st.st_size > 64 * 1024 * 1024) {
		close(fd);
		return -EINVAL;
	}
	size_t elen = (size_t)st.st_size;
	uint8_t *elf = mmap(NULL, elen, PROT_READ, MAP_PRIVATE, fd, 0);
	close(fd);
	if (elf == MAP_FAILED)
		return -errno;

	uint8_t *model = calloc(1, GF_LEN_MODEL_BUF);
	if (!model) {
		munmap(elf, elen);
		return -ENOMEM;
	}

	int rc = 0;
	if (asp_en) {
		const char *s1 = asp_b ? "__asp_Cap_B_2_bin" : "__asp_Cap_A_4_bin";
		const char *s2 = asp_b ? "__asp_Cap_B_Retry_1_bin" : "__asp_Cap_A_Retry_1_bin";
		rc = read_elf_symbol(elf, elen, s1, model + GF_MODEL_DATA1_OFF,
				     GF_MODEL_ASP1_LEN);
		if (!rc)
			rc = read_elf_symbol(elf, elen, s2, model + GF_MODEL_DATA2_OFF,
					     GF_MODEL_ASP2_LEN);
		if (!rc) {
			gf_put32(model + GF_MODEL_LEN1_OFF, GF_MODEL_ASP1_LEN);
			gf_put32(model + GF_MODEL_LEN2_OFF, GF_MODEL_ASP2_LEN);
			rc = gf_upload_model_buf(g, model);
		} else {
			fprintf(stderr, "gf3626-worker: missing ASP weights (%s/%s): %d\n",
				s1, s2, rc);
		}
	}

	if (!rc && mistouch) {
		const char *msym = "DLWeightLightDubaiB4_4_4_0MisTouch";
		if (chip != GF_CHIP_GF3626)
			fprintf(stderr, "gf3626-worker: unexpected chip 0x%x for mistouch\n",
				chip);
		memset(model, 0, GF_LEN_MODEL_BUF);
		gf_put32(model + GF_MODEL_TYPE_OFF, 1u);
		gf_put32(model + GF_MODEL_MISTOUCH_LEN_OFF, GF_MODEL_MISTOUCH_WORDS);
		rc = read_elf_symbol(elf, elen, msym, model + GF_MODEL_DATA1_OFF,
				     GF_MODEL_MISTOUCH_BYTES);
		if (!rc)
			rc = gf_upload_model_buf(g, model);
		else
			fprintf(stderr, "gf3626-worker: missing mistouch weights (%s): %d\n",
				msym, rc);
	}

	free(model);
	munmap(elf, elen);
	return rc;
}

static int gf_cancel_sensor(struct gf_ctx *g)
{
	uint8_t buf[GF_LEN_CANCEL] = { 0 };
	int st = gf_invoke(g, GF_CMD_CANCEL, buf, sizeof(buf));
	return st < 0 ? st : 0;
}

static int gf_ensure_init(struct gf_ctx *g)
{
	if (g->initialized)
		return 0;

	int rc = gf_power_on(g);
	if (rc)
		return rc;

	uint8_t detect[GF_LEN_DETECT_SENSOR] = { 0 };
	int st = -EIO;
	for (int attempt = 0; attempt < 4; attempt++) {
		memset(detect, 0, sizeof(detect));
		st = gf_invoke(g, GF_CMD_DETECT_SENSOR, detect, sizeof(detect));
		if (st == 0)
			break;
		if (st < 0)
			return st;
		(void)ioctl(g->fp_fd, TEE_FP_IOC_RESET);
		usleep(20000);
	}
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: detect_sensor failed: %d\n", st);
		return -EIO;
	}

	uint8_t init[GF_LEN_INIT] = { 0 };
	st = gf_invoke(g, GF_CMD_INIT, init, sizeof(init));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: init failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}

	rc = gf_upload_models(g, detect + GF_DETECT_CFG_OFF);
	if (rc)
		return rc;

	uint8_t fin[GF_LEN_INIT_FINISHED] = { 0 };
	st = gf_invoke(g, GF_CMD_INIT_FINISHED, fin, sizeof(fin));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: init_finished failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}

	uint8_t post[GF_LEN_POST_INIT] = { 0 };
	post[GF_TA_HDR_SIZE] = detect[GF_DETECT_CFG_OFF + GF_CFG_MT_FLAG_OFF];
	st = gf_invoke(g, GF_CMD_POST_INIT, post, sizeof(post));
	if (st != 0)
		fprintf(stderr, "gf3626-worker: post_init (0x455) returned %d\n", st);

	uint8_t grp[GF_LEN_SET_ACTIVE_GROUP] = { 0 };
	st = gf_invoke(g, GF_CMD_SET_ACTIVE_GROUP, grp, sizeof(grp));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: set_active_group failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}

	/* Put sensor to sleep until an operation explicitly arms it. */
	(void)gf_cancel_sensor(g);
	gf_drain_irq(g);
	g->initialized = true;
	return 0;
}

static int read_control_line(struct gf_ctx *g, char *line, size_t cap, int timeout_ms)
{
	size_t used = 0;
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	while (used + 1 < cap) {
		if (worker_stopping)
			return -ECANCELED;
		if (g->resident)
			resident_notify("WATCHDOG=1");
		int wait = 500;
		if (timeout_ms >= 0) {
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0)
				return -ETIMEDOUT;
			if (rem < wait)
				wait = (int)rem;
		}
		struct pollfd p = { .fd = g->ctrl_fd, .events = POLLIN };
		int r = poll(&p, 1, wait);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -errno;
		if (!r)
			continue;
		if (p.revents & (POLLERR | POLLNVAL))
			return -EIO;
		char c;
		ssize_t n = read(g->ctrl_fd, &c, 1);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -ECANCELED;
		if (c == '\n') {
			line[used] = '\0';
			return 0;
		}
		if ((unsigned char)c < ' ' || (unsigned char)c > '~')
			return -EPROTO;
		line[used++] = c;
	}
	return -EOVERFLOW;
}

/* Process one hardware IRQ through Goodix's multi-step GF_CMD_IRQ state machine.
 * Returns >= 0 for final GF status, or < 0 for transport error. */
static int gf_process_irq(struct gf_ctx *g, uint32_t *irq_type_out)
{
	uint8_t *buf = g->irq_buf;
	gf_build_irq(buf);

	int st = gf_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
	if (st < 0)
		return st;

	uint32_t irq_type = gf_get32(buf + GF_IRQ_TYPE_OFF);
	uint32_t step = gf_get32(buf + GF_IRQ_STEP_OFF);
	uint32_t op = gf_get32(buf + GF_IRQ_OP_OFF);

	if (st == 0 && step == 4u) {
		st = gf_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
		if (st < 0)
			return st;
		irq_type |= gf_get32(buf + GF_IRQ_TYPE_OFF);
		step = gf_get32(buf + GF_IRQ_STEP_OFF);
		op = gf_get32(buf + GF_IRQ_OP_OFF);
	}
	if (st == 0 && step == 5u) {
		st = gf_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
		if (st < 0)
			return st;
		irq_type |= gf_get32(buf + GF_IRQ_TYPE_OFF);
		step = gf_get32(buf + GF_IRQ_STEP_OFF);
		op = gf_get32(buf + GF_IRQ_OP_OFF);
	}
	if ((irq_type & GF_IRQ_FINGER_DOWN_MASK) && step == 2u && op != 0x2fu) {
		st = gf_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
		if (st < 0)
			return st;
		irq_type |= gf_get32(buf + GF_IRQ_TYPE_OFF);
	}
	if (st == (int)GF_ERROR_MATCH_FAIL_AND_RETRY) {
		st = gf_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
		if (st < 0)
			return st;
		irq_type |= gf_get32(buf + GF_IRQ_TYPE_OFF);
	}
	if (irq_type & GF_IRQ_RESET_MASK) {
		fprintf(stderr, "gf3626-worker: sensor requested reset (irq=0x%x)\n",
			irq_type);
		(void)ioctl(g->fp_fd, TEE_FP_IOC_RESET);
	}

	if (irq_type_out)
		*irq_type_out = irq_type;
	return st;
}

/* Wait for an IRQ on /dev/tee_fp while watching ctrl_fd for cancel or suspend.
 * Returns 0 on IRQ ready, 1 on suspend/resume cycle needing re-arm,
 * 2 on suspend/resume cycle with sensor kept armed, or < 0 on cancel/timeout/error. */
static int gf_wait_irq(struct gf_ctx *g, bool allow_suspend, int timeout_ms)
{
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	if (gf_irq_level(g) > 0) {
		gf_drain_irq(g);
		return 0;
	}

	while (!worker_stopping) {
		if (g->resident)
			resident_notify("WATCHDOG=1");
		int wait = 500;
		if (timeout_ms >= 0) {
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0)
				return -ETIMEDOUT;
			if (rem < wait)
				wait = (int)rem;
		}
		struct pollfd p[2] = {
			{ .fd = g->ctrl_fd, .events = POLLIN },
			{ .fd = g->fp_fd, .events = POLLIN },
		};
		int r = poll(p, 2, wait);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -errno;
		if (!r)
			continue;

		if (p[0].revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) {
			char cmd[64];
			int cr = read_control_line(g, cmd, sizeof(cmd), 100);
			if (cr < 0)
				return -ECANCELED;
			if (allow_suspend && !strcmp(cmd, "suspend")) {
				/* Keep the sensor powered and armed in authenticate standby across
				 * s2idle so a touch on the side sensor can assert its wakeup IRQ,
				 * and leave /dev/tee_fp unread until resume so the wakeup event is
				 * picked up immediately by the standby loop. */
				if (emit_line(g, "UFW1 suspended") < 0)
					return -EPIPE;
				while (!worker_stopping) {
					cr = read_control_line(g, cmd, sizeof(cmd), -1);
					if (cr < 0)
						return -ECANCELED;
					if (!strcmp(cmd, "resume")) {
						if (emit_line(g, "UFW1 resumed") < 0)
							return -EPIPE;
						return 2;
					}
				}
				return -ECANCELED;
			}
			return -ECANCELED;
		}

		if (p[1].revents & POLLIN) {
			uint32_t seq;
			if (read(g->fp_fd, &seq, sizeof(seq)) <= 0)
				return -EIO;
			return 0;
		}
	}
	return -ECANCELED;
}

static int gf_wait_finger_up(struct gf_ctx *g, int timeout_ms)
{
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	while (!worker_stopping) {
		int rem = -1;
		if (timeout_ms >= 0) {
			int64_t left = deadline - monotonic_ms();
			if (left <= 0)
				return -ETIMEDOUT;
			rem = (int)left;
		}
		int wr = gf_wait_irq(g, false, rem);
		if (wr < 0)
			return wr;
		uint32_t irq_type = 0;
		int st = gf_process_irq(g, &irq_type);
		if (st < 0)
			return st;
		if (irq_type & GF_IRQ_FINGER_UP_MASK)
			return 0;
	}
	return -ECANCELED;
}

static int gf_save_template(struct gf_ctx *g, uint32_t gid, uint32_t fid)
{
	uint8_t buf[GF_LEN_SAVE] = { 0 };
	gf_put32(buf + GF_TA_HDR_SIZE, gid);
	gf_put32(buf + GF_TA_HDR_SIZE + 4u, fid);
	int st = gf_invoke(g, GF_CMD_SAVE, buf, sizeof(buf));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: save(gid=%u, fid=%u) failed: %d\n",
			gid, fid, st);
		return st < 0 ? st : -EIO;
	}
	return 0;
}

static int gf_authorize(struct gf_ctx *g, uint8_t hat_out[GF_HAT_SIZE])
{
	uint8_t pre[GF_LEN_PRE_ENROLL] = { 0 };
	int st = gf_invoke(g, GF_CMD_PRE_ENROLL, pre, sizeof(pre));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: pre_enroll failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}
	uint64_t challenge = gf_get64(pre + GF_TA_HDR_SIZE);
	if (!challenge)
		return -EPROTO;

	int rc;
	if (authorization_available()) {
		rc = worker_authorize(NULL, challenge, hat_out);
	} else {
		if (fprintf(g->records, "UFW1 challenge %llu\n",
			    (unsigned long long)challenge) < 0 ||
		    fflush(g->records))
			return -EPIPE;
		char line[16];
		rc = read_control_line(g, line, sizeof(line), 30000);
		if (!rc && strcmp(line, "hat"))
			rc = -ENOKEY;
		size_t used = 0;
		int64_t deadline = monotonic_ms() + 30000;
		while (!rc && used < GF_HAT_SIZE) {
			if (worker_stopping) {
				rc = -ECANCELED;
				break;
			}
			if (g->resident)
				resident_notify("WATCHDOG=1");
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0) {
				rc = -ETIMEDOUT;
				break;
			}
			struct pollfd p = { .fd = g->ctrl_fd, .events = POLLIN };
			int r = poll(&p, 1, rem > 500 ? 500 : (int)rem);
			if (r < 0 && errno == EINTR)
				continue;
			if (r < 0) {
				rc = -errno;
				break;
			}
			if (!r)
				continue;
			ssize_t n = read(g->ctrl_fd, hat_out + used, GF_HAT_SIZE - used);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0)
				rc = -ENOKEY;
			else
				used += (size_t)n;
		}
	}
	if (rc)
		explicit_bzero(hat_out, GF_HAT_SIZE);
	return rc;
}

static int do_enroll(struct gf_ctx *g)
{
	int rc = gf_ensure_init(g);
	if (rc)
		return rc;

	uint8_t hat[GF_HAT_SIZE] = { 0 };
	rc = gf_authorize(g, hat);
	if (rc)
		return rc;

	uint8_t ebuf[GF_LEN_ENROLL];
	gf_build_enroll(ebuf, 0u, hat);
	explicit_bzero(hat, sizeof(hat));

	int st = gf_invoke(g, GF_CMD_ENROLL, ebuf, sizeof(ebuf));
	explicit_bzero(ebuf, sizeof(ebuf));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: enroll start failed: %d\n", st);
		uint8_t post[GF_LEN_POST_ENROLL] = { 0 };
		(void)gf_invoke(g, GF_CMD_POST_ENROLL, post, sizeof(post));
		return st < 0 ? st : -EACCES;
	}
	gf_drain_irq(g);

	rc = emit_line(g, "UFW1 prepared");
	if (rc)
		goto abort_enroll;

	uint32_t total = 0;
	uint32_t last_rem = 1;
	uint32_t fid = 0;
	uint32_t gid = 0;

	for (int iter = 0; iter < 120 && !worker_stopping; iter++) {
		char cmd[64];
		rc = read_control_line(g, cmd, sizeof(cmd), 120000);
		if (rc)
			goto abort_enroll;
		if (strcmp(cmd, "capture")) {
			rc = -EPROTO;
			goto abort_enroll;
		}

		bool finger_up = false;
		bool got_image = false;
		int img_status = (int)GF_ERROR_ACQUIRED_PARTIAL;

		while (!got_image && !worker_stopping) {
			rc = gf_wait_irq(g, false, 120000);
			if (rc < 0)
				goto abort_enroll;
			uint32_t irq_type = 0;
			int ir = gf_process_irq(g, &irq_type);
			if (ir < 0) {
				rc = ir;
				goto abort_enroll;
			}
			if (irq_type & GF_IRQ_FINGER_UP_MASK)
				finger_up = true;
			if (irq_type & GF_IRQ_IMAGE_MASK) {
				got_image = true;
				img_status = ir;
			} else if (ir != 0 && gf_is_retryable_status((uint32_t)ir)) {
				got_image = true;
				img_status = ir;
			}
		}
		if (!got_image) {
			rc = -ECANCELED;
			goto abort_enroll;
		}

		rc = emit_line(g, "UFW1 captured");
		if (rc)
			goto abort_enroll;

		uint32_t sample_code = 3;
		uint32_t rem = last_rem;

		if (img_status == 0) {
			gid = gf_get32(g->irq_buf + GF_IRQ_GID_OFF);
			fid = gf_get32(g->irq_buf + GF_IRQ_FID_OFF);
			rem = gf_get16(g->irq_buf + GF_IRQ_SAMPLES_REM_OFF);
			if (total == 0)
				total = rem + 1u;
			if (total > 100u)
				total = 100u;
			last_rem = rem;
			sample_code = 0;
		} else if (gf_is_retryable_status((uint32_t)img_status)) {
			if (total == 0) {
				total = 15u;
				rem = 15u;
			}
			sample_code = 3;
		} else {
			fprintf(stderr, "gf3626-worker: enroll irq status=%d\n", img_status);
			if (total == 0) {
				total = 15u;
				rem = 15u;
			}
			sample_code = 3;
		}

		if (fprintf(g->records, "UFW1 sample %u %u 0 %u\n",
			    sample_code, rem, total) < 0 ||
		    fflush(g->records)) {
			rc = -EPIPE;
			goto abort_enroll;
		}

		rc = read_control_line(g, cmd, sizeof(cmd), 10000);
		if (rc)
			goto abort_enroll;
		if (strcmp(cmd, "finish")) {
			rc = -EPROTO;
			goto abort_enroll;
		}

		if (sample_code == 0 && rem == 0) {
			if (fid == 0) {
				rc = -EIO;
				goto abort_enroll;
			}
			rc = gf_save_template(g, gid, fid);
			if (rc)
				goto abort_enroll;
			uint8_t post[GF_LEN_POST_ENROLL] = { 0 };
			(void)gf_invoke(g, GF_CMD_POST_ENROLL, post, sizeof(post));
			(void)gf_cancel_sensor(g);
			if (!g->resident)
				gf_power_off(g);
			rc = emit_line(g, "UFW1 cleaned");
			if (rc)
				return rc;
			if (fprintf(g->records, "UFF1 result 0 %u\n", fid) < 0 ||
			    fflush(g->records))
				return -EPIPE;
			return 0;
		}

		if (!finger_up) {
			rc = gf_wait_finger_up(g, -1);
			if (rc)
				goto abort_enroll;
		}
		rc = emit_line(g, "UFW1 idle");
		if (rc)
			goto abort_enroll;
	}
	rc = -ECANCELED;

abort_enroll:
	if (!g->broken && g->session_open) {
		uint8_t post[GF_LEN_POST_ENROLL] = { 0 };
		(void)gf_cancel_sensor(g);
		(void)gf_invoke(g, GF_CMD_POST_ENROLL, post, sizeof(post));
	}
	return rc;
}

static int gf_arm_authenticate(struct gf_ctx *g)
{
	uint8_t abuf[GF_LEN_AUTHENTICATE];
	gf_build_authenticate(abuf, 0u, 0u);
	int st = gf_invoke(g, GF_CMD_AUTHENTICATE, abuf, sizeof(abuf));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: authenticate start failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}
	gf_drain_irq(g);
	return 0;
}

static int do_verify(struct gf_ctx *g)
{
	int rc = gf_ensure_init(g);
	if (rc)
		return rc;
	rc = gf_arm_authenticate(g);
	if (rc)
		return rc;

	rc = emit_line(g, "UFW1 standby");
	if (rc)
		goto abort_verify;

	bool finger_up = false;
	bool got_image = false;
	int img_status = (int)GF_ERROR_NOT_MATCH;

	/* Wait in standby until finger touch IRQ fires. */
	while (!worker_stopping) {
		rc = gf_wait_irq(g, true, -1);
		if (rc < 0)
			goto abort_verify;
		if (rc == 1) {
			/* Resumed after power-off: re-arm authenticate and continue standby. */
			rc = gf_arm_authenticate(g);
			if (rc)
				goto abort_verify;
			continue;
		}
		if (rc == 2) {
			/* Resumed while still armed: re-check pending/live IRQ immediately. */
			continue;
		}

		uint32_t irq_type = 0;
		int ir = gf_process_irq(g, &irq_type);
		if (ir < 0) {
			rc = ir;
			goto abort_verify;
		}
		if (irq_type & GF_IRQ_FINGER_UP_MASK)
			finger_up = true;
		if (irq_type & GF_IRQ_IMAGE_MASK) {
			got_image = true;
			img_status = ir;
			break;
		}
		if (irq_type & GF_IRQ_FINGER_DOWN_MASK)
			break;
		if (irq_type & GF_IRQ_RESET_MASK) {
			rc = gf_arm_authenticate(g);
			if (rc)
				goto abort_verify;
		}
	}
	if (worker_stopping) {
		rc = -ECANCELED;
		goto abort_verify;
	}

	rc = emit_line(g, "UFW1 down");
	if (rc)
		goto abort_verify;

	char cmd[64];
	for (;;) {
		rc = read_control_line(g, cmd, sizeof(cmd), 15000);
		if (rc)
			goto abort_verify;
		if (!strcmp(cmd, "suspend")) {
			rc = emit_line(g, "UFW1 suspend-busy");
			if (rc)
				goto abort_verify;
			continue;
		}
		if (strcmp(cmd, "capture")) {
			rc = -EPROTO;
			goto abort_verify;
		}
		break;
	}

	/* If only FINGER_DOWN arrived so far, wait for the IMAGE IRQ. */
	while (!got_image && !worker_stopping) {
		rc = gf_wait_irq(g, false, 5000);
		if (rc < 0) {
			if (rc == -ETIMEDOUT) {
				img_status = (int)GF_ERROR_TOO_FAST;
				got_image = true;
				break;
			}
			goto abort_verify;
		}
		uint32_t irq_type = 0;
		int ir = gf_process_irq(g, &irq_type);
		if (ir < 0) {
			rc = ir;
			goto abort_verify;
		}
		if (irq_type & GF_IRQ_FINGER_UP_MASK)
			finger_up = true;
		if (irq_type & GF_IRQ_IMAGE_MASK) {
			got_image = true;
			img_status = ir;
		} else if (ir != 0 && (ir == (int)GF_ERROR_NOT_MATCH ||
				       gf_is_retryable_status((uint32_t)ir))) {
			got_image = true;
			img_status = ir;
		}
	}

	rc = emit_line(g, "UFW1 captured");
	if (rc)
		goto abort_verify;

	uint32_t code = 1;
	uint32_t fid = 0;
	if (img_status == 0) {
		uint32_t gid = gf_get32(g->irq_buf + GF_IRQ_GID_OFF);
		fid = gf_get32(g->irq_buf + GF_IRQ_FID_OFF);
		if (fid != 0) {
			code = 0;
			if (g->irq_buf[GF_IRQ_UPDATE_FLAG_OFF] != 0)
				(void)gf_save_template(g, gid, fid);
		}
	} else if (img_status == (int)GF_ERROR_NOT_MATCH ||
		   img_status == (int)GF_ERROR_MATCH_FAIL_AND_RETRY) {
		code = 1;
	} else if (gf_is_retryable_status((uint32_t)img_status)) {
		code = 3;
	} else {
		fprintf(stderr, "gf3626-worker: verify status=%d\n", img_status);
		code = 1;
	}

	if (fprintf(g->records, "UFW1 sample %u 0 %u 0\n", code, fid) < 0 ||
	    fflush(g->records)) {
		rc = -EPIPE;
		goto abort_verify;
	}

	rc = read_control_line(g, cmd, sizeof(cmd), 10000);
	if (rc)
		goto abort_verify;
	if (strcmp(cmd, "finish")) {
		rc = -EPROTO;
		goto abort_verify;
	}

	if (code != 0 && !finger_up && !worker_stopping)
		(void)gf_wait_finger_up(g, 2500);

	(void)gf_cancel_sensor(g);
	if (!g->resident)
		gf_power_off(g);

	rc = emit_line(g, "UFW1 cleaned");
	if (rc)
		return rc;
	if (fprintf(g->records, "UFF1 result %u %u\n", code, fid) < 0 ||
	    fflush(g->records))
		return -EPIPE;
	return 0;

abort_verify:
	if (!g->broken && g->session_open)
		(void)gf_cancel_sensor(g);
	return rc;
}

static int gf_operate(struct gf_ctx *g, const char *op, uint32_t id)
{
	int rc = 0;

	if (!strcmp(op, "probe") || !strcmp(op, "open")) {
		if (g->fp_fd < 0) {
			g->fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
			if (g->fp_fd < 0)
				return -errno;
		}
		rc = gf_ensure_init(g);
		if (!g->resident)
			gf_power_off(g);
		if (!rc)
			rc = emit_line(g, "UFF1 result 0 0");
	} else if (!strcmp(op, "list")) {
		if (g->fp_fd < 0) {
			g->fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
			if (g->fp_fd < 0)
				return -errno;
		}
		rc = gf_ensure_init(g);
		if (!rc) {
			uint8_t enu[GF_LEN_ENUMERATE] = { 0 };
			int st = gf_invoke(g, GF_CMD_ENUMERATE, enu, sizeof(enu));
			if (st != 0) {
				rc = st < 0 ? st : -EIO;
			} else {
				uint32_t fids[GF_MAX_TEMPLATES] = { 0 };
				uint32_t cnt = gf_parse_enumerate(enu, fids);
				for (uint32_t i = 0; !rc && i < cnt; i++) {
					if (fprintf(g->records, "UFF1 item %u\n", fids[i]) < 0)
						rc = -EPIPE;
				}
			}
		}
		if (!g->resident)
			gf_power_off(g);
		if (!rc)
			rc = emit_line(g, "UFF1 result 0 0");
	} else if (!strcmp(op, "delete")) {
		if (!id)
			return -EINVAL;
		if (g->fp_fd < 0) {
			g->fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
			if (g->fp_fd < 0)
				return -errno;
		}
		rc = gf_ensure_init(g);
		if (!rc) {
			uint8_t rbuf[GF_LEN_REMOVE] = { 0 };
			gf_put32(rbuf + GF_TA_HDR_SIZE, 0u);
			gf_put32(rbuf + GF_TA_HDR_SIZE + 4u, id);
			int st = gf_invoke(g, GF_CMD_REMOVE, rbuf, sizeof(rbuf));
			if (st != 0) {
				fprintf(stderr, "gf3626-worker: remove(%u) failed: %d\n",
					id, st);
				rc = st < 0 ? st : -EIO;
			}
		}
		if (!g->resident)
			gf_power_off(g);
		if (!rc)
			rc = emit_line(g, "UFF1 result 0 0");
	} else if (!strcmp(op, "enroll")) {
		if (g->fp_fd < 0) {
			g->fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
			if (g->fp_fd < 0)
				return -errno;
		}
		rc = do_enroll(g);
	} else if (!strcmp(op, "verify")) {
		if (g->fp_fd < 0) {
			g->fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
			if (g->fp_fd < 0)
				return -errno;
		}
		rc = do_verify(g);
	} else {
		fprintf(stderr, "gf3626-worker: unknown operation '%s'\n", op);
		rc = -EINVAL;
	}
	return rc;
}

static bool runtime_private(void)
{
	struct stat d;
	return !lstat(GF_RUNTIME, &d) && S_ISDIR(d.st_mode) && !d.st_uid && !(d.st_mode & 077);
}

static int resident_write(int fd, const void *data, size_t size)
{
	const uint8_t *p = data;
	while (size) {
		ssize_t n = send(fd, p, size, MSG_NOSIGNAL);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -EPIPE;
		p += (size_t)n;
		size -= (size_t)n;
	}
	return 0;
}

static int parse_template_id(const char *s, uint32_t *id_out)
{
	if (!s || s[0] < '0' || s[0] > '9')
		return -EINVAL;
	errno = 0;
	char *end = NULL;
	unsigned long v = strtoul(s, &end, 10);
	if (errno || !end || *end || !v || v > UINT32_MAX)
		return -EINVAL;
	*id_out = (uint32_t)v;
	return 0;
}

static int resident_parse_request(const char *line, char op_out[16], uint32_t *id_out)
{
	*id_out = 0;
	if (strncmp(line, "UFFC1 ", 6))
		return -EPROTO;
	const char *p = line + 6;
	const char *sp = strchr(p, ' ');
	size_t olen = sp ? (size_t)(sp - p) : strlen(p);
	if (!olen || olen >= 16)
		return -EPROTO;
	memcpy(op_out, p, olen);
	op_out[olen] = '\0';
	if (sp) {
		if (strcmp(op_out, "delete") || parse_template_id(sp + 1, id_out))
			return -EPROTO;
	}
	return 0;
}

static int resident_serve(void)
{
	if (!runtime_private()) {
		fprintf(stderr, "gf3626-worker: %s is missing or not root-only\n", GF_RUNTIME);
		return 1;
	}

	int64_t t0 = monotonic_ms();
	struct gf_ctx g = {
		.tee_fd = -1,
		.fp_fd = -1,
		.ctrl_fd = -1,
		.shm_fd = -1,
		.resident = true,
	};
	g.irq_buf = calloc(1, GF_LEN_IRQ);
	if (!g.irq_buf)
		return 1;

	g.tee_fd = open(GF_TEE_DEVICE, O_RDWR | O_CLOEXEC);
	if (g.tee_fd < 0) {
		fprintf(stderr, "gf3626-worker: open %s: %s\n", GF_TEE_DEVICE, strerror(errno));
		free(g.irq_buf);
		return 1;
	}
	if (gf_open_session(&g) < 0) {
		close(g.tee_fd);
		free(g.irq_buf);
		return 1;
	}
	g.fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
	if (g.fp_fd < 0) {
		fprintf(stderr, "gf3626-worker: open %s: %s\n", GF_FP_DEVICE, strerror(errno));
		gf_close_session(&g);
		close(g.tee_fd);
		free(g.irq_buf);
		return 1;
	}
	if (gf_ensure_init(&g) < 0) {
		fprintf(stderr, "gf3626-worker: resident init failed\n");
		gf_power_off(&g);
		close(g.fp_fd);
		gf_close_session(&g);
		close(g.tee_fd);
		free(g.irq_buf);
		return 1;
	}

	int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (listener < 0) {
		gf_power_off(&g);
		close(g.fp_fd);
		gf_close_session(&g);
		close(g.tee_fd);
		free(g.irq_buf);
		return 1;
	}

	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, GF_SOCKET, sizeof(GF_SOCKET));
	struct stat owned;
	bool bound = false;
	int ret = 1;

	unlink(GF_SOCKET);
	if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) || lstat(GF_SOCKET, &owned))
		goto done;
	bound = true;
	if (chmod(GF_SOCKET, 0600) || listen(listener, 4))
		goto done;

	fprintf(stderr, "GF3626 resident session ready after %lld ms\n",
		(long long)(monotonic_ms() - t0));
	resident_notify("READY=1\nSTATUS=Holding the GF3626 session; sensor asleep between requests");

	while (!worker_stopping) {
		resident_notify("WATCHDOG=1");
		struct pollfd p = { .fd = listener, .events = POLLIN };
		int ready = poll(&p, 1, 1000);
		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || (p.revents & (POLLERR | POLLHUP | POLLNVAL)))
			goto done;
		if (!ready)
			continue;

		int client = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
		if (client < 0) {
			if (errno == EINTR)
				continue;
			goto done;
		}
		struct ucred peer;
		socklen_t psz = sizeof(peer);
		if (getsockopt(client, SOL_SOCKET, SO_PEERCRED, &peer, &psz) ||
		    psz != sizeof(peer) || peer.uid) {
			close(client);
			continue;
		}

		g.ctrl_fd = client;
		char line[80];
		char op[16];
		uint32_t id = 0;
		if (read_control_line(&g, line, sizeof(line), 2000) ||
		    resident_parse_request(line, op, &id)) {
			close(client);
			g.ctrl_fd = -1;
			continue;
		}
		int dup_fd = dup(client);
		if (dup_fd < 0) {
			close(client);
			g.ctrl_fd = -1;
			continue;
		}
		FILE *records = fdopen(dup_fd, "w");
		if (!records) {
			close(dup_fd);
			close(client);
			g.ctrl_fd = -1;
			continue;
		}
		g.records = records;
		(void)gf_operate(&g, op, id);
		fclose(records);
		g.records = NULL;
		close(client);
		g.ctrl_fd = -1;

		if (g.broken) {
			fprintf(stderr, "gf3626-worker: TEE session broken, reopening\n");
			gf_power_off(&g);
			gf_close_session(&g);
			close(g.tee_fd);
			g.tee_fd = -1;
			g.broken = false;
			g.tee_fd = open(GF_TEE_DEVICE, O_RDWR | O_CLOEXEC);
			if (g.tee_fd < 0 || gf_open_session(&g) < 0 || gf_ensure_init(&g) < 0) {
				fprintf(stderr, "gf3626-worker: reopen failed, exiting\n");
				goto done;
			}
		}
	}
	ret = 0;

done:
	close(listener);
	if (bound) {
		struct stat cur;
		if (!lstat(GF_SOCKET, &cur) && cur.st_dev == owned.st_dev &&
		    cur.st_ino == owned.st_ino)
			unlink(GF_SOCKET);
	}
	gf_power_off(&g);
	if (g.fp_fd >= 0)
		close(g.fp_fd);
	gf_close_session(&g);
	if (g.tee_fd >= 0)
		close(g.tee_fd);
	free(g.irq_buf);
	return ret;
}

static int resident_connect(void)
{
	struct stat node, self, server;
	if (!runtime_private() || lstat(GF_SOCKET, &node) || !S_ISSOCK(node.st_mode) ||
	    node.st_uid || (node.st_mode & 077))
		return -1;
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;
	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, GF_SOCKET, sizeof(GF_SOCKET));
	struct ucred peer;
	socklen_t psz = sizeof(peer);
	char exe[80];
	if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) ||
	    getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &psz) ||
	    psz != sizeof(peer) || peer.uid || peer.pid <= 1)
		goto fail;
	snprintf(exe, sizeof(exe), "/proc/%d/exe", peer.pid);
	if (stat("/proc/self/exe", &self) || stat(exe, &server) ||
	    self.st_dev != server.st_dev || self.st_ino != server.st_ino)
		goto fail;
	return fd;
fail:
	close(fd);
	return -1;
}

static int resident_client(int fd, const char *op, const char *id_str, FILE *records)
{
	char req[80];
	int ret = 1;
	int n = snprintf(req, sizeof(req), "UFFC1 %s%s%s\n", op,
			 id_str ? " " : "", id_str ? id_str : "");
	if (n <= 0 || n >= (int)sizeof(req) || resident_write(fd, req, (size_t)n))
		goto done;

	char received[16385] = { 0 };
	size_t total = 0;
	bool cancelled = false;
	bool interactive = !strcmp(op, "verify") || !strcmp(op, "enroll");
	int64_t deadline = INT64_MAX;

	for (;;) {
		if (worker_stopping && !cancelled) {
			shutdown(fd, SHUT_WR);
			cancelled = true;
			deadline = monotonic_ms() + 15000;
		}
		if (monotonic_ms() >= deadline)
			break;
		struct pollfd p[2] = {
			{ .fd = fd, .events = POLLIN },
			{ .fd = cancelled || !interactive ? -1 : STDIN_FILENO, .events = POLLIN },
		};
		int ready = poll(p, 2, 100);
		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || (p[0].revents & (POLLERR | POLLNVAL)))
			break;
		if (p[0].revents & (POLLIN | POLLHUP)) {
			char buf[1024];
			ssize_t cnt = read(fd, buf, sizeof(buf));
			if (cnt == 0) {
				if (!cancelled && (!strncmp(received, "UFF1 result ", 12) ||
						   strstr(received, "\nUFF1 result ")))
					ret = 0;
				break;
			}
			if (cnt < 0) {
				if (errno == EINTR)
					continue;
				break;
			}
			if ((size_t)cnt > sizeof(received) - 1 - total)
				break;
			memcpy(received + total, buf, (size_t)cnt);
			total += (size_t)cnt;
			if (fwrite(buf, 1, (size_t)cnt, records) != (size_t)cnt ||
			    fflush(records))
				break;
		}
		if (p[1].revents & (POLLIN | POLLHUP)) {
			uint8_t buf[256];
			ssize_t cnt = read(STDIN_FILENO, buf, sizeof(buf));
			if (cnt < 0 && errno == EINTR)
				continue;
			if (cnt <= 0) {
				shutdown(fd, SHUT_WR);
				cancelled = true;
				deadline = monotonic_ms() + 15000;
			} else {
				int failed = resident_write(fd, buf, (size_t)cnt);
				explicit_bzero(buf, sizeof(buf));
				if (failed)
					break;
			}
		}
	}
done:
	shutdown(fd, SHUT_RDWR);
	close(fd);
	return ret;
}

int main(int argc, char **argv)
{
	if (argc < 2) {
		fprintf(stderr, "usage: gf3626-worker <probe|open|list|delete|enroll|verify|serve> [firmware] [id]\n");
		return 1;
	}
	const char *op = argv[1];
	(void)prctl(PR_SET_DUMPABLE, 0);

	struct sigaction sa = { 0 };
	sa.sa_handler = on_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
	signal(SIGPIPE, SIG_IGN);

	if (!strcmp(op, "serve"))
		return resident_serve();

	int rec_fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
	if (rec_fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0)
		return 2;
	FILE *records = fdopen(rec_fd, "w");
	if (!records) {
		close(rec_fd);
		return 2;
	}

	int resident = resident_connect();
	if (resident >= 0) {
		const char *id_str = (!strcmp(op, "delete") && argc >= 4) ? argv[3] : NULL;
		int status = resident_client(resident, op, id_str, records);
		if (fclose(records))
			status = 1;
		return status ? 1 : 0;
	}

	struct gf_ctx g = {
		.tee_fd = -1,
		.fp_fd = -1,
		.ctrl_fd = STDIN_FILENO,
		.shm_fd = -1,
		.records = records,
	};
	g.irq_buf = calloc(1, GF_LEN_IRQ);
	if (!g.irq_buf) {
		fclose(records);
		return 1;
	}

	g.tee_fd = open(GF_TEE_DEVICE, O_RDWR | O_CLOEXEC);
	if (g.tee_fd < 0) {
		fprintf(stderr, "gf3626-worker: open %s: %s\n", GF_TEE_DEVICE, strerror(errno));
		free(g.irq_buf);
		fclose(records);
		return 1;
	}

	int rc = gf_open_session(&g);
	if (!rc) {
		uint32_t id = 0;
		if (!strcmp(op, "delete")) {
			if (argc < 4 || parse_template_id(argv[3], &id))
				rc = -EINVAL;
		}
		if (!rc)
			rc = gf_operate(&g, op, id);
	}

	if (g.fp_fd >= 0) {
		gf_power_off(&g);
		close(g.fp_fd);
	}
	gf_close_session(&g);
	if (g.tee_fd >= 0)
		close(g.tee_fd);
	free(g.irq_buf);
	if (fclose(records))
		rc = -EPIPE;

	return rc ? 1 : 0;
}
