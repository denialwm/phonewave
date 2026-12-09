/* Builds the FSR 4.1.1 INT8 U-Net graph on a QNN HTP graph handle directly
 * from the 128 KB raw InitializerBuffer weights for any (tw, th) divisible
 * by 4. All temporary allocations made during graph construction are owned
 * by the returned arena and must be freed after graphFinalize().
 */
#ifndef FSR4_GRAPH_H
#define FSR4_GRAPH_H

#include <stddef.h>
#include <stdint.h>

#include "QnnInterface.h"
#include "QnnTypes.h"

struct fsr4_arena;

struct fsr4_build_result {
	Qnn_Tensor_t tin;
	Qnn_Tensor_t tout;
	uint32_t conv_count;
	struct fsr4_arena *arena;
};

/* Returns 0 on success, negative errno on error. */
int fsr4_graph_build(const QNN_INTERFACE_VER_TYPE *q, Qnn_GraphHandle_t g,
		     const uint8_t *weights, size_t weights_len,
		     uint32_t tw, uint32_t th, struct fsr4_build_result *out);

void fsr4_arena_free(struct fsr4_arena *arena);

#endif /* FSR4_GRAPH_H */
