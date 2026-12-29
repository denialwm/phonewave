/* NAFNet-SIDD-width32 FP16 still-photo denoiser QNN HTP graph builder.
 *
 * Reads the DNAF32F1 binary bundle produced by tools/export_nafnet32.py
 * (MIT-licensed Megvii NAFNet-SIDD-width32 with beta/gamma folded into
 * conv3/conv5 and weights transposed to QNN HWIO FP16 layout) and constructs
 * the 36-block U-Net graph using native QNN HTP FP16 tensors.
 */
#include "denoise-graph.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "QnnOpDef.h"

#define DN_MAGIC     "DNAF32F1"
#define DN_VERSION   1u
#define DN_WIDTH     32u
#define DN_MAX_T     1024u

struct dn_header {
	char magic[8];
	uint32_t version;
	uint32_t width;
	uint32_t enc_blks[4];
	uint32_t mid_blks;
	uint32_t dec_blks[4];
	uint32_t total_fp16_elems;
	uint32_t reserved[2];
};

struct dn_chunk {
	struct dn_chunk *next;
	size_t used;
	size_t cap;
	uint8_t data[];
};

struct denoise_arena {
	struct dn_chunk *head;
};

static void *dn_alloc(struct denoise_arena *a, size_t sz)
{
	sz = (sz + 15u) & ~(size_t)15u;
	if (!a->head || a->head->used + sz > a->head->cap) {
		size_t cap = sz > (1u << 20) ? sz : (1u << 20);
		struct dn_chunk *c = calloc(1, sizeof(*c) + cap);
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

static void *dn_calloc(struct denoise_arena *a, size_t n, size_t esz)
{
	void *p = dn_alloc(a, n * esz);
	if (p)
		memset(p, 0, n * esz);
	return p;
}

void denoise_arena_free(struct denoise_arena *a)
{
	if (!a)
		return;
	struct dn_chunk *c = a->head;
	while (c) {
		struct dn_chunk *nx = c->next;
		free(c);
		c = nx;
	}
	free(a);
}

struct dn_ctx {
	const QNN_INTERFACE_VER_TYPE *q;
	Qnn_GraphHandle_t g;
	struct denoise_arena *a;
	const uint16_t *wdata;
	size_t wpos;
	size_t wtotal;
	Qnn_Tensor_t T[DN_MAX_T];
	uint32_t n_t;
	uint32_t op_seq;
	uint32_t param_seq;
	uint32_t conv_count;
	int err;
};

static const char *dn_name(struct dn_ctx *c, const char *fmt, uint32_t a, uint32_t b)
{
	char *s = dn_alloc(c->a, 48);
	if (!s) {
		c->err = -ENOMEM;
		return "e";
	}
	snprintf(s, 48, fmt, a, b);
	return s;
}

static const uint16_t *take_fp16(struct dn_ctx *c, size_t n)
{
	if (c->err)
		return NULL;
	if (n > c->wtotal - c->wpos) {
		fprintf(stderr, "denoise-graph: weight buffer truncated at %zu + %zu > %zu\n",
			c->wpos, n, c->wtotal);
		c->err = -EINVAL;
		return NULL;
	}
	const uint16_t *p = c->wdata + c->wpos;
	c->wpos += n;
	return p;
}

static Qnn_Tensor_t mk_fp16_tensor(const char *name, Qnn_TensorType_t type,
				   uint32_t rank, uint32_t *dims,
				   const void *data, uint32_t bytes)
{
	Qnn_Tensor_t t = QNN_TENSOR_INIT;
	t.version = QNN_TENSOR_VERSION_1;
	t.v1.name = name;
	t.v1.type = type;
	t.v1.dataFormat = QNN_TENSOR_DATA_FORMAT_FLAT_BUFFER;
	t.v1.dataType = QNN_DATATYPE_FLOAT_16;
	t.v1.rank = rank;
	t.v1.dimensions = dims;
	t.v1.memType = QNN_TENSORMEMTYPE_RAW;
	if (data) {
		t.v1.clientBuf.data = (void *)data;
		t.v1.clientBuf.dataSize = bytes;
	}
	return t;
}

static uint32_t create_act(struct dn_ctx *c, uint32_t h, uint32_t w, uint32_t ch,
			   Qnn_TensorType_t type, const char *fixed_name)
{
	if (c->err)
		return 0;
	if (c->n_t >= DN_MAX_T) {
		fprintf(stderr, "denoise-graph: tensor limit %u exceeded\n", DN_MAX_T);
		c->err = -ENOSPC;
		return 0;
	}
	uint32_t tid = c->n_t++;
	uint32_t *dims = dn_calloc(c->a, 4, sizeof(uint32_t));
	if (!dims) {
		c->err = -ENOMEM;
		return 0;
	}
	dims[0] = 1;
	dims[1] = h;
	dims[2] = w;
	dims[3] = ch;
	const char *nm = fixed_name ? fixed_name : dn_name(c, "dnt%u", tid, 0);
	if (c->err)
		return 0;
	Qnn_Tensor_t t = mk_fp16_tensor(nm, type, 4, dims, NULL, 0);
	Qnn_ErrorHandle_t e = c->q->tensorCreateGraphTensor(c->g, &t);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "denoise-graph: tensorCreateGraphTensor(%s %ux%ux%u) failed: %lu\n",
			nm, h, w, ch, (unsigned long)e);
		c->err = -EIO;
		return 0;
	}
	c->T[tid] = t;
	return tid;
}

static Qnn_Tensor_t create_static_fp16(struct dn_ctx *c, const char *tag,
				       uint32_t rank, const uint32_t *dims_in,
				       const uint16_t *data, size_t elems)
{
	Qnn_Tensor_t t = QNN_TENSOR_INIT;
	if (c->err)
		return t;
	uint32_t *dims = dn_calloc(c->a, rank, sizeof(uint32_t));
	if (!dims) {
		c->err = -ENOMEM;
		return t;
	}
	memcpy(dims, dims_in, rank * sizeof(uint32_t));
	uint32_t seq = c->param_seq++;
	char *s = dn_alloc(c->a, 48);
	if (!s) {
		c->err = -ENOMEM;
		return t;
	}
	snprintf(s, 48, "dn_%s_%u", tag, seq);
	t = mk_fp16_tensor(s, QNN_TENSOR_TYPE_STATIC, rank, dims, data, (uint32_t)(elems * 2u));
	Qnn_ErrorHandle_t e = c->q->tensorCreateGraphTensor(c->g, &t);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "denoise-graph: static tensor %s failed: %lu\n", s, (unsigned long)e);
		c->err = -EIO;
	}
	return t;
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

static Qnn_Param_t mk_sparam_f32(const char *name, float v)
{
	Qnn_Param_t p = QNN_PARAM_INIT;
	p.paramType = QNN_PARAMTYPE_SCALAR;
	p.name = name;
	p.scalarParam.dataType = QNN_DATATYPE_FLOAT_32;
	p.scalarParam.floatValue = v;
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

static Qnn_Param_t mk_tparam_u32(struct dn_ctx *c, const char *name,
				 uint32_t rank, uint32_t d0, uint32_t d1,
				 const uint32_t *vals)
{
	Qnn_Param_t p = QNN_PARAM_INIT;
	if (c->err)
		return p;
	uint32_t count = (rank == 1) ? d0 : (d0 * d1);
	uint32_t *dims = dn_calloc(c->a, rank, sizeof(uint32_t));
	uint32_t *buf = dn_calloc(c->a, count, sizeof(uint32_t));
	char *nm = dn_alloc(c->a, 48);
	if (!dims || !buf || !nm) {
		c->err = -ENOMEM;
		return p;
	}
	dims[0] = d0;
	if (rank > 1)
		dims[1] = d1;
	memcpy(buf, vals, count * sizeof(uint32_t));
	snprintf(nm, 48, "dnp%u_%.20s", c->param_seq++, name);

	p.paramType = QNN_PARAMTYPE_TENSOR;
	p.name = name;
	Qnn_Tensor_t t = QNN_TENSOR_INIT;
	t.version = QNN_TENSOR_VERSION_1;
	t.v1.name = nm;
	t.v1.type = QNN_TENSOR_TYPE_STATIC;
	t.v1.dataFormat = QNN_TENSOR_DATA_FORMAT_FLAT_BUFFER;
	t.v1.dataType = QNN_DATATYPE_UINT_32;
	t.v1.rank = rank;
	t.v1.dimensions = dims;
	t.v1.memType = QNN_TENSORMEMTYPE_RAW;
	t.v1.clientBuf.data = buf;
	t.v1.clientBuf.dataSize = count * sizeof(uint32_t);
	Qnn_ErrorHandle_t e = c->q->tensorCreateGraphTensor(c->g, &t);
	if (e != QNN_SUCCESS) {
		fprintf(stderr, "denoise-graph: param tensor %s failed: %lu\n", nm, (unsigned long)e);
		c->err = -EIO;
	}
	p.tensorParam = t;
	return p;
}

static int add_node_multi(struct dn_ctx *c, const char *type,
			  Qnn_Param_t *params, uint32_t np,
			  Qnn_Tensor_t *ins, uint32_t ni,
			  Qnn_Tensor_t *outs, uint32_t no)
{
	if (c->err)
		return c->err;
	uint32_t seq = c->op_seq++;
	Qnn_OpConfig_t op = QNN_OPCONFIG_INIT;
	op.version = QNN_OPCONFIG_VERSION_1;
	op.v1.name = dn_name(c, "dnop%u", seq, 0);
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
		fprintf(stderr, "denoise-graph: graphAddNode(%s, dnop%u) failed: %lu\n",
			type, seq, (unsigned long)e);
		c->err = -EIO;
		return -EIO;
	}
	return 0;
}

static int add_node(struct dn_ctx *c, const char *type,
		    Qnn_Param_t *params, uint32_t np,
		    Qnn_Tensor_t *ins, uint32_t ni, uint32_t out_id)
{
	return add_node_multi(c, type, params, np, ins, ni, &c->T[out_id], 1);
}

static uint32_t op_conv(struct dn_ctx *c, uint32_t in_id,
			uint32_t ic, uint32_t oc, uint32_t kh, uint32_t kw,
			uint32_t stride, uint32_t pad, uint32_t group, int has_bias)
{
	if (c->err)
		return 0;
	uint32_t *idims = c->T[in_id].v1.dimensions;
	if (idims[3] != ic) {
		fprintf(stderr, "denoise-graph: conv ic mismatch: %u != %u\n", idims[3], ic);
		c->err = -EINVAL;
		return 0;
	}
	uint32_t oh = (idims[1] + 2u * pad - kh) / stride + 1u;
	uint32_t ow = (idims[2] + 2u * pad - kw) / stride + 1u;

	uint32_t icg = ic / group;
	size_t welems = (size_t)kh * kw * icg * oc;
	const uint16_t *wptr = take_fp16(c, welems);
	const uint16_t *bptr = has_bias ? take_fp16(c, oc)
					: (const uint16_t *)dn_calloc(c->a, oc, sizeof(uint16_t));
	if (c->err || !wptr || !bptr) {
		c->err = c->err ? c->err : -ENOMEM;
		return 0;
	}

	uint32_t wdims[4] = {kh, kw, icg, oc};
	uint32_t bdims[1] = {oc};
	Qnn_Tensor_t tw = create_static_fp16(c, "w", 4, wdims, wptr, welems);
	Qnn_Tensor_t tb = create_static_fp16(c, "b", 1, bdims, bptr, oc);
	uint32_t out_id = create_act(c, oh, ow, oc, QNN_TENSOR_TYPE_NATIVE, NULL);

	uint32_t stv[2] = {stride, stride};
	uint32_t pv[4] = {pad, pad, pad, pad};
	Qnn_Param_t p[3];
	uint32_t np = 2;
	p[0] = mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_STRIDE, 1, 2, 0, stv);
	p[1] = mk_tparam_u32(c, QNN_OP_CONV_2D_PARAM_PAD_AMOUNT, 2, 2, 2, pv);
	if (group > 1u) {
		p[2] = mk_sparam_u32(QNN_OP_CONV_2D_PARAM_GROUP, group);
		np = 3;
	}
	Qnn_Tensor_t ins[3] = {c->T[in_id], tw, tb};
	add_node(c, QNN_OP_CONV_2D, p, np, ins, 3, out_id);
	c->conv_count++;
	return out_id;
}

static uint32_t op_layernorm(struct dn_ctx *c, uint32_t in_id, uint32_t ch)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	const uint16_t *gamma = take_fp16(c, ch);
	const uint16_t *beta = take_fp16(c, ch);
	if (c->err)
		return 0;
	uint32_t cdims[1] = {ch};
	Qnn_Tensor_t tg = create_static_fp16(c, "lng", 1, cdims, gamma, ch);
	Qnn_Tensor_t tb = create_static_fp16(c, "lnb", 1, cdims, beta, ch);
	uint32_t out_id = create_act(c, d[1], d[2], ch, QNN_TENSOR_TYPE_NATIVE, NULL);

	uint32_t axes[1] = {3};
	Qnn_Param_t p[2] = {
		mk_tparam_u32(c, QNN_OP_LAYER_NORM_PARAM_AXES, 1, 1, 0, axes),
		mk_sparam_f32(QNN_OP_LAYER_NORM_PARAM_EPSILON, 1e-6f),
	};
	Qnn_Tensor_t ins[3] = {c->T[in_id], tg, tb};
	add_node(c, QNN_OP_LAYER_NORM, p, 2, ins, 3, out_id);
	return out_id;
}

static uint32_t op_simple_gate(struct dn_ctx *c, uint32_t in_id)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	uint32_t half = d[3] / 2u;
	uint32_t lo = create_act(c, d[1], d[2], half, QNN_TENSOR_TYPE_NATIVE, NULL);
	uint32_t hi = create_act(c, d[1], d[2], half, QNN_TENSOR_TYPE_NATIVE, NULL);
	uint32_t sidx[1] = {half};
	Qnn_Param_t p[2] = {
		mk_sparam_u32(QNN_OP_SPLIT_PARAM_AXIS, 3),
		mk_tparam_u32(c, QNN_OP_SPLIT_PARAM_SPLIT_INDEX, 1, 1, 0, sidx),
	};
	Qnn_Tensor_t outs[2] = {c->T[lo], c->T[hi]};
	add_node_multi(c, QNN_OP_SPLIT, p, 2, &c->T[in_id], 1, outs, 2);

	uint32_t prod = create_act(c, d[1], d[2], half, QNN_TENSOR_TYPE_NATIVE, NULL);
	Qnn_Tensor_t mins[2] = {c->T[lo], c->T[hi]};
	add_node(c, QNN_OP_ELEMENT_WISE_MULTIPLY, NULL, 0, mins, 2, prod);
	return prod;
}

static uint32_t op_reduce_mean_hw(struct dn_ctx *c, uint32_t in_id)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	uint32_t out_id = create_act(c, 1, 1, d[3], QNN_TENSOR_TYPE_NATIVE, NULL);
	uint32_t axes[2] = {1, 2};
	Qnn_Param_t p[2] = {
		mk_tparam_u32(c, QNN_OP_REDUCE_MEAN_PARAM_AXES, 1, 2, 0, axes),
		mk_sparam_bool(QNN_OP_REDUCE_MEAN_PARAM_KEEP_DIMS, 1),
	};
	add_node(c, QNN_OP_REDUCE_MEAN, p, 2, &c->T[in_id], 1, out_id);
	return out_id;
}

static uint32_t op_mul(struct dn_ctx *c, uint32_t a_id, uint32_t b_id)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[a_id].v1.dimensions;
	uint32_t out_id = create_act(c, d[1], d[2], d[3], QNN_TENSOR_TYPE_NATIVE, NULL);
	Qnn_Tensor_t ins[2] = {c->T[a_id], c->T[b_id]};
	add_node(c, QNN_OP_ELEMENT_WISE_MULTIPLY, NULL, 0, ins, 2, out_id);
	return out_id;
}

static uint32_t op_add(struct dn_ctx *c, uint32_t a_id, uint32_t b_id,
		       Qnn_TensorType_t out_type, const char *out_name)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[a_id].v1.dimensions;
	uint32_t out_id = create_act(c, d[1], d[2], d[3], out_type, out_name);
	Qnn_Tensor_t ins[2] = {c->T[a_id], c->T[b_id]};
	add_node(c, QNN_OP_ELEMENT_WISE_ADD, NULL, 0, ins, 2, out_id);
	return out_id;
}

static uint32_t op_d2s(struct dn_ctx *c, uint32_t in_id, uint32_t bs)
{
	if (c->err)
		return 0;
	uint32_t *d = c->T[in_id].v1.dimensions;
	uint32_t out_id = create_act(c, d[1] * bs, d[2] * bs, d[3] / (bs * bs),
				     QNN_TENSOR_TYPE_NATIVE, NULL);
	uint32_t bsv[2] = {bs, bs};
	Qnn_Param_t p[2] = {
		mk_tparam_u32(c, QNN_OP_DEPTH_TO_SPACE_PARAM_BLOCK_SIZE, 1, 2, 0, bsv),
		mk_sparam_u32(QNN_OP_DEPTH_TO_SPACE_PARAM_MODE, QNN_OP_DEPTH_TO_SPACE_MODE_CRD),
	};
	add_node(c, QNN_OP_DEPTH_TO_SPACE, p, 2, &c->T[in_id], 1, out_id);
	return out_id;
}

static uint32_t build_nafblock(struct dn_ctx *c, uint32_t inp_id, uint32_t ch)
{
	uint32_t x = op_layernorm(c, inp_id, ch);
	x = op_conv(c, x, ch, 2u * ch, 1, 1, 1, 0, 1, 1);
	x = op_conv(c, x, 2u * ch, 2u * ch, 3, 3, 1, 1, 2u * ch, 1);
	x = op_simple_gate(c, x);
	uint32_t pool = op_reduce_mean_hw(c, x);
	uint32_t att = op_conv(c, pool, ch, ch, 1, 1, 1, 0, 1, 1);
	x = op_mul(c, x, att);
	x = op_conv(c, x, ch, ch, 1, 1, 1, 0, 1, 1);
	uint32_t y = op_add(c, inp_id, x, QNN_TENSOR_TYPE_NATIVE, NULL);

	uint32_t h = op_layernorm(c, y, ch);
	h = op_conv(c, h, ch, 2u * ch, 1, 1, 1, 0, 1, 1);
	h = op_simple_gate(c, h);
	h = op_conv(c, h, ch, ch, 1, 1, 1, 0, 1, 1);
	return op_add(c, y, h, QNN_TENSOR_TYPE_NATIVE, NULL);
}

int denoise_graph_build(const QNN_INTERFACE_VER_TYPE *q, Qnn_GraphHandle_t graph,
			const uint8_t *weights, size_t weights_len,
			uint32_t tw, uint32_t th, struct denoise_build_result *out)
{
	if (!q || !graph || !weights || !out)
		return -EINVAL;
	if (tw < 64u || th < 64u || (tw % 16u) != 0 || (th % 16u) != 0 || tw > 1024u || th > 1024u)
		return -EINVAL;
	if (weights_len < sizeof(struct dn_header))
		return -EINVAL;

	struct dn_header hdr;
	memcpy(&hdr, weights, sizeof(hdr));
	if (memcmp(hdr.magic, DN_MAGIC, 8) != 0 || hdr.version != DN_VERSION || hdr.width != DN_WIDTH) {
		fprintf(stderr, "denoise-graph: invalid weight bundle header\n");
		return -EINVAL;
	}
	size_t expected_len = sizeof(struct dn_header) + (size_t)hdr.total_fp16_elems * 2u;
	if (weights_len != expected_len) {
		fprintf(stderr, "denoise-graph: weight size mismatch (%zu != %zu)\n",
			weights_len, expected_len);
		return -EINVAL;
	}

	struct denoise_arena *arena = calloc(1, sizeof(*arena));
	struct dn_ctx *c = calloc(1, sizeof(*c));
	if (!arena || !c) {
		free(arena);
		free(c);
		return -ENOMEM;
	}

	c->q = q;
	c->g = graph;
	c->a = arena;
	c->wdata = (const uint16_t *)(weights + sizeof(struct dn_header));
	c->wtotal = hdr.total_fp16_elems;

	uint32_t in_id = create_act(c, th, tw, 3, QNN_TENSOR_TYPE_APP_WRITE, "dn_in");
	uint32_t x = op_conv(c, in_id, 3, hdr.width, 3, 3, 1, 1, 1, 1);

	uint32_t encs[4] = {0, 0, 0, 0};
	uint32_t ch = hdr.width;
	for (uint32_t s = 0; s < 4 && !c->err; s++) {
		for (uint32_t b = 0; b < hdr.enc_blks[s] && !c->err; b++)
			x = build_nafblock(c, x, ch);
		encs[s] = x;
		x = op_conv(c, x, ch, 2u * ch, 2, 2, 2, 0, 1, 1);
		ch *= 2u;
	}

	for (uint32_t b = 0; b < hdr.mid_blks && !c->err; b++)
		x = build_nafblock(c, x, ch);

	for (uint32_t s = 0; s < 4 && !c->err; s++) {
		x = op_conv(c, x, ch, 2u * ch, 1, 1, 1, 0, 1, 0);
		x = op_d2s(c, x, 2);
		ch /= 2u;
		x = op_add(c, x, encs[3u - s], QNN_TENSOR_TYPE_NATIVE, NULL);
		for (uint32_t b = 0; b < hdr.dec_blks[s] && !c->err; b++)
			x = build_nafblock(c, x, ch);
	}

	x = op_conv(c, x, hdr.width, 3, 3, 3, 1, 1, 1, 1);
	uint32_t out_id = op_add(c, x, in_id, QNN_TENSOR_TYPE_APP_READ, "dn_out");

	if (!c->err && c->wpos != c->wtotal) {
		fprintf(stderr, "denoise-graph: consumed %zu != %zu fp16 weights\n",
			c->wpos, c->wtotal);
		c->err = -EINVAL;
	}

	int err = c->err;
	if (err) {
		denoise_arena_free(arena);
		free(c);
		return err;
	}

	out->tin = c->T[in_id];
	out->tout = c->T[out_id];
	out->arena = arena;
	out->conv_count = c->conv_count;
	free(c);
	return 0;
}
