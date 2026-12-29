#ifndef DENOISE_GRAPH_H
#define DENOISE_GRAPH_H

#include <stddef.h>
#include <stdint.h>

#include "QnnInterface.h"
#include "QnnTypes.h"

/* NAFNet-SIDD-width32 FP16 still-photo denoiser graph builder for QNN HTP.
 *
 * I/O encoding:
 *   Input:  [1, H, W, 3] QNN_DATATYPE_FLOAT_16, sRGB in [0.0, 1.0]
 *   Output: [1, H, W, 3] QNN_DATATYPE_FLOAT_16, denoised sRGB (residual added inside graph)
 *
 * Tile dimensions (tw, th) must be multiples of 16 in [64, 1024].
 */
struct denoise_arena;

struct denoise_build_result {
	Qnn_Tensor_t tin;
	Qnn_Tensor_t tout;
	struct denoise_arena *arena;
	uint32_t conv_count;
};

int denoise_graph_build(const QNN_INTERFACE_VER_TYPE *q, Qnn_GraphHandle_t graph,
			const uint8_t *weights, size_t weights_len,
			uint32_t tw, uint32_t th, struct denoise_build_result *out);

void denoise_arena_free(struct denoise_arena *arena);

#endif /* DENOISE_GRAPH_H */
