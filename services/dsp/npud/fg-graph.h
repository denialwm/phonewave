#ifndef FG_GRAPH_H
#define FG_GRAPH_H

#include <stddef.h>
#include <stdint.h>
#include "fsr4-graph.h"

/* Output encoding for fg_graph_build():
 *   Input:  [1, H, W, 6] UFIXED_POINT_8  (offset=0, scale=1/255.0):
 *           ch 0..2 = img0 sRGB [0..255], ch 3..5 = img1 sRGB [0..255]
 *   Output: [1, H, W, 5] UFIXED_POINT_16 (offset=-32768, scale=1/512.0):
 *           ch 0..1 = flow_0 (x, y in flow-grid pixels),
 *           ch 2..3 = flow_1 (x, y in flow-grid pixels),
 *           ch 4    = raw mask logit (apply sigmoid on GPU)
 */
#define FG_OUT_SCALE  (1.0f / 512.0f)
#define FG_OUT_OFFSET (-32768)

struct fg_build_result {
	Qnn_Tensor_t tin;
	Qnn_Tensor_t tout;
	struct fsr4_arena *arena;
	uint32_t conv_count;
};

int fg_graph_build(const QNN_INTERFACE_VER_TYPE *q, Qnn_GraphHandle_t graph,
		   const uint8_t *weights, size_t weights_len,
		   uint32_t fw, uint32_t fh, struct fg_build_result *out);

void fg_arena_free(struct fsr4_arena *arena);

#endif /* FG_GRAPH_H */
