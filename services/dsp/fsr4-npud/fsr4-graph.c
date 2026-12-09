/* Optimized FSR 4.1.1 INT8 U-Net graph builder for Hexagon v81 HTP.
 *
 * Improvements over naive concat-based graph:
 * - Drops useless concat(h1, x) when P == C (all 4 full-res 848x600 blocks).
 * - Uses Split(x) when P < C so 3x3 conv only processes P channels (with
 *   native group=P/16) and 1x1 conv only processes C channels (no zero padding).
 * - Replaces multi-copy residual skip concats (cat3 and build_up 448-ch/160-ch
 *   s2d+concat) with native ElementWiseAdd using exact power-of-2 tensor scale
 *   propagation, eliminating >50 MB of intermediate tensors and VTCM spills.
 */
#include "fsr4-graph.h"

#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "QnnOpDef.h"

#define MAX_TENSORS 320
#define DELTA_SCALE 1.0f

struct fsr4_arena {
	void **ptrs;
	size_t count;
	size_t cap;
};

static void *arena_calloc(struct fsr4_arena *a, size_t n, size_t sz)
{
	if (a->count == a->cap) {
		size_t ncap = a->cap ? a->cap * 2 : 256;
		void **np = realloc(a->ptrs, ncap * sizeof(*np));
		if (!np)
			return NULL;
		a->ptrs = np;
		a->cap = ncap;
	}
	void *p = calloc(n, sz);
	if (!p)
		return NULL;
	a->ptrs[a->count++] = p;
	return p;
}

void fsr4_arena_free(struct fsr4_arena *a)
{
	if (!a)
		return;
	for (size_t i = 0; i < a->count; i++)
		free(a->ptrs[i]);
	free(a->ptrs);
	free(a);
}

struct gctx {
	const QNN_INTERFACE_VER_TYPE *q;
	Qnn_GraphHandle_t g;
	struct fsr4_arena *a;
	Qnn_Tensor_t T[MAX_TENSORS];
	float t_scale[MAX_TENSORS];
	uint32_t next_id;
	uint32_t next_aux;
	uint32_t op_seq;
	uint32_t conv_count;
	int err;
};

static char *aname(struct gctx *c, const char *fmt, uint32_t a, uint32_t b)
{
	char *s = arena_calloc(c->a, 1, 40);
	if (!s) {
		c->err = -ENOMEM;
		return NULL;
	}
	snprintf(s, 40, fmt, a, b);
	return s;
}

static Qnn_Tensor_t mk_tensor(const char *nm, Qnn_TensorType_t type, Qnn_DataType_t dt,
			      uint32_t rank, uint32_t *dims, void *data, uint32_t bytes)
{
	Qnn_Tensor_t t = QNN_TENSOR_INIT;
	t.version = QNN_TENSOR_VERSION_1;
	t.v1.name = nm;
	t.v1.type = type;
	t.v1.dataFormat = QNN_TENSOR_DATA_FORMAT_DENSE;
	t.v1.dataType = dt;
	t.v1.rank = rank;
	t.v1.dimensions = dims;
	t.v1.memType = QNN_TENSORMEMTYPE_RAW;
	t.v1.clientBuf.data = data;
	t.v1.clientBuf.dataSize = bytes;
	return t;
}

static void set_scale1(Qnn_Tensor_t *t, float s)
{
	t->v1.quantizeParams.encodingDefinition = QNN_DEFINITION_DEFINED;
	t->v1.quantizeParams.quantizationEncoding = QNN_QUANTIZATION_ENCODING_SCALE_OFFSET;
	t->v1.quantizeParams.scaleOffsetEncoding.scale = s;
	t->v1.quantizeParams.scaleOffsetEncoding.offset = 0;
}

static int set_scales_axis(struct gctx *c, Qnn_Tensor_t *t, const float *s, uint32_t n, int32_t axis)
{
	if (n == 1) {
		set_scale1(t, s[0]);
		return 0;
	}
	Qnn_ScaleOffset_t *so = arena_calloc(c->a, n, sizeof(*so));
	if (!so) {
		c->err = -ENOMEM;
		return -ENOMEM;
	}
	for (uint32_t i = 0; i < n; i++) {
		so[i].scale = s[i];
		so[i].offset = 0;
	}
	t->v1.quantizeParams.encodingDefinition = QNN_DEFINITION_DEFINED;
	t->v1.quantizeParams.quantizationEncoding = QNN_QUANTIZATION_ENCODING_AXIS_SCALE_OFFSET;
	t->v1.quantizeParams.axisScaleOffsetEncoding.axis = axis;
	t->v1.quantizeParams.axisScaleOffsetEncoding.numScaleOffsets = n;
	t->v1.quantizeParams.axisScaleOffsetEncoding.scaleOffset = so;
	return 0;
}

static uint32_t alloc_id(struct gctx *c)
{
	if (c->next_id >= 220) {
		c->err = -ENOSPC;
		return 0;
	}
	return c->next_id++;
}

static uint32_t alloc_aux(struct gctx *c)
{
	if (c->next_aux >= MAX_TENSORS) {
		c->err = -ENOSPC;
		return 0;
	}
	return c->next_aux++;
}

static int create_act(struct gctx *c, uint32_t id, uint32_t h, uint32_t w, uint32_t ch,
		      int bits, Qnn_TensorType_t type, float scale)
{
	if (c->err)
		return c->err;
	uint32_t *d = arena_calloc(c->a, 4, sizeof(uint32_t));
	if (!d) {
		c->err = -ENOMEM;
		return -ENOMEM;
	}
	d[0] = 1;
	d[1] = h;
	d[2] = w;
	d[3] = ch;
	const char *nm = (id == 0) ? "in" : aname(c, "t%u", id, 0);
	if (c->err)
		return c->err;
	c->T[id] = mk_tensor(nm, type,
			     bits == 16 ? QNN_DATATYPE_SFIXED_POINT_16 : QNN_DATATYPE_SFIXED_POINT_8,
			     4, d, NULL, 0);
	set_scale1(&c->T[id], scale);
	c->t_scale[id] = scale;
	Qnn_ErrorHandle_t e = c->q->tensorCreateGraphTensor(c->g, &c->T[id]);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "fsr4-graph: tensorCreateGraphTensor(%s) failed: %lu\n", nm, (unsigned long)e);
		c->err = -EIO;
		return -EIO;
	}
	return 0;
}

static Qnn_Param_t mk_tparam(struct gctx *c, const char *pname, uint32_t seq, uint32_t rank,
			     uint32_t d0, uint32_t d1, const uint32_t *vals)
{
	Qnn_Param_t p = QNN_PARAM_INIT;
	if (c->err)
		return p;
	uint32_t n = (rank == 1) ? d0 : d0 * d1;
	uint32_t *d = arena_calloc(c->a, 2, sizeof(uint32_t));
	uint32_t *v = arena_calloc(c->a, n, sizeof(uint32_t));
	char *nm = arena_calloc(c->a, 1, 40);
	if (!d || !v || !nm) {
		c->err = -ENOMEM;
		return p;
	}
	d[0] = d0;
	d[1] = d1;
	memcpy(v, vals, n * sizeof(uint32_t));
	snprintf(nm, 40, "p%u_%.20s", seq, pname);
	p.paramType = QNN_PARAMTYPE_TENSOR;
	p.name = pname;
	p.tensorParam = mk_tensor(nm, QNN_TENSOR_TYPE_STATIC, QNN_DATATYPE_UINT_32, rank, d, v, n * 4);
	Qnn_ErrorHandle_t e = c->q->tensorCreateGraphTensor(c->g, &p.tensorParam);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "fsr4-graph: param tensor %s failed: %lu\n", nm, (unsigned long)e);
		c->err = -EIO;
	}
	return p;
}

static int add_node_multi(struct gctx *c, const char *type, Qnn_Param_t *params, uint32_t np,
			  Qnn_Tensor_t *ins, uint32_t ni, Qnn_Tensor_t *outs, uint32_t no)
{
	if (c->err)
		return c->err;
	uint32_t seq = c->op_seq++;
	Qnn_OpConfig_t op = QNN_OPCONFIG_INIT;
	op.version = QNN_OPCONFIG_VERSION_1;
	op.v1.name = aname(c, "op%u", seq, 0);
	op.v1.packageName = QNN_OP_PACKAGE_NAME_QTI_AISW;
	op.v1.typeName = type;
	op.v1.numOfParams = np;
	op.v1.params = params;
	op.v1.numOfInputs = ni;
	op.v1.inputTensors = ins;
	op.v1.numOfOutputs = no;
	op.v1.outputTensors = outs;
	if (c->err)
		return c->err;
	Qnn_ErrorHandle_t e = c->q->graphAddNode(c->g, op);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "fsr4-graph: graphAddNode(%s, op%u) failed: %lu\n", type, seq, (unsigned long)e);
		c->err = -EIO;
		return -EIO;
	}
	return 0;
}

static int add_node(struct gctx *c, const char *type, Qnn_Param_t *params, uint32_t np,
		    Qnn_Tensor_t *ins, uint32_t ni, uint32_t out_id)
{
	return add_node_multi(c, type, params, np, ins, ni, &c->T[out_id], 1);
}

static uint32_t op_conv(struct gctx *c, uint32_t in_id, uint32_t kh, uint32_t kw,
			uint32_t ci, uint32_t co, uint32_t stride, uint32_t pad,
			uint32_t group, int relu, int bits, int is_last,
			float out_scale, const float *scales, uint32_t nscales,
			int8_t *w_arena, int32_t *b_arena)
{
	if (c->err)
		return 0;
	uint32_t *idims = c->T[in_id].v1.dimensions;
	if (idims[3] != ci) {
		fprintf(stderr, "fsr4-graph: conv ci mismatch: tensor %u != weights %u\n", idims[3], ci);
		c->err = -EINVAL;
		return 0;
	}
	uint32_t oh = (idims[1] + 2 * pad - kh) / stride + 1;
	uint32_t ow = (idims[2] + 2 * pad - kw) / stride + 1;
	uint32_t out_id = alloc_id(c);
	uint32_t *wdim = arena_calloc(c->a, 4, sizeof(uint32_t));
	uint32_t *bdim = arena_calloc(c->a, 1, sizeof(uint32_t));
	if (c->err || !wdim || !bdim) {
		c->err = c->err ? c->err : -ENOMEM;
		return 0;
	}
	wdim[0] = kh;
	wdim[1] = kw;
	wdim[2] = ci / group;
	wdim[3] = co;
	bdim[0] = co;

	float in_scale = c->t_scale[in_id];
	float wsc[64], bsc[64];
	for (uint32_t i = 0; i < nscales; i++) {
		wsc[i] = scales[i] * (out_scale / in_scale);
		bsc[i] = scales[i] * out_scale;
	}

	Qnn_Tensor_t tw = mk_tensor(aname(c, "w%u", out_id, 0), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_8, 4, wdim, w_arena, kh * kw * (ci / group) * co);
	set_scales_axis(c, &tw, wsc, nscales, 3);
	Qnn_Tensor_t tb = mk_tensor(aname(c, "b%u", out_id, 0), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_32, 1, bdim, b_arena, co * 4);
	set_scales_axis(c, &tb, bsc, nscales, 0);
	if (c->err)
		return 0;

	if (c->q->tensorCreateGraphTensor(c->g, &tw) != QNN_SUCCESS ||
	    c->q->tensorCreateGraphTensor(c->g, &tb) != QNN_SUCCESS) {
		fprintf(stderr, "fsr4-graph: weight/bias tensor failed for out %u\n", out_id);
		c->err = -EIO;
		return 0;
	}

	uint32_t stv[2] = {stride, stride};
	uint32_t pv[4] = {pad, pad, pad, pad};
	Qnn_Param_t p[3];
	uint32_t np = 2;
	p[0] = mk_tparam(c, QNN_OP_CONV_2D_PARAM_STRIDE, out_id, 1, 2, 0, stv);
	p[1] = mk_tparam(c, QNN_OP_CONV_2D_PARAM_PAD_AMOUNT, out_id, 2, 2, 2, pv);
	if (group > 1) {
		p[2] = (Qnn_Param_t)QNN_PARAM_INIT;
		p[2].paramType = QNN_PARAMTYPE_SCALAR;
		p[2].name = QNN_OP_CONV_2D_PARAM_GROUP;
		p[2].scalarParam.dataType = QNN_DATATYPE_UINT_32;
		p[2].scalarParam.uint32Value = group;
		np = 3;
	}

	Qnn_TensorType_t ot = is_last ? QNN_TENSOR_TYPE_APP_READ : QNN_TENSOR_TYPE_NATIVE;
	uint32_t conv_out = out_id;
	if (relu) {
		conv_out = alloc_aux(c);
		create_act(c, conv_out, oh, ow, co, bits, QNN_TENSOR_TYPE_NATIVE, out_scale);
	}
	create_act(c, out_id, oh, ow, co, bits, ot, out_scale);

	uint32_t eff_in = in_id;
	if (bits == 16) {
		/* HTP has no int8-in, int16-out conv; convert activation to int16 first. */
		uint32_t c16 = alloc_aux(c);
		create_act(c, c16, idims[1], idims[2], ci, 16, QNN_TENSOR_TYPE_NATIVE, in_scale);
		Qnn_Tensor_t cin[1] = {c->T[in_id]};
		add_node(c, QNN_OP_CONVERT, NULL, 0, cin, 1, c16);
		eff_in = c16;
	}

	Qnn_Tensor_t ins[3] = {c->T[eff_in], tw, tb};
	add_node(c, QNN_OP_CONV_2D, p, np, ins, 3, conv_out);
	if (relu) {
		Qnn_Tensor_t rin[1] = {c->T[conv_out]};
		add_node(c, QNN_OP_RELU, NULL, 0, rin, 1, out_id);
	}
	c->conv_count++;
	return out_id;
}

static uint32_t op_concat(struct gctx *c, const uint32_t *in_ids, uint32_t n, float out_scale)
{
	if (c->err)
		return 0;
	uint32_t out_id = alloc_id(c);
	Qnn_Tensor_t *ins = arena_calloc(c->a, n, sizeof(*ins));
	if (c->err || !ins) {
		c->err = c->err ? c->err : -ENOMEM;
		return 0;
	}
	uint32_t ch = 0;
	uint32_t *d0 = NULL;
	for (uint32_t i = 0; i < n; i++) {
		ins[i] = c->T[in_ids[i]];
		d0 = c->T[in_ids[i]].v1.dimensions;
		ch += d0[3];
	}
	create_act(c, out_id, d0[1], d0[2], ch, 8, QNN_TENSOR_TYPE_NATIVE, out_scale);
	Qnn_Param_t p = QNN_PARAM_INIT;
	p.paramType = QNN_PARAMTYPE_SCALAR;
	p.name = QNN_OP_CONCAT_PARAM_AXIS;
	p.scalarParam.dataType = QNN_DATATYPE_UINT_32;
	p.scalarParam.uint32Value = 3;
	add_node(c, QNN_OP_CONCAT, &p, 1, ins, n, out_id);
	return out_id;
}

static void op_split_half(struct gctx *c, uint32_t in_id, uint32_t *lo_out, uint32_t *hi_out)
{
	if (c->err) {
		*lo_out = *hi_out = 0;
		return;
	}
	uint32_t *d = c->T[in_id].v1.dimensions;
	float sc = c->t_scale[in_id];
	uint32_t lo = alloc_id(c);
	uint32_t hi = alloc_id(c);
	create_act(c, lo, d[1], d[2], d[3] / 2, 8, QNN_TENSOR_TYPE_NATIVE, sc);
	create_act(c, hi, d[1], d[2], d[3] / 2, 8, QNN_TENSOR_TYPE_NATIVE, sc);
	uint32_t sidx[1] = {d[3] / 2};
	Qnn_Param_t p[2];
	p[0] = (Qnn_Param_t)QNN_PARAM_INIT;
	p[0].paramType = QNN_PARAMTYPE_SCALAR;
	p[0].name = QNN_OP_SPLIT_PARAM_AXIS;
	p[0].scalarParam.dataType = QNN_DATATYPE_UINT_32;
	p[0].scalarParam.uint32Value = 3;
	p[1] = mk_tparam(c, QNN_OP_SPLIT_PARAM_SPLIT_INDEX, lo, 1, 1, 0, sidx);
	Qnn_Tensor_t ins[1] = {c->T[in_id]};
	Qnn_Tensor_t outs[2] = {c->T[lo], c->T[hi]};
	add_node_multi(c, QNN_OP_SPLIT, p, 2, ins, 1, outs, 2);
	*lo_out = lo;
	*hi_out = hi;
}

static uint32_t op_add(struct gctx *c, uint32_t a_id, uint32_t b_id, float out_scale)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[a_id].v1.dimensions;
	uint32_t out_id = alloc_id(c);
	create_act(c, out_id, d[1], d[2], d[3], 8, QNN_TENSOR_TYPE_NATIVE, out_scale);
	Qnn_Tensor_t ins[2] = {c->T[a_id], c->T[b_id]};
	add_node(c, QNN_OP_ELEMENT_WISE_ADD, NULL, 0, ins, 2, out_id);
	return out_id;
}

static uint32_t op_mul_ch_scale(struct gctx *c, uint32_t x_id, uint32_t C,
				const int8_t *qvals, float qscale, float out_scale)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[x_id].v1.dimensions;
	uint32_t out_id = alloc_id(c);
	uint32_t *sdim = arena_calloc(c->a, 4, sizeof(uint32_t));
	int8_t *sv = arena_calloc(c->a, C, 1);
	if (c->err || !sdim || !sv) {
		c->err = c->err ? c->err : -ENOMEM;
		return 0;
	}
	sdim[0] = 1; sdim[1] = 1; sdim[2] = 1; sdim[3] = C;
	memcpy(sv, qvals, C);
	Qnn_Tensor_t ts = mk_tensor(aname(c, "ms%u", out_id, 0), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_8, 4, sdim, sv, C);
	set_scale1(&ts, qscale);
	if (c->q->tensorCreateGraphTensor(c->g, &ts) != QNN_SUCCESS) {
		fprintf(stderr, "fsr4-graph: mul scale tensor failed\n");
		c->err = -EIO;
		return 0;
	}
	create_act(c, out_id, d[1], d[2], C, 8, QNN_TENSOR_TYPE_NATIVE, out_scale);
	Qnn_Tensor_t ins[2] = {c->T[x_id], ts};
	add_node(c, QNN_OP_ELEMENT_WISE_MULTIPLY, NULL, 0, ins, 2, out_id);
	return out_id;
}

static inline uint32_t align128(uint32_t x) { return (x + 127u) & ~127u; }

static uint32_t build_block(struct gctx *c, const uint8_t *W, uint32_t x,
			    uint32_t w1o, uint32_t P, uint32_t C, int s1, int s2,
			    float sx_lo, float sx_hi, uint32_t sx_split,
			    float sa,
			    float so_lo, float so_hi, uint32_t so_split)
{
	const uint32_t grp = 16;
	const int8_t *w1 = (const int8_t *)(W + w1o);
	uint32_t b1o = w1o + 9 * P * grp;
	const int32_t *b1 = (const int32_t *)(W + b1o);

	uint32_t w2o = align128(b1o + 4 * P);
	const int8_t *w2 = (const int8_t *)(W + w2o);
	uint32_t b2o = w2o + 2 * C * C;
	const int32_t *b2 = (const int32_t *)(W + b2o);

	uint32_t w3o = align128(b2o + 8 * C);
	const int8_t *w3 = (const int8_t *)(W + w3o);
	const int32_t *b3 = (const int32_t *)(W + w3o + 2 * C * C);

	float sx_in = c->t_scale[x];

	/* 1) 3x3 conv over first P channels only (Split if P < C).
	 * Keep dense group=1 (zero-padded off-diagonal when P=32) so Hexagon runs on HMX! */
	uint32_t x_lo = x, x_hi = 0;
	if (P < C)
		op_split_half(c, x, &x_lo, &x_hi);

	int8_t *k1 = arena_calloc(c->a, 9 * P * P, 1);
	int32_t *b1c = arena_calloc(c->a, P, sizeof(int32_t));
	if (!k1 || !b1c) {
		c->err = -ENOMEM;
		return 0;
	}
	memcpy(b1c, b1, P * sizeof(int32_t));
	/* w1: [ky][kx][o][gi], k1: [ky][kx][ci][o] */
	for (uint32_t ky = 0; ky < 3; ky++)
		for (uint32_t kx = 0; kx < 3; kx++)
			for (uint32_t o = 0; o < P; o++) {
				uint32_t g0 = (o / grp) * grp;
				for (uint32_t gi = 0; gi < grp; gi++)
					k1[((ky * 3 + kx) * P + (g0 + gi)) * P + o] =
						w1[((ky * 3 + kx) * P + o) * grp + gi];
			}

	float sc1 = ldexpf(1.0f, -s1);
	uint32_t h1 = op_conv(c, x_lo, 3, 3, P, P, 1, 1, 1, 0, 8, 0, sx_in, &sc1, 1, k1, b1c);

	/* 2) 1x1 conv C -> 2C + ReLU (no concat when P == C; concat(h1, x_hi) when P < C). */
	uint32_t in2 = h1;
	if (P < C) {
		uint32_t cat2_in[2] = {h1, x_hi};
		in2 = op_concat(c, cat2_in, 2, sx_in);
	}
	int8_t *k2 = arena_calloc(c->a, C * (2 * C), 1);
	int32_t *b2c = arena_calloc(c->a, 2 * C, sizeof(int32_t));
	if (!k2 || !b2c) {
		c->err = -ENOMEM;
		return 0;
	}
	memcpy(b2c, b2, 2 * C * sizeof(int32_t));
	/* w2: [o][i] (2C x C) -> k2[i][o] (C x 2C) */
	for (uint32_t o = 0; o < 2 * C; o++)
		for (uint32_t i = 0; i < C; i++)
			k2[i * (2 * C) + o] = w2[o * C + i];
	float sc2 = ldexpf(1.0f, -s2);
	uint32_t h2 = op_conv(c, in2, 1, 1, C, 2 * C, 1, 0, 1, 1, 8, 0, 1.0f, &sc2, 1, k2, b2c);

	/* 3) 1x1 conv 2C -> C + ElementWiseAdd residual skip (zero skip copies!). */
	int8_t *k3 = arena_calloc(c->a, (2 * C) * C, 1);
	int32_t *b3c = arena_calloc(c->a, C, sizeof(int32_t));
	if (!k3 || !b3c) {
		c->err = -ENOMEM;
		return 0;
	}
	memcpy(b3c, b3, C * sizeof(int32_t));
	for (uint32_t o = 0; o < C; o++)
		for (uint32_t i = 0; i < 2 * C; i++)
			k3[i * C + o] = w3[o * (2 * C) + i];

	/* Compute per-channel skip ratio R[ch] = sx[ch] * so[ch] (always 0.5 or 1.0). */
	float r0 = sx_lo * so_lo;
	int uniform_r = 1;
	int8_t mul_q[64];
	float sc3[64];
	for (uint32_t ch = 0; ch < C; ch++) {
		float sx = (ch < sx_split) ? sx_lo : sx_hi;
		float so = (ch < so_split) ? so_lo : so_hi;
		float r = sx * so;
		if (fabsf(r - r0) > 1e-6f)
			uniform_r = 0;
		mul_q[ch] = (int8_t)lrintf(r * 64.0f);
		sc3[ch] = (sa * so) / DELTA_SCALE;
	}
	uint32_t nsc3 = (so_lo == so_hi) ? 1 : C;

	if (uniform_r) {
		/* Exact scale propagation: out_scale = sx_in / r0 so Add(delta, x) computes delta + r0*x! */
		float out_scale = sx_in / r0;
		uint32_t delta = op_conv(c, h2, 1, 1, 2 * C, C, 1, 0, 1, 0, 8, 0,
					 out_scale * DELTA_SCALE, sc3, nsc3, k3, b3c);
		return op_add(c, delta, x, out_scale);
	} else {
		/* Per-channel skip scale (1.0 vs 0.5) via exact ElementWiseMultiply + Add. */
		uint32_t x_sc = op_mul_ch_scale(c, x, C, mul_q, 1.0f / 64.0f, sx_in);
		uint32_t delta = op_conv(c, h2, 1, 1, 2 * C, C, 1, 0, 1, 0, 8, 0,
					 sx_in * DELTA_SCALE, sc3, nsc3, k3, b3c);
		return op_add(c, delta, x_sc, sx_in);
	}
}

static uint32_t build_down(struct gctx *c, const uint8_t *W, uint32_t x,
			   uint32_t wo, uint32_t ci, uint32_t co, float sc)
{
	const int8_t *w = (const int8_t *)(W + wo);
	const int32_t *b = (const int32_t *)(W + wo + 4 * co * ci);
	int8_t *k = arena_calloc(c->a, 4 * ci * co, 1);
	int32_t *bc = arena_calloc(c->a, co, sizeof(int32_t));
	if (!k || !bc) {
		c->err = -ENOMEM;
		return 0;
	}
	memcpy(bc, b, co * sizeof(int32_t));
	for (uint32_t ky = 0; ky < 2; ky++)
		for (uint32_t kx = 0; kx < 2; kx++)
			for (uint32_t o = 0; o < co; o++)
				for (uint32_t i = 0; i < ci; i++)
					k[((ky * 2 + kx) * ci + i) * co + o] =
						w[((ky * 2 + kx) * co + o) * ci + i];
	/* Reset scale cleanly back to 1.0 after downsampling. */
	return op_conv(c, x, 2, 2, ci, co, 2, 0, 1, 0, 8, 0, 1.0f, &sc, 1, k, bc);
}

static uint32_t op_tconv(struct gctx *c, uint32_t in_id, uint32_t kh, uint32_t kw,
			 uint32_t ci, uint32_t co, uint32_t stride,
			 float out_scale, float sc,
			 int8_t *w_arena, int32_t *b_arena)
{
	if (c->err)
		return 0;
	uint32_t *idims = c->T[in_id].v1.dimensions;
	uint32_t oh = idims[1] * stride;
	uint32_t ow = idims[2] * stride;
	uint32_t out_id = alloc_id(c);
	uint32_t *wdim = arena_calloc(c->a, 4, sizeof(uint32_t));
	uint32_t *bdim = arena_calloc(c->a, 1, sizeof(uint32_t));
	if (c->err || !wdim || !bdim) {
		c->err = c->err ? c->err : -ENOMEM;
		return 0;
	}
	wdim[0] = kh;
	wdim[1] = kw;
	wdim[2] = ci;
	wdim[3] = co;
	bdim[0] = co;

	float in_scale = c->t_scale[in_id];
	float wsc = sc * (out_scale / in_scale);
	float bsc = sc * out_scale;

	Qnn_Tensor_t tw = mk_tensor(aname(c, "tw%u", out_id, 0), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_8, 4, wdim, w_arena, kh * kw * ci * co);
	set_scale1(&tw, wsc);
	Qnn_Tensor_t tb = mk_tensor(aname(c, "tb%u", out_id, 0), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_32, 1, bdim, b_arena, co * 4);
	set_scale1(&tb, bsc);
	if (c->err)
		return 0;
	if (c->q->tensorCreateGraphTensor(c->g, &tw) != QNN_SUCCESS ||
	    c->q->tensorCreateGraphTensor(c->g, &tb) != QNN_SUCCESS) {
		fprintf(stderr, "fsr4-graph: tconv weight/bias tensor failed for out %u\n", out_id);
		c->err = -EIO;
		return 0;
	}

	uint32_t stv[2] = {stride, stride};
	uint32_t pv[4] = {0, 0, 0, 0};
	uint32_t opv[2] = {0, 0};
	Qnn_Param_t p[3] = {
		mk_tparam(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_STRIDE, out_id, 1, 2, 0, stv),
		mk_tparam(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_PAD_AMOUNT, out_id, 2, 2, 2, pv),
		mk_tparam(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_OUTPUT_PADDING, out_id, 1, 2, 0, opv),
	};
	create_act(c, out_id, oh, ow, co, 8, QNN_TENSOR_TYPE_NATIVE, out_scale);
	Qnn_Tensor_t ins[3] = {c->T[in_id], tw, tb};
	add_node(c, QNN_OP_TRANSPOSE_CONV_2D, p, 3, ins, 3, out_id);
	c->conv_count++;
	return out_id;
}

static uint32_t build_up(struct gctx *c, const uint8_t *W, uint32_t y, uint32_t skip,
			 uint32_t wo, uint32_t ci, uint32_t co,
			 float sx, float sa, float so)
{
	const int8_t *w = (const int8_t *)(W + wo);
	const int32_t *b = (const int32_t *)(W + wo + 4 * co * ci);

	int8_t *k = arena_calloc(c->a, 4 * ci * co, 1);
	int32_t *bc = arena_calloc(c->a, co, sizeof(int32_t));
	if (!k || !bc) {
		c->err = -ENOMEM;
		return 0;
	}
	memcpy(bc, b, co * sizeof(int32_t));
	/* w: [dy][dx][co][ci] -> TransposeConv2d k: [dy][dx][ci][co] */
	for (uint32_t dy = 0; dy < 2; dy++)
		for (uint32_t dx = 0; dx < 2; dx++)
			for (uint32_t o = 0; o < co; o++)
				for (uint32_t i = 0; i < ci; i++)
					k[((dy * 2 + dx) * ci + i) * co + o] =
						w[((dy * 2 + dx) * co + o) * ci + i];

	/* Direct 2x2 stride-2 TransposeConv2d -> ElementWiseAdd(skip) (zero d2s, zero 4*co buffer!) */
	float r = sx * so;
	float out_scale = c->t_scale[skip] / r;
	float sc = (sa * so) / DELTA_SCALE;
	uint32_t u = op_tconv(c, y, 2, 2, ci, co, 2, out_scale * DELTA_SCALE, sc, k, bc);
	return op_add(c, u, skip, out_scale);
}

int fsr4_graph_build(const QNN_INTERFACE_VER_TYPE *q, Qnn_GraphHandle_t g,
		     const uint8_t *W, size_t W_len,
		     uint32_t tw, uint32_t th, struct fsr4_build_result *out)
{
	if (!q || !g || !W || !out)
		return -EINVAL;
	if (W_len < 130976)
		return -EINVAL;
	if (tw < 16 || th < 16 || (tw % 4) != 0 || (th % 4) != 0 || tw > 2048 || th > 2048)
		return -EINVAL;

	struct fsr4_arena *a = calloc(1, sizeof(*a));
	if (!a)
		return -ENOMEM;

	struct gctx c = {
		.q = q,
		.g = g,
		.a = a,
		.next_id = 1,
		.next_aux = 220,
	};

	/* Input tensor 0: (1, th, tw, 16) int8 at scale 1.0 */
	create_act(&c, 0, th, tw, 16, 8, QNN_TENSOR_TYPE_APP_WRITE, 1.0f);

	/* FSR 4.1.1 INT8 U-Net (chain.NET): 15 stages + head */
	uint32_t outs[15];
	uint32_t t = 0;

	/* 0 */ t = build_block(&c, W, t,   1152, 16, 16, 7, 8, 1.0f/64, 1.0f/64, 16, 1.0f/4096,  64.0f, 64.0f, 16); outs[0] = t;
	/* 1 */ t = build_block(&c, W, t,   4864, 16, 16, 8, 7, 1.0f/64, 1.0f/64, 16, 1.0f/4096,  32.0f, 32.0f, 16); outs[1] = t;
	/* 2 */ t = build_down (&c, W, t,   8576, 16, 32, 1.0f/128);                                                    outs[2] = t;
	/* 3 */ t = build_block(&c, W, t,  10752, 16, 32, 7, 8, 1.0f/64, 1.0f/64, 32, 1.0f/16384, 64.0f, 32.0f, 16); outs[3] = t;
	/* 4 */ t = build_block(&c, W, t,  17664, 16, 32, 8, 8, 1.0f/64, 1.0f/32, 16, 1.0f/8192,  32.0f, 32.0f, 32); outs[4] = t;
	/* 5 */ t = build_down (&c, W, t,  24576, 32, 64, 1.0f/256);                                                    outs[5] = t;
	/* 6 */ t = build_block(&c, W, t,  33024, 32, 64, 7, 7, 1.0f/32, 1.0f/32, 64, 1.0f/4096,  32.0f, 16.0f, 32); outs[6] = t;
	/* 7 */ t = build_block(&c, W, t,  54912, 32, 64, 9, 6, 1.0f/32, 1.0f/16, 32, 1.0f/4096,  16.0f, 16.0f, 64); outs[7] = t;
	/* 8 */ t = build_block(&c, W, t,  76800, 32, 64, 8, 7, 1.0f/16, 1.0f/16, 64, 1.0f/2048,  16.0f, 16.0f, 64); outs[8] = t;
	/* 9 */ t = build_up   (&c, W, t, outs[4],  98688, 64, 32, 1.0f/32, 1.0f/8192, 16.0f);                         outs[9] = t;
	/*10 */ t = build_block(&c, W, t, 107008, 16, 32, 8, 7, 1.0f/16, 1.0f/16, 32, 1.0f/2048,  16.0f, 16.0f, 32); outs[10] = t;
	/*11 */ t = build_block(&c, W, t, 113920, 16, 32, 8, 8, 1.0f/16, 1.0f/16, 32, 1.0f/4096,   8.0f,  8.0f, 32); outs[11] = t;
	/*12 */ t = build_up   (&c, W, t, outs[1], 120832, 32, 16, 1.0f/32, 1.0f/4096, 32.0f);                         outs[12] = t;
	/*13 */ t = build_block(&c, W, t, 123008, 16, 16, 7, 8, 1.0f/32, 1.0f/32, 16, 1.0f/2048,  16.0f, 16.0f, 16); outs[13] = t;
	/*14 */ t = build_block(&c, W, t, 126720, 16, 16, 8, 7, 1.0f/16, 1.0f/16, 16, 1.0f/1024,  16.0f, 16.0f, 16); outs[14] = t;

	/* Head: 1x1 conv 16 -> 32 int8 (divisor 80.0), output channel = sub_pixel * 8 + value */
	const int8_t *hw = (const int8_t *)(W + 130432);
	const int32_t *hb = (const int32_t *)(W + 130944);
	int8_t *hk = arena_calloc(a, 16 * 32, 1);
	int32_t *hb4 = arena_calloc(a, 32, sizeof(int32_t));
	if (!hk || !hb4) {
		fsr4_arena_free(a);
		return -ENOMEM;
	}
	for (uint32_t o = 0; o < 32; o++)
		for (uint32_t i = 0; i < 16; i++)
			hk[i * 32 + o] = hw[o * 16 + i];
	for (uint32_t s = 0; s < 4; s++)
		memcpy(hb4 + s * 8, hb, 8 * sizeof(int32_t));
	float hsc = 1.0f / 80.0f;
	uint32_t oid = op_conv(&c, t, 1, 1, 16, 32, 1, 0, 1, 0, 8, 1, 1.0f, &hsc, 1, hk, hb4);

	if (c.err) {
		fsr4_arena_free(a);
		return c.err;
	}

	out->tin = c.T[0];
	out->tout = c.T[oid];
	out->conv_count = c.conv_count;
	out->arena = a;
	return 0;
}
