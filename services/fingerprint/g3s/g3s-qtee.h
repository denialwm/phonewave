/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The G3s app in the Qualcomm TEE (goodixfp64 on the Nothing Phone (1)),
 * loaded through qcomtee's QSEECom compatibility loader. keymaster64, which
 * wraps the key that signs auth tokens, is reached over /dev/qseecom_app.
 *
 * The app reads its calibration and keeps its encrypted prints through two
 * host file services. FS (0x0a) is ours while the session lives. GPFS
 * (0x7000) also serves Gatekeeper's protected files (qseecom-secure-storage)
 * and the TEE has one of it, so each side serves it only while it holds
 * G3S_FILES_LOCK. */
#ifndef G3S_QTEE_H
#define G3S_QTEE_H
#include <linux/qcom_qseecom.h>
#include <pthread.h>
#include <stdarg.h>
#include <sys/file.h>
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"

static struct qcomtee_param in(void *p, size_t n)
{ return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_INPUT, .ubuf = { p, n } }; }
static struct qcomtee_param out(void *p, size_t n)
{ return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_OUTPUT, .ubuf = { p, n } }; }
static struct qcomtee_param obj(struct qcomtee_object *p)
{ return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_INPUT, .object = p }; }
static struct qcomtee_param newobj(void)
{ return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_OUTPUT }; }

static int invoke(struct qcomtee_object *o, const char *name, uint32_t op,
		  struct qcomtee_param *p, int count)
{
	qcomtee_result_t result = UINT32_MAX;
	int ret = qcomtee_object_invoke(o, op, p, count, &result);
	if (ret || result)
		fprintf(stderr, "%s: transport=%d service=%d\n", name, ret, (int32_t)result);
	return ret ? -1 : (int32_t)result;
}

/* Every plain name in the sensor's persist directory is calibration. */
#define GOODIX_CALIBRATION_ALL
#define GOODIX_TEMPLATE_ROOT G3S_DATA_PATH "/"
#include "../goodix/goodix-storage.h"

#ifndef G3S_STATE
#define G3S_STATE       "/var/lib/phonewave-fingerprint"
#endif
#define G3S_TEE_NODE    "/dev/tee0"
#define G3S_CALIBRATION G3S_STATE "/calibration"
#define G3S_STORE       G3S_STATE "/g3s"
#define G3S_FILES_LOCK  "/var/lib/qseecom-secure-storage/listener.lock"
#define G3S_FILES_WAIT_MS 5000
#define G3S_GROUP       0u
#define G3S_PACKET_MAX  4096u
#define G3S_KEY_SIZE    256u

struct g3s_tee {
	struct qcomtee_object *root, *env, *loader, *app, *packet;
	struct goodix_storage storage;
	int lock;
	uint32_t sequence;
};
#define G3S_TEE_INIT { .lock = -1 }

/* storage_stop cancels its thread in here. */
static int tee_call(int fd, unsigned long op, ...)
{
	va_list ap;
	va_start(ap, op);
	void *p = va_arg(ap, void *);
	va_end(ap);
	int old;
	pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, &old);
	int ret = ioctl(fd, op, p), saved = errno;
	pthread_setcanceltype(old, NULL);
	errno = saved;
	return ret;
}

/* The stock library's 32-bit envelope. Returns TA result (>=0) or -errno. */
static int g3s_tee_call(struct g3s_tee *t, void *packet, size_t size)
{
	if (!t->app || !size || size > G3S_PACKET_MAX) return -EINVAL;
	uint32_t request[16] = { 0 }, request_out[16] = { 0 }, response[16] = { 0 };
	uint32_t offsets[4] = { 0 }, is64 = 0;
	uint64_t ms = (uint64_t)time(NULL) * 1000;
	void *shared = qcomtee_memory_object_addr(t->packet);

	memset(shared, 0, G3S_PACKET_MAX);
	memcpy(shared, packet, size);
	request[1] = (uint32_t)size;
	request[2] = ++t->sequence;
	memcpy(request + 4, &ms, sizeof(ms));
	struct qcomtee_param p[] = {
		in(request, 64), in(response, 64), in(offsets, 16), in(&is64, 4),
		out(request_out, 64), out(response, 64),
		obj(t->packet), obj(NULL), obj(NULL), obj(NULL),
	};
	int ret = -EIO;
	if (!invoke(t->app, "G3s command", 0, p, 10) && p[5].ubuf.size >= 32) {
		memcpy(packet, shared, size);
		uint32_t status = response[7] ? response[7] : g3s_result(packet);
		if (status <= INT_MAX) ret = (int)status;
		else fprintf(stderr, "G3s command status %#x\n", status);
	}
	explicit_bzero(shared, G3S_PACKET_MAX);
	explicit_bzero(request_out, sizeof(request_out));
	return ret;
}

static int g3s_tee_files(struct g3s_tee *t, bool serve)
{
	if (!serve) {
		if (t->lock < 0) return 0;
		storage_gpfs_stop(&t->storage);
		close(t->lock);
		t->lock = -1;
		return 0;
	}
	if (t->lock >= 0) return 0;
	int fd = open(G3S_FILES_LOCK, O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
	if (fd < 0) {
		perror(G3S_FILES_LOCK);
		return -errno;
	}
	for (int waited = 0; flock(fd, LOCK_EX | LOCK_NB); waited += 5) {
		if (errno != EWOULDBLOCK || waited >= G3S_FILES_WAIT_MS || worker_stopping) {
			fprintf(stderr, "G3s file service is in use\n");
			close(fd);
			return -EBUSY;
		}
		usleep(5000);
	}
	if (storage_gpfs_start(&t->storage, t->root, t->env)) {
		close(fd);
		return -EIO;
	}
	t->lock = fd;
	return 0;
}

static int load_app(struct g3s_tee *t, const char *path)
{
	struct qcomtee_object *memory = NULL;
	struct stat st;
	int ret = -EIO, fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);

	if (fd < 0) return -errno;
	if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size < 64 || st.st_size > 32 * 1024 * 1024)
		goto done;
	size_t size = (size_t)st.st_size, offset = 0;
	if (qcomtee_memory_object_alloc(size, t->root, &memory)) goto done;
	uint8_t *bytes = qcomtee_memory_object_addr(memory);
	while (offset < size) {
		ssize_t n = read(fd, bytes + offset, size - offset);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) goto done;
		offset += (size_t)n;
	}
	char name[] = "goodixfp64";
	struct qcomtee_param p[] = { in(name, sizeof(name) - 1), obj(memory), newobj() };
	if (!memcmp(bytes, "\177ELF\002\001", 6) && !invoke(t->loader, "load goodixfp64", 0, p, 3)) {
		t->app = p[2].object;
		ret = 0;
	}
done:
	if (memory) qcomtee_memory_object_release(memory);
	close(fd);
	return ret;
}

/* keymaster64 wraps its token key for the loaded app, which takes the reply
 * as it is (CaEntry::startTap). */
static int give_key(struct g3s_tee *t)
{
	uint32_t request[2] = { 0x205, 2 }, status;
	uint8_t packet[0x1c + G3S_KEY_SIZE] = { 0 };
	struct qcom_qseecom_lookup lookup = { .name = "keymaster64" };
	int ret = -EIO, fd = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC);

	if (fd < 0) return -errno;
	g3s_header(packet, 1000, 10);
	if (!ioctl(fd, QCOM_QSEECOM_IOC_LOOKUP, &lookup)) {
		struct qcom_qseecom_send send = {
			.app_id = lookup.app_id, .req_len = sizeof(request), .rsp_len = G3S_KEY_SIZE,
			.req_ptr = (uintptr_t)request, .rsp_ptr = (uintptr_t)(packet + 0x1c),
		};
		if (!ioctl(fd, QCOM_QSEECOM_IOC_SEND, &send)) {
			memcpy(&status, packet + 0x1c, 4);
			if (!status) ret = g3s_tee_call(t, packet, sizeof(packet));
		}
	}
	close(fd);
	explicit_bzero(packet, sizeof(packet));
	if (ret) fprintf(stderr, "G3s token key refused: %d\n", ret);
	return ret > 0 ? -EIO : ret;
}

static int g3s_tee_open(struct g3s_tee *t, const char *firmware)
{
	t->root = qcomtee_object_root_init(G3S_TEE_NODE, tee_call, NULL, NULL);
	if (!t->root) return -EIO;
	uint8_t credentials[] = { 0xa2, 1, 0, 3, 0x6a, 'g', '3', 's', '-', 'w', 'o', 'r', 'k', 'e', 'r' };
	struct qcomtee_param reg[] = { in(credentials, sizeof(credentials)), newobj() };
	if (invoke(t->root, "register with the TEE", 1, reg, 2)) return -EIO;
	t->env = reg[1].object;
	uint32_t id = 122;
	struct qcomtee_param find[] = { in(&id, 4), newobj() };
	if (invoke(t->env, "open the app loader", 0, find, 2)) return -EIO;
	t->loader = find[1].object;
	if (qcomtee_memory_object_alloc(G3S_PACKET_MAX, t->root, &t->packet)) return -ENOMEM;
	if (storage_start(&t->storage, t->root, t->env, G3S_CALIBRATION, G3S_STORE, false)) return -EIO;
	int ret = load_app(t, firmware);
	return ret ? ret : give_key(t);
}

static bool g3s_tee_ready(const struct g3s_tee *t) { return t->app; }

static void g3s_tee_close(struct g3s_tee *t)
{
	if (t->app) {
		invoke(t->app, "unload goodixfp64", 2, NULL, 0);
		qcomtee_object_refs_dec(t->app);
	}
	/* Unload the app before unregistering the file services it uses. */
	g3s_tee_files(t, false);
	storage_stop(&t->storage);
	if (t->packet) {
		explicit_bzero(qcomtee_memory_object_addr(t->packet), G3S_PACKET_MAX);
		qcomtee_memory_object_release(t->packet);
	}
	if (t->loader) qcomtee_object_refs_dec(t->loader);
	if (t->env) qcomtee_object_refs_dec(t->env);
	if (t->root) qcomtee_object_refs_dec(t->root);
	*t = (struct g3s_tee)G3S_TEE_INIT;
}
#endif
