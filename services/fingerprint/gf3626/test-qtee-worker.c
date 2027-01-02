/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host test of gf3626-qtee-worker's own logic, without a TEE: the trusted
 * app's assembly from a split .mdt, the resident requests and the storage
 * root of ASUS's app. libqcomtee is replaced by stubs; memory objects are
 * plain allocations.
 *   test-qtee-worker DIRECTORY        synthetic firmware in DIRECTORY
 *   test-qtee-worker DIRECTORY APP OUT  also writes the app read from APP
 *                                       (a stock .mdt) to OUT */
/* The worker defines it itself, before any header. */
#undef _GNU_SOURCE
#define main gfq_worker_main
#include "gf3626-qtee-worker.c"
#undef main
#include <assert.h>

struct fake_memory {
	struct qcomtee_object object;
	size_t size;
	uint8_t bytes[];
};

struct qcomtee_object *qcomtee_object_root_init(const char *dev, tee_call_t call,
						void (*release)(void *), void *arg)
{
	(void)dev;
	(void)call;
	(void)release;
	(void)arg;
	return NULL;
}

int qcomtee_object_cb_init(struct qcomtee_object *object, struct qcomtee_object_ops *ops,
			   struct qcomtee_object *root)
{
	(void)object;
	(void)ops;
	(void)root;
	return -1;
}

int qcomtee_object_invoke(struct qcomtee_object *object, qcomtee_op_t op,
			  struct qcomtee_param *params, int num_params, qcomtee_result_t *result)
{
	(void)object;
	(void)op;
	(void)params;
	(void)num_params;
	(void)result;
	assert(!"no TEE call in the host test");
	return -1;
}

int qcomtee_object_process_one(struct qcomtee_object *root)
{
	(void)root;
	return -1;
}

void qcomtee_object_refs_dec(struct qcomtee_object *object)
{
	(void)object;
}

int qcomtee_memory_object_alloc(size_t size, struct qcomtee_object *root,
				struct qcomtee_object **object)
{
	(void)root;
	struct fake_memory *m = calloc(1, sizeof(*m) + size);
	if (!m)
		return -1;
	m->size = size;
	*object = &m->object;
	return 0;
}

void *qcomtee_memory_object_addr(struct qcomtee_object *object)
{
	return container_of(object, struct fake_memory, object)->bytes;
}

size_t qcomtee_memory_object_size(struct qcomtee_object *object)
{
	return container_of(object, struct fake_memory, object)->size;
}

void qcomtee_memory_object_release(struct qcomtee_object *object)
{
	free(container_of(object, struct fake_memory, object));
}

/* The app's names arrive in 256-byte fields. */
static const char *field(const char *name)
{
	static char buf[TZ_CM_MAX_NAME_LEN];
	assert(strlen(name) < sizeof(buf));
	memset(buf, 0, sizeof(buf));
	strcpy(buf, name);
	return buf;
}

static void write_file(const char *dir, const char *name, const void *data, size_t size)
{
	char path[PATH_MAX];
	snprintf(path, sizeof(path), "%s/%s", dir, name);
	int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	assert(fd >= 0);
	assert(write(fd, data, size) == (ssize_t)size);
	close(fd);
}

static struct qcomtee_object *read_named(struct gfq_ctx *g, const char *dir, const char *name)
{
	char path[PATH_MAX];
	snprintf(path, sizeof(path), "%s/%s", dir, name);
	return read_app(g, path);
}

/* An ELF64 header with three program headers: a 0x40-byte segment at
 * 0x100, an empty one, and 0x20 bytes at 0x300. */
static size_t synthetic_mdt(uint8_t mdt[0x200])
{
	memset(mdt, 0, 0x200);
	Elf64_Ehdr eh = { 0 };
	memcpy(eh.e_ident, "\177ELF\002\001\001", 7);
	eh.e_phoff = sizeof(eh);
	eh.e_phentsize = sizeof(Elf64_Phdr);
	eh.e_phnum = 3;
	memcpy(mdt, &eh, sizeof(eh));
	Elf64_Phdr ph[3] = {
		{ .p_type = PT_NULL, .p_offset = 0x100, .p_filesz = 0x40 },
		{ .p_type = PT_NULL, .p_offset = 0x180, .p_filesz = 0 },
		{ .p_type = PT_LOAD, .p_offset = 0x300, .p_filesz = 0x20 },
	};
	memcpy(mdt + sizeof(eh), ph, sizeof(ph));
	return sizeof(eh) + sizeof(ph);
}

int main(int argc, char **argv)
{
	assert(argc == 2 || argc == 4);
	const char *dir = argv[1];
	struct gfq_ctx g = { .fp_fd = -1, .ctrl_fd = -1 };

	/* A split app: the headers, then each segment at its offset. The
	 * hash copy a stock .mdt carries after its headers is left out. */
	uint8_t mdt[0x200], seg0[0x40], seg2[0x20];
	size_t mdt_len = synthetic_mdt(mdt);
	memset(seg0, 0xa5, sizeof(seg0));
	memset(seg2, 0x5a, sizeof(seg2));
	memset(mdt + mdt_len, 0xcc, 0x10);
	write_file(dir, "app.mdt", mdt, mdt_len + 0x10);
	write_file(dir, "app.b00", seg0, sizeof(seg0));
	write_file(dir, "app.b02", seg2, sizeof(seg2));
	struct qcomtee_object *mem = read_named(&g, dir, "app.mdt");
	assert(mem);
	struct fake_memory *m = container_of(mem, struct fake_memory, object);
	assert(m->size == 0x320);
	assert(!memcmp(m->bytes, mdt, mdt_len));
	for (size_t i = mdt_len; i < 0x100; i++)
		assert(m->bytes[i] == 0);
	assert(!memcmp(m->bytes + 0x100, seg0, sizeof(seg0)));
	assert(!memcmp(m->bytes + 0x300, seg2, sizeof(seg2)));
	for (size_t i = 0x140; i < 0x300; i++)
		assert(m->bytes[i] == 0);
	qcomtee_memory_object_release(mem);
	puts("PASS: a split app is its headers and its segments at their offsets");

	/* A segment that differs from its header, or is missing, stops it. */
	write_file(dir, "app.b02", seg2, sizeof(seg2) - 1);
	assert(!read_named(&g, dir, "app.mdt"));
	char path[PATH_MAX];
	snprintf(path, sizeof(path), "%s/app.b02", dir);
	assert(!unlink(path));
	assert(!read_named(&g, dir, "app.mdt"));
	write_file(dir, "bad.mdt", "not an elf", 10);
	assert(!read_named(&g, dir, "bad.mdt"));
	Elf64_Phdr far = { .p_offset = GFQ_MAX_TA_SIZE, .p_filesz = 1 };
	memcpy(mdt + sizeof(Elf64_Ehdr), &far, sizeof(far));
	write_file(dir, "far.mdt", mdt, mdt_len);
	assert(!read_named(&g, dir, "far.mdt"));
	snprintf(path, sizeof(path), "%s/link.mdt", dir);
	assert(!symlink("app.mdt", path));
	assert(!read_named(&g, dir, "link.mdt"));
	puts("PASS: mismatched, missing, foreign, oversized and linked apps are refused");

	/* An assembled app is taken as it is. */
	uint8_t elf[0x80] = { 0 };
	memcpy(elf, "\177ELF\002\001", 6);
	elf[0x7f] = 0x42;
	write_file(dir, "app.elf", elf, sizeof(elf));
	mem = read_named(&g, dir, "app.elf");
	assert(mem);
	m = container_of(mem, struct fake_memory, object);
	assert(m->size == sizeof(elf) && !memcmp(m->bytes, elf, sizeof(elf)));
	qcomtee_memory_object_release(mem);
	puts("PASS: an assembled app is loaded unchanged");

	/* The resident session's requests. */
	char op[16];
	uint32_t id = 7;
	assert(!resident_parse_request("UFFC1 verify", op, &id) && !strcmp(op, "verify") && !id);
	assert(!resident_parse_request("UFFC1 delete 42", op, &id) && !strcmp(op, "delete") &&
	       id == 42u);
	static const char *const bad[] = {
		"UFFC1 delete", "UFFC1 delete 0", "UFFC1 delete 042", "UFFC1 delete 4294967296",
		"UFFC1 verify 3", "UFFC1 serve", "UFFC1 ", "UFF1 verify", "UFFC1 enrollmentxyzzy",
	};
	for (size_t i = 0; i < sizeof(bad) / sizeof(*bad); i++)
		assert(resident_parse_request(bad[i], op, &id));
	puts("PASS: the resident session takes only its six requests");

	/* ASUS's app keeps its prints in /data/vendor_de/0/fpdata/. */
	char name[80];
	assert(storage_name(field("/data/vendor_de/0/fpdata/finger_0_1234.so"), name) == 1 &&
	       !strcmp(name, "finger_0_1234.so"));
	assert(storage_name(field("/data/vendor_de/0/fpdata/auth_token.so"), name) == 1);
	assert(storage_name(field("/data/vendor/goodix/template.bin"), name) < 0);
	assert(storage_name(field("/data/vendor_de/1/fpdata/finger_0_1.so"), name) < 0);
	assert(storage_name(field("/data/vendor_de/0/fpdata/../../../etc/shadow"), name) < 0);
	assert(storage_root_dir(field("/data/vendor_de/0/fpdata")) &&
	       storage_root_dir(field("/data/vendor_de/0")) &&
	       storage_root_dir(field("/data/vendor_de/0/fpdata/")));
	assert(!storage_root_dir(field("/data/vendor_de/1")) &&
	       !storage_root_dir(field("/data/vendor")));
	puts("PASS: the app's storage is its fpdata folder alone");

	if (argc == 4) {
		mem = read_app(&g, argv[2]);
		assert(mem);
		m = container_of(mem, struct fake_memory, object);
		int fd = open(argv[3], O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
		assert(fd >= 0 && write(fd, m->bytes, m->size) == (ssize_t)m->size);
		close(fd);
		printf("app %s: %zu bytes\n", argv[2], m->size);
		qcomtee_memory_object_release(mem);
	}
	return 0;
}
