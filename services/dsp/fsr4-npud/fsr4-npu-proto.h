/* Shared wire protocol between fsr4-npud (Phonewave) and clients
 * (denial-gaming Vulkan layer, test tools).
 *
 * Transport: abstract AF_UNIX SOCK_STREAM socket "\0denial-fsr4-npu".
 * All fields are little-endian fixed-width integers (same ABI for
 * aarch64 and x86_64 clients).
 */
#ifndef FSR4_NPU_PROTO_H
#define FSR4_NPU_PROTO_H

#include <stdint.h>

#define FSR4_NPU_SOCK_NAME      "denial-fsr4-npu"
#define FSR4_NPU_PROTO_VERSION  2u
#define FSR4_NPU_WEIGHTS_SIZE   131072u /* 128 KB FSR4UPSCALER_InitializerBuffer */
#define FSR4_NPU_MAX_SLOTS      8u

enum fsr4_npu_op {
	FSR4_NPU_OP_PING       = 1, /* probe daemon liveness */
	FSR4_NPU_OP_INIT       = 2, /* create 1-slot session (legacy socket RUN) */
	FSR4_NPU_OP_RUN        = 3, /* execute graph on slot 0 over socket */
	FSR4_NPU_OP_INIT_STRIP = 4, /* create N-slot session + shared-memory doorbell */
};

struct fsr4_npu_req {
	uint32_t op;
	uint32_t flags; /* INIT/INIT_STRIP: low 24 bits = weights len (0 or 131072), high 8 bits = n_slots (1..4) */
	uint32_t tw;    /* tensor width  (half output width,  multiple of 4) */
	uint32_t th;    /* tensor height per strip (multiple of 4) */
};

/* Response header.
 * - INIT: 2 FDs via SCM_RIGHTS: [0]=tensor_fd, [1]=head_fd.
 * - INIT_STRIP (n_slots = N): 2*N+1 FDs via SCM_RIGHTS:
 *     [0..N-1]     = tensor_fd[0..N-1] (int8)
 *     [N..2*N-1]   = head_fd[0..N-1]   (int8)
 *     [2*N]        = doorbell_fd       (4096-byte shared memfd)
 */
struct fsr4_npu_rsp {
	int32_t  status;       /* 0 on success, negative errno on failure */
	uint32_t version;      /* FSR4_NPU_PROTO_VERSION */
	uint64_t tensor_bytes; /* logical input bytes per slot:  tw * th * 16 */
	uint64_t head_bytes;   /* logical output bytes per slot: tw * th * 32 */
	uint64_t alloc_tensor; /* dma-buf allocation size per slot (page aligned) */
	uint64_t alloc_head;   /* dma-buf allocation size per slot (page aligned) */
	uint64_t time_ns;      /* INIT: prepare/load ns; RUN: graphExecute ns */
};

/* Shared 4 KB page for sub-microsecond atomic doorbell IPC (little-endian). */
struct fsr4_npu_doorbell {
	uint32_t req_seq;         /* client increments (release) to kick strip */
	uint32_t rsp_seq;         /* daemon sets = req_seq (release) when done */
	uint32_t slot;            /* 0 .. n_slots-1 */
	uint32_t stop;            /* 1 = client shutting down session */
	int32_t  status;          /* 0 on success, negative errno on error */
	uint32_t daemon_sleeping; /* 1 while daemon is in futex_wait(&req_seq) */
	uint32_t client_sleeping; /* 1 while client is in futex_wait(&rsp_seq) */
	uint32_t reserved;
	uint64_t time_ns;         /* pure QnnGraph_execute duration in ns */
};

#endif /* FSR4_NPU_PROTO_H */
