/* RIFE v4.22-lite (4-block multiscale optical flow + fusion mask) QNN HTP
 * graph builder for Hexagon v81 NPU.
 *
 * Reads the calibrated DFG422Q1 binary bundle exported by export_rife422.py
 * (per-channel INT8 Conv2d/TransposeConv2d weights with folded ResConv.beta
 * and folded timestep=0.5, plus calibrated per-tensor activation ranges).
 *
 * Runs warp-at-scale (GridSample at each block's 1/scale resolution) using
 * UFIXED_POINT_8 feature maps + UFIXED_POINT_16 flows/grids so all 4 blocks
 * stay compact in Hexagon v81 VTCM.
 */
#include "fg-graph.h"

#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <QnnOpDef.h>

#define FG_MAGIC      "DFG422Q1"
#define FG_N_LAYERS   48u
#define FG_N_ACT      96u
#define FG_MAX_T      2048

struct fg_layer {
	uint32_t is_tconv, ic, oc, kh, kw, stride, pad;
	const float *w_scale;
	const float *bias;
	const int8_t *weight;
};

struct fg_weights {
	float act_min[FG_N_ACT];
	float act_max[FG_N_ACT];
	struct fg_layer L[FG_N_LAYERS];
};

struct arena_chunk {
	struct arena_chunk *next;
	size_t used;
	size_t cap;
	uint8_t data[];
};

struct fsr4_arena {
	struct arena_chunk *head;
};

static void *fg_alloc(struct fsr4_arena *a, size_t sz)
{
	sz = (sz + 15u) & ~(size_t)15u;
	if (!a->head || a->head->used + sz > a->head->cap) {
		size_t cap = sz > (1u << 20) ? sz : (1u << 20);
		struct arena_chunk *c = calloc(1, sizeof(*c) + cap);
		if (!c)
			return NULL;
		c->cap = cap;
		c->next = a->head;
		a->head = c;
	}
	void *p = a->head->data + a->head->used;
	a->head->used += sz;
	return p;
}

static void *fg_calloc(struct fsr4_arena *a, size_t n, size_t esz)
{
	void *p = fg_alloc(a, n * esz);
	if (p)
		memset(p, 0, n * esz);
	return p;
}

void fg_arena_free(struct fsr4_arena *a)
{
	if (!a)
		return;
	struct arena_chunk *c = a->head;
	while (c) {
		struct arena_chunk *nx = c->next;
		free(c);
		c = nx;
	}
	free(a);
}

struct fg_ctx {
	const QNN_INTERFACE_VER_TYPE *q;
	Qnn_GraphHandle_t g;
	struct fsr4_arena *a;
	const struct fg_weights *W;
	Qnn_Tensor_t T[FG_MAX_T];
	float t_scale[FG_MAX_T];
	int32_t t_off[FG_MAX_T];
	uint32_t n_t;
	uint32_t n_nodes;
	uint32_t n_params;
	uint32_t conv_count;
	int err;
};

static const char *fg_name(struct fg_ctx *c, const char *fmt, uint32_t a, uint32_t b)
{
	char *s = fg_alloc(c->a, 48);
	if (!s) {
		c->err = -ENOMEM;
		return "e";
	}
	snprintf(s, 48, fmt, a, b);
	return s;
}

static uint32_t alloc_tid(struct fg_ctx *c)
{
	if (c->n_t >= FG_MAX_T) {
		c->err = -ENOMEM;
		return 0;
	}
	return c->n_t++;
}

static void range_to_qparams(float mn, float mx, int bits, float *sc_out, int32_t *off_out)
{
	int qmax = (1 << bits) - 1;
	float span = mx - mn;
	if (span < 1e-6f)
		span = 1e-6f;
	float sc = span / (float)qmax;
	int32_t zp = (int32_t)lroundf(-mn / sc);
	if (zp < 0)
		zp = 0;
	if (zp > qmax)
		zp = qmax;
	*sc_out = sc;
	*off_out = -zp; /* QNN: real = (quant + offset) * scale */
}

static Qnn_Tensor_t mk_tensor(const char *name, Qnn_TensorType_t type, Qnn_DataType_t dt,
			      uint32_t rank, uint32_t *dims, void *data, uint32_t bytes)
{
	Qnn_Tensor_t t = QNN_TENSOR_INIT;
	t.version = QNN_TENSOR_VERSION_1;
	t.v1.name = name;
	t.v1.type = type;
	t.v1.dataFormat = QNN_TENSOR_DATA_FORMAT_FLAT_BUFFER;
	t.v1.dataType = dt;
	t.v1.rank = rank;
	t.v1.dimensions = dims;
	t.v1.memType = QNN_TENSORMEMTYPE_RAW;
	if (data) {
		t.v1.clientBuf.data = data;
		t.v1.clientBuf.dataSize = bytes;
	}
	return t;
}

static void set_scale_off(Qnn_Tensor_t *t, float sc, int32_t off)
{
	t->v1.quantizeParams.encodingDefinition = QNN_DEFINITION_DEFINED;
	t->v1.quantizeParams.quantizationEncoding = QNN_QUANTIZATION_ENCODING_SCALE_OFFSET;
	t->v1.quantizeParams.scaleOffsetEncoding.scale = sc;
	t->v1.quantizeParams.scaleOffsetEncoding.offset = off;
}

static void set_axis_scales(struct fg_ctx *c, Qnn_Tensor_t *t, int32_t axis,
			    const float *scales, uint32_t n)
{
	Qnn_ScaleOffset_t *arr = fg_calloc(c->a, n, sizeof(Qnn_ScaleOffset_t));
	if (!arr) {
		c->err = -ENOMEM;
		return;
	}
	for (uint32_t i = 0; i < n; i++) {
		arr[i].scale = scales[i];
		arr[i].offset = 0;
	}
	t->v1.quantizeParams.encodingDefinition = QNN_DEFINITION_DEFINED;
	t->v1.quantizeParams.quantizationEncoding = QNN_QUANTIZATION_ENCODING_AXIS_SCALE_OFFSET;
	t->v1.quantizeParams.axisScaleOffsetEncoding.axis = axis;
	t->v1.quantizeParams.axisScaleOffsetEncoding.numScaleOffsets = n;
	t->v1.quantizeParams.axisScaleOffsetEncoding.scaleOffset = arr;
}

static uint32_t create_act(struct fg_ctx *c, uint32_t h, uint32_t w, uint32_t ch,
			   int bits, Qnn_TensorType_t type, float sc, int32_t off)
{
	if (c->err)
		return 0;
	uint32_t tid = alloc_tid(c);
	uint32_t *dims = fg_calloc(c->a, 4, sizeof(uint32_t));
	if (c->err || !dims) {
		c->err = c->err ? c->err : -ENOMEM;
		return 0;
	}
	dims[0] = 1;
	dims[1] = h;
	dims[2] = w;
	dims[3] = ch;
	Qnn_DataType_t dt = (bits == 16) ? QNN_DATATYPE_UFIXED_POINT_16 : QNN_DATATYPE_UFIXED_POINT_8;
	Qnn_Tensor_t t = mk_tensor(fg_name(c, "fgt%u", tid, 0), type, dt, 4, dims, NULL, 0);
	set_scale_off(&t, sc, off);
	Qnn_ErrorHandle_t e = c->q->tensorCreateGraphTensor(c->g, &t);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "fg-graph: tensorCreateGraphTensor(%u %ux%ux%u b%d) failed: %lu\n",
			tid, h, w, ch, bits, (unsigned long)e);
		c->err = -EIO;
		return 0;
	}
	c->T[tid] = t;
	c->t_scale[tid] = sc;
	c->t_off[tid] = off;
	return tid;
}

static uint32_t create_act_slot(struct fg_ctx *c, uint32_t h, uint32_t w, uint32_t ch,
				int bits, uint32_t act_slot)
{
	float sc;
	int32_t off;
	range_to_qparams(c->W->act_min[act_slot], c->W->act_max[act_slot], bits, &sc, &off);
	return create_act(c, h, w, ch, bits, QNN_TENSOR_TYPE_NATIVE, sc, off);
}

static Qnn_Param_t mk_sparam_u32(const char *name, uint32_t v)
{
	Qnn_Param_t p = QNN_PARAM_INIT;
	p.paramType = QNN_PARAMTYPE_SCALAR;
	p.name = name;
	p.scalarParam.dataType = QNN_DATATYPE_UINT_32;
	p.scalarParam.uint32Value = v;
	return p;
}

static Qnn_Param_t mk_sparam_bool(const char *name, uint8_t v)
{
	Qnn_Param_t p = QNN_PARAM_INIT;
	p.paramType = QNN_PARAMTYPE_SCALAR;
	p.name = name;
	p.scalarParam.dataType = QNN_DATATYPE_BOOL_8;
	p.scalarParam.bool8Value = v;
	return p;
}

static Qnn_Param_t mk_tparam_u32(struct fg_ctx *c, const char *name, uint32_t tag,
				 uint32_t rank, uint32_t d0, uint32_t d1, const uint32_t *vals)
{
	Qnn_Param_t p = QNN_PARAM_INIT;
	p.paramType = QNN_PARAMTYPE_TENSOR;
	p.name = name;
	uint32_t count = (rank == 1) ? d0 : (d0 * d1);
	uint32_t *dims = fg_calloc(c->a, rank, sizeof(uint32_t));
	uint32_t *buf = fg_calloc(c->a, count, sizeof(uint32_t));
	if (!dims || !buf) {
		c->err = -ENOMEM;
		return p;
	}
	dims[0] = d0;
	if (rank > 1)
		dims[1] = d1;
	memcpy(buf, vals, count * sizeof(uint32_t));
	p.tensorParam = mk_tensor(fg_name(c, "fgp%u_%u", tag, c->n_params++), QNN_TENSOR_TYPE_STATIC,
				  QNN_DATATYPE_UINT_32, rank, dims, buf, count * 4u);
	if (c->q->tensorCreateGraphTensor(c->g, &p.tensorParam) != QNN_SUCCESS)
		c->err = -EIO;
	return p;
}

static void add_node_multi(struct fg_ctx *c, const char *op, Qnn_Param_t *params, uint32_t nparams,
			   Qnn_Tensor_t *ins, uint32_t nins, Qnn_Tensor_t *outs, uint32_t nouts)
{
	if (c->err)
		return;
	Qnn_OpConfig_t cfg = QNN_OPCONFIG_INIT;
	cfg.version = QNN_OPCONFIG_VERSION_1;
	cfg.v1.name = fg_name(c, "fgn%u", c->n_nodes++, 0);
	cfg.v1.packageName = QNN_OP_PACKAGE_NAME_QTI_AISW;
	cfg.v1.typeName = op;
	cfg.v1.numOfParams = nparams;
	cfg.v1.params = params;
	cfg.v1.numOfInputs = nins;
	cfg.v1.inputTensors = ins;
	cfg.v1.numOfOutputs = nouts;
	cfg.v1.outputTensors = outs;
	Qnn_ErrorHandle_t e = c->q->graphAddNode(c->g, cfg);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "fg-graph: graphAddNode(%s, n=%u) failed: %lu\n",
			op, c->n_nodes - 1, (unsigned long)e);
		c->err = -EIO;
	}
}

static void add_node(struct fg_ctx *c, const char *op, Qnn_Param_t *params, uint32_t nparams,
		     Qnn_Tensor_t *ins, uint32_t nins, uint32_t out_id)
{
	add_node_multi(c, op, params, nparams, ins, nins, &c->T[out_id], 1);
}

/* Conv2d or TransposeConv2d from layer index `lidx`, with optional input-channel
 * permutation `perm_ic` (used on block0..3 conv0.0 so we avoid splitting c0/c1!). */
static uint32_t op_layer(struct fg_ctx *c, uint32_t in_id, uint32_t lidx,
			 int out_bits, uint32_t act_slot, const uint32_t *perm_ic)
{
	if (c->err)
		return 0;
	const struct fg_layer *L = &c->W->L[lidx];
	uint32_t *idims = c->T[in_id].v1.dimensions;
	uint32_t ih = idims[1], iw = idims[2], ic = idims[3];
	if (ic != L->ic) {
		fprintf(stderr, "fg-graph: layer %u ic mismatch: got %u want %u\n", lidx, ic, L->ic);
		c->err = -EINVAL;
		return 0;
	}
	uint32_t oh, ow;
	if (L->is_tconv) {
		oh = ih * L->stride;
		ow = iw * L->stride;
	} else {
		oh = (ih + 2u * L->pad - L->kh) / L->stride + 1u;
		ow = (iw + 2u * L->pad - L->kw) / L->stride + 1u;
	}

	uint32_t out_id = create_act_slot(c, oh, ow, L->oc, out_bits, act_slot);
	if (c->err)
		return 0;

	size_t wcount = (size_t)L->kh * L->kw * L->ic * L->oc;
	int8_t *wbuf = fg_alloc(c->a, wcount);
	int32_t *bbuf = fg_calloc(c->a, L->oc, sizeof(int32_t));
	float *bscales = fg_calloc(c->a, L->oc, sizeof(float));
	uint32_t *wdim = fg_calloc(c->a, 4, sizeof(uint32_t));
	uint32_t *bdim = fg_calloc(c->a, 1, sizeof(uint32_t));
	if (!wbuf || !bbuf || !bscales || !wdim || !bdim) {
		c->err = -ENOMEM;
		return 0;
	}

	if (!perm_ic) {
		memcpy(wbuf, L->weight, wcount);
	} else {
		/* perm_ic[new_ic] = orig_ic */
		for (uint32_t y = 0; y < L->kh; y++) {
			for (uint32_t x = 0; x < L->kw; x++) {
				for (uint32_t ni = 0; ni < L->ic; ni++) {
					uint32_t oi = perm_ic[ni];
					const int8_t *src = L->weight + (((size_t)y * L->kw + x) * L->ic + oi) * L->oc;
					int8_t *dst = wbuf + (((size_t)y * L->kw + x) * L->ic + ni) * L->oc;
					memcpy(dst, src, L->oc);
				}
			}
		}
	}

	float in_sc = c->t_scale[in_id];
	for (uint32_t o = 0; o < L->oc; o++) {
		float bsc = in_sc * L->w_scale[o];
		if (bsc < 1e-12f)
			bsc = 1e-12f;
		bscales[o] = bsc;
		double q = (double)L->bias[o] / (double)bsc;
		if (q > 2147483000.0) q = 2147483000.0;
		if (q < -2147483000.0) q = -2147483000.0;
		bbuf[o] = (int32_t)llround(q);
	}

	wdim[0] = L->kh; wdim[1] = L->kw; wdim[2] = L->ic; wdim[3] = L->oc;
	bdim[0] = L->oc;

	Qnn_Tensor_t tw = mk_tensor(fg_name(c, "fgw%u_%u", lidx, out_id), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_8, 4, wdim, wbuf, (uint32_t)wcount);
	Qnn_Tensor_t tb = mk_tensor(fg_name(c, "fgb%u_%u", lidx, out_id), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_32, 1, bdim, bbuf, L->oc * 4u);
	if (L->is_tconv) {
		/* QNN HTP TransposeConv2d uses per-tensor weight/bias scales */
		float wmax = 1e-8f;
		for (uint32_t o = 0; o < L->oc; o++)
			if (L->w_scale[o] > wmax)
				wmax = L->w_scale[o];
		for (size_t i = 0; i < wcount; i++) {
			uint32_t o = (uint32_t)(i % L->oc);
			float wf = (float)wbuf[i] * L->w_scale[o];
			int32_t q = (int32_t)lroundf(wf / wmax);
			if (q > 127) q = 127;
			if (q < -127) q = -127;
			wbuf[i] = (int8_t)q;
		}
		float bsc = in_sc * wmax;
		if (bsc < 1e-12f) bsc = 1e-12f;
		for (uint32_t o = 0; o < L->oc; o++) {
			double q = (double)L->bias[o] / (double)bsc;
			if (q > 2147483000.0) q = 2147483000.0;
			if (q < -2147483000.0) q = -2147483000.0;
			bbuf[o] = (int32_t)llround(q);
		}
		set_scale_off(&tw, wmax, 0);
		set_scale_off(&tb, bsc, 0);
	} else {
		set_axis_scales(c, &tw, 3, L->w_scale, L->oc);
		set_axis_scales(c, &tb, 0, bscales, L->oc);
	}

	if (c->err)
		return 0;
	if (c->q->tensorCreateGraphTensor(c->g, &tw) != QNN_SUCCESS ||
	    c->q->tensorCreateGraphTensor(c->g, &tb) != QNN_SUCCESS) {
		fprintf(stderr, "fg-graph: weight/bias tensor failed for layer %u\n", lidx);
		c->err = -EIO;
		return 0;
	}

	uint32_t stv[2] = {L->stride, L->stride};
	uint32_t pv[4] = {L->pad, L->pad, L->pad, L->pad};
	Qnn_Tensor_t ins[3] = {c->T[in_id], tw, tb};
	if (L->is_tconv) {
		uint32_t opv[2] = {0, 0};
		Qnn_Param_t p[3] = {
			mk_tparam_u32(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_STRIDE, out_id, 1, 2, 0, stv),
			mk_tparam_u32(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_PAD_AMOUNT, out_id, 2, 2, 2, pv),
			mk_tparam_u32(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_OUTPUT_PADDING, out_id, 1, 2, 0, opv),
		};
		add_node(c, QNN_OP_TRANSPOSE_CONV_2D, p, 3, ins, 3, out_id);
	} else {
		uint32_t dv[2] = {1, 1};
		Qnn_Param_t p[4] = {
			mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_STRIDE, out_id, 1, 2, 0, stv),
			mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_PAD_AMOUNT, out_id, 2, 2, 2, pv),
			mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_DILATION, out_id, 1, 2, 0, dv),
			mk_sparam_u32(QNN_OP_CONV_2D_PARAM_GROUP, 1),
		};
		add_node(c, QNN_OP_CONV_2D, p, 4, ins, 3, out_id);
	}
	c->conv_count++;
	return out_id;
}

/* Emit a slice [oc_start .. oc_start + oc_cnt) of a TransposeConv2d layer
 * with its own tight output dynamic range and per-tensor weight scale. */
static uint32_t op_tconv_slice(struct fg_ctx *c, uint32_t in_id, uint32_t lidx,
			       uint32_t oc_start, uint32_t oc_cnt,
			       float out_min, float out_max)
{
	if (c->err)
		return 0;
	const struct fg_layer *L = &c->W->L[lidx];
	uint32_t *idims = c->T[in_id].v1.dimensions;
	uint32_t oh = idims[1] * L->stride;
	uint32_t ow = idims[2] * L->stride;

	float osc;
	int32_t ooff;
	range_to_qparams(out_min, out_max, 8, &osc, &ooff);
	uint32_t out_id = create_act(c, oh, ow, oc_cnt, 8, QNN_TENSOR_TYPE_NATIVE, osc, ooff);
	if (c->err)
		return 0;

	size_t wcount = (size_t)L->kh * L->kw * L->ic * oc_cnt;
	int8_t *wbuf = fg_alloc(c->a, wcount);
	int32_t *bbuf = fg_calloc(c->a, oc_cnt, sizeof(int32_t));
	uint32_t *wdim = fg_calloc(c->a, 4, sizeof(uint32_t));
	uint32_t *bdim = fg_calloc(c->a, 1, sizeof(uint32_t));
	if (!wbuf || !bbuf || !wdim || !bdim) {
		c->err = -ENOMEM;
		return 0;
	}

	float wmax = 1e-8f;
	for (uint32_t o = 0; o < oc_cnt; o++)
		if (L->w_scale[oc_start + o] > wmax)
			wmax = L->w_scale[oc_start + o];

	size_t spatial_ic = (size_t)L->kh * L->kw * L->ic;
	for (size_t s = 0; s < spatial_ic; s++) {
		const int8_t *src = L->weight + s * L->oc + oc_start;
		int8_t *dst = wbuf + s * oc_cnt;
		for (uint32_t o = 0; o < oc_cnt; o++) {
			float wf = (float)src[o] * L->w_scale[oc_start + o];
			int32_t q = (int32_t)lroundf(wf / wmax);
			if (q > 127) q = 127;
			if (q < -127) q = -127;
			dst[o] = (int8_t)q;
		}
	}
	float in_sc = c->t_scale[in_id];
	float bsc = in_sc * wmax;
	if (bsc < 1e-12f) bsc = 1e-12f;
	for (uint32_t o = 0; o < oc_cnt; o++) {
		double q = (double)L->bias[oc_start + o] / (double)bsc;
		if (q > 2147483000.0) q = 2147483000.0;
		if (q < -2147483000.0) q = -2147483000.0;
		bbuf[o] = (int32_t)llround(q);
	}
	wdim[0] = L->kh; wdim[1] = L->kw; wdim[2] = L->ic; wdim[3] = oc_cnt;
	bdim[0] = oc_cnt;

	Qnn_Tensor_t tw = mk_tensor(fg_name(c, "fgws%u_%u", lidx, out_id), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_8, 4, wdim, wbuf, (uint32_t)wcount);
	Qnn_Tensor_t tb = mk_tensor(fg_name(c, "fgbs%u_%u", lidx, out_id), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_32, 1, bdim, bbuf, oc_cnt * 4u);
	set_scale_off(&tw, wmax, 0);
	set_scale_off(&tb, bsc, 0);
	if (c->err || c->q->tensorCreateGraphTensor(c->g, &tw) != QNN_SUCCESS ||
	    c->q->tensorCreateGraphTensor(c->g, &tb) != QNN_SUCCESS) {
		c->err = -EIO;
		return 0;
	}

	uint32_t stv[2] = {L->stride, L->stride};
	uint32_t pv[4] = {L->pad, L->pad, L->pad, L->pad};
	uint32_t opv[2] = {0, 0};
	Qnn_Param_t p[3] = {
		mk_tparam_u32(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_STRIDE, out_id, 1, 2, 0, stv),
		mk_tparam_u32(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_PAD_AMOUNT, out_id, 2, 2, 2, pv),
		mk_tparam_u32(c, QNN_OP_TRANSPOSE_CONV_2D_PARAM_OUTPUT_PADDING, out_id, 1, 2, 0, opv),
	};
	Qnn_Tensor_t ins[3] = {c->T[in_id], tw, tb};
	add_node(c, QNN_OP_TRANSPOSE_CONV_2D, p, 3, ins, 3, out_id);
	c->conv_count++;
	return out_id;
}

static uint32_t op_lrelu(struct fg_ctx *c, uint32_t in_id, uint32_t act_slot)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	uint32_t out_id = create_act_slot(c, d[1], d[2], d[3], 8, act_slot);
	uint32_t *adim = fg_calloc(c->a, 1, sizeof(uint32_t));
	uint8_t *abuf = fg_alloc(c->a, d[3]);
	if (c->err || !adim || !abuf) {
		c->err = c->err ? c->err : -ENOMEM;
		return 0;
	}
	adim[0] = d[3];
	memset(abuf, 200, d[3]); /* 200 * 0.001 = 0.200 exact! */
	Qnn_Tensor_t ta = mk_tensor(fg_name(c, "fgal%u", out_id, 0), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_UFIXED_POINT_8, 1, adim, abuf, d[3]);
	set_scale_off(&ta, 0.001f, 0);
	if (c->q->tensorCreateGraphTensor(c->g, &ta) != QNN_SUCCESS) {
		c->err = -EIO;
		return 0;
	}
	Qnn_Tensor_t ins[2] = {c->T[in_id], ta};
	add_node(c, QNN_OP_PRELU, NULL, 0, ins, 2, out_id);
	return out_id;
}

/* Conv2d + LeakyReLU(0.2) with optional input-channel permutation and per-channel
 * input pre-scaling compensation (`ic_gain[new_ic]` multiplies weights so large-range
 * channels like flow/mask can be scaled down into [-3,+3] before 8-bit concat). */
static uint32_t op_conv_lrelu(struct fg_ctx *c, uint32_t in_id, uint32_t lidx,
			      uint32_t act_slot, const uint32_t *perm_ic,
			      const float *ic_gain)
{
	/* Pre-activation negative range is ~5x wider than post-LReLU(0.2) negative range */
	if (c->err)
		return 0;
	const struct fg_layer *L = &c->W->L[lidx];
	uint32_t *idims = c->T[in_id].v1.dimensions;
	uint32_t oh = (idims[1] + 2u * L->pad - L->kh) / L->stride + 1u;
	uint32_t ow = (idims[2] + 2u * L->pad - L->kw) / L->stride + 1u;

	float post_min = c->W->act_min[act_slot];
	float post_max = c->W->act_max[act_slot];
	float pre_min = post_min * 5.0f;
	float pre_sc;
	int32_t pre_off;
	range_to_qparams(pre_min, post_max, 8, &pre_sc, &pre_off);

	uint32_t pre_id = create_act(c, oh, ow, L->oc, 8, QNN_TENSOR_TYPE_NATIVE, pre_sc, pre_off);
	if (c->err)
		return 0;

	/* Emit Conv2d into pre_id */
	size_t wcount = (size_t)L->kh * L->kw * L->ic * L->oc;
	int8_t *wbuf = fg_alloc(c->a, wcount);
	int32_t *bbuf = fg_calloc(c->a, L->oc, sizeof(int32_t));
	float *wscales = fg_calloc(c->a, L->oc, sizeof(float));
	float *bscales = fg_calloc(c->a, L->oc, sizeof(float));
	uint32_t *wdim = fg_calloc(c->a, 4, sizeof(uint32_t));
	uint32_t *bdim = fg_calloc(c->a, 1, sizeof(uint32_t));
	if (!wbuf || !bbuf || !wscales || !bscales || !wdim || !bdim) {
		c->err = -ENOMEM;
		return 0;
	}
	if (!perm_ic && !ic_gain) {
		memcpy(wbuf, L->weight, wcount);
		memcpy(wscales, L->w_scale, L->oc * sizeof(float));
	} else {
		/* Recompute per-OC max when ic_gain amplifies some input channels */
		for (uint32_t o = 0; o < L->oc; o++)
			wscales[o] = 1e-8f;
		for (uint32_t y = 0; y < L->kh; y++) {
			for (uint32_t x = 0; x < L->kw; x++) {
				for (uint32_t ni = 0; ni < L->ic; ni++) {
					uint32_t oi = perm_ic ? perm_ic[ni] : ni;
					float g = ic_gain ? ic_gain[ni] : 1.0f;
					const int8_t *src = L->weight + (((size_t)y * L->kw + x) * L->ic + oi) * L->oc;
					for (uint32_t o = 0; o < L->oc; o++) {
						float wf = fabsf((float)src[o] * L->w_scale[o] * g);
						if (wf > wscales[o])
							wscales[o] = wf;
					}
				}
			}
		}
		for (uint32_t o = 0; o < L->oc; o++)
			wscales[o] /= 127.0f;
		for (uint32_t y = 0; y < L->kh; y++) {
			for (uint32_t x = 0; x < L->kw; x++) {
				for (uint32_t ni = 0; ni < L->ic; ni++) {
					uint32_t oi = perm_ic ? perm_ic[ni] : ni;
					float g = ic_gain ? ic_gain[ni] : 1.0f;
					const int8_t *src = L->weight + (((size_t)y * L->kw + x) * L->ic + oi) * L->oc;
					int8_t *dst = wbuf + (((size_t)y * L->kw + x) * L->ic + ni) * L->oc;
					for (uint32_t o = 0; o < L->oc; o++) {
						float wf = (float)src[o] * L->w_scale[o] * g;
						int32_t q = (int32_t)lroundf(wf / wscales[o]);
						if (q > 127) q = 127;
						if (q < -127) q = -127;
						dst[o] = (int8_t)q;
					}
				}
			}
		}
	}
	float in_sc = c->t_scale[in_id];
	for (uint32_t o = 0; o < L->oc; o++) {
		float bsc = in_sc * wscales[o];
		if (bsc < 1e-12f) bsc = 1e-12f;
		bscales[o] = bsc;
		double q = (double)L->bias[o] / (double)bsc;
		if (q > 2147483000.0) q = 2147483000.0;
		if (q < -2147483000.0) q = -2147483000.0;
		bbuf[o] = (int32_t)llround(q);
	}
	wdim[0] = L->kh; wdim[1] = L->kw; wdim[2] = L->ic; wdim[3] = L->oc;
	bdim[0] = L->oc;

	Qnn_Tensor_t tw = mk_tensor(fg_name(c, "fgw%u_%u", lidx, pre_id), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_8, 4, wdim, wbuf, (uint32_t)wcount);
	set_axis_scales(c, &tw, 3, wscales, L->oc);
	Qnn_Tensor_t tb = mk_tensor(fg_name(c, "fgb%u_%u", lidx, pre_id), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_SFIXED_POINT_32, 1, bdim, bbuf, L->oc * 4u);
	set_axis_scales(c, &tb, 0, bscales, L->oc);
	if (c->err || c->q->tensorCreateGraphTensor(c->g, &tw) != QNN_SUCCESS ||
	    c->q->tensorCreateGraphTensor(c->g, &tb) != QNN_SUCCESS) {
		c->err = -EIO;
		return 0;
	}
	uint32_t stv[2] = {L->stride, L->stride};
	uint32_t pv[4] = {L->pad, L->pad, L->pad, L->pad};
	uint32_t dv[2] = {1, 1};
	Qnn_Param_t p[4] = {
		mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_STRIDE, pre_id, 1, 2, 0, stv),
		mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_PAD_AMOUNT, pre_id, 2, 2, 2, pv),
		mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_DILATION, pre_id, 1, 2, 0, dv),
		mk_sparam_u32(QNN_OP_CONV_2D_PARAM_GROUP, 1),
	};
	Qnn_Tensor_t ins[3] = {c->T[in_id], tw, tb};
	add_node(c, QNN_OP_CONV_2D, p, 4, ins, 3, pre_id);
	c->conv_count++;
	return op_lrelu(c, pre_id, act_slot);
}

static uint32_t op_add(struct fg_ctx *c, uint32_t a_id, uint32_t b_id, int bits,
		       float out_min, float out_max)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[a_id].v1.dimensions;
	float sc;
	int32_t off;
	range_to_qparams(out_min, out_max, bits, &sc, &off);
	uint32_t out_id = create_act(c, d[1], d[2], d[3], bits, QNN_TENSOR_TYPE_NATIVE, sc, off);
	Qnn_Tensor_t ins[2] = {c->T[a_id], c->T[b_id]};
	add_node(c, QNN_OP_ELEMENT_WISE_ADD, NULL, 0, ins, 2, out_id);
	return out_id;
}

static uint32_t op_convert(struct fg_ctx *c, uint32_t in_id, int bits, float out_sc, int32_t out_off,
			   Qnn_TensorType_t type)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	uint32_t out_id = create_act(c, d[1], d[2], d[3], bits, type, out_sc, out_off);
	add_node(c, QNN_OP_CONVERT, NULL, 0, &c->T[in_id], 1, out_id);
	return out_id;
}

static uint32_t op_concat(struct fg_ctx *c, const uint32_t *ids, uint32_t n, int bits,
			  float out_sc, int32_t out_off, Qnn_TensorType_t type)
{
	if (c->err)
		return 0;
	uint32_t h = c->T[ids[0]].v1.dimensions[1];
	uint32_t w = c->T[ids[0]].v1.dimensions[2];
	uint32_t ch = 0;
	Qnn_Tensor_t ins[8];
	for (uint32_t i = 0; i < n; i++) {
		ch += c->T[ids[i]].v1.dimensions[3];
		ins[i] = c->T[ids[i]];
	}
	uint32_t out_id = create_act(c, h, w, ch, bits, type, out_sc, out_off);
	Qnn_Param_t p[1] = {mk_sparam_u32(QNN_OP_CONCAT_PARAM_AXIS, 3)};
	add_node(c, QNN_OP_CONCAT, p, 1, ins, n, out_id);
	return out_id;
}

static void op_split(struct fg_ctx *c, uint32_t in_id, const uint32_t *split_idx, uint32_t n_splits,
		     int bits, uint32_t *out_ids)
{
	if (c->err)
		return;
	uint32_t *d = c->T[in_id].v1.dimensions;
	uint32_t n_outs = n_splits + 1u;
	Qnn_Tensor_t outs[4];
	uint32_t prev = 0;
	for (uint32_t i = 0; i < n_outs; i++) {
		uint32_t end = (i < n_splits) ? split_idx[i] : d[3];
		out_ids[i] = create_act(c, d[1], d[2], end - prev, bits, QNN_TENSOR_TYPE_NATIVE,
					c->t_scale[in_id], c->t_off[in_id]);
		outs[i] = c->T[out_ids[i]];
		prev = end;
	}
	Qnn_Param_t p[2] = {
		mk_sparam_u32(QNN_OP_SPLIT_PARAM_AXIS, 3),
		mk_tparam_u32(c, QNN_OP_SPLIT_PARAM_SPLIT_INDEX, out_ids[0], 1, n_splits, 0, split_idx),
	};
	add_node_multi(c, QNN_OP_SPLIT, p, 2, &c->T[in_id], 1, outs, n_outs);
}

static uint32_t op_resize(struct fg_ctx *c, uint32_t in_id, uint32_t oh, uint32_t ow, int bits)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	if (d[1] == oh && d[2] == ow)
		return in_id;
	uint32_t out_id = create_act(c, oh, ow, d[3], bits, QNN_TENSOR_TYPE_NATIVE,
				     c->t_scale[in_id], c->t_off[in_id]);
	Qnn_Param_t p[2] = {
		mk_sparam_bool(QNN_OP_RESIZE_BILINEAR_PARAM_ALIGN_CORNERS, 0),
		mk_sparam_bool(QNN_OP_RESIZE_BILINEAR_PARAM_HALF_PIXEL_CENTERS, 1),
	};
	add_node(c, QNN_OP_RESIZE_BILINEAR, p, 2, &c->T[in_id], 1, out_id);
	return out_id;
}

static uint32_t op_d2s(struct fg_ctx *c, uint32_t in_id, uint32_t bs, int bits)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	uint32_t out_id = create_act(c, d[1] * bs, d[2] * bs, d[3] / (bs * bs), bits,
				     QNN_TENSOR_TYPE_NATIVE, c->t_scale[in_id], c->t_off[in_id]);
	uint32_t bsv[2] = {bs, bs};
	Qnn_Param_t p[2] = {
		mk_tparam_u32(c, QNN_OP_DEPTH_TO_SPACE_PARAM_BLOCK_SIZE, out_id, 1, 2, 0, bsv),
		mk_sparam_u32(QNN_OP_DEPTH_TO_SPACE_PARAM_MODE, QNN_OP_DEPTH_TO_SPACE_MODE_CRD),
	};
	add_node(c, QNN_OP_DEPTH_TO_SPACE, p, 2, &c->T[in_id], 1, out_id);
	return out_id;
}

/* Multiply tensor by a per-channel or scalar float constant (bits=16) */
static uint32_t op_mul_const(struct fg_ctx *c, uint32_t in_id, const float *vals, uint32_t nvals,
			     int bits, float out_min, float out_max)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	float cmax = 1e-6f;
	for (uint32_t i = 0; i < nvals; i++)
		if (fabsf(vals[i]) > cmax)
			cmax = fabsf(vals[i]);
	uint32_t *cdim = fg_calloc(c->a, 4, sizeof(uint32_t));
	uint16_t *cbuf = fg_calloc(c->a, nvals, sizeof(uint16_t));
	if (!cdim || !cbuf) {
		c->err = -ENOMEM;
		return 0;
	}
	cdim[0] = 1; cdim[1] = 1; cdim[2] = 1; cdim[3] = nvals;
	float csc = cmax / 32767.0f;
	for (uint32_t i = 0; i < nvals; i++) {
		int32_t q = 32768 + (int32_t)lroundf(vals[i] / csc);
		if (q < 0) q = 0;
		if (q > 65535) q = 65535;
		cbuf[i] = (uint16_t)q;
	}
	uint32_t out_id;
	float osc;
	int32_t ooff;
	range_to_qparams(out_min, out_max, bits, &osc, &ooff);
	out_id = create_act(c, d[1], d[2], d[3], bits, QNN_TENSOR_TYPE_NATIVE, osc, ooff);
	Qnn_Tensor_t tc = mk_tensor(fg_name(c, "fgmc%u", out_id, 0), QNN_TENSOR_TYPE_STATIC,
				    QNN_DATATYPE_UFIXED_POINT_16, 4, cdim, cbuf, nvals * 2u);
	set_scale_off(&tc, csc, -32768);
	if (c->q->tensorCreateGraphTensor(c->g, &tc) != QNN_SUCCESS) {
		c->err = -EIO;
		return 0;
	}
	Qnn_Tensor_t ins[2] = {c->T[in_id], tc};
	add_node(c, QNN_OP_ELEMENT_WISE_MULTIPLY, NULL, 0, ins, 2, out_id);
	return out_id;
}

/* Warp `feat_id` ([1, sh, sw, C] UFIXED_POINT_8) by `flow2_id` ([1, sh, sw, 2] UFIXED_POINT_16)
 * using QNN_OP_GRID_SAMPLE (mode=BILINEAR, padding_mode=BORDER, align_corners=true). */
static uint32_t op_warp(struct fg_ctx *c, uint32_t feat_id, uint32_t flow2_id)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[feat_id].v1.dimensions;
	uint32_t sh = d[1], sw = d[2], ch = d[3];

	/* 1) Convert pixel flow -> normalized [-2, +2] offset: flow * {2/(sw-1), 2/(sh-1)} */
	float norm_k[2] = {2.0f / (float)(sw - 1u), 2.0f / (float)(sh - 1u)};
	uint32_t fl_norm = op_mul_const(c, flow2_id, norm_k, 2, 16, -2.0f, 2.0f);

	/* 2) Static base identity grid [1, sh, sw, 2] in [-1, +1] (UFIXED_POINT_16) */
	size_t n = (size_t)sh * sw * 2u;
	uint16_t *gbuf = fg_calloc(c->a, n, sizeof(uint16_t));
	uint32_t *gdim = fg_calloc(c->a, 4, sizeof(uint32_t));
	if (!gbuf || !gdim) {
		c->err = -ENOMEM;
		return 0;
	}
	gdim[0] = 1; gdim[1] = sh; gdim[2] = sw; gdim[3] = 2;
	float gsc = 2.0f / 65534.0f;
	for (uint32_t y = 0; y < sh; y++) {
		float ny = -1.0f + 2.0f * (float)y / (float)(sh - 1u);
		uint16_t qy = (uint16_t)(32768 + (int32_t)lroundf(ny / gsc));
		for (uint32_t x = 0; x < sw; x++) {
			float nx = -1.0f + 2.0f * (float)x / (float)(sw - 1u);
			uint16_t qx = (uint16_t)(32768 + (int32_t)lroundf(nx / gsc));
			size_t idx = ((size_t)y * sw + x) * 2u;
			gbuf[idx + 0] = qx;
			gbuf[idx + 1] = qy;
		}
	}
	uint32_t grid_id = create_act(c, sh, sw, 2, 16, QNN_TENSOR_TYPE_NATIVE, 6.0f / 65535.0f, -32768);
	Qnn_Tensor_t tbase = mk_tensor(fg_name(c, "fgbg%u", grid_id, 0), QNN_TENSOR_TYPE_STATIC,
				       QNN_DATATYPE_UFIXED_POINT_16, 4, gdim, gbuf, (uint32_t)(n * 2u));
	set_scale_off(&tbase, gsc, -32768);
	if (c->err || c->q->tensorCreateGraphTensor(c->g, &tbase) != QNN_SUCCESS) {
		c->err = -EIO;
		return 0;
	}
	Qnn_Tensor_t add_ins[2] = {tbase, c->T[fl_norm]};
	add_node(c, QNN_OP_ELEMENT_WISE_ADD, NULL, 0, add_ins, 2, grid_id);

	/* 3) QNN_OP_GRID_SAMPLE (matching UFIXED_POINT_16 input & grid for subpixel precision) */
	float fsc16 = c->t_scale[feat_id] * (255.0f / 65535.0f);
	int32_t foff16 = (int32_t)lroundf((float)c->t_off[feat_id] * (65535.0f / 255.0f));
	uint32_t feat16 = op_convert(c, feat_id, 16, fsc16, foff16, QNN_TENSOR_TYPE_NATIVE);
	uint32_t out16 = create_act(c, sh, sw, ch, 16, QNN_TENSOR_TYPE_NATIVE, fsc16, foff16);
	Qnn_Param_t gp[3] = {
		mk_sparam_bool(QNN_OP_GRID_SAMPLE_PARAM_ALIGN_CORNERS, 1),
		mk_sparam_u32(QNN_OP_GRID_SAMPLE_PARAM_MODE, QNN_OP_GRID_SAMPLE_MODE_BILINEAR),
		mk_sparam_u32(QNN_OP_GRID_SAMPLE_PARAM_PADDING_MODE, QNN_OP_GRID_SAMPLE_PADDING_MODE_BORDER),
	};
	Qnn_Tensor_t gs_ins[2] = {c->T[feat16], c->T[grid_id]};
	add_node(c, QNN_OP_GRID_SAMPLE, gp, 3, gs_ins, 2, out16);
	return op_convert(c, out16, 8, c->t_scale[feat_id], c->t_off[feat_id], QNN_TENSOR_TYPE_NATIVE);
}

static int parse_weights(const uint8_t *buf, size_t len, struct fg_weights *out)
{
	if (len < 20 || memcmp(buf, FG_MAGIC, 8) != 0)
		return -EINVAL;
	uint32_t ver, nl, na;
	memcpy(&ver, buf + 8, 4);
	memcpy(&nl, buf + 12, 4);
	memcpy(&na, buf + 16, 4);
	if (ver != 1 || nl != FG_N_LAYERS || na != FG_N_ACT)
		return -EINVAL;
	size_t off = 20;
	if (off + (size_t)na * 8u > len)
		return -EINVAL;
	for (uint32_t i = 0; i < na; i++) {
		memcpy(&out->act_min[i], buf + off, 4);
		memcpy(&out->act_max[i], buf + off + 4, 4);
		off += 8;
	}
	for (uint32_t i = 0; i < nl; i++) {
		if (off + 28 > len)
			return -EINVAL;
		struct fg_layer *L = &out->L[i];
		uint32_t hdr[7];
		memcpy(hdr, buf + off, 28);
		off += 28;
		L->is_tconv = hdr[0];
		L->ic = hdr[1];
		L->oc = hdr[2];
		L->kh = hdr[3];
		L->kw = hdr[4];
		L->stride = hdr[5];
		L->pad = hdr[6];
		size_t wbytes = (size_t)L->kh * L->kw * L->ic * L->oc;
		size_t need = (size_t)L->oc * 8u + wbytes;
		if (off + need > len)
			return -EINVAL;
		L->w_scale = (const float *)(buf + off);
		off += (size_t)L->oc * 4u;
		L->bias = (const float *)(buf + off);
		off += (size_t)L->oc * 4u;
		L->weight = (const int8_t *)(buf + off);
		off += wbytes;
	}
	return 0;
}

static uint32_t build_encode(struct fg_ctx *c, uint32_t img_id)
{
	uint32_t x = op_conv_lrelu(c, img_id, 0, 0, NULL, NULL);
	x = op_conv_lrelu(c, x, 1, 1, NULL, NULL);
	x = op_conv_lrelu(c, x, 2, 2, NULL, NULL);
	x = op_layer(c, x, 3, 8, 3, NULL);
	return x;
}

/* Reorder block0 input [c0(7), c1(7)] = [s0(3), f0(4), s1(3), f1(4)]
 * to match original [s0(3), s1(3), f0(4), f1(4)] without splitting! */
static const uint32_t PERM_B0[14] = {
	0, 1, 2,  6, 7, 8, 9,  3, 4, 5,  10, 11, 12, 13
};
/* Reorder block1..3 input [wc0(7), wc1(7), mask(1), feat(8), flow(4)]
 * to match original [w0(3), w1(3), wf0(4), wf1(4), mask(1), feat(8), flow(4)]! */
static const uint32_t PERM_BN[27] = {
	0, 1, 2,  6, 7, 8, 9,  3, 4, 5,  10, 11, 12, 13,
	14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26
};

int fg_graph_build(const QNN_INTERFACE_VER_TYPE *q, Qnn_GraphHandle_t graph,
		   const uint8_t *weights, size_t weights_len,
		   uint32_t fw, uint32_t fh, struct fg_build_result *out)
{
	memset(out, 0, sizeof(*out));
	if ((fw % 32u) != 0 || (fh % 32u) != 0 || fw < 64 || fh < 64)
		return -EINVAL;

	struct fg_weights W;
	if (parse_weights(weights, weights_len, &W) < 0)
		return -EINVAL;

	struct fg_ctx *c = calloc(1, sizeof(*c));
	struct fsr4_arena *a = calloc(1, sizeof(*a));
	if (!c || !a) {
		free(c);
		free(a);
		return -ENOMEM;
	}
	c->q = q;
	c->g = graph;
	c->a = a;
	c->W = &W;

	/* 1) Input: [1, fh, fw, 6] UFIXED_POINT_8 ([0, 1] sRGB) */
	uint32_t in_id = create_act(c, fh, fw, 6, 8, QNN_TENSOR_TYPE_APP_WRITE, 1.0f / 255.0f, 0);

	/* Split into s0 [3] and s1 [3] */
	uint32_t sp3[1] = {3};
	uint32_t s_ids[2] = {0, 0};
	op_split(c, in_id, sp3, 1, 8, s_ids);
	uint32_t s0 = s_ids[0], s1 = s_ids[1];

	/* 2) Feature encoder head on s0 and s1 */
	uint32_t f0 = build_encode(c, s0);
	uint32_t f1 = build_encode(c, s1);

	/* Unified quant range for concat(s, f) so GridSample warps all 7 ch in one shot */
	float cf_min = fminf(0.0f, W.act_min[3]);
	float cf_max = fmaxf(1.0f, W.act_max[3]);
	float cf_sc;
	int32_t cf_off;
	range_to_qparams(cf_min, cf_max, 8, &cf_sc, &cf_off);
	uint32_t pair0[2] = {s0, f0};
	uint32_t pair1[2] = {s1, f1};
	uint32_t c0 = op_concat(c, pair0, 2, 8, cf_sc, cf_off, QNN_TENSOR_TYPE_NATIVE);
	uint32_t c1 = op_concat(c, pair1, 2, 8, cf_sc, cf_off, QNN_TENSOR_TYPE_NATIVE);

	/* 3) Build 2x feature pyramid for c0, c1: full, /2, /4, /8 */
	uint32_t c0_pyr[4], c1_pyr[4];
	c0_pyr[3] = c0; c1_pyr[3] = c1;
	c0_pyr[2] = op_resize(c, c0_pyr[3], fh / 2u, fw / 2u, 8);
	c1_pyr[2] = op_resize(c, c1_pyr[3], fh / 2u, fw / 2u, 8);
	c0_pyr[1] = op_resize(c, c0_pyr[2], fh / 4u, fw / 4u, 8);
	c1_pyr[1] = op_resize(c, c1_pyr[2], fh / 4u, fw / 4u, 8);
	c0_pyr[0] = op_resize(c, c0_pyr[1], fh / 8u, fw / 8u, 8);
	c1_pyr[0] = op_resize(c, c1_pyr[1], fh / 8u, fw / 8u, 8);

	/* 4) 4 coarse-to-fine IFBlocks: scales [8, 4, 2, 1], propagating 2x step-by-step
	 * so no intermediate tensor is ever blown up to full res prematurely! */
	static const uint32_t scales[4] = {8, 4, 2, 1};
	uint32_t flow = 0, mask_u8 = 0, feat_u8 = 0, mask_u16 = 0;

	for (uint32_t bi = 0; bi < 4 && !c->err; bi++) {
		uint32_t sc = scales[bi];
		uint32_t lbase = 4u + bi * 11u;
		uint32_t abase = 4u + bi * 23u;
		uint32_t x;

		float ic_gain[27];
		for (int gi = 0; gi < 27; gi++)
			ic_gain[gi] = 1.0f;

		if (bi == 0) {
			uint32_t cat_ids[2] = {c0_pyr[0], c1_pyr[0]};
			x = op_concat(c, cat_ids, 2, 8, cf_sc, cf_off, QNN_TENSOR_TYPE_NATIVE);
		} else {
			/* flow, mask_u8, feat_u8 are ALREADY at this block's exact resolution & pixel scale! */
			uint32_t sp2[1] = {2};
			uint32_t fl_pair[2] = {0, 0};
			op_split(c, flow, sp2, 1, 16, fl_pair);
			uint32_t wc0 = op_warp(c, c0_pyr[bi], fl_pair[0]);
			uint32_t wc1 = op_warp(c, c1_pyr[bi], fl_pair[1]);

			/* Scale flow down into [-2, +2] and mask down into [-2, +2] BEFORE 8-bit concat
			 * so RGB [0, 1] keeps full 8-bit precision (~60 levels instead of 3!),
			 * and compensate with exact inverse ic_gain on conv0.0 weights! */
			uint32_t prev_ab = 4u + (bi - 1u) * 23u;
			float inv_sc = 1.0f / (float)sc;
			float fl_lim = fmaxf(fabsf(W.act_min[prev_ab + 20u]), fabsf(W.act_max[prev_ab + 20u])) * inv_sc;
			float fl_div = (fl_lim > 2.0f) ? (fl_lim / 2.0f) : 1.0f;
			float fl_mul = 1.0f / fl_div;
			uint32_t fl_scaled = (fl_div > 1.01f)
				? op_mul_const(c, flow, &fl_mul, 1, 16, -2.0f, 2.0f)
				: flow;
			float fl_sc8;
			int32_t fl_off8;
			range_to_qparams(-2.0f, 2.0f, 8, &fl_sc8, &fl_off8);
			uint32_t fl_u8 = op_convert(c, fl_scaled, 8, fl_sc8, fl_off8, QNN_TENSOR_TYPE_NATIVE);

			/* Also scale mask into [-2, +2] */
			float m_lim = fmaxf(fabsf(fmaxf(W.act_min[prev_ab + 21u], -12.0f)),
					    fabsf(fminf(W.act_max[prev_ab + 21u],  12.0f)));
			float m_div = (m_lim > 2.0f) ? (m_lim / 2.0f) : 1.0f;
			uint32_t m_scaled = mask_u8;
			if (m_div > 1.01f) {
				/* Re-interpret quantized mask with scale / m_div -> ZERO extra op!
				 * Actually use Convert from 16-bit or MulConst so QNN stays exact: */
				float msc16;
				int32_t moff16;
				range_to_qparams(-m_lim, m_lim, 16, &msc16, &moff16);
				uint32_t m16 = op_convert(c, mask_u8, 16, msc16, moff16, QNN_TENSOR_TYPE_NATIVE);
				float mmul = 1.0f / m_div;
				uint32_t m16s = op_mul_const(c, m16, &mmul, 1, 16, -2.0f, 2.0f);
				m_scaled = op_convert(c, m16s, 8, fl_sc8, fl_off8, QNN_TENSOR_TYPE_NATIVE);
			}

			ic_gain[14] = m_div;
			ic_gain[23] = fl_div;
			ic_gain[24] = fl_div;
			ic_gain[25] = fl_div;
			ic_gain[26] = fl_div;

			float umin = fminf(cf_min, fminf(-2.0f, W.act_min[prev_ab + 22u]));
			float umax = fmaxf(cf_max, fmaxf( 2.0f, W.act_max[prev_ab + 22u]));
			float usc;
			int32_t uoff;
			range_to_qparams(umin, umax, 8, &usc, &uoff);
			uint32_t cat_ids[5] = {wc0, wc1, m_scaled, feat_u8, fl_u8};
			x = op_concat(c, cat_ids, 5, 8, usc, uoff, QNN_TENSOR_TYPE_NATIVE);
		}

		/* conv0.0 + conv0.1 (each stride 2) */
		x = op_conv_lrelu(c, x, lbase + 0u, abase + 0u,
				  bi == 0 ? PERM_B0 : PERM_BN,
				  bi == 0 ? NULL : ic_gain);
		x = op_conv_lrelu(c, x, lbase + 1u, abase + 1u, NULL, NULL);

		/* 8x ResConv(c): y = conv(x); x = LReLU(y + x) */
		for (uint32_t ri = 0; ri < 8 && !c->err; ri++) {
			uint32_t y = op_layer(c, x, lbase + 2u + ri, 8, abase + 2u + ri, NULL);
			float post_mn = W.act_min[abase + 10u + ri];
			float post_mx = W.act_max[abase + 10u + ri];
			uint32_t s_id = op_add(c, y, x, 8, post_mn * 5.0f, post_mx);
			x = op_lrelu(c, s_id, abase + 10u + ri);
		}

		/* Split lastconv (c->52, 4x4 TConv -> PixelShuffle(2)) into dedicated heads:
		 *   - flow head (ch 0..15 -> 4 ch) with tight flow-only range!
		 *   - mask head (ch 16..19 -> 1 ch) with [-12, +12] range!
		 *   - feat head (ch 20..51 -> 8 ch, skipped on final block3!) */
		float fd_mn = W.act_min[abase + 18u];
		float fd_mx = W.act_max[abase + 18u];
		uint32_t fd_tc = op_tconv_slice(c, x, lbase + 10u, 0, 16, fd_mn, fd_mx);
		uint32_t fd_u8 = op_d2s(c, fd_tc, 2, 8);

		float m_mn = fmaxf(W.act_min[abase + 21u], -12.0f);
		float m_mx = fminf(W.act_max[abase + 21u],  12.0f);
		uint32_t m_tc = op_tconv_slice(c, x, lbase + 10u, 16, 4, m_mn, m_mx);
		uint32_t m_cur = op_d2s(c, m_tc, 2, 8);

		/* Accumulate flow at current block scale (16-bit) */
		float fd_sc16;
		int32_t fd_off16;
		range_to_qparams(fd_mn, fd_mx, 16, &fd_sc16, &fd_off16);
		uint32_t fd = op_convert(c, fd_u8, 16, fd_sc16, fd_off16, QNN_TENSOR_TYPE_NATIVE);
		float inv_sc = 1.0f / (float)sc;
		if (bi == 0) {
			flow = fd;
		} else {
			flow = op_add(c, flow, fd, 16,
				      W.act_min[abase + 20u] * inv_sc,
				      W.act_max[abase + 20u] * inv_sc);
		}

		if (bi < 3) {
			uint32_t ft_tc = op_tconv_slice(c, x, lbase + 10u, 20, 32,
							W.act_min[abase + 22u], W.act_max[abase + 22u]);
			uint32_t ft_cur = op_d2s(c, ft_tc, 2, 8);

			/* Upsample flow, mask, feat by ONLY 2x to next block's resolution! */
			uint32_t next_sc = scales[bi + 1u];
			uint32_t nh = fh / next_sc, nw = fw / next_sc;
			uint32_t fl_up = op_resize(c, flow, nh, nw, 16);
			float two = 2.0f;
			float inv_nsc = 1.0f / (float)next_sc;
			flow = op_mul_const(c, fl_up, &two, 1, 16,
					    W.act_min[abase + 20u] * inv_nsc,
					    W.act_max[abase + 20u] * inv_nsc);
			mask_u8 = op_resize(c, m_cur, nh, nw, 8);
			feat_u8 = op_resize(c, ft_cur, nh, nw, 8);
		} else {
			float msc16;
			int32_t moff16;
			range_to_qparams(m_mn, m_mx, 16, &msc16, &moff16);
			mask_u16 = op_convert(c, m_cur, 16, msc16, moff16, QNN_TENSOR_TYPE_NATIVE);
		}
	}

	/* 4) Final output: [1, fh, fw, 5] UFIXED_POINT_16 (scale=1/512, offset=-32768 -> [-64, +64)) */
	uint32_t out_pair[2] = {flow, mask_u16};
	uint32_t out_id = op_concat(c, out_pair, 2, 16, FG_OUT_SCALE, FG_OUT_OFFSET, QNN_TENSOR_TYPE_APP_READ);

	int err = c->err;
	if (!err) {
		out->tin = c->T[in_id];
		out->tout = c->T[out_id];
		out->arena = a;
		out->conv_count = c->conv_count;
	} else {
		fg_arena_free(a);
	}
	free(c);
	return err;
}
