/* Shared wire protocol between npud (Phonewave) and clients
 * (denial-ffx Vulkan layer, test tools, future NPU services).
 *
 * Transport: abstract AF_UNIX SOCK_STREAM socket "\0denial-npud".
 * All fields are little-endian fixed-width integers (same ABI for
 * aarch64 and x86_64 clients).
 */
#ifndef NPUD_PROTO_H
#define NPUD_PROTO_H

#include <stdint.h>

#define NPUD_SOCK_NAME         "denial-npud"
#define NPUD_PROTO_VERSION     2u
#define NPUD_FSR4_WEIGHTS_SIZE 131072u /* 128 KB FSR4UPSCALER_InitializerBuffer */
#define NPUD_MAX_SLOTS         8u

enum npud_op {
	NPUD_OP_PING            = 1, /* probe daemon liveness */
	NPUD_OP_INIT_FSR4       = 2, /* create 1-slot FSR 4 session (legacy socket RUN) */
	NPUD_OP_RUN             = 3, /* execute graph on slot 0 over socket */
	NPUD_OP_INIT_FSR4_STRIP = 4, /* create N-slot FSR 4 strip session + shared-memory doorbell */
	NPUD_OP_INIT_FG         = 5, /* create 1-slot RIFE v4.22-lite framegen session + doorbell */
	NPUD_OP_INIT_DENOISE    = 6, /* create 1-slot NAFNet-SIDD-width32 FP16 denoise session + doorbell */
};

struct npud_req {
	uint32_t op;
	uint32_t flags; /* INIT_FSR4[_STRIP]: low 24 bits = weights len (0 or 131072), high 8 bits = n_slots */
	uint32_t tw;    /* tensor width */
	uint32_t th;    /* tensor height per strip */
};

/* Response header.
 * - INIT_FSR4: 2 FDs via SCM_RIGHTS: [0]=tensor_fd, [1]=head_fd.
 * - INIT_FSR4_STRIP (n_slots = N): 2*N+1 FDs via SCM_RIGHTS:
 *     [0..N-1]   = tensor_fd[0..N-1] (int8)
 *     [N..2*N-1] = head_fd[0..N-1]   (int8)
 *     [2*N]      = doorbell_fd       (4096-byte shared memfd)
 * - INIT_FG: 3 FDs via SCM_RIGHTS: [0]=in_fd (uint8x6), [1]=out_fd (uint16x5), [2]=doorbell_fd.
 * - INIT_DENOISE: 3 FDs via SCM_RIGHTS: [0]=in_fd (fp16x3), [1]=out_fd (fp16x3), [2]=doorbell_fd.
 */
struct npud_rsp {
	int32_t  status;       /* 0 on success, negative errno on failure */
	uint32_t version;      /* NPUD_PROTO_VERSION */
	uint64_t tensor_bytes; /* logical input bytes per slot */
	uint64_t head_bytes;   /* logical output bytes per slot */
	uint64_t alloc_tensor; /* dma-buf allocation size per slot (page aligned) */
	uint64_t alloc_head;   /* dma-buf allocation size per slot (page aligned) */
	uint64_t time_ns;      /* INIT: prepare/load ns; RUN: graphExecute ns */
};

/* Shared 4 KB page for sub-microsecond atomic doorbell IPC (little-endian). */
struct npud_doorbell {
	uint32_t req_seq;         /* client increments (release) to kick execution */
	uint32_t rsp_seq;         /* daemon sets = req_seq (release) when done */
	uint32_t slot;            /* 0 .. n_slots-1 */
	uint32_t stop;            /* 1 = client shutting down session */
	int32_t  status;          /* 0 on success, negative errno on error */
	uint32_t daemon_sleeping; /* 1 while daemon is in futex_wait(&req_seq) */
	uint32_t client_sleeping; /* 1 while client is in futex_wait(&rsp_seq) */
	uint32_t reserved;
	uint64_t time_ns;         /* pure QnnGraph_execute duration in ns */
};

#endif /* NPUD_PROTO_H */
