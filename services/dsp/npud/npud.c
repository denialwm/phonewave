/* npud: Hexagon NPU daemon for live FSR 4.1.1 INT8 upscaling.
 *
 * Listens on abstract Unix socket "\0denial-fsr4-npu", compiles/caches QNN HTP
 * graphs for arbitrary output resolutions (tw, th divisible by 4), allocates
 * zero-copy /dev/dma_heap/system dma-bufs shared with the client via
 * SCM_RIGHTS, and manages HTP burst power voting with idle release.
 */
#define _GNU_SOURCE
#include "denoise-graph.h"
#include "fsr4-graph.h"
#include "fg-graph.h"
#include "npud-proto.h"

#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <linux/dma-heap.h>
#include <linux/futex.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#include "HTP/QnnHtpContext.h"
#include "HTP/QnnHtpDevice.h"
#include "HTP/QnnHtpGraph.h"
#include "QnnInterface.h"
#include "QnnMem.h"
#include "QnnTypes.h"

#define MAX_CLIENTS 8
#define IDLE_POWER_DROP_SEC 2.0

struct cache_head {
	char magic[8];
	uint64_t weights_hash;
	uint32_t tw, th;
	uint32_t in_id, out_id, out_type;
	uint32_t out_dims[4];
	uint64_t size;
};

struct session {
	int active;
	uint32_t tw, th;
	uint32_t n_slots;
	Qnn_ContextHandle_t ctx;
	Qnn_GraphHandle_t graph;
	Qnn_Tensor_t tin_tpl, tout_tpl;
	Qnn_Tensor_t tin[NPUD_MAX_SLOTS];
	Qnn_Tensor_t tout[NPUD_MAX_SLOTS];
	uint32_t in_dims[4];
	uint32_t out_dims[4];
	char in_name[32];
	char out_name[32];
	int tensor_fd[NPUD_MAX_SLOTS];
	int head_fd[NPUD_MAX_SLOTS];
	void *tensor_map[NPUD_MAX_SLOTS];
	void *head_map[NPUD_MAX_SLOTS];
	size_t tensor_bytes, head_bytes;
	size_t alloc_tensor, alloc_head;
	Qnn_MemHandle_t tensor_mem[NPUD_MAX_SLOTS];
	Qnn_MemHandle_t head_mem[NPUD_MAX_SLOTS];
	int db_fd;
	struct npud_doorbell *db;
	pthread_t db_thread;
	int db_running;
	uint64_t frames;
};

struct client {
	int fd;
	struct session sess;
};

static volatile sig_atomic_t g_stop = 0;
static pthread_mutex_t g_exec_mu = PTHREAD_MUTEX_INITIALIZER;
static QNN_INTERFACE_VER_TYPE g_q;
static Qnn_LogHandle_t g_log = NULL;
static Qnn_BackendHandle_t g_be = NULL;
static Qnn_DeviceHandle_t g_dev = NULL;
static QnnHtpDevice_PerfInfrastructure_t g_perf;
static int g_has_perf = 0;
static uint32_t g_power_id = 0;
static int g_burst_active = 0;
static double g_last_run = 0.0;
static void (*g_remote_register_buf)(void *buf, int size, int fd) = NULL;
static char g_cache_dir[512] = "/var/cache/npud";
/* Set from the command line (main). */
static const char *g_fsr4_weights, *g_fg_weights, *g_denoise_weights, *g_qnn_dir;

static void on_sig(int sig)
{
	(void)sig;
	g_stop = 1;
}

static double now_sec(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec + t.tv_nsec * 1e-9;
}

static uint64_t now_ns(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (uint64_t)t.tv_sec * 1000000000ULL + (uint64_t)t.tv_nsec;
}

static uint64_t fnv1a64(const uint8_t *p, size_t n)
{
	uint64_t h = 14695981039346656037ULL;
	while (n--)
		h = (h ^ *p++) * 1099511628211ULL;
	return h;
}

static size_t align4096(size_t n) { return (n + 4095u) & ~(size_t)4095u; }

static void qnn_logcb(const char *fmt, QnnLog_Level_t level, uint64_t ts, va_list args)
{
	(void)ts;
	if (level > QNN_LOG_LEVEL_WARN)
		return;
	fprintf(stderr, "qnn: ");
	vfprintf(stderr, fmt, args);
	fprintf(stderr, "\n");
}

static int read_full(int fd, void *buf, size_t len)
{
	uint8_t *p = buf;
	while (len > 0) {
		ssize_t n = recv(fd, p, len, 0);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -errno;
		}
		if (n == 0)
			return -EPIPE;
		p += n;
		len -= (size_t)n;
	}
	return 0;
}

static int write_full(int fd, const void *buf, size_t len)
{
	const uint8_t *p = buf;
	while (len > 0) {
		ssize_t n = send(fd, p, len, MSG_NOSIGNAL);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -errno;
		}
		p += n;
		len -= (size_t)n;
	}
	return 0;
}

static int send_rsp_fds(int fd, const struct npud_rsp *rsp, const int *fds, int nfds)
{
	struct iovec iov = {.iov_base = (void *)rsp, .iov_len = sizeof(*rsp)};
	union {
		char buf[CMSG_SPACE(sizeof(int) * 20)];
		struct cmsghdr align;
	} cbuf;
	struct msghdr msg;
	memset(&msg, 0, sizeof(msg));
	msg.msg_iov = &iov;
	msg.msg_iovlen = 1;
	if (nfds > 0) {
		memset(&cbuf, 0, sizeof(cbuf));
		msg.msg_control = cbuf.buf;
		msg.msg_controllen = CMSG_SPACE((size_t)nfds * sizeof(int));
		struct cmsghdr *cm = CMSG_FIRSTHDR(&msg);
		cm->cmsg_level = SOL_SOCKET;
		cm->cmsg_type = SCM_RIGHTS;
		cm->cmsg_len = CMSG_LEN((size_t)nfds * sizeof(int));
		memcpy(CMSG_DATA(cm), fds, (size_t)nfds * sizeof(int));
	}
	ssize_t n;
	do {
		n = sendmsg(fd, &msg, MSG_NOSIGNAL);
	} while (n < 0 && errno == EINTR);
	if (n < 0)
		return -errno;
	if ((size_t)n < sizeof(*rsp))
		return write_full(fd, (const uint8_t *)rsp + n, sizeof(*rsp) - (size_t)n);
	return 0;
}

static void set_burst(int enable)
{
	if (!g_has_perf || g_burst_active == enable)
		return;
	QnnHtpPerfInfrastructure_PowerConfig_t dcvs;
	memset(&dcvs, 0, sizeof(dcvs));
	dcvs.option = QNN_HTP_PERF_INFRASTRUCTURE_POWER_CONFIGOPTION_DCVS_V3;
	QnnHtpPerfInfrastructure_DcvsV3_t *v = &dcvs.dcvsV3Config;
	v->contextId = g_power_id;
	v->setDcvsEnable = 1;
	v->setSleepLatency = 1;
	v->setSleepDisable = 1;
	v->setBusParams = 1;
	v->setCoreParams = 1;

	QnnHtpPerfInfrastructure_PowerConfig_t latency;
	memset(&latency, 0, sizeof(latency));
	latency.option = QNN_HTP_PERF_INFRASTRUCTURE_POWER_CONFIGOPTION_RPC_CONTROL_LATENCY;

	QnnHtpPerfInfrastructure_PowerConfig_t polling;
	memset(&polling, 0, sizeof(polling));
	polling.option = QNN_HTP_PERF_INFRASTRUCTURE_POWER_CONFIGOPTION_RPC_POLLING_TIME;

	QnnHtpPerfInfrastructure_PowerConfig_t hmx_to;
	memset(&hmx_to, 0, sizeof(hmx_to));
	hmx_to.option = QNN_HTP_PERF_INFRASTRUCTURE_POWER_CONFIGOPTION_HMX_TIMEOUT_INTERVAL_US;

	QnnHtpPerfInfrastructure_PowerConfig_t hmx_v2;
	memset(&hmx_v2, 0, sizeof(hmx_v2));
	hmx_v2.option = QNN_HTP_PERF_INFRASTRUCTURE_POWER_CONFIGOPTION_HMX_V2;

	QnnHtpPerfInfrastructure_PowerConfig_t ddr_perf;
	memset(&ddr_perf, 0, sizeof(ddr_perf));
	ddr_perf.option = QNN_HTP_PERF_INFRASTRUCTURE_POWER_CONFIGOPTION_DDR_PERF_MODE;

	if (enable) {
		v->dcvsEnable = 1;
		v->powerMode = QNN_HTP_PERF_INFRASTRUCTURE_POWERMODE_PERFORMANCE_MODE;
		v->sleepLatency = 40;
		v->sleepDisable = 0;
		v->busVoltageCornerMin = DCVS_VOLTAGE_VCORNER_SVS;
		v->busVoltageCornerTarget = DCVS_VOLTAGE_VCORNER_MAX_VOLTAGE_CORNER;
		v->busVoltageCornerMax = DCVS_VOLTAGE_VCORNER_MAX_VOLTAGE_CORNER;
		v->coreVoltageCornerMin = DCVS_VOLTAGE_VCORNER_SVS;
		v->coreVoltageCornerTarget = DCVS_VOLTAGE_VCORNER_MAX_VOLTAGE_CORNER;
		v->coreVoltageCornerMax = DCVS_VOLTAGE_VCORNER_MAX_VOLTAGE_CORNER;
		latency.rpcControlLatencyConfig = 40;
		polling.rpcPollingTimeConfig = 500;
		hmx_to.hmxTimeoutIntervalUsConfig = 2000;
		hmx_v2.hmxV2Config.hmxPickDefault = 0;
		hmx_v2.hmxV2Config.hmxVoltageCornerMin = DCVS_EXP_VCORNER_SVS;
		hmx_v2.hmxV2Config.hmxVoltageCornerTarget = DCVS_EXP_VCORNER_MAX;
		hmx_v2.hmxV2Config.hmxVoltageCornerMax = DCVS_EXP_VCORNER_MAX;
		hmx_v2.hmxV2Config.hmxPerfMode = QNN_HTP_PERF_INFRASTRUCTURE_CLK_PERF_HIGH;
		ddr_perf.ddrPerfModeConfig = 1;
	} else {
		v->dcvsEnable = 1;
		v->powerMode = QNN_HTP_PERF_INFRASTRUCTURE_POWERMODE_POWER_SAVER_MODE;
		v->sleepLatency = 1000;
		v->sleepDisable = 0;
		v->busVoltageCornerMin = DCVS_VOLTAGE_VCORNER_MIN_VOLTAGE_CORNER;
		v->busVoltageCornerTarget = DCVS_VOLTAGE_VCORNER_SVS;
		v->busVoltageCornerMax = DCVS_VOLTAGE_VCORNER_NOM;
		v->coreVoltageCornerMin = DCVS_VOLTAGE_VCORNER_MIN_VOLTAGE_CORNER;
		v->coreVoltageCornerTarget = DCVS_VOLTAGE_VCORNER_SVS;
		v->coreVoltageCornerMax = DCVS_VOLTAGE_VCORNER_NOM;
		latency.rpcControlLatencyConfig = 1000;
		polling.rpcPollingTimeConfig = 0;
		hmx_to.hmxTimeoutIntervalUsConfig = 10000;
		hmx_v2.hmxV2Config.hmxPickDefault = 1;
		ddr_perf.ddrPerfModeConfig = 0;
	}
	if (enable) {
		const QnnHtpPerfInfrastructure_PowerConfig_t *configs[] = {&dcvs, &latency, &polling, &hmx_to, &hmx_v2, NULL};
		Qnn_ErrorHandle_t e = g_perf.setPowerConfig(g_power_id, configs);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: full setPowerConfig(1) failed (%lu), retrying core+poll\n",
				(unsigned long)e);
			const QnnHtpPerfInfrastructure_PowerConfig_t *fb[] = {&dcvs, &latency, &polling, NULL};
			e = g_perf.setPowerConfig(g_power_id, fb);
		}
		if (e == QNN_SUCCESS) {
			g_burst_active = 1;
			fprintf(stderr, "npud: HTP power burst\n");
		} else {
			fprintf(stderr, "npud: setPowerConfig(1) failed: %lu\n", (unsigned long)e);
		}
	} else {
		const QnnHtpPerfInfrastructure_PowerConfig_t *configs[] = {&dcvs, &latency, &polling, &hmx_to, &hmx_v2, NULL};
		Qnn_ErrorHandle_t e = g_perf.setPowerConfig(g_power_id, configs);
		if (e != QNN_SUCCESS) {
			const QnnHtpPerfInfrastructure_PowerConfig_t *fb[] = {&dcvs, &latency, &polling, NULL};
			e = g_perf.setPowerConfig(g_power_id, fb);
		}
		if (e == QNN_SUCCESS) {
			g_burst_active = 0;
			fprintf(stderr, "npud: HTP power idle\n");
		} else {
			fprintf(stderr, "npud: setPowerConfig(0) failed: %lu\n", (unsigned long)e);
		}
	}
}

static int heap_alloc(size_t alloc_size, void **map_out)
{
	int heap = open("/dev/dma_heap/system", O_RDWR | O_CLOEXEC);
	if (heap < 0)
		return -errno;
	struct dma_heap_allocation_data a = {
		.len = alloc_size,
		.fd_flags = O_RDWR | O_CLOEXEC,
	};
	if (ioctl(heap, DMA_HEAP_IOCTL_ALLOC, &a) < 0) {
		int e = -errno;
		close(heap);
		return e;
	}
	close(heap);
	void *m = mmap(NULL, alloc_size, PROT_READ | PROT_WRITE, MAP_SHARED, a.fd, 0);
	if (m == MAP_FAILED) {
		int e = -errno;
		close(a.fd);
		return e;
	}
	*map_out = m;
	return a.fd;
}

static int mem_register(Qnn_ContextHandle_t ctx, int fd, void *map, size_t alloc_size,
			uint32_t *dims, Qnn_DataType_t dtype, Qnn_MemHandle_t *out_h)
{
	g_remote_register_buf(map, (int)alloc_size, fd);
	Qnn_MemDescriptor_t d = QNN_MEM_DESCRIPTOR_INIT;
	d.memShape.numDim = 4;
	d.memShape.dimSize = dims;
	d.dataType = dtype;
	d.memType = QNN_MEM_TYPE_ION;
	d.ionInfo.fd = fd;
	Qnn_MemHandle_t h = NULL;
	Qnn_ErrorHandle_t e = g_q.memRegister(ctx, &d, 1, &h);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "npud: memRegister failed: %lu\n", (unsigned long)e);
		g_remote_register_buf(map, (int)alloc_size, -1);
		return -EIO;
	}
	*out_h = h;
	return 0;
}

static Qnn_Tensor_t mk_io_tensor(uint32_t id, const char *nm, Qnn_TensorType_t type,
				 Qnn_DataType_t dt, uint32_t *dims)
{
	Qnn_Tensor_t t = QNN_TENSOR_INIT;
	t.version = QNN_TENSOR_VERSION_1;
	t.v1.id = id;
	t.v1.name = nm;
	t.v1.type = type;
	t.v1.dataFormat = QNN_TENSOR_DATA_FORMAT_DENSE;
	t.v1.dataType = dt;
	t.v1.rank = 4;
	t.v1.dimensions = dims;
	t.v1.memType = QNN_TENSORMEMTYPE_RAW;
	t.v1.quantizeParams.encodingDefinition = QNN_DEFINITION_DEFINED;
	t.v1.quantizeParams.quantizationEncoding = QNN_QUANTIZATION_ENCODING_SCALE_OFFSET;
	t.v1.quantizeParams.scaleOffsetEncoding.scale = 1.0f;
	t.v1.quantizeParams.scaleOffsetEncoding.offset = 0;
	return t;
}

static Qnn_Tensor_t mk_fp16_io_tensor(uint32_t id, const char *nm, Qnn_TensorType_t type,
				      uint32_t *dims)
{
	Qnn_Tensor_t t = QNN_TENSOR_INIT;
	t.version = QNN_TENSOR_VERSION_1;
	t.v1.id = id;
	t.v1.name = nm;
	t.v1.type = type;
	t.v1.dataFormat = QNN_TENSOR_DATA_FORMAT_FLAT_BUFFER;
	t.v1.dataType = QNN_DATATYPE_FLOAT_16;
	t.v1.rank = 4;
	t.v1.dimensions = dims;
	t.v1.memType = QNN_TENSORMEMTYPE_RAW;
	return t;
}

static void ensure_dir(const char *path)
{
	if (mkdir(path, 0755) < 0 && errno != EEXIST)
		fprintf(stderr, "npud: mkdir %s: %s\n", path, strerror(errno));
}

static void cache_path(char *out, size_t cap, uint64_t whash, uint32_t tw, uint32_t th)
{
	snprintf(out, cap, "%s/ctx_%016llx_%ux%u.bin", g_cache_dir,
		 (unsigned long long)whash, tw, th);
}

static int load_cached_graph(const char *path, uint64_t whash, uint32_t tw, uint32_t th,
			     struct session *s)
{
	FILE *f = fopen(path, "rb");
	if (!f)
		return 0;
	struct cache_head h;
	void *bin = NULL;
	int ok = fread(&h, sizeof(h), 1, f) == 1 &&
		 !memcmp(h.magic, "FSR4CTX8", 8) &&
		 h.weights_hash == whash && h.tw == tw && h.th == th &&
		 h.size > 0 && h.size < (64ULL << 20);
	if (ok) {
		bin = malloc(h.size);
		ok = bin && fread(bin, 1, h.size, f) == h.size;
	}
	fclose(f);
	if (ok) {
		ok = g_q.contextCreateFromBinary(g_be, g_dev, NULL, bin, h.size, &s->ctx, NULL) == QNN_SUCCESS &&
		     g_q.graphRetrieve(s->ctx, "fsr4", &s->graph) == QNN_SUCCESS;
	}
	free(bin);
	if (!ok) {
		if (s->ctx) {
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			s->graph = NULL;
		}
		return 0;
	}
	s->in_dims[0] = 1; s->in_dims[1] = th; s->in_dims[2] = tw; s->in_dims[3] = 16;
	memcpy(s->out_dims, h.out_dims, sizeof(s->out_dims));
	snprintf(s->out_name, sizeof(s->out_name), "t%u", h.out_id);
	s->tin_tpl = mk_io_tensor(h.in_id, "in", QNN_TENSOR_TYPE_APP_WRITE,
				  QNN_DATATYPE_SFIXED_POINT_8, s->in_dims);
	s->tout_tpl = mk_io_tensor(h.out_id, s->out_name, QNN_TENSOR_TYPE_APP_READ,
				   h.out_type, s->out_dims);
	return 1;
}

static void save_cached_graph(const char *path, uint64_t whash, uint32_t tw, uint32_t th,
			      const struct session *s)
{
	Qnn_ContextBinarySize_t size = 0, written = 0;
	if (g_q.contextGetBinarySize(s->ctx, &size) != QNN_SUCCESS || !size)
		return;
	void *bin = malloc(size);
	if (!bin)
		return;
	if (g_q.contextGetBinary(s->ctx, bin, size, &written) != QNN_SUCCESS) {
		free(bin);
		return;
	}
	ensure_dir(g_cache_dir);
	struct cache_head h;
	memset(&h, 0, sizeof(h));
	memcpy(h.magic, "FSR4CTX8", 8);
	h.weights_hash = whash;
	h.tw = tw;
	h.th = th;
	h.in_id = s->tin_tpl.v1.id;
	h.out_id = s->tout_tpl.v1.id;
	h.out_type = s->tout_tpl.v1.dataType;
	h.size = written;
	memcpy(h.out_dims, s->out_dims, sizeof(h.out_dims));
	char tmp[600];
	snprintf(tmp, sizeof(tmp), "%s.tmp.%d", path, getpid());
	FILE *f = fopen(tmp, "wb");
	int ok = f && fwrite(&h, sizeof(h), 1, f) == 1 && fwrite(bin, 1, written, f) == written;
	if (f && fclose(f))
		ok = 0;
	if (ok && rename(tmp, path) == 0) {
		fprintf(stderr, "npud: cached %ux%u graph in %s (%.1f MB)\n",
			tw, th, path, written / 1e6);
	} else {
		unlink(tmp);
	}
	free(bin);
}

static inline void cpu_relax(void)
{
#if defined(__aarch64__)
	__asm__ volatile("yield" ::: "memory");
#elif defined(__x86_64__)
	__asm__ volatile("pause" ::: "memory");
#endif
}

static void *doorbell_main(void *arg)
{
	struct session *s = arg;
	struct npud_doorbell *db = s->db;
	/* Elevate priority so NPU dispatch never stalls behind game threads. */
	struct sched_param sp = {.sched_priority = 20};
	pthread_setschedparam(pthread_self(), SCHED_FIFO, &sp);
	uint32_t last_seq = 0;
	uint64_t last_work_ns = 0;
	int last_was_final = 1;

	for (;;) {
		uint32_t seq = __atomic_load_n(&db->req_seq, __ATOMIC_ACQUIRE);
		if (seq == last_seq) {
			if (__atomic_load_n(&db->stop, __ATOMIC_ACQUIRE) || g_stop)
				break;
			/* Hot-spin briefly (up to 250 us) only between strips of the same frame;
			 * after the final strip of a frame, sleep immediately in futex_wait so
			 * idle CPU and heat stay at 0%. */
			if (!last_was_final && now_ns() - last_work_ns < 250000ULL) {
				for (int k = 0; k < 64; k++) {
					cpu_relax();
					if (__atomic_load_n(&db->req_seq, __ATOMIC_ACQUIRE) != last_seq)
						break;
				}
				continue;
			}
			__atomic_store_n(&db->daemon_sleeping, 1u, __ATOMIC_SEQ_CST);
			seq = __atomic_load_n(&db->req_seq, __ATOMIC_SEQ_CST);
			if (seq == last_seq && !__atomic_load_n(&db->stop, __ATOMIC_ACQUIRE) && !g_stop) {
				struct timespec ts = {.tv_sec = 0, .tv_nsec = 200000000L};
				syscall(SYS_futex, &db->req_seq, FUTEX_WAIT, last_seq, &ts, NULL, 0);
			}
			__atomic_store_n(&db->daemon_sleeping, 0u, __ATOMIC_RELEASE);
			if (__atomic_load_n(&db->stop, __ATOMIC_ACQUIRE) || g_stop)
				break;
			seq = __atomic_load_n(&db->req_seq, __ATOMIC_ACQUIRE);
			if (seq == last_seq)
				continue;
		}
		if (__atomic_load_n(&db->stop, __ATOMIC_ACQUIRE) || g_stop)
			break;

		uint32_t slot = __atomic_load_n(&db->slot, __ATOMIC_RELAXED);
		if (slot >= s->n_slots) {
			db->status = -EINVAL;
			db->time_ns = 0;
			last_was_final = 1;
		} else {
			pthread_mutex_lock(&g_exec_mu);
			set_burst(1);
			uint64_t t0 = now_ns();
			Qnn_ErrorHandle_t e = g_q.graphExecute(s->graph, &s->tin[slot], 1,
							       &s->tout[slot], 1, NULL, NULL);
			uint64_t dt = now_ns() - t0;
			g_last_run = now_sec();
			pthread_mutex_unlock(&g_exec_mu);
			db->time_ns = dt;
			if (e != QNN_SUCCESS) {
				fprintf(stderr, "npud: doorbell graphExecute failed: %lu\n", (unsigned long)e);
				db->status = -EIO;
			} else {
				db->status = 0;
				s->frames++;
			}
			last_was_final = (slot + 1u >= s->n_slots);
		}
		last_seq = seq;
		last_work_ns = now_ns();
		__atomic_store_n(&db->rsp_seq, seq, __ATOMIC_SEQ_CST);
		if (__atomic_load_n(&db->client_sleeping, __ATOMIC_SEQ_CST))
			syscall(SYS_futex, &db->rsp_seq, FUTEX_WAKE, 1, NULL, NULL, 0);
	}
	return NULL;
}

static void session_reset_fds(struct session *s)
{
	for (uint32_t i = 0; i < NPUD_MAX_SLOTS; i++) {
		s->tensor_fd[i] = -1;
		s->head_fd[i] = -1;
	}
	s->db_fd = -1;
}

static void session_destroy(struct session *s)
{
	if (!s->active)
		return;
	if (s->db_running && s->db) {
		__atomic_store_n(&s->db->stop, 1u, __ATOMIC_RELEASE);
		__atomic_fetch_add(&s->db->req_seq, 1u, __ATOMIC_RELEASE);
		syscall(SYS_futex, &s->db->req_seq, FUTEX_WAKE, 1, NULL, NULL, 0);
		pthread_join(s->db_thread, NULL);
		s->db_running = 0;
	}
	if (s->db) {
		munmap(s->db, 4096);
		s->db = NULL;
	}
	if (s->db_fd >= 0) {
		close(s->db_fd);
		s->db_fd = -1;
	}
	for (uint32_t i = 0; i < s->n_slots; i++) {
		if (g_q.memDeRegister) {
			if (s->tensor_mem[i])
				g_q.memDeRegister(&s->tensor_mem[i], 1);
			if (s->head_mem[i])
				g_q.memDeRegister(&s->head_mem[i], 1);
		}
	}
	if (s->ctx)
		g_q.contextFree(s->ctx, NULL);
	for (uint32_t i = 0; i < s->n_slots; i++) {
		if (s->tensor_map[i]) {
			g_remote_register_buf(s->tensor_map[i], (int)s->alloc_tensor, -1);
			munmap(s->tensor_map[i], s->alloc_tensor);
		}
		if (s->head_map[i]) {
			g_remote_register_buf(s->head_map[i], (int)s->alloc_head, -1);
			munmap(s->head_map[i], s->alloc_head);
		}
		if (s->tensor_fd[i] >= 0)
			close(s->tensor_fd[i]);
		if (s->head_fd[i] >= 0)
			close(s->head_fd[i]);
	}
	fprintf(stderr, "npud: closed session %ux%u x%u (%llu runs)\n",
		s->tw, s->th, s->n_slots, (unsigned long long)s->frames);
	memset(s, 0, sizeof(*s));
	session_reset_fds(s);
}

static int load_default_weights(uint8_t *buf, size_t want)
{
	const char *candidates[] = {
		g_fsr4_weights,
		"/var/lib/npud/weights.bin",
		"/usr/share/npud/weights.bin",
		NULL,
	};
	for (int i = 0; i < 3; i++) {
		if (!candidates[i] || !candidates[i][0])
			continue;
		FILE *f = fopen(candidates[i], "rb");
		if (!f)
			continue;
		size_t n = fread(buf, 1, want, f);
		fclose(f);
		if (n == want) {
			fprintf(stderr, "npud: loaded default weights from %s\n", candidates[i]);
			return 0;
		}
	}
	return -ENOENT;
}

static int session_init(struct session *s, uint32_t tw, uint32_t th, uint32_t n_slots, int with_doorbell,
			const uint8_t *weights, size_t weights_len, uint64_t *elapsed_ns)
{
	session_destroy(s);
	session_reset_fds(s);

	if (tw < 16 || th < 16 || (tw % 4) != 0 || (th % 4) != 0 || tw > 2048 || th > 2048)
		return -EINVAL;
	if (n_slots < 1 || n_slots > NPUD_MAX_SLOTS)
		return -EINVAL;

	uint64_t t0 = now_ns();
	uint64_t whash = fnv1a64(weights, weights_len);
	char cpath[560];
	cache_path(cpath, sizeof(cpath), whash, tw, th);

	if (load_cached_graph(cpath, whash, tw, th, s)) {
		fprintf(stderr, "npud: loaded cached %ux%u graph in %.1f ms\n",
			tw, th, (now_ns() - t0) / 1e6);
	} else {
		Qnn_ErrorHandle_t e = g_q.contextCreate(g_be, g_dev, NULL, &s->ctx);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: contextCreate failed: %lu\n", (unsigned long)e);
			return -EIO;
		}
		QnnHtpGraph_CustomConfig_t gc_opt = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_opt.option = QNN_HTP_GRAPH_CONFIG_OPTION_OPTIMIZATION;
		gc_opt.optimizationOption.type = QNN_HTP_GRAPH_OPTIMIZATION_TYPE_FINALIZE_OPTIMIZATION_FLAG;
		gc_opt.optimizationOption.floatValue = 3.0f;

		QnnHtpGraph_CustomConfig_t gc_vtcm = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_vtcm.option = QNN_HTP_GRAPH_CONFIG_OPTION_VTCM_SIZE_IN_MB;
		gc_vtcm.vtcmSizeInMB = 8;

		QnnHtpGraph_CustomConfig_t gc_hvx = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_hvx.option = QNN_HTP_GRAPH_CONFIG_OPTION_NUM_HVX_THREADS;
		gc_hvx.numHvxThreads = 8;

		QnnHtpGraph_CustomConfig_t gc_pack = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_pack.option = QNN_HTP_GRAPH_CONFIG_OPTION_WEIGHTS_PACKING;
		gc_pack.weightsPacking = true;

		QnnHtpGraph_CustomConfig_t gc_fuse = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_fuse.option = QNN_HTP_GRAPH_CONFIG_OPTION_ADVANCED_ACTIVATION_FUSION;
		gc_fuse.advancedActivationFusion = true;

		QnnGraph_Config_t gcfgs[5] = {
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_opt},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_vtcm},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_hvx},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_pack},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_fuse},
		};
		const QnnGraph_Config_t *gcfg_ptrs[] = {&gcfgs[0], &gcfgs[1], &gcfgs[2], &gcfgs[3], &gcfgs[4], NULL};
		e = g_q.graphCreate(s->ctx, "fsr4", gcfg_ptrs, &s->graph);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: graphCreate with O3+8MB+HVX8+pack+fuse failed (%lu), retrying O3+8MB+HVX8+pack\n",
				(unsigned long)e);
			const QnnGraph_Config_t *gcfg_fb[] = {&gcfgs[0], &gcfgs[1], &gcfgs[2], &gcfgs[3], NULL};
			e = g_q.graphCreate(s->ctx, "fsr4", gcfg_fb, &s->graph);
		}
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: graphCreate failed: %lu\n", (unsigned long)e);
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return -EIO;
		}
		struct fsr4_build_result br;
		int rc = fsr4_graph_build(&g_q, s->graph, weights, weights_len, tw, th, &br);
		if (rc < 0) {
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return rc;
		}
		e = g_q.graphFinalize(s->graph, NULL, NULL);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: graphFinalize(%ux%u) failed: %lu\n",
				tw, th, (unsigned long)e);
			fsr4_arena_free(br.arena);
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return -EIO;
		}
		if (g_q.contextGetProperty) {
			QnnHtpContext_CustomProperty_t sp = QNN_HTP_CONTEXT_CUSTOM_PROPERTY_INIT;
			sp.option = QNN_HTP_CONTEXT_GET_PROP_MAX_SPILLFILL_BUFFER_SIZE;
			QnnContext_Property_t prop = {.option = QNN_CONTEXT_PROPERTY_OPTION_CUSTOM, .customProperty = &sp};
			QnnContext_Property_t *props[] = {&prop, NULL};
			if (g_q.contextGetProperty(s->ctx, props) == QNN_SUCCESS) {
				fprintf(stderr, "npud: spill/fill buffer = %.2f MB\n",
					(double)sp.spillfillBufferSize / (1024.0 * 1024.0));
			}
		}
		s->in_dims[0] = 1; s->in_dims[1] = th; s->in_dims[2] = tw; s->in_dims[3] = 16;
		memcpy(s->out_dims, br.tout.v1.dimensions, sizeof(s->out_dims));
		snprintf(s->out_name, sizeof(s->out_name), "t%u", br.tout.v1.id);
		s->tin_tpl = mk_io_tensor(br.tin.v1.id, "in", QNN_TENSOR_TYPE_APP_WRITE,
					  QNN_DATATYPE_SFIXED_POINT_8, s->in_dims);
		s->tout_tpl = mk_io_tensor(br.tout.v1.id, s->out_name, QNN_TENSOR_TYPE_APP_READ,
					   br.tout.v1.dataType, s->out_dims);
		fsr4_arena_free(br.arena);
		fprintf(stderr, "npud: finalized %ux%u (%u convs) in %.0f ms\n",
			tw, th, br.conv_count, (now_ns() - t0) / 1e6);
		save_cached_graph(cpath, whash, tw, th, s);
		/* Reload serialized binary immediately so even the first launch at a new
		 * resolution runs with pure runtime context (no prepare-context slowdown). */
		g_q.contextFree(s->ctx, NULL);
		s->ctx = NULL;
		s->graph = NULL;
		if (!load_cached_graph(cpath, whash, tw, th, s)) {
			fprintf(stderr, "npud: failed to reload freshly cached %s\n", cpath);
			return -EIO;
		}
	}

	s->tw = tw;
	s->th = th;
	s->n_slots = n_slots;
	s->tensor_bytes = (size_t)tw * th * 16;
	s->head_bytes = (size_t)tw * th * 32;
	s->alloc_tensor = align4096(s->tensor_bytes);
	s->alloc_head = align4096(s->head_bytes);
	s->active = 1;

	for (uint32_t i = 0; i < n_slots; i++) {
		s->tensor_fd[i] = heap_alloc(s->alloc_tensor, &s->tensor_map[i]);
		if (s->tensor_fd[i] < 0) {
			int e = s->tensor_fd[i];
			s->tensor_fd[i] = -1;
			session_destroy(s);
			return e;
		}
		s->head_fd[i] = heap_alloc(s->alloc_head, &s->head_map[i]);
		if (s->head_fd[i] < 0) {
			int e = s->head_fd[i];
			s->head_fd[i] = -1;
			session_destroy(s);
			return e;
		}
		int rc = mem_register(s->ctx, s->tensor_fd[i], s->tensor_map[i], s->alloc_tensor,
				      s->in_dims, QNN_DATATYPE_SFIXED_POINT_8, &s->tensor_mem[i]);
		if (rc < 0) {
			session_destroy(s);
			return rc;
		}
		rc = mem_register(s->ctx, s->head_fd[i], s->head_map[i], s->alloc_head,
				  s->out_dims, QNN_DATATYPE_SFIXED_POINT_8, &s->head_mem[i]);
		if (rc < 0) {
			session_destroy(s);
			return rc;
		}
		s->tin[i] = s->tin_tpl;
		s->tin[i].v1.memType = QNN_TENSORMEMTYPE_MEMHANDLE;
		s->tin[i].v1.memHandle = s->tensor_mem[i];
		s->tout[i] = s->tout_tpl;
		s->tout[i].v1.memType = QNN_TENSORMEMTYPE_MEMHANDLE;
		s->tout[i].v1.memHandle = s->head_mem[i];
	}

	if (with_doorbell) {
		s->db_fd = memfd_create("npud-db", MFD_CLOEXEC);
		if (s->db_fd < 0 || ftruncate(s->db_fd, 4096) < 0) {
			int e = -errno;
			session_destroy(s);
			return e;
		}
		s->db = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, s->db_fd, 0);
		if (s->db == MAP_FAILED) {
			int e = -errno;
			s->db = NULL;
			session_destroy(s);
			return e;
		}
		memset(s->db, 0, sizeof(*s->db));
		if (pthread_create(&s->db_thread, NULL, doorbell_main, s) != 0) {
			session_destroy(s);
			return -ENOMEM;
		}
		s->db_running = 1;
	}

	/* Force fresh burst power vote on next inference after context create/finalize. */
	pthread_mutex_lock(&g_exec_mu);
	g_burst_active = 0;
	pthread_mutex_unlock(&g_exec_mu);

	*elapsed_ns = now_ns() - t0;
	return 0;
}

static uint8_t *load_default_fg_weights(size_t *out_len)
{
	const char *candidates[] = {
		g_fg_weights,
		"/var/lib/npud/fg_rife422_qnn.bin",
		"/usr/share/npud/fg_rife422_qnn.bin",
		NULL,
	};
	for (int i = 0; candidates[i] || i == 0; i++) {
		if (i > 0 && !candidates[i])
			break;
		if (!candidates[i] || !candidates[i][0])
			continue;
		FILE *f = fopen(candidates[i], "rb");
		if (!f)
			continue;
		fseek(f, 0, SEEK_END);
		long sz = ftell(f);
		fseek(f, 0, SEEK_SET);
		if (sz <= 20 || sz > (64L << 20)) {
			fclose(f);
			continue;
		}
		uint8_t *buf = malloc((size_t)sz);
		if (!buf) {
			fclose(f);
			return NULL;
		}
		if (fread(buf, 1, (size_t)sz, f) == (size_t)sz) {
			fclose(f);
			fprintf(stderr, "npud: loaded FG weights from %s (%.2f MB)\n",
				candidates[i], sz / 1048576.0);
			*out_len = (size_t)sz;
			return buf;
		}
		free(buf);
		fclose(f);
	}
	return NULL;
}

static void fg_cache_path(char *out, size_t cap, uint64_t whash, uint32_t fw, uint32_t fh)
{
	snprintf(out, cap, "%s/fg_%016llx_%ux%u.bin", g_cache_dir,
		 (unsigned long long)whash, fw, fh);
}

static int load_cached_fg_graph(const char *path, uint64_t whash, uint32_t fw, uint32_t fh,
				struct session *s)
{
	FILE *f = fopen(path, "rb");
	if (!f)
		return 0;
	struct cache_head h;
	void *bin = NULL;
	int ok = fread(&h, sizeof(h), 1, f) == 1 &&
		 !memcmp(h.magic, "FG422C1\0", 8) &&
		 h.weights_hash == whash && h.tw == fw && h.th == fh &&
		 h.size > 0 && h.size < (64ULL << 20);
	if (ok) {
		bin = malloc(h.size);
		ok = bin && fread(bin, 1, h.size, f) == h.size;
	}
	fclose(f);
	if (ok) {
		ok = g_q.contextCreateFromBinary(g_be, g_dev, NULL, bin, h.size, &s->ctx, NULL) == QNN_SUCCESS &&
		     g_q.graphRetrieve(s->ctx, "rife422", &s->graph) == QNN_SUCCESS;
	}
	free(bin);
	if (!ok) {
		if (s->ctx) {
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			s->graph = NULL;
		}
		return 0;
	}
	s->in_dims[0] = 1; s->in_dims[1] = fh; s->in_dims[2] = fw; s->in_dims[3] = 6;
	memcpy(s->out_dims, h.out_dims, sizeof(s->out_dims));
	snprintf(s->in_name, sizeof(s->in_name), "fgt0");
	snprintf(s->out_name, sizeof(s->out_name), "fgt%u", h.out_id);
	s->tin_tpl = mk_io_tensor(h.in_id, s->in_name, QNN_TENSOR_TYPE_APP_WRITE,
				  QNN_DATATYPE_UFIXED_POINT_8, s->in_dims);
	s->tin_tpl.v1.quantizeParams.scaleOffsetEncoding.scale = 1.0f / 255.0f;
	s->tin_tpl.v1.quantizeParams.scaleOffsetEncoding.offset = 0;
	s->tout_tpl = mk_io_tensor(h.out_id, s->out_name, QNN_TENSOR_TYPE_APP_READ,
				   QNN_DATATYPE_UFIXED_POINT_16, s->out_dims);
	s->tout_tpl.v1.quantizeParams.scaleOffsetEncoding.scale = FG_OUT_SCALE;
	s->tout_tpl.v1.quantizeParams.scaleOffsetEncoding.offset = FG_OUT_OFFSET;
	return 1;
}

static void save_cached_fg_graph(const char *path, uint64_t whash, uint32_t fw, uint32_t fh,
				 const struct session *s)
{
	Qnn_ContextBinarySize_t size = 0, written = 0;
	if (g_q.contextGetBinarySize(s->ctx, &size) != QNN_SUCCESS || !size)
		return;
	void *bin = malloc(size);
	if (!bin)
		return;
	if (g_q.contextGetBinary(s->ctx, bin, size, &written) != QNN_SUCCESS) {
		free(bin);
		return;
	}
	ensure_dir(g_cache_dir);
	struct cache_head h;
	memset(&h, 0, sizeof(h));
	memcpy(h.magic, "FG422C1\0", 8);
	h.weights_hash = whash;
	h.tw = fw;
	h.th = fh;
	h.in_id = s->tin_tpl.v1.id;
	h.out_id = s->tout_tpl.v1.id;
	h.out_type = s->tout_tpl.v1.dataType;
	h.size = written;
	memcpy(h.out_dims, s->out_dims, sizeof(h.out_dims));
	char tmp[600];
	snprintf(tmp, sizeof(tmp), "%s.tmp.%d", path, getpid());
	FILE *f = fopen(tmp, "wb");
	int ok = f && fwrite(&h, sizeof(h), 1, f) == 1 && fwrite(bin, 1, written, f) == written;
	if (f && fclose(f))
		ok = 0;
	if (ok && rename(tmp, path) == 0) {
		fprintf(stderr, "npud: cached FG %ux%u graph in %s (%.1f MB)\n",
			fw, fh, path, written / 1e6);
	} else {
		unlink(tmp);
	}
	free(bin);
}

static int session_init_fg(struct session *s, uint32_t fw, uint32_t fh,
			   const uint8_t *weights, size_t weights_len, uint64_t *elapsed_ns)
{
	session_destroy(s);
	session_reset_fds(s);

	if (fw < 64 || fh < 64 || (fw % 32u) != 0 || (fh % 32u) != 0 || fw > 1024 || fh > 1024)
		return -EINVAL;

	uint64_t t0 = now_ns();
	uint64_t whash = fnv1a64(weights, weights_len);
	char cpath[560];
	fg_cache_path(cpath, sizeof(cpath), whash, fw, fh);

	if (load_cached_fg_graph(cpath, whash, fw, fh, s)) {
		fprintf(stderr, "npud: loaded cached FG %ux%u graph in %.1f ms\n",
			fw, fh, (now_ns() - t0) / 1e6);
	} else {
		Qnn_ErrorHandle_t e = g_q.contextCreate(g_be, g_dev, NULL, &s->ctx);
		if (e != QNN_SUCCESS)
			return -EIO;
		QnnHtpGraph_CustomConfig_t gc_opt = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_opt.option = QNN_HTP_GRAPH_CONFIG_OPTION_OPTIMIZATION;
		gc_opt.optimizationOption.type = QNN_HTP_GRAPH_OPTIMIZATION_TYPE_FINALIZE_OPTIMIZATION_FLAG;
		gc_opt.optimizationOption.floatValue = 3.0f;

		QnnHtpGraph_CustomConfig_t gc_vtcm = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_vtcm.option = QNN_HTP_GRAPH_CONFIG_OPTION_VTCM_SIZE_IN_MB;
		gc_vtcm.vtcmSizeInMB = 8;

		QnnHtpGraph_CustomConfig_t gc_hvx = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_hvx.option = QNN_HTP_GRAPH_CONFIG_OPTION_NUM_HVX_THREADS;
		gc_hvx.numHvxThreads = 8;

		QnnHtpGraph_CustomConfig_t gc_pack = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_pack.option = QNN_HTP_GRAPH_CONFIG_OPTION_WEIGHTS_PACKING;
		gc_pack.weightsPacking = true;

		QnnGraph_Config_t gcfgs[4] = {
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_opt},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_vtcm},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_hvx},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_pack},
		};
		const QnnGraph_Config_t *gcfg_ptrs[] = {&gcfgs[0], &gcfgs[1], &gcfgs[2], &gcfgs[3], NULL};
		e = g_q.graphCreate(s->ctx, "rife422", gcfg_ptrs, &s->graph);
		if (e != QNN_SUCCESS) {
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return -EIO;
		}
		struct fg_build_result br;
		int rc = fg_graph_build(&g_q, s->graph, weights, weights_len, fw, fh, &br);
		if (rc < 0) {
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return rc;
		}
		e = g_q.graphFinalize(s->graph, NULL, NULL);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: FG graphFinalize(%ux%u) failed: %lu\n",
				fw, fh, (unsigned long)e);
			fg_arena_free(br.arena);
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return -EIO;
		}
		s->in_dims[0] = 1; s->in_dims[1] = fh; s->in_dims[2] = fw; s->in_dims[3] = 6;
		s->out_dims[0] = 1; s->out_dims[1] = fh; s->out_dims[2] = fw; s->out_dims[3] = 5;
		snprintf(s->in_name, sizeof(s->in_name), "%s", br.tin.v1.name);
		snprintf(s->out_name, sizeof(s->out_name), "%s", br.tout.v1.name);
		s->tin_tpl = mk_io_tensor(br.tin.v1.id, s->in_name, QNN_TENSOR_TYPE_APP_WRITE,
					  QNN_DATATYPE_UFIXED_POINT_8, s->in_dims);
		s->tin_tpl.v1.quantizeParams.scaleOffsetEncoding.scale = 1.0f / 255.0f;
		s->tin_tpl.v1.quantizeParams.scaleOffsetEncoding.offset = 0;
		s->tout_tpl = mk_io_tensor(br.tout.v1.id, s->out_name, QNN_TENSOR_TYPE_APP_READ,
					   QNN_DATATYPE_UFIXED_POINT_16, s->out_dims);
		s->tout_tpl.v1.quantizeParams.scaleOffsetEncoding.scale = FG_OUT_SCALE;
		s->tout_tpl.v1.quantizeParams.scaleOffsetEncoding.offset = FG_OUT_OFFSET;
		fg_arena_free(br.arena);
		fprintf(stderr, "npud: finalized FG %ux%u (%u convs) in %.0f ms\n",
			fw, fh, br.conv_count, (now_ns() - t0) / 1e6);
		save_cached_fg_graph(cpath, whash, fw, fh, s);
		g_q.contextFree(s->ctx, NULL);
		s->ctx = NULL;
		s->graph = NULL;
		if (!load_cached_fg_graph(cpath, whash, fw, fh, s)) {
			fprintf(stderr, "npud: failed to reload freshly cached FG %s\n", cpath);
			return -EIO;
		}
	}

	s->tw = fw;
	s->th = fh;
	s->n_slots = 1;
	s->tensor_bytes = (size_t)fw * fh * 6u;
	s->head_bytes = (size_t)fw * fh * 5u * 2u;
	s->alloc_tensor = align4096(s->tensor_bytes);
	s->alloc_head = align4096(s->head_bytes);
	s->active = 1;

	s->tensor_fd[0] = heap_alloc(s->alloc_tensor, &s->tensor_map[0]);
	if (s->tensor_fd[0] < 0) {
		int e = s->tensor_fd[0];
		s->tensor_fd[0] = -1;
		session_destroy(s);
		return e;
	}
	s->head_fd[0] = heap_alloc(s->alloc_head, &s->head_map[0]);
	if (s->head_fd[0] < 0) {
		int e = s->head_fd[0];
		s->head_fd[0] = -1;
		session_destroy(s);
		return e;
	}
	int rc = mem_register(s->ctx, s->tensor_fd[0], s->tensor_map[0], s->alloc_tensor,
			      s->in_dims, QNN_DATATYPE_UFIXED_POINT_8, &s->tensor_mem[0]);
	if (rc < 0) {
		session_destroy(s);
		return rc;
	}
	rc = mem_register(s->ctx, s->head_fd[0], s->head_map[0], s->alloc_head,
			  s->out_dims, QNN_DATATYPE_UFIXED_POINT_16, &s->head_mem[0]);
	if (rc < 0) {
		session_destroy(s);
		return rc;
	}
	s->tin[0] = s->tin_tpl;
	s->tin[0].v1.memType = QNN_TENSORMEMTYPE_MEMHANDLE;
	s->tin[0].v1.memHandle = s->tensor_mem[0];
	s->tout[0] = s->tout_tpl;
	s->tout[0].v1.memType = QNN_TENSORMEMTYPE_MEMHANDLE;
	s->tout[0].v1.memHandle = s->head_mem[0];

	s->db_fd = memfd_create("fsr4-fg-db", MFD_CLOEXEC);
	if (s->db_fd < 0 || ftruncate(s->db_fd, 4096) < 0) {
		int e = -errno;
		session_destroy(s);
		return e;
	}
	s->db = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, s->db_fd, 0);
	if (s->db == MAP_FAILED) {
		int e = -errno;
		s->db = NULL;
		session_destroy(s);
		return e;
	}
	memset(s->db, 0, sizeof(*s->db));
	if (pthread_create(&s->db_thread, NULL, doorbell_main, s) != 0) {
		session_destroy(s);
		return -ENOMEM;
	}
	s->db_running = 1;

	pthread_mutex_lock(&g_exec_mu);
	g_burst_active = 0;
	pthread_mutex_unlock(&g_exec_mu);

	*elapsed_ns = now_ns() - t0;
	return 0;
}

static uint8_t *load_default_denoise_weights(size_t *out_len)
{
	const char *candidates[] = {
		g_denoise_weights,
		"/var/lib/npud/denoise_nafnet32_fp16.bin",
		"/usr/share/npud/denoise_nafnet32_fp16.bin",
		NULL,
	};
	for (int i = 0; i < 3; i++) {
		if (!candidates[i] || !candidates[i][0])
			continue;
		FILE *f = fopen(candidates[i], "rb");
		if (!f)
			continue;
		fseek(f, 0, SEEK_END);
		long sz = ftell(f);
		fseek(f, 0, SEEK_SET);
		if (sz <= 64 || sz > (128L << 20)) {
			fclose(f);
			continue;
		}
		uint8_t *buf = malloc((size_t)sz);
		if (!buf) {
			fclose(f);
			return NULL;
		}
		if (fread(buf, 1, (size_t)sz, f) == (size_t)sz) {
			fclose(f);
			fprintf(stderr, "npud: loaded denoise weights from %s (%.2f MB)\n",
				candidates[i], sz / 1048576.0);
			*out_len = (size_t)sz;
			return buf;
		}
		free(buf);
		fclose(f);
	}
	return NULL;
}

static void denoise_cache_path(char *out, size_t cap, uint64_t whash, uint32_t tw, uint32_t th)
{
	snprintf(out, cap, "%s/denoise_%016llx_%ux%u.bin", g_cache_dir,
		 (unsigned long long)whash, tw, th);
}

static int load_cached_denoise_graph(const char *path, uint64_t whash, uint32_t tw, uint32_t th,
				     struct session *s)
{
	FILE *f = fopen(path, "rb");
	if (!f)
		return 0;
	struct cache_head h;
	void *bin = NULL;
	int ok = fread(&h, sizeof(h), 1, f) == 1 &&
		 !memcmp(h.magic, "DNAF32C1", 8) &&
		 h.weights_hash == whash && h.tw == tw && h.th == th &&
		 h.size > 0 && h.size < (256ULL << 20);
	if (ok) {
		bin = malloc(h.size);
		ok = bin && fread(bin, 1, h.size, f) == h.size;
	}
	fclose(f);
	if (ok) {
		ok = g_q.contextCreateFromBinary(g_be, g_dev, NULL, bin, h.size, &s->ctx, NULL) == QNN_SUCCESS &&
		     g_q.graphRetrieve(s->ctx, "nafnet32", &s->graph) == QNN_SUCCESS;
	}
	free(bin);
	if (!ok) {
		if (s->ctx) {
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			s->graph = NULL;
		}
		return 0;
	}
	s->in_dims[0] = 1; s->in_dims[1] = th; s->in_dims[2] = tw; s->in_dims[3] = 3;
	memcpy(s->out_dims, h.out_dims, sizeof(s->out_dims));
	snprintf(s->in_name, sizeof(s->in_name), "dn_in");
	snprintf(s->out_name, sizeof(s->out_name), "dn_out");
	s->tin_tpl = mk_fp16_io_tensor(h.in_id, s->in_name, QNN_TENSOR_TYPE_APP_WRITE, s->in_dims);
	s->tout_tpl = mk_fp16_io_tensor(h.out_id, s->out_name, QNN_TENSOR_TYPE_APP_READ, s->out_dims);
	return 1;
}

static void save_cached_denoise_graph(const char *path, uint64_t whash, uint32_t tw, uint32_t th,
				      const struct session *s)
{
	Qnn_ContextBinarySize_t size = 0, written = 0;
	if (g_q.contextGetBinarySize(s->ctx, &size) != QNN_SUCCESS || !size)
		return;
	void *bin = malloc(size);
	if (!bin)
		return;
	if (g_q.contextGetBinary(s->ctx, bin, size, &written) != QNN_SUCCESS) {
		free(bin);
		return;
	}
	ensure_dir(g_cache_dir);
	struct cache_head h;
	memset(&h, 0, sizeof(h));
	memcpy(h.magic, "DNAF32C1", 8);
	h.weights_hash = whash;
	h.tw = tw;
	h.th = th;
	h.in_id = s->tin_tpl.v1.id;
	h.out_id = s->tout_tpl.v1.id;
	h.out_type = s->tout_tpl.v1.dataType;
	h.size = written;
	memcpy(h.out_dims, s->out_dims, sizeof(h.out_dims));
	char tmp[600];
	snprintf(tmp, sizeof(tmp), "%s.tmp.%d", path, getpid());
	FILE *f = fopen(tmp, "wb");
	int ok = f && fwrite(&h, sizeof(h), 1, f) == 1 && fwrite(bin, 1, written, f) == written;
	if (f && fclose(f))
		ok = 0;
	if (ok && rename(tmp, path) == 0) {
		fprintf(stderr, "npud: cached denoise %ux%u graph in %s (%.1f MB)\n",
			tw, th, path, written / 1e6);
	} else {
		unlink(tmp);
	}
	free(bin);
}

static int session_init_denoise(struct session *s, uint32_t tw, uint32_t th,
				const uint8_t *weights, size_t weights_len, uint64_t *elapsed_ns)
{
	session_destroy(s);
	session_reset_fds(s);

	if (tw < 64 || th < 64 || (tw % 16u) != 0 || (th % 16u) != 0 || tw > 1024 || th > 1024)
		return -EINVAL;

	uint64_t t0 = now_ns();
	uint64_t whash = fnv1a64(weights, weights_len);
	char cpath[560];
	denoise_cache_path(cpath, sizeof(cpath), whash, tw, th);

	if (load_cached_denoise_graph(cpath, whash, tw, th, s)) {
		fprintf(stderr, "npud: loaded cached denoise %ux%u graph in %.1f ms\n",
			tw, th, (now_ns() - t0) / 1e6);
	} else {
		Qnn_ErrorHandle_t e = g_q.contextCreate(g_be, g_dev, NULL, &s->ctx);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: denoise contextCreate failed: %lu\n", (unsigned long)e);
			return -EIO;
		}
		QnnHtpGraph_CustomConfig_t gc_prec = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_prec.option = QNN_HTP_GRAPH_CONFIG_OPTION_PRECISION;
		gc_prec.precision = QNN_PRECISION_FLOAT16;

		QnnHtpGraph_CustomConfig_t gc_opt = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_opt.option = QNN_HTP_GRAPH_CONFIG_OPTION_OPTIMIZATION;
		gc_opt.optimizationOption.type = QNN_HTP_GRAPH_OPTIMIZATION_TYPE_FINALIZE_OPTIMIZATION_FLAG;
		gc_opt.optimizationOption.floatValue = 2.0f;

		QnnHtpGraph_CustomConfig_t gc_vtcm = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_vtcm.option = QNN_HTP_GRAPH_CONFIG_OPTION_VTCM_SIZE_IN_MB;
		gc_vtcm.vtcmSizeInMB = 8;

		QnnHtpGraph_CustomConfig_t gc_hvx = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_hvx.option = QNN_HTP_GRAPH_CONFIG_OPTION_NUM_HVX_THREADS;
		gc_hvx.numHvxThreads = 8;

		QnnHtpGraph_CustomConfig_t gc_pack = QNN_HTP_GRAPH_CUSTOM_CONFIG_INIT;
		gc_pack.option = QNN_HTP_GRAPH_CONFIG_OPTION_WEIGHTS_PACKING;
		gc_pack.weightsPacking = true;

		QnnGraph_Config_t gcfgs[5] = {
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_prec},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_opt},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_vtcm},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_hvx},
			{.option = QNN_GRAPH_CONFIG_OPTION_CUSTOM, .customConfig = &gc_pack},
		};
		const QnnGraph_Config_t *gcfg_ptrs[] = {&gcfgs[0], &gcfgs[1], &gcfgs[2], &gcfgs[3], &gcfgs[4], NULL};
		e = g_q.graphCreate(s->ctx, "nafnet32", gcfg_ptrs, &s->graph);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: denoise graphCreate with pack failed (%lu), retrying without pack\n",
				(unsigned long)e);
			const QnnGraph_Config_t *gcfg_fb[] = {&gcfgs[0], &gcfgs[1], &gcfgs[2], &gcfgs[3], NULL};
			e = g_q.graphCreate(s->ctx, "nafnet32", gcfg_fb, &s->graph);
		}
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: denoise graphCreate failed: %lu\n", (unsigned long)e);
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return -EIO;
		}
		struct denoise_build_result br;
		int rc = denoise_graph_build(&g_q, s->graph, weights, weights_len, tw, th, &br);
		if (rc < 0) {
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return rc;
		}
		e = g_q.graphFinalize(s->graph, NULL, NULL);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: denoise graphFinalize(%ux%u) failed: %lu\n",
				tw, th, (unsigned long)e);
			denoise_arena_free(br.arena);
			g_q.contextFree(s->ctx, NULL);
			s->ctx = NULL;
			return -EIO;
		}
		s->in_dims[0] = 1; s->in_dims[1] = th; s->in_dims[2] = tw; s->in_dims[3] = 3;
		s->out_dims[0] = 1; s->out_dims[1] = th; s->out_dims[2] = tw; s->out_dims[3] = 3;
		snprintf(s->in_name, sizeof(s->in_name), "%s", br.tin.v1.name);
		snprintf(s->out_name, sizeof(s->out_name), "%s", br.tout.v1.name);
		s->tin_tpl = mk_fp16_io_tensor(br.tin.v1.id, s->in_name, QNN_TENSOR_TYPE_APP_WRITE, s->in_dims);
		s->tout_tpl = mk_fp16_io_tensor(br.tout.v1.id, s->out_name, QNN_TENSOR_TYPE_APP_READ, s->out_dims);
		denoise_arena_free(br.arena);
		fprintf(stderr, "npud: finalized denoise %ux%u (%u convs) in %.0f ms\n",
			tw, th, br.conv_count, (now_ns() - t0) / 1e6);
		save_cached_denoise_graph(cpath, whash, tw, th, s);
		g_q.contextFree(s->ctx, NULL);
		s->ctx = NULL;
		s->graph = NULL;
		if (!load_cached_denoise_graph(cpath, whash, tw, th, s)) {
			fprintf(stderr, "npud: failed to reload freshly cached denoise %s\n", cpath);
			return -EIO;
		}
	}

	s->tw = tw;
	s->th = th;
	s->n_slots = 1;
	s->tensor_bytes = (size_t)tw * th * 3u * 2u;
	s->head_bytes = (size_t)tw * th * 3u * 2u;
	s->alloc_tensor = align4096(s->tensor_bytes);
	s->alloc_head = align4096(s->head_bytes);
	s->active = 1;

	s->tensor_fd[0] = heap_alloc(s->alloc_tensor, &s->tensor_map[0]);
	if (s->tensor_fd[0] < 0) {
		int e = s->tensor_fd[0];
		s->tensor_fd[0] = -1;
		session_destroy(s);
		return e;
	}
	s->head_fd[0] = heap_alloc(s->alloc_head, &s->head_map[0]);
	if (s->head_fd[0] < 0) {
		int e = s->head_fd[0];
		s->head_fd[0] = -1;
		session_destroy(s);
		return e;
	}
	int rc = mem_register(s->ctx, s->tensor_fd[0], s->tensor_map[0], s->alloc_tensor,
			      s->in_dims, QNN_DATATYPE_FLOAT_16, &s->tensor_mem[0]);
	if (rc < 0) {
		session_destroy(s);
		return rc;
	}
	rc = mem_register(s->ctx, s->head_fd[0], s->head_map[0], s->alloc_head,
			  s->out_dims, QNN_DATATYPE_FLOAT_16, &s->head_mem[0]);
	if (rc < 0) {
		session_destroy(s);
		return rc;
	}
	s->tin[0] = s->tin_tpl;
	s->tin[0].v1.memType = QNN_TENSORMEMTYPE_MEMHANDLE;
	s->tin[0].v1.memHandle = s->tensor_mem[0];
	s->tout[0] = s->tout_tpl;
	s->tout[0].v1.memType = QNN_TENSORMEMTYPE_MEMHANDLE;
	s->tout[0].v1.memHandle = s->head_mem[0];

	s->db_fd = memfd_create("npud-denoise-db", MFD_CLOEXEC);
	if (s->db_fd < 0 || ftruncate(s->db_fd, 4096) < 0) {
		int e = -errno;
		session_destroy(s);
		return e;
	}
	s->db = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, s->db_fd, 0);
	if (s->db == MAP_FAILED) {
		int e = -errno;
		s->db = NULL;
		session_destroy(s);
		return e;
	}
	memset(s->db, 0, sizeof(*s->db));
	if (pthread_create(&s->db_thread, NULL, doorbell_main, s) != 0) {
		session_destroy(s);
		return -ENOMEM;
	}
	s->db_running = 1;

	pthread_mutex_lock(&g_exec_mu);
	g_burst_active = 0;
	pthread_mutex_unlock(&g_exec_mu);

	*elapsed_ns = now_ns() - t0;
	return 0;
}

static int handle_client(struct client *cl)
{
	struct npud_req req;
	int rc = read_full(cl->fd, &req, sizeof(req));
	if (rc < 0)
		return rc;

	struct npud_rsp rsp;
	memset(&rsp, 0, sizeof(rsp));
	rsp.version = NPUD_PROTO_VERSION;

	switch (req.op) {
	case NPUD_OP_PING:
		rsp.status = 0;
		return send_rsp_fds(cl->fd, &rsp, NULL, 0);

	case NPUD_OP_INIT_FSR4:
	case NPUD_OP_INIT_FSR4_STRIP: {
		int is_strip = (req.op == NPUD_OP_INIT_FSR4_STRIP);
		uint32_t wlen = req.flags & 0x00ffffffu;
		uint32_t n_slots = is_strip ? ((req.flags >> 24) & 0xffu) : 1u;
		if (n_slots == 0)
			n_slots = 1u;
		uint8_t *wbuf = malloc(NPUD_FSR4_WEIGHTS_SIZE);
		if (!wbuf) {
			rsp.status = -ENOMEM;
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);
		}
		if (wlen == NPUD_FSR4_WEIGHTS_SIZE) {
			rc = read_full(cl->fd, wbuf, NPUD_FSR4_WEIGHTS_SIZE);
			if (rc < 0) {
				free(wbuf);
				return rc;
			}
		} else if (wlen == 0) {
			rc = load_default_weights(wbuf, NPUD_FSR4_WEIGHTS_SIZE);
			if (rc < 0) {
				free(wbuf);
				rsp.status = rc;
				return send_rsp_fds(cl->fd, &rsp, NULL, 0);
			}
		} else {
			free(wbuf);
			rsp.status = -EINVAL;
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);
		}

		uint64_t elapsed = 0;
		rc = session_init(&cl->sess, req.tw, req.th, n_slots, is_strip, wbuf, NPUD_FSR4_WEIGHTS_SIZE, &elapsed);
		free(wbuf);
		rsp.status = rc;
		if (rc < 0)
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);

		rsp.tensor_bytes = cl->sess.tensor_bytes;
		rsp.head_bytes = cl->sess.head_bytes;
		rsp.alloc_tensor = cl->sess.alloc_tensor;
		rsp.alloc_head = cl->sess.alloc_head;
		rsp.time_ns = elapsed;
		int fds[NPUD_MAX_SLOTS * 2 + 1];
		int nfds = 0;
		for (uint32_t i = 0; i < n_slots; i++)
			fds[nfds++] = cl->sess.tensor_fd[i];
		for (uint32_t i = 0; i < n_slots; i++)
			fds[nfds++] = cl->sess.head_fd[i];
		if (is_strip)
			fds[nfds++] = cl->sess.db_fd;
		return send_rsp_fds(cl->fd, &rsp, fds, nfds);
	}

	case NPUD_OP_INIT_FG: {
		size_t wlen = 0;
		uint8_t *wbuf = load_default_fg_weights(&wlen);
		if (!wbuf) {
			rsp.status = -ENOENT;
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);
		}
		uint64_t elapsed = 0;
		rc = session_init_fg(&cl->sess, req.tw, req.th, wbuf, wlen, &elapsed);
		free(wbuf);
		rsp.status = rc;
		if (rc < 0)
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);

		rsp.tensor_bytes = cl->sess.tensor_bytes;
		rsp.head_bytes = cl->sess.head_bytes;
		rsp.alloc_tensor = cl->sess.alloc_tensor;
		rsp.alloc_head = cl->sess.alloc_head;
		rsp.time_ns = elapsed;
		int fds[3] = {cl->sess.tensor_fd[0], cl->sess.head_fd[0], cl->sess.db_fd};
		return send_rsp_fds(cl->fd, &rsp, fds, 3);
	}

	case NPUD_OP_INIT_DENOISE: {
		size_t wlen = 0;
		uint8_t *wbuf = load_default_denoise_weights(&wlen);
		if (!wbuf) {
			rsp.status = -ENOENT;
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);
		}
		uint64_t elapsed = 0;
		rc = session_init_denoise(&cl->sess, req.tw, req.th, wbuf, wlen, &elapsed);
		free(wbuf);
		rsp.status = rc;
		if (rc < 0)
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);

		rsp.tensor_bytes = cl->sess.tensor_bytes;
		rsp.head_bytes = cl->sess.head_bytes;
		rsp.alloc_tensor = cl->sess.alloc_tensor;
		rsp.alloc_head = cl->sess.alloc_head;
		rsp.time_ns = elapsed;
		int fds[3] = {cl->sess.tensor_fd[0], cl->sess.head_fd[0], cl->sess.db_fd};
		return send_rsp_fds(cl->fd, &rsp, fds, 3);
	}

	case NPUD_OP_RUN: {
		if (!cl->sess.active) {
			rsp.status = -EINVAL;
			return send_rsp_fds(cl->fd, &rsp, NULL, 0);
		}
		pthread_mutex_lock(&g_exec_mu);
		set_burst(1);
		uint64_t t0 = now_ns();
		Qnn_ErrorHandle_t e = g_q.graphExecute(cl->sess.graph, &cl->sess.tin[0], 1,
						       &cl->sess.tout[0], 1, NULL, NULL);
		rsp.time_ns = now_ns() - t0;
		g_last_run = now_sec();
		pthread_mutex_unlock(&g_exec_mu);
		if (e != QNN_SUCCESS) {
			fprintf(stderr, "npud: graphExecute failed: %lu\n", (unsigned long)e);
			rsp.status = -EIO;
		} else {
			cl->sess.frames++;
			rsp.status = 0;
		}
		return send_rsp_fds(cl->fd, &rsp, NULL, 0);
	}

	default:
		rsp.status = -ENOSYS;
		return send_rsp_fds(cl->fd, &rsp, NULL, 0);
	}
}

static int init_qnn(void)
{
	void *rpc = dlopen("libcdsprpc.so", RTLD_NOW | RTLD_LOCAL);
	g_remote_register_buf = rpc ? dlsym(rpc, "remote_register_buf") : NULL;
	if (!g_remote_register_buf) {
		fprintf(stderr, "npud: failed to load remote_register_buf from libcdsprpc.so: %s\n",
			dlerror());
		return -ENOENT;
	}

	void *so = NULL;
	const char *qdir = g_qnn_dir;
	if (qdir && qdir[0]) {
		char p[512];
		snprintf(p, sizeof(p), "%s/libQnnHtp.so", qdir);
		so = dlopen(p, RTLD_NOW | RTLD_LOCAL);
	}
	if (!so)
		so = dlopen("libQnnHtp.so", RTLD_NOW | RTLD_LOCAL);
	if (!so) {
		fprintf(stderr, "npud: dlopen libQnnHtp.so failed: %s\n", dlerror());
		return -ENOENT;
	}

	typedef Qnn_ErrorHandle_t (*ProvidersFn)(const QnnInterface_t ***, uint32_t *);
	ProvidersFn get_prov = (ProvidersFn)dlsym(so, "QnnInterface_getProviders");
	if (!get_prov) {
		fprintf(stderr, "npud: QnnInterface_getProviders missing\n");
		return -ENOENT;
	}
	const QnnInterface_t **prov = NULL;
	uint32_t n = 0;
	if (get_prov(&prov, &n) != QNN_SUCCESS || !n) {
		fprintf(stderr, "npud: getProviders failed\n");
		return -EIO;
	}
	g_q = prov[0]->QNN_INTERFACE_VER_NAME;
	if (g_q.logCreate)
		g_q.logCreate(qnn_logcb, QNN_LOG_LEVEL_WARN, &g_log);
	if (g_q.backendCreate(g_log, NULL, &g_be) != QNN_SUCCESS) {
		fprintf(stderr, "npud: backendCreate failed\n");
		return -EIO;
	}
	if (g_q.deviceCreate && g_q.deviceCreate(g_log, NULL, &g_dev) != QNN_SUCCESS)
		g_dev = NULL;

	QnnDevice_Infrastructure_t infra = NULL;
	if (g_q.deviceGetInfrastructure &&
	    g_q.deviceGetInfrastructure(&infra) == QNN_SUCCESS && infra) {
		g_perf = ((QnnHtpDevice_Infrastructure_t *)infra)->perfInfra;
		if (g_perf.createPowerConfigId &&
		    g_perf.createPowerConfigId(0, 0, &g_power_id) == QNN_SUCCESS) {
			g_has_perf = 1;
		}
	}
	return 0;
}

static int listen_abstract(const char *name)
{
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -errno;
	struct sockaddr_un addr;
	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	size_t nlen = strlen(name);
	addr.sun_path[0] = '\0';
	memcpy(addr.sun_path + 1, name, nlen);
	socklen_t alen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + nlen);
	if (bind(fd, (struct sockaddr *)&addr, alen) < 0) {
		int e = -errno;
		close(fd);
		return e;
	}
	if (listen(fd, MAX_CLIENTS) < 0) {
		int e = -errno;
		close(fd);
		return e;
	}
	return fd;
}

int main(int argc, char **argv)
{
	/* npud [--cache DIR] [--qnn DIR] [--fsr4-weights FILE] [--fg-weights FILE] [--denoise-weights FILE] */
	for (int i = 1; i < argc; i += 2) {
		if (i + 1 >= argc)
			goto usage;
		if (!strcmp(argv[i], "--cache"))
			snprintf(g_cache_dir, sizeof(g_cache_dir), "%s", argv[i + 1]);
		else if (!strcmp(argv[i], "--qnn"))
			g_qnn_dir = argv[i + 1];
		else if (!strcmp(argv[i], "--fsr4-weights"))
			g_fsr4_weights = argv[i + 1];
		else if (!strcmp(argv[i], "--fg-weights"))
			g_fg_weights = argv[i + 1];
		else if (!strcmp(argv[i], "--denoise-weights"))
			g_denoise_weights = argv[i + 1];
		else
			goto usage;
	}
	signal(SIGPIPE, SIG_IGN);
	signal(SIGINT, on_sig);
	signal(SIGTERM, on_sig);

	ensure_dir(g_cache_dir);

	if (init_qnn() < 0)
		return 1;

	int lfd = listen_abstract(NPUD_SOCK_NAME);
	if (lfd < 0) {
		fprintf(stderr, "npud: bind @%s failed: %s\n",
			NPUD_SOCK_NAME, strerror(-lfd));
		return 1;
	}
	fprintf(stderr, "npud: ready on @%s (cache: %s)\n",
		NPUD_SOCK_NAME, g_cache_dir);

	struct client clients[MAX_CLIENTS];
	for (int i = 0; i < MAX_CLIENTS; i++) {
		memset(&clients[i], 0, sizeof(clients[i]));
		clients[i].fd = -1;
		session_reset_fds(&clients[i].sess);
	}

	while (!g_stop) {
		struct pollfd pfds[1 + MAX_CLIENTS];
		int idx_map[1 + MAX_CLIENTS];
		nfds_t nfds = 0;

		pfds[nfds].fd = lfd;
		pfds[nfds].events = POLLIN;
		idx_map[nfds++] = -1;

		for (int i = 0; i < MAX_CLIENTS; i++) {
			if (clients[i].fd >= 0) {
				pfds[nfds].fd = clients[i].fd;
				pfds[nfds].events = POLLIN;
				idx_map[nfds++] = i;
			}
		}

		int timeout_ms = g_burst_active ? 500 : -1;
		int pr = poll(pfds, nfds, timeout_ms);
		if (pr < 0) {
			if (errno == EINTR)
				continue;
			perror("npud: poll");
			break;
		}

		pthread_mutex_lock(&g_exec_mu);
		if (g_burst_active && (now_sec() - g_last_run) > IDLE_POWER_DROP_SEC)
			set_burst(0);
		pthread_mutex_unlock(&g_exec_mu);

		if (pr == 0)
			continue;

		if (pfds[0].revents & POLLIN) {
			int cfd = accept4(lfd, NULL, NULL, SOCK_CLOEXEC);
			if (cfd >= 0) {
				int slot = -1;
				for (int i = 0; i < MAX_CLIENTS; i++) {
					if (clients[i].fd < 0) {
						slot = i;
						break;
					}
				}
				if (slot < 0) {
					fprintf(stderr, "npud: too many clients, rejecting\n");
					close(cfd);
				} else {
					clients[slot].fd = cfd;
					fprintf(stderr, "npud: client connected (slot %d)\n", slot);
				}
			}
		}

		for (nfds_t k = 1; k < nfds; k++) {
			if (!(pfds[k].revents & (POLLIN | POLLHUP | POLLERR)))
				continue;
			int i = idx_map[k];
			if (handle_client(&clients[i]) < 0) {
				session_destroy(&clients[i].sess);
				close(clients[i].fd);
				clients[i].fd = -1;
			}
		}
	}

	for (int i = 0; i < MAX_CLIENTS; i++) {
		if (clients[i].fd >= 0) {
			session_destroy(&clients[i].sess);
			close(clients[i].fd);
		}
	}
	close(lfd);
	set_burst(0);
	if (g_has_perf && g_perf.destroyPowerConfigId)
		g_perf.destroyPowerConfigId(g_power_id);
	if (g_dev && g_q.deviceFree)
		g_q.deviceFree(g_dev);
	if (g_be && g_q.backendFree)
		g_q.backendFree(g_be);
	fprintf(stderr, "npud: shutdown complete\n");
	return 0;
usage:
	fprintf(stderr, "usage: npud [--cache DIR] [--qnn DIR] [--fsr4-weights FILE] [--fg-weights FILE] [--denoise-weights FILE]\n");
	return 2;
}
