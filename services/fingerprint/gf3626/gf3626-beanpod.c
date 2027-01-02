/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Microtrust Beanpod iSEE TEE backend for the shared Goodix GF3626 (Milan)
 * fingerprint worker (Lenovo Idea Tab Pro / tb373fu).
 *
 * Talks to the signed Goodix TA (7778c03fc30c4dd0a319ea29643d4d4b.ta) over
 * /dev/tee0, controls power/reset and interrupts via /dev/tee_fp, and loads
 * vendor anti-spoofing and mistouch weights read-only from stock vendor_b's
 * libgf_hal.so. Templates are stored sealed by the TA via Beanpod's VFS/RPMB
 * storage. */
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/tee.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include "gf3626-tee.h"

#define GF_TEE_DEVICE		"/dev/tee0"
#define GF_FP_DEVICE		"/dev/tee_fp"
#define GF_HAL_SO_PATH		"/run/stock-firmware/vendor/lib64/libgf_hal.so"
#define GF_SHM_SIZE		0x80000u

/* Goodix GF3626 TA UUID: 7778c03f-c30c-4dd0-a319-ea29643d4d4b */
static const uint8_t gf_ta_uuid[16] = {
	0x77, 0x78, 0xc0, 0x3f, 0xc3, 0x0c, 0x4d, 0xd0,
	0xa3, 0x19, 0xea, 0x29, 0x64, 0x3d, 0x4d, 0x4b,
};

struct gf3626_tee {
	int tee_fd;
	int fp_fd;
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
};

static int beanpod_invoke(struct gf3626_tee *g, uint32_t cmd_id,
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

static int beanpod_fp_fd(struct gf3626_tee *g)
{
	if (g->fp_fd < 0) {
		g->fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
		if (g->fp_fd < 0)
			return -errno;
	}
	return g->fp_fd;
}

static bool beanpod_is_broken(const struct gf3626_tee *g)
{
	return g->broken;
}

static int beanpod_power_on(struct gf3626_tee *g)
{
	if (g->powered)
		return 0;
	int fd = beanpod_fp_fd(g);
	if (fd < 0)
		return fd;
	if (ioctl(fd, TEE_FP_IOC_ENABLE_POWER) < 0)
		return -errno;
	g->powered = true;
	return 0;
}

static void beanpod_power_off(struct gf3626_tee *g)
{
	if (!g->powered || g->fp_fd < 0)
		return;
	if (g->initialized && g->session_open && !g->broken) {
		uint8_t ex[GF_LEN_EXIT] = { 0 };
		(void)beanpod_invoke(g, GF_CMD_EXIT, ex, sizeof(ex));
	}
	g->initialized = false;
	(void)ioctl(g->fp_fd, TEE_FP_IOC_DISABLE_POWER);
	g->powered = false;
}

static void beanpod_drain_irq(struct gf3626_tee *g)
{
	if (g->fp_fd < 0)
		return;
	struct pollfd p = { .fd = g->fp_fd, .events = POLLIN };
	while (poll(&p, 1, 0) > 0 && (p.revents & POLLIN)) {
		uint32_t seq;
		if (read(g->fp_fd, &seq, sizeof(seq)) <= 0)
			break;
	}
}

static int beanpod_irq_level(struct gf3626_tee *g)
{
	struct tee_fp_state st = { 0 };
	if (g->fp_fd < 0 || ioctl(g->fp_fd, TEE_FP_IOC_GET_STATE, &st) < 0)
		return -errno;
	return st.irq_level ? 1 : 0;
}

static int beanpod_cancel(struct gf3626_tee *g)
{
	uint8_t buf[GF_LEN_CANCEL] = { 0 };
	int st = beanpod_invoke(g, GF_CMD_CANCEL, buf, sizeof(buf));
	return st < 0 ? st : 0;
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

static int beanpod_upload_model_buf(struct gf3626_tee *g, const uint8_t *model_buf)
{
	uint8_t *pkt = malloc(GF_LEN_MODEL_CHUNK_PKT);
	if (!pkt)
		return -ENOMEM;

	int rc = 0;
	for (uint32_t i = 0; i < GF_MODEL_NUM_CHUNKS; i++) {
		gf_build_model_chunk(pkt, model_buf, i);
		int st = beanpod_invoke(g, GF_CMD_INIT_MODEL, pkt,
					GF_LEN_MODEL_CHUNK_PKT);
		if (st != 0) {
			fprintf(stderr, "gf3626-worker: model chunk %u failed: %d\n",
				i, st);
			rc = st < 0 ? st : -EIO;
			break;
		}
	}
	free(pkt);
	return rc;
}

static int beanpod_upload_models(struct gf3626_tee *g, const uint8_t *cfg)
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
			rc = beanpod_upload_model_buf(g, model);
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
			rc = beanpod_upload_model_buf(g, model);
		else
			fprintf(stderr, "gf3626-worker: missing mistouch weights (%s): %d\n",
				msym, rc);
	}

	free(model);
	munmap(elf, elen);
	return rc;
}

static int beanpod_ensure_init(struct gf3626_tee *g)
{
	if (g->initialized)
		return 0;

	int rc = beanpod_power_on(g);
	if (rc)
		return rc;

	uint8_t detect[GF_LEN_DETECT_SENSOR] = { 0 };
	int st = -EIO;
	for (int attempt = 0; attempt < 4; attempt++) {
		memset(detect, 0, sizeof(detect));
		st = beanpod_invoke(g, GF_CMD_DETECT_SENSOR, detect, sizeof(detect));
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
	st = beanpod_invoke(g, GF_CMD_INIT, init, sizeof(init));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: init failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}

	rc = beanpod_upload_models(g, detect + GF_DETECT_CFG_OFF);
	if (rc)
		return rc;

	uint8_t fin[GF_LEN_INIT_FINISHED] = { 0 };
	st = beanpod_invoke(g, GF_CMD_INIT_FINISHED, fin, sizeof(fin));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: init_finished failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}

	uint8_t post[GF_LEN_POST_INIT] = { 0 };
	post[GF_TA_HDR_SIZE] = detect[GF_DETECT_CFG_OFF + GF_CFG_MT_FLAG_OFF];
	st = beanpod_invoke(g, GF_CMD_POST_INIT, post, sizeof(post));
	if (st != 0)
		fprintf(stderr, "gf3626-worker: post_init (0x455) returned %d\n", st);

	uint8_t grp[GF_LEN_SET_ACTIVE_GROUP] = { 0 };
	st = beanpod_invoke(g, GF_CMD_SET_ACTIVE_GROUP, grp, sizeof(grp));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: set_active_group failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}

	(void)beanpod_cancel(g);
	beanpod_drain_irq(g);
	g->initialized = true;
	return 0;
}

static int beanpod_process_irq(struct gf3626_tee *g, uint32_t *irq_type_out)
{
	uint8_t *buf = g->irq_buf;
	gf_build_irq(buf);

	int st = beanpod_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
	if (st < 0)
		return st;

	uint32_t irq_type = gf_get32(buf + GF_IRQ_TYPE_OFF);
	uint32_t step = gf_get32(buf + GF_IRQ_STEP_OFF);
	uint32_t op = gf_get32(buf + GF_IRQ_OP_OFF);

	if (st == 0 && step == 4u) {
		st = beanpod_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
		if (st < 0)
			return st;
		irq_type |= gf_get32(buf + GF_IRQ_TYPE_OFF);
		step = gf_get32(buf + GF_IRQ_STEP_OFF);
		op = gf_get32(buf + GF_IRQ_OP_OFF);
	}
	if (st == 0 && step == 5u) {
		st = beanpod_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
		if (st < 0)
			return st;
		irq_type |= gf_get32(buf + GF_IRQ_TYPE_OFF);
		step = gf_get32(buf + GF_IRQ_STEP_OFF);
		op = gf_get32(buf + GF_IRQ_OP_OFF);
	}
	if ((irq_type & GF_IRQ_FINGER_DOWN_MASK) && step == 2u && op != 0x2fu) {
		st = beanpod_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
		if (st < 0)
			return st;
		irq_type |= gf_get32(buf + GF_IRQ_TYPE_OFF);
	}
	if (st == (int)GF_ERROR_MATCH_FAIL_AND_RETRY) {
		st = beanpod_invoke(g, GF_CMD_IRQ, buf, GF_LEN_IRQ);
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

static int beanpod_verify_begin(struct gf3626_tee *g)
{
	uint8_t abuf[GF_LEN_AUTHENTICATE];
	gf_build_authenticate(abuf, 0u, 0u);
	int st = beanpod_invoke(g, GF_CMD_AUTHENTICATE, abuf, sizeof(abuf));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: authenticate start failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}
	beanpod_drain_irq(g);
	return 0;
}

static int beanpod_verify_poll(struct gf3626_tee *g, bool touch_down,
			       bool helper_capturing,
			       struct gf3626_irq_event *ev)
{
	(void)touch_down;
	uint32_t irq_type = 0;
	int st = beanpod_process_irq(g, &irq_type);
	if (st < 0)
		return st;

	ev->finger_down = (irq_type & GF_IRQ_FINGER_DOWN_MASK) != 0;
	ev->finger_up = (irq_type & GF_IRQ_FINGER_UP_MASK) != 0;
	ev->reset_needed = (irq_type & GF_IRQ_RESET_MASK) != 0;
	ev->status = (uint32_t)st;

	bool final = (irq_type & GF_IRQ_IMAGE_MASK) != 0 ||
		     (helper_capturing && st != 0);
	if (final) {
		uint32_t gid = gf_get32(g->irq_buf + GF_IRQ_GID_OFF);
		uint32_t fid = gf_get32(g->irq_buf + GF_IRQ_FID_OFF);
		ev->verify_outcome = gf_classify_verify_status((uint32_t)st, fid);
		if (ev->verify_outcome == GF_VERIFY_MATCH) {
			ev->gid = gid;
			ev->fid = fid;
			ev->save_update = g->irq_buf[GF_IRQ_UPDATE_FLAG_OFF] != 0;
		}
	}
	return 0;
}

static int beanpod_poll_finger_up(struct gf3626_tee *g, bool *finger_up)
{
	uint32_t irq_type = 0;
	int st = beanpod_process_irq(g, &irq_type);
	if (st < 0)
		return st;
	*finger_up = (irq_type & GF_IRQ_FINGER_UP_MASK) != 0;
	return 0;
}

static int beanpod_save_template(struct gf3626_tee *g, uint32_t gid,
				 uint32_t fid, bool enroll)
{
	(void)enroll;
	uint8_t buf[GF_LEN_SAVE] = { 0 };
	gf_put32(buf + GF_TA_HDR_SIZE, gid);
	gf_put32(buf + GF_TA_HDR_SIZE + 4u, fid);
	int st = beanpod_invoke(g, GF_CMD_SAVE, buf, sizeof(buf));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: save(gid=%u, fid=%u) failed: %d\n",
			gid, fid, st);
		return st < 0 ? st : -EIO;
	}
	return 0;
}

static int beanpod_pre_enroll(struct gf3626_tee *g, uint64_t *challenge)
{
	uint8_t pre[GF_LEN_PRE_ENROLL] = { 0 };
	int st = beanpod_invoke(g, GF_CMD_PRE_ENROLL, pre, sizeof(pre));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: pre_enroll failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}
	*challenge = gf_get64(pre + GF_TA_HDR_SIZE);
	return 0;
}

static int beanpod_enroll_start(struct gf3626_tee *g,
				const uint8_t hat[GF_HAT_SIZE])
{
	uint8_t ebuf[GF_LEN_ENROLL];
	gf_build_enroll(ebuf, 0u, hat);
	int st = beanpod_invoke(g, GF_CMD_ENROLL, ebuf, sizeof(ebuf));
	explicit_bzero(ebuf, sizeof(ebuf));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: enroll start failed: %d\n", st);
		return st < 0 ? st : -EACCES;
	}
	beanpod_drain_irq(g);
	return 0;
}

static int beanpod_enroll_poll(struct gf3626_tee *g,
			       struct gf3626_irq_event *ev)
{
	uint32_t irq_type = 0;
	int ir = beanpod_process_irq(g, &irq_type);
	if (ir < 0)
		return ir;

	ev->finger_up = (irq_type & GF_IRQ_FINGER_UP_MASK) != 0;
	ev->status = (uint32_t)ir;

	bool got = (irq_type & GF_IRQ_IMAGE_MASK) != 0 ||
		   (ir != 0 && gf_is_retryable_status((uint32_t)ir));
	if (!got)
		return 0;

	ev->enroll_sample = true;
	if (ir == 0) {
		ev->gid = gf_get32(g->irq_buf + GF_IRQ_GID_OFF);
		ev->fid = gf_get32(g->irq_buf + GF_IRQ_FID_OFF);
		ev->enroll_remaining = gf_get16(g->irq_buf + GF_IRQ_SAMPLES_REM_OFF);
		ev->enroll_code = 0u;
		ev->enroll_completed = (ev->enroll_remaining == 0u);
	} else {
		if (!gf_is_retryable_status((uint32_t)ir))
			fprintf(stderr, "gf3626-worker: enroll irq status=%d\n", ir);
		ev->enroll_code = 3u;
	}
	return 0;
}

static void beanpod_enroll_finish(struct gf3626_tee *g, bool ok)
{
	(void)ok;
	if (g->broken || !g->session_open)
		return;
	uint8_t post[GF_LEN_POST_ENROLL] = { 0 };
	(void)beanpod_cancel(g);
	(void)beanpod_invoke(g, GF_CMD_POST_ENROLL, post, sizeof(post));
}

static int beanpod_enumerate(struct gf3626_tee *g,
			     uint32_t fids[GF_MAX_TEMPLATES], uint32_t *count)
{
	uint8_t enu[GF_LEN_ENUMERATE] = { 0 };
	int st = beanpod_invoke(g, GF_CMD_ENUMERATE, enu, sizeof(enu));
	if (st != 0)
		return st < 0 ? st : -EIO;
	*count = gf_parse_enumerate(enu, fids);
	return 0;
}

static int beanpod_remove(struct gf3626_tee *g, uint32_t fid)
{
	uint8_t rbuf[GF_LEN_REMOVE] = { 0 };
	gf_put32(rbuf + GF_TA_HDR_SIZE, 0u);
	gf_put32(rbuf + GF_TA_HDR_SIZE + 4u, fid);
	int st = beanpod_invoke(g, GF_CMD_REMOVE, rbuf, sizeof(rbuf));
	if (st != 0) {
		fprintf(stderr, "gf3626-worker: remove(%u) failed: %d\n", fid, st);
		return st < 0 ? st : -EIO;
	}
	return 0;
}

static void beanpod_close(struct gf3626_tee *g)
{
	if (!g)
		return;
	beanpod_power_off(g);
	if (g->fp_fd >= 0)
		close(g->fp_fd);
	if (g->shm_buf && g->shm_buf != MAP_FAILED) {
		explicit_bzero(g->shm_buf, g->shm_size);
		munmap(g->shm_buf, g->shm_size);
	}
	if (g->shm_fd >= 0)
		close(g->shm_fd);
	if (g->session_open && g->tee_fd >= 0) {
		struct tee_ioctl_close_session_arg cs = { .session = g->session };
		ioctl(g->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
	}
	if (g->tee_fd >= 0)
		close(g->tee_fd);
	free(g->irq_buf);
	free(g);
}

static int beanpod_open(struct gf3626_tee **out, const char *firmware,
			bool resident)
{
	(void)firmware;
	struct gf3626_tee *g = calloc(1, sizeof(*g));
	if (!g)
		return -ENOMEM;
	g->tee_fd = -1;
	g->fp_fd = -1;
	g->shm_fd = -1;
	g->irq_buf = calloc(1, GF_LEN_IRQ);
	if (!g->irq_buf) {
		free(g);
		return -ENOMEM;
	}

	g->tee_fd = open(GF_TEE_DEVICE, O_RDWR | O_CLOEXEC);
	if (g->tee_fd < 0) {
		int rc = -errno;
		fprintf(stderr, "gf3626-worker: open %s: %s\n",
			GF_TEE_DEVICE, strerror(-rc));
		beanpod_close(g);
		return rc;
	}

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
	if (ioctl(g->tee_fd, TEE_IOC_OPEN_SESSION, &bd) < 0) {
		int rc = -errno;
		beanpod_close(g);
		return rc;
	}
	if (ob.arg.ret != 0) {
		fprintf(stderr, "gf3626-worker: open_session ret=0x%x orig=%u\n",
			ob.arg.ret, ob.arg.ret_origin);
		beanpod_close(g);
		return -EIO;
	}
	g->session = ob.arg.session;
	g->session_open = true;

	struct tee_ioctl_shm_alloc_data sd = { .size = GF_SHM_SIZE };
	int shm_fd = ioctl(g->tee_fd, TEE_IOC_SHM_ALLOC, &sd);
	if (shm_fd < 0) {
		int rc = -errno;
		beanpod_close(g);
		return rc;
	}
	if (sd.size < GF_SHM_SIZE) {
		close(shm_fd);
		beanpod_close(g);
		return -ENOMEM;
	}
	uint8_t *buf = mmap(NULL, sd.size, PROT_READ | PROT_WRITE,
			    MAP_SHARED, shm_fd, 0);
	if (buf == MAP_FAILED) {
		int rc = -errno;
		close(shm_fd);
		beanpod_close(g);
		return rc;
	}
	g->shm_fd = shm_fd;
	g->shm_id = sd.id;
	g->shm_size = sd.size;
	g->shm_buf = buf;

	if (resident) {
		int fd = beanpod_fp_fd(g);
		if (fd < 0) {
			fprintf(stderr, "gf3626-worker: open %s: %s\n",
				GF_FP_DEVICE, strerror(-fd));
			beanpod_close(g);
			return fd;
		}
	}

	*out = g;
	return 0;
}

const struct gf3626_tee_ops gf3626_tee_backend = {
	.worker_name = "gf3626-worker",
	.ready_status = "Holding the GF3626 session; sensor asleep between requests",
	.require_firmware_arg = false,
	.keep_armed_in_suspend = true,
	.active_polling = false,
	.wait_finger_up_after_verify = true,
	.open = beanpod_open,
	.close = beanpod_close,
	.fp_fd = beanpod_fp_fd,
	.is_broken = beanpod_is_broken,
	.ensure_init = beanpod_ensure_init,
	.power_off = beanpod_power_off,
	.drain_irq = beanpod_drain_irq,
	.irq_level = beanpod_irq_level,
	.enumerate = beanpod_enumerate,
	.remove = beanpod_remove,
	.verify_begin = beanpod_verify_begin,
	.verify_poll = beanpod_verify_poll,
	.pre_enroll = beanpod_pre_enroll,
	.enroll_start = beanpod_enroll_start,
	.enroll_poll = beanpod_enroll_poll,
	.enroll_finish = beanpod_enroll_finish,
	.save_template = beanpod_save_template,
	.cancel = beanpod_cancel,
	.poll_finger_up = beanpod_poll_finger_up,
};
