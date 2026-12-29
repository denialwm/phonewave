#!/usr/bin/env python3
"""Export pretrained NAFNet-SIDD-width32 (.pth, MIT license) to a flat FP16
weight bundle for Phonewave's npud QNN HTP denoiser graph (denoise-graph.c).

Pure Python + NumPy (no PyTorch installation required).

Format ("DNAF32F1"):
  Header (64 bytes, little-endian):
    0..8   magic             "DNAF32F1"
    8..12  version           uint32 = 1
    12..16 width             uint32 = 32
    16..32 enc_blks[4]       uint32[4] = {2, 2, 4, 8}
    32..36 mid_blks          uint32 = 12
    36..52 dec_blks[4]       uint32[4] = {2, 2, 2, 2}
    52..56 total_fp16_elems  uint32 (exact float16 element count in payload)
    56..64 reserved          uint32[2] = {0, 0}

  Payload (starts at byte 64, raw IEEE 754 float16 in NHWC/HWIO QNN layout):
    - intro.weight [3, 3, 3, 32], intro.bias [32]
    - For s in 0..4 (c = width << s):
        enc_blks[s] NAFBlocks (each 16 tensors, beta folded into conv3, gamma into conv5):
          norm1.w [c], norm1.b [c],
          conv1.w [1, 1, c, 2c], conv1.b [2c],
          conv2.w [3, 3, 1, 2c], conv2.b [2c],
          sca.1.w [1, 1, c, c], sca.1.b [c],
          conv3.w [1, 1, c, c], conv3.b [c],
          norm2.w [c], norm2.b [c],
          conv4.w [1, 1, c, 2c], conv4.b [2c],
          conv5.w [1, 1, c, c], conv5.b [c]
        downs[s].weight [2, 2, c, 2c], downs[s].bias [2c]
    - mid_blks NAFBlocks (c = width << 4 = 512)
    - For s in 0..4 (c_in = 512 >> s, c_out = c_in >> 1):
        ups[s].0.weight [1, 1, c_in, 2*c_in] (no bias)
        dec_blks[s] NAFBlocks (c = c_out)
    - ending.weight [3, 3, 32, 3], ending.bias [3]
"""
from __future__ import annotations

import argparse
from collections import OrderedDict
import hashlib
import io
import os
import pickle
import struct
import sys
import zipfile
import numpy as np

MAGIC = b"DNAF32F1"
VERSION = 1
WIDTH = 32
ENC_BLKS = (2, 2, 4, 8)
MID_BLKS = 12
DEC_BLKS = (2, 2, 2, 2)
EXPECTED_SHA256 = "89c70e808d1783b6c07911306e106aaf0d4f7f3da8c61078b99ff7f8929a26f4"


class _DummyStorage:
    pass


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def load_pth_params(path: str) -> dict[str, np.ndarray]:
    zf = zipfile.ZipFile(path, "r")
    prefix = zf.namelist()[0].split("/")[0]
    storages: dict[str, np.ndarray] = {}

    class _Unpickler(pickle.Unpickler):
        def persistent_load(self, pid):
            _, _cls, key, _loc, _size = pid
            if key not in storages:
                raw = zf.read(f"{prefix}/data/{key}")
                storages[key] = np.frombuffer(raw, dtype=np.float32)
            return storages[key]

        def find_class(self, mod: str, name: str):
            if mod == "torch._utils" and name == "_rebuild_tensor_v2":
                def rebuild(storage, offset, shape, stride, req_grad, hooks):
                    arr = storage[offset:]
                    if len(shape) == 0:
                        return arr[:1].reshape(()).copy()
                    n = int(np.prod(shape))
                    # Verify contiguous C-order stride
                    expected = []
                    acc = 1
                    for dim in reversed(shape):
                        expected.append(acc)
                        acc *= dim
                    expected.reverse()
                    if tuple(stride) == tuple(expected):
                        return arr[:n].reshape(shape).copy()
                    # Non-contiguous fallback
                    itemsize = arr.strides[0]
                    return np.lib.stride_tricks.as_strided(
                        arr,
                        shape=shape,
                        strides=tuple(s * itemsize for s in stride),
                    ).copy()

                return rebuild
            if mod == "torch" and name.endswith("Storage"):
                return _DummyStorage
            if mod == "collections" and name == "OrderedDict":
                return OrderedDict
            return super().find_class(mod, name)

    data = _Unpickler(io.BytesIO(zf.read(f"{prefix}/data.pkl"))).load()
    zf.close()
    params = data["params"] if isinstance(data, dict) and "params" in data else data
    return dict(params)


def conv_oihw_to_hwio(w: np.ndarray) -> np.ndarray:
    """Transpose PyTorch [OC, IC/group, KH, KW] -> QNN [KH, KW, IC/group, OC]."""
    assert w.ndim == 4, f"expected 4D conv weight, got {w.shape}"
    return np.ascontiguousarray(w.transpose(2, 3, 1, 0))


def collect_tensors(params: dict[str, np.ndarray]) -> list[tuple[str, np.ndarray]]:
    out: list[tuple[str, np.ndarray]] = []
    used: set[str] = set()

    def take(key: str, expected_shape: tuple[int, ...]) -> np.ndarray:
        if key not in params:
            raise KeyError(f"missing checkpoint parameter: {key}")
        arr = params[key]
        if tuple(arr.shape) != expected_shape:
            raise ValueError(f"{key}: expected shape {expected_shape}, got {arr.shape}")
        used.add(key)
        return arr

    def emit_conv(prefix: str, oc: int, ic: int, kh: int, kw: int, group: int = 1, bias: bool = True):
        w = take(f"{prefix}.weight", (oc, ic // group, kh, kw))
        out.append((f"{prefix}.weight", conv_oihw_to_hwio(w)))
        if bias:
            b = take(f"{prefix}.bias", (oc,))
            out.append((f"{prefix}.bias", b))

    def emit_block(prefix: str, c: int):
        beta = take(f"{prefix}.beta", (1, c, 1, 1)).reshape(c)
        gamma = take(f"{prefix}.gamma", (1, c, 1, 1)).reshape(c)

        out.append((f"{prefix}.norm1.weight", take(f"{prefix}.norm1.weight", (c,))))
        out.append((f"{prefix}.norm1.bias", take(f"{prefix}.norm1.bias", (c,))))

        emit_conv(f"{prefix}.conv1", 2 * c, c, 1, 1)
        emit_conv(f"{prefix}.conv2", 2 * c, 2 * c, 3, 3, group=2 * c)
        emit_conv(f"{prefix}.sca.1", c, c, 1, 1)

        w3 = take(f"{prefix}.conv3.weight", (c, c, 1, 1)) * beta.reshape(c, 1, 1, 1)
        b3 = take(f"{prefix}.conv3.bias", (c,)) * beta
        out.append((f"{prefix}.conv3.weight", conv_oihw_to_hwio(w3)))
        out.append((f"{prefix}.conv3.bias", b3))

        out.append((f"{prefix}.norm2.weight", take(f"{prefix}.norm2.weight", (c,))))
        out.append((f"{prefix}.norm2.bias", take(f"{prefix}.norm2.bias", (c,))))

        emit_conv(f"{prefix}.conv4", 2 * c, c, 1, 1)

        w5 = take(f"{prefix}.conv5.weight", (c, c, 1, 1)) * gamma.reshape(c, 1, 1, 1)
        b5 = take(f"{prefix}.conv5.bias", (c,)) * gamma
        out.append((f"{prefix}.conv5.weight", conv_oihw_to_hwio(w5)))
        out.append((f"{prefix}.conv5.bias", b5))

    emit_conv("intro", WIDTH, 3, 3, 3)

    c = WIDTH
    for s, nblk in enumerate(ENC_BLKS):
        for b in range(nblk):
            emit_block(f"encoders.{s}.{b}", c)
        emit_conv(f"downs.{s}", 2 * c, c, 2, 2)
        c *= 2

    for b in range(MID_BLKS):
        emit_block(f"middle_blks.{b}", c)

    for s, nblk in enumerate(DEC_BLKS):
        emit_conv(f"ups.{s}.0", 2 * c, c, 1, 1, bias=False)
        c //= 2
        for b in range(nblk):
            emit_block(f"decoders.{s}.{b}", c)

    emit_conv("ending", 3, WIDTH, 3, 3)

    unused = sorted(set(params.keys()) - used)
    if unused:
        raise RuntimeError(f"unconsumed checkpoint keys: {unused}")

    return out


def export_bundle(pth_path: str, out_path: str, skip_sha: bool = False) -> None:
    if not skip_sha:
        digest = sha256_file(pth_path)
        if digest != EXPECTED_SHA256:
            raise RuntimeError(
                f"SHA-256 mismatch for {pth_path}:\n"
                f"  got:      {digest}\n"
                f"  expected: {EXPECTED_SHA256}"
            )

    params = load_pth_params(pth_path)
    tensors = collect_tensors(params)

    chunks: list[np.ndarray] = []
    max_abs = 0.0
    for name, arr in tensors:
        arr_f32 = np.ascontiguousarray(arr, dtype=np.float32)
        if not np.all(np.isfinite(arr_f32)):
            raise ValueError(f"non-finite value in {name}")
        cur_max = float(np.max(np.abs(arr_f32)))
        if cur_max > max_abs:
            max_abs = cur_max
        arr_f16 = arr_f32.astype(np.float16)
        if not np.all(np.isfinite(arr_f16)):
            raise ValueError(f"FP16 overflow in {name} (max_abs={cur_max})")
        chunks.append(arr_f16.reshape(-1))

    flat = np.concatenate(chunks)
    total_elems = int(flat.size)

    header = struct.pack(
        "<8sII4II4IIII",
        MAGIC,
        VERSION,
        WIDTH,
        *ENC_BLKS,
        MID_BLKS,
        *DEC_BLKS,
        total_elems,
        0,
        0,
    )
    assert len(header) == 64

    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    tmp_path = out_path + ".tmp"
    with open(tmp_path, "wb") as f:
        f.write(header)
        f.write(flat.tobytes())
    os.replace(tmp_path, out_path)

    total_bytes = 64 + total_elems * 2
    print(
        f"exported {len(tensors)} tensors ({total_elems:,} fp16 elems, "
        f"{total_bytes / 1048576.0:.2f} MiB, max|w|={max_abs:.4f}) -> {out_path}"
    )


def _conv2d_nhwc(x: np.ndarray, w_hwio: np.ndarray, b: np.ndarray | None, stride: int = 1, pad: int = 0, group: int = 1) -> np.ndarray:
    """Reference NHWC Conv2d matching QNN Conv2d layout [H, W, C] and [KH, KW, IC/g, OC]."""
    H, W, IC = x.shape
    KH, KW, _, OC = w_hwio.shape
    dtype = x.dtype
    if pad > 0:
        x = np.pad(x, ((pad, pad), (pad, pad), (0, 0)), mode="constant")
    OH = (x.shape[0] - KH) // stride + 1
    OW = (x.shape[1] - KW) // stride + 1
    if group == IC and group == OC:
        # Depthwise: accumulate in float32 like HTP FP16 MACs, cast back to dtype
        acc = np.zeros((OH, OW, OC), dtype=np.float32)
        for dy in range(KH):
            for dx in range(KW):
                acc += x[dy:dy + OH * stride:stride, dx:dx + OW * stride:stride, :].astype(np.float32) * w_hwio[dy, dx, 0, :].astype(np.float32)
    elif KH == 1 and KW == 1 and stride == 1 and group == 1:
        acc = x.reshape(-1, IC).astype(np.float32) @ w_hwio[0, 0].astype(np.float32)
        acc = acc.reshape(OH, OW, OC)
    else:
        assert group == 1
        acc = np.zeros((OH, OW, OC), dtype=np.float32)
        for dy in range(KH):
            for dx in range(KW):
                patch = x[dy:dy + OH * stride:stride, dx:dx + OW * stride:stride, :]
                acc += (patch.reshape(-1, IC).astype(np.float32) @ w_hwio[dy, dx].astype(np.float32)).reshape(OH, OW, OC)
    if b is not None:
        acc += b.astype(np.float32)
    return acc.astype(dtype)


def _layer_norm_nhwc(x: np.ndarray, gamma: np.ndarray, beta: np.ndarray, eps: float = 1e-6) -> np.ndarray:
    xf = x.astype(np.float32)
    mu = xf.mean(axis=-1, keepdims=True)
    var = ((xf - mu) ** 2).mean(axis=-1, keepdims=True)
    y = (xf - mu) / np.sqrt(var + eps)
    y = y * gamma.astype(np.float32) + beta.astype(np.float32)
    return y.astype(x.dtype)


def _depth_to_space_crd(x: np.ndarray, bs: int = 2) -> np.ndarray:
    """QNN DepthToSpace CRD: [H, W, C_out * bs * bs] -> [H*bs, W*bs, C_out]."""
    H, W, C = x.shape
    c_out = C // (bs * bs)
    # CRD channel order: c_out * (bs*bs) + ry * bs + rx
    t = x.reshape(H, W, c_out, bs, bs)
    t = t.transpose(0, 3, 1, 4, 2)
    return t.reshape(H * bs, W * bs, c_out)


def run_bundle_reference(bin_path: str, img_hwc_f32: np.ndarray, as_fp16: bool = True) -> np.ndarray:
    with open(bin_path, "rb") as f:
        header = f.read(64)
        payload = np.frombuffer(f.read(), dtype=np.float16)

    magic, ver, width, e0, e1, e2, e3, mid, d0, d1, d2, d3, total_elems, _, _ = struct.unpack(
        "<8sII4II4IIII", header
    )
    assert magic == MAGIC and ver == VERSION
    assert payload.size == total_elems

    pos = 0
    dtype = np.float16 if as_fp16 else np.float32

    def read_t(shape: tuple[int, ...]) -> np.ndarray:
        nonlocal pos
        n = int(np.prod(shape))
        t = payload[pos:pos + n].reshape(shape).astype(dtype)
        pos += n
        return t

    def run_block(x: np.ndarray, c: int) -> np.ndarray:
        nw1 = read_t((c,))
        nb1 = read_t((c,))
        w1 = read_t((1, 1, c, 2 * c))
        b1 = read_t((2 * c,))
        w2 = read_t((3, 3, 1, 2 * c))
        b2 = read_t((2 * c,))
        ws = read_t((1, 1, c, c))
        bs = read_t((c,))
        w3 = read_t((1, 1, c, c))
        b3 = read_t((c,))
        nw2 = read_t((c,))
        nb2 = read_t((c,))
        w4 = read_t((1, 1, c, 2 * c))
        b4 = read_t((2 * c,))
        w5 = read_t((1, 1, c, c))
        b5 = read_t((c,))

        h = _layer_norm_nhwc(x, nw1, nb1)
        h = _conv2d_nhwc(h, w1, b1)
        h = _conv2d_nhwc(h, w2, b2, pad=1, group=2 * c)
        h = (h[:, :, :c].astype(np.float32) * h[:, :, c:].astype(np.float32)).astype(dtype)
        pool = h.astype(np.float32).mean(axis=(0, 1), keepdims=True).astype(dtype)
        att = _conv2d_nhwc(pool, ws, bs)
        h = (h.astype(np.float32) * att.astype(np.float32)).astype(dtype)
        h = _conv2d_nhwc(h, w3, b3)
        y = (x.astype(np.float32) + h.astype(np.float32)).astype(dtype)

        h2 = _layer_norm_nhwc(y, nw2, nb2)
        h2 = _conv2d_nhwc(h2, w4, b4)
        h2 = (h2[:, :, :c].astype(np.float32) * h2[:, :, c:].astype(np.float32)).astype(dtype)
        h2 = _conv2d_nhwc(h2, w5, b5)
        return (y.astype(np.float32) + h2.astype(np.float32)).astype(dtype)

    inp = img_hwc_f32.astype(dtype)
    w_intro = read_t((3, 3, 3, width))
    b_intro = read_t((width,))
    x = _conv2d_nhwc(inp, w_intro, b_intro, pad=1)

    encs = []
    c = width
    for nblk in (e0, e1, e2, e3):
        for _ in range(nblk):
            x = run_block(x, c)
        encs.append(x)
        wd = read_t((2, 2, c, 2 * c))
        bd = read_t((2 * c,))
        x = _conv2d_nhwc(x, wd, bd, stride=2, pad=0)
        c *= 2

    for _ in range(mid):
        x = run_block(x, c)

    for nblk, skip in zip((d0, d1, d2, d3), reversed(encs)):
        wu = read_t((1, 1, c, 2 * c))
        x = _conv2d_nhwc(x, wu, None)
        x = _depth_to_space_crd(x, 2)
        c //= 2
        x = (x.astype(np.float32) + skip.astype(np.float32)).astype(dtype)
        for _ in range(nblk):
            x = run_block(x, c)

    w_end = read_t((3, 3, width, 3))
    b_end = read_t((3,))
    x = _conv2d_nhwc(x, w_end, b_end, pad=1)
    out = (x.astype(np.float32) + inp.astype(np.float32)).astype(dtype)
    assert pos == total_elems, f"consumed {pos} != {total_elems}"
    return out.astype(np.float32)


def run_pth_fp32_reference(pth_path: str, img_hwc_f32: np.ndarray) -> np.ndarray:
    """Direct unfolded FP32 forward pass from the raw .pth checkpoint."""
    p = load_pth_params(pth_path)

    def conv(x, key, stride=1, pad=0, group=1, bias=True):
        w = conv_oihw_to_hwio(p[f"{key}.weight"])
        b = p[f"{key}.bias"] if bias else None
        return _conv2d_nhwc(x, w, b, stride=stride, pad=pad, group=group)

    def block(x, pref, c):
        h = _layer_norm_nhwc(x, p[f"{pref}.norm1.weight"], p[f"{pref}.norm1.bias"])
        h = conv(h, f"{pref}.conv1")
        h = conv(h, f"{pref}.conv2", pad=1, group=2 * c)
        h = h[:, :, :c] * h[:, :, c:]
        pool = h.mean(axis=(0, 1), keepdims=True)
        h = h * conv(pool, f"{pref}.sca.1")
        h = conv(h, f"{pref}.conv3")
        y = x + h * p[f"{pref}.beta"].reshape(1, 1, c)
        h2 = _layer_norm_nhwc(y, p[f"{pref}.norm2.weight"], p[f"{pref}.norm2.bias"])
        h2 = conv(h2, f"{pref}.conv4")
        h2 = h2[:, :, :c] * h2[:, :, c:]
        h2 = conv(h2, f"{pref}.conv5")
        return y + h2 * p[f"{pref}.gamma"].reshape(1, 1, c)

    x = conv(img_hwc_f32, "intro", pad=1)
    encs = []
    c = WIDTH
    for s, nblk in enumerate(ENC_BLKS):
        for b in range(nblk):
            x = block(x, f"encoders.{s}.{b}", c)
        encs.append(x)
        x = conv(x, f"downs.{s}", stride=2, pad=0)
        c *= 2
    for b in range(MID_BLKS):
        x = block(x, f"middle_blks.{b}", c)
    for s, (nblk, skip) in enumerate(zip(DEC_BLKS, reversed(encs))):
        x = conv(x, f"ups.{s}.0", bias=False)
        x = _depth_to_space_crd(x, 2)
        c //= 2
        x = x + skip
        for b in range(nblk):
            x = block(x, f"decoders.{s}.{b}", c)
    x = conv(x, "ending", pad=1)
    return x + img_hwc_f32


def verify(pth_path: str, bin_path: str) -> None:
    rng = np.random.default_rng(42)
    # 64x64 synthetic noisy gradient + texture patch in [0, 1]
    yy, xx = np.mgrid[0:64, 0:64].astype(np.float32) / 63.0
    clean = np.stack([0.15 + 0.6 * xx, 0.20 + 0.5 * yy, 0.25 + 0.4 * (1.0 - xx)], axis=-1)
    noisy = np.clip(clean + rng.normal(0.0, 0.08, size=clean.shape).astype(np.float32), 0.0, 1.0)

    ref_f32 = run_pth_fp32_reference(pth_path, noisy)
    got_f16 = run_bundle_reference(bin_path, noisy, as_fp16=True)

    diff_255 = np.abs(ref_f32 - got_f16) * 255.0
    mean_diff = float(diff_255.mean())
    max_diff = float(diff_255.max())
    in_rmse = float(np.sqrt(np.mean((noisy - clean) ** 2)) * 255.0)
    out_rmse = float(np.sqrt(np.mean((np.clip(got_f16, 0.0, 1.0) - clean) ** 2)) * 255.0)
    print(
        f"verify (64x64): FP32 vs exported FP16 diff (0..255): "
        f"mean={mean_diff:.4f}, max={max_diff:.4f}; "
        f"noise RMSE {in_rmse:.2f} -> {out_rmse:.2f}"
    )
    if max_diff > 0.25 or not np.all(np.isfinite(got_f16)):
        raise RuntimeError(f"verification failed: max_diff={max_diff}")


def main() -> int:
    ap = argparse.ArgumentParser(description="Export NAFNet-SIDD-width32 .pth to npud FP16 bundle")
    ap.add_argument(
        "--in",
        dest="inp",
        default=os.path.expanduser("~/.cache/phonewave/npud/NAFNet-SIDD-width32.pth"),
        help="Input NAFNet-SIDD-width32.pth checkpoint",
    )
    ap.add_argument(
        "--out",
        dest="out",
        default=os.path.expanduser("~/.cache/phonewave/npud/denoise_nafnet32_fp16.bin"),
        help="Output DNAF32F1 FP16 weight bundle",
    )
    ap.add_argument("--skip-sha", action="store_true", help="Skip SHA-256 verification of input .pth")
    ap.add_argument("--verify", action="store_true", help="Run FP32 vs exported FP16 parity check")
    args = ap.parse_args()

    export_bundle(args.inp, args.out, skip_sha=args.skip_sha)
    if args.verify:
        verify(args.inp, args.out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
