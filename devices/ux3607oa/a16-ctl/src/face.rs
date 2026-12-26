use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tract_onnx::prelude::*;

use crate::sys::{glob_dir, read_text, run_capture};

const MEDIA_DEV: &str = "/dev/media0";
const IR_FLASH: &str = "/sys/class/leds/ir:flash/brightness";
const CRED_DIR: &str = "/var/lib/a16-face";
const MODEL_DIR: &str = "/var/lib/a16-face/models";
const SYS_MODEL_DIR: &str = "/usr/lib/a16/models";
const YUNET_FILE: &str = "face_detection_yunet_2023mar.onnx";
const SFACE_FILE: &str = "face_recognition_sface_2021dec.onnx";
const YUNET_URL: &str = "https://github.com/opencv/opencv_zoo/raw/main/models/face_detection_yunet/face_detection_yunet_2023mar.onnx";
const SFACE_URL: &str = "https://github.com/opencv/opencv_zoo/raw/main/models/face_recognition_sface/face_recognition_sface_2021dec.onnx";
const YUNET_SHA256: &str = "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4";
const SFACE_SHA256: &str = "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79";
const PAM_HELPER: &str = "/usr/lib/a16/a16-face-pam-helper";
const MEDIA_READY: &str = "/run/a16-face-media-ready";

const WIDTH: usize = 560;
const HEIGHT: usize = 360;
const PAD_W: usize = 640; // YuNet 2023mar ONNX native graph shape
const PAD_H: usize = 640;

// Standard ArcFace / OpenCV SFace 112x112 5-point reference landmarks
const SFACE_REF: [(f64, f64); 5] = [
    (38.2946, 51.6963),
    (73.5318, 51.5014),
    (56.0252, 71.7366),
    (41.5493, 92.3655),
    (70.7299, 92.2041),
];

#[derive(Serialize, Deserialize)]
struct SealedFace {
    version: u32,
    backend: String,
    user: String,
    embeddings: Vec<Vec<f32>>,
}

type Plan = SimplePlan<TypedFact, Box<dyn TypedOp>, Graph<TypedFact, Box<dyn TypedOp>>>;

struct FaceModels {
    yunet: Plan,
    sface: Plan,
}

#[derive(Clone, Debug)]
struct FaceDet {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    score: f32,
    kps: [(f32, f32); 5],
}

fn cred_path(user: &str) -> String {
    let safe: String = user
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    format!("{}/{}.cred", CRED_DIR, safe)
}

fn set_ir_flash(level: u32) {
    let _ = fs::write(IR_FLASH, level.to_string());
}

fn resolve_video_dev() -> String {
    let (_, out, _) = run_capture("media-ctl", &["-d", MEDIA_DEV, "-e", "msm_vfe1_video0"]);
    if out.starts_with("/dev/video") {
        out
    } else {
        "/dev/video4".to_string()
    }
}

fn resolve_hm1092_entity() -> String {
    for d in glob_dir("/sys/class/video4linux", "v4l-subdev") {
        if let Some(name) = read_text(d.join("name")) {
            if name.starts_with("hm1092 ") {
                return name;
            }
        }
    }
    "hm1092 26-0024".to_string()
}

fn setup_pipeline(force: bool) -> String {
    let vdev = resolve_video_dev();
    if !force && Path::new(MEDIA_READY).exists() {
        return vdev;
    }
    let hm = resolve_hm1092_entity();
    let links = "\"msm_csiphy0\":1->\"msm_csid0\":0[0], \
                 \"msm_csiphy0\":1->\"msm_csid3\":0[0], \
                 \"msm_csiphy0\":1->\"msm_csid4\":0[0], \
                 \"msm_csiphy0\":1->\"msm_csid1\":0[1], \
                 \"msm_csid1\":1->\"msm_vfe1_rdi0\":0[1]";
    let fmts = format!(
        "\"{hm}\":0[fmt:Y10_1X10/{WIDTH}x{HEIGHT}], \
         \"msm_csiphy0\":0[fmt:Y10_1X10/{WIDTH}x{HEIGHT}], \
         \"msm_csid1\":0[fmt:Y10_1X10/{WIDTH}x{HEIGHT}], \
         \"msm_vfe1_rdi0\":0[fmt:Y10_1X10/{WIDTH}x{HEIGHT}]"
    );
    let st = Command::new("media-ctl")
        .args(["-d", MEDIA_DEV, "-l", links, "-V", &fmts])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if st.map(|s| s.success()).unwrap_or(false) {
        let _ = fs::write(MEDIA_READY, "");
    }
    vdev
}

fn capture_y10p_frame(vdev: &str, flash_level: u32, count: usize) -> Option<(Vec<u8>, usize)> {
    let tmp = format!("/tmp/a16ir_{}_{}.raw", std::process::id(), flash_level);
    set_ir_flash(flash_level);
    if flash_level > 0 {
        thread::sleep(Duration::from_millis(30));
    }
    let fmt = format!("--set-fmt-video=width={},height={},pixelformat=Y10P", WIDTH, HEIGHT);
    let cnt = format!("--stream-count={}", count);
    let to = format!("--stream-to={}", tmp);
    let st = Command::new("v4l2-ctl")
        .args(["-d", vdev, &fmt, "--stream-mmap=4", &cnt, &to])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    set_ir_flash(0);

    let ok = st.map(|s| s.success()).unwrap_or(false);
    let data = if ok { fs::read(&tmp).ok() } else { None };
    let _ = fs::remove_file(&tmp);

    let data = data?;
    if count == 0 || data.len() < count {
        return None;
    }
    let frame_size = data.len() / count;
    if frame_size < (WIDTH * HEIGHT * 5 / 4) {
        return None;
    }
    let stride = frame_size / HEIGHT;
    Some((data[data.len() - frame_size..].to_vec(), stride))
}

fn unpack_y10p(frame: &[u8], stride: usize) -> Vec<u8> {
    let mut out = vec![0u8; WIDTH * HEIGHT];
    let groups = WIDTH / 4;
    for y in 0..HEIGHT {
        let row = &frame[y * stride..];
        let dst = &mut out[y * WIDTH..(y + 1) * WIDTH];
        for g in 0..groups {
            let s = g * 5;
            let d = g * 4;
            dst[d] = row[s];
            dst[d + 1] = row[s + 1];
            dst[d + 2] = row[s + 2];
            dst[d + 3] = row[s + 3];
        }
    }
    out
}

/// Fast 8x8 tile CLAHE (clip_limit = 2.5) matching OpenCV createCLAHE(2.5, (8,8))
fn clahe_8x8(img: &[u8], w: usize, h: usize, clip_limit: f32) -> Vec<u8> {
    const GX: usize = 8;
    const GY: usize = 8;
    let tw = (w + GX - 1) / GX;
    let th = (h + GY - 1) / GY;
    let mut luts = vec![[0u8; 256]; GX * GY];

    for ty in 0..GY {
        let y0 = ty * th;
        let y1 = ((ty + 1) * th).min(h);
        for tx in 0..GX {
            let x0 = tx * tw;
            let x1 = ((tx + 1) * tw).min(w);
            let mut hist = [0u32; 256];
            let mut total = 0u32;
            for y in y0..y1 {
                let row = &img[y * w..];
                for x in x0..x1 {
                    hist[row[x] as usize] += 1;
                    total += 1;
                }
            }
            if total == 0 {
                continue;
            }
            let limit = ((clip_limit * total as f32) / 256.0).max(1.0) as u32;
            let mut excess = 0u32;
            for c in &mut hist {
                if *c > limit {
                    excess += *c - limit;
                    *c = limit;
                }
            }
            let add = excess / 256;
            let rem = (excess % 256) as usize;
            for (i, c) in hist.iter_mut().enumerate() {
                *c += add + if i < rem { 1 } else { 0 };
            }
            let mut cdf = 0u32;
            let lut = &mut luts[ty * GX + tx];
            for i in 0..256 {
                cdf += hist[i];
                lut[i] = ((cdf as f32 * 255.0 / total as f32).round()).clamp(0.0, 255.0) as u8;
            }
        }
    }

    let mut out = vec![0u8; w * h];
    for y in 0..h {
        let fy = (y as f32 + 0.5) / th as f32 - 0.5;
        let ty0 = (fy.floor() as isize).clamp(0, (GY - 1) as isize) as usize;
        let ty1 = (ty0 + 1).min(GY - 1);
        let wy = (fy - ty0 as f32).clamp(0.0, 1.0);
        for x in 0..w {
            let fx = (x as f32 + 0.5) / tw as f32 - 0.5;
            let tx0 = (fx.floor() as isize).clamp(0, (GX - 1) as isize) as usize;
            let tx1 = (tx0 + 1).min(GX - 1);
            let wx = (fx - tx0 as f32).clamp(0.0, 1.0);
            let v = img[y * w + x] as usize;
            let v00 = luts[ty0 * GX + tx0][v] as f32;
            let v10 = luts[ty0 * GX + tx1][v] as f32;
            let v01 = luts[ty1 * GX + tx0][v] as f32;
            let v11 = luts[ty1 * GX + tx1][v] as f32;
            let top = v00 + (v10 - v00) * wx;
            let bot = v01 + (v11 - v01) * wx;
            out[y * w + x] = (top + (bot - top) * wy).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn capture_active_ir(vdev: &mut String) -> Option<(Vec<u8>, Vec<u8>, f32, f32)> {
    let mut dark = capture_y10p_frame(vdev, 0, 1);
    if dark.is_none() {
        *vdev = setup_pipeline(true);
        dark = capture_y10p_frame(vdev, 0, 1);
    }
    let (dark_raw, sd) = dark?;
    let (lit_raw, sl) = capture_y10p_frame(vdev, 96, 2)?;

    let dark_u8 = unpack_y10p(&dark_raw, sd);
    let lit_u8 = unpack_y10p(&lit_raw, sl);
    let mut diff = vec![0u8; WIDTH * HEIGHT];
    let mut sum_d = 0u64;
    let mut sum_l = 0u64;
    for i in 0..diff.len() {
        sum_d += dark_u8[i] as u64;
        sum_l += lit_u8[i] as u64;
        diff[i] = lit_u8[i].saturating_sub(dark_u8[i]);
    }
    let enhanced = clahe_8x8(&diff, WIDTH, HEIGHT, 2.5);
    let n = (WIDTH * HEIGHT) as f32;
    Some((diff, enhanced, sum_d as f32 / n, sum_l as f32 / n))
}

fn resolve_model_path(file: &str) -> Result<String, String> {
    for dir in [MODEL_DIR, SYS_MODEL_DIR] {
        let p = format!("{}/{}", dir, file);
        if Path::new(&p).is_file() {
            return Ok(p);
        }
    }
    Err(format!(
        "missing {} in {} (run: sudo a16-ctl face fetch-models)",
        file, MODEL_DIR
    ))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let data = fs::read(path).map_err(|e| format!("read {}: {}", path.display(), e))?;
    let hash = Sha256::digest(&data);
    Ok(hash.iter().map(|b| format!("{:02x}", b)).collect())
}

fn fetch_one_model(file: &str, url: &str, expected_sha256: &str) -> Result<(), String> {
    let _ = fs::create_dir_all(MODEL_DIR);
    let _ = fs::set_permissions(MODEL_DIR, fs::Permissions::from_mode(0o755));
    let dest = Path::new(MODEL_DIR).join(file);
    if dest.is_file() && sha256_file(&dest).ok().as_deref() == Some(expected_sha256) {
        println!("OK (cached): {}", dest.display());
        return Ok(());
    }
    let tmp = Path::new(MODEL_DIR).join(format!("{}.tmp", file));
    println!("Downloading {} ...", file);
    let status = Command::new("curl")
        .args(["-fsSL", "-o", &tmp.to_string_lossy(), url])
        .status()
        .map_err(|e| format!("curl spawn failed: {}", e))?;
    if !status.success() {
        let _ = fs::remove_file(&tmp);
        return Err(format!("download failed for {}", url));
    }
    let got = sha256_file(&tmp)?;
    if got != expected_sha256 {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            file, expected_sha256, got
        ));
    }
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
    fs::rename(&tmp, &dest).map_err(|e| format!("rename {}: {}", dest.display(), e))?;
    println!("Verified and installed: {}", dest.display());
    Ok(())
}

fn face_fetch_models() -> i32 {
    for (file, url, sha) in [
        (YUNET_FILE, YUNET_URL, YUNET_SHA256),
        (SFACE_FILE, SFACE_URL, SFACE_SHA256),
    ] {
        if let Err(e) = fetch_one_model(file, url, sha) {
            eprintln!("face fetch-models: {}", e);
            return 1;
        }
    }
    0
}

fn load_models() -> Result<FaceModels, String> {
    let yunet_path = resolve_model_path(YUNET_FILE)?;
    let sface_path = resolve_model_path(SFACE_FILE)?;

    let mut yunet_m = tract_onnx::onnx()
        .model_for_path(&yunet_path)
        .map_err(|e| format!("YuNet load: {:#}", e))?;
    let _ = yunet_m.set_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), tvec!(1, 3, PAD_H, PAD_W)));
    let yunet = yunet_m
        .into_optimized()
        .map_err(|e| format!("YuNet opt: {:#}", e))?
        .into_runnable()
        .map_err(|e| format!("YuNet runnable: {:#}", e))?;

    let mut sface_m = tract_onnx::onnx()
        .model_for_path(&sface_path)
        .map_err(|e| format!("SFace load: {:#}", e))?;
    let _ = sface_m.set_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), tvec!(1, 3, 112, 112)));
    let sface = sface_m
        .into_optimized()
        .map_err(|e| format!("SFace opt: {:#}", e))?
        .into_runnable()
        .map_err(|e| format!("SFace runnable: {:#}", e))?;

    Ok(FaceModels { yunet, sface })
}

fn iou(a: &FaceDet, b: &FaceDet) -> f32 {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    let inter = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
    let union = a.w * a.h + b.w * b.h - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

fn detect_yunet(yunet: &Plan, enhanced: &[u8]) -> Result<Vec<FaceDet>, String> {
    // Build [1, 3, PAD_H, PAD_W] float32 (grayscale replicated across 3 channels)
    let plane = PAD_H * PAD_W;
    let mut input = vec![0.0f32; 3 * plane];
    for y in 0..HEIGHT {
        let src = &enhanced[y * WIDTH..(y + 1) * WIDTH];
        let row_off = y * PAD_W;
        for x in 0..WIDTH {
            let v = src[x] as f32;
            input[row_off + x] = v;
            input[plane + row_off + x] = v;
            input[2 * plane + row_off + x] = v;
        }
    }
    let tensor: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, PAD_H, PAD_W), input)
        .map_err(|e| e.to_string())?
        .into();

    let outputs = yunet.run(tvec!(tensor.into())).map_err(|e| format!("YuNet run: {}", e))?;
    if outputs.len() < 12 {
        return Err(format!("Expected 12 YuNet outputs, got {}", outputs.len()));
    }

    // Outputs ordered: cls_8, cls_16, cls_32, obj_8, obj_16, obj_32, bbox_8, bbox_16, bbox_32, kps_8, kps_16, kps_32
    let strides = [8usize, 16, 32];
    let mut dets = Vec::new();
    for (si, &stride) in strides.iter().enumerate() {
        let cls = outputs[si].to_array_view::<f32>().map_err(|e| e.to_string())?;
        let obj = outputs[3 + si].to_array_view::<f32>().map_err(|e| e.to_string())?;
        let bbox = outputs[6 + si].to_array_view::<f32>().map_err(|e| e.to_string())?;
        let kps = outputs[9 + si].to_array_view::<f32>().map_err(|e| e.to_string())?;

        let cls_s = cls.as_slice().ok_or("cls non-contiguous")?;
        let obj_s = obj.as_slice().ok_or("obj non-contiguous")?;
        let bbox_s = bbox.as_slice().ok_or("bbox non-contiguous")?;
        let kps_s = kps.as_slice().ok_or("kps non-contiguous")?;

        let cols = PAD_W / stride;
        let rows = PAD_H / stride;
        let s_f = stride as f32;

        for r in 0..rows {
            for c in 0..cols {
                let idx = r * cols + c;
                let sc = (cls_s[idx].clamp(0.0, 1.0) * obj_s[idx].clamp(0.0, 1.0)).sqrt();
                if sc < 0.75 {
                    continue;
                }
                let b = &bbox_s[idx * 4..idx * 4 + 4];
                let cx = (c as f32 + b[0]) * s_f;
                let cy = (r as f32 + b[1]) * s_f;
                let w = b[2].exp() * s_f;
                let h = b[3].exp() * s_f;
                let x = cx - w * 0.5;
                let y = cy - h * 0.5;

                let k = &kps_s[idx * 10..idx * 10 + 10];
                let mut lm = [(0.0f32, 0.0f32); 5];
                for j in 0..5 {
                    lm[j] = ((c as f32 + k[j * 2]) * s_f, (r as f32 + k[j * 2 + 1]) * s_f);
                }
                dets.push(FaceDet { x, y, w, h, score: sc, kps: lm });
            }
        }
    }

    dets.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut keep: Vec<FaceDet> = Vec::new();
    for d in dets {
        if keep.iter().all(|k| iou(k, &d) < 0.3) {
            keep.push(d);
            if keep.len() >= 5 {
                break;
            }
        }
    }
    Ok(keep)
}

/// 2D similarity transform (Umeyama) mapping src 5 landmarks -> dst 5 landmarks:
/// x' = a*x - b*y + tx, y' = b*x + a*y + ty
fn estimate_similarity(src: &[(f32, f32); 5], dst: &[(f64, f64); 5]) -> (f64, f64, f64, f64) {
    let n = 5.0;
    let (mut mx, mut my, mut dx, mut dy) = (0.0, 0.0, 0.0, 0.0);
    for i in 0..5 {
        mx += src[i].0 as f64;
        my += src[i].1 as f64;
        dx += dst[i].0;
        dy += dst[i].1;
    }
    mx /= n; my /= n; dx /= n; dy /= n;

    let (mut num_a, mut num_b, mut den) = (0.0, 0.0, 0.0);
    for i in 0..5 {
        let sx = src[i].0 as f64 - mx;
        let sy = src[i].1 as f64 - my;
        let tx = dst[i].0 - dx;
        let ty = dst[i].1 - dy;
        num_a += sx * tx + sy * ty;
        num_b += sx * ty - sy * tx;
        den += sx * sx + sy * sy;
    }
    let den = den.max(1e-9);
    let a = num_a / den;
    let b = num_b / den;
    let tx = dx - (a * mx - b * my);
    let ty = dy - (b * mx + a * my);
    (a, b, tx, ty)
}

fn align_crop_112(enhanced: &[u8], kps: &[(f32, f32); 5]) -> Vec<f32> {
    // We want inverse mapping dst(u,v) -> src(x,y) for bilinear sampling
    let (a, b, tx, ty) = estimate_similarity(kps, &SFACE_REF);
    let det = (a * a + b * b).max(1e-12);
    let ia = a / det;
    let ib = -b / det;

    let plane = 112 * 112;
    let mut out = vec![0.0f32; 3 * plane];
    for v in 0..112 {
        for u in 0..112 {
            let du = u as f64 - tx;
            let dv = v as f64 - ty;
            let sx = ia * du - ib * dv;
            let sy = ib * du + ia * dv;

            let val = if sx >= 0.0 && sy >= 0.0 && sx < (WIDTH - 1) as f64 && sy < (HEIGHT - 1) as f64 {
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let fx = (sx - x0 as f64) as f32;
                let fy = (sy - y0 as f64) as f32;
                let p00 = enhanced[y0 * WIDTH + x0] as f32;
                let p10 = enhanced[y0 * WIDTH + x0 + 1] as f32;
                let p01 = enhanced[(y0 + 1) * WIDTH + x0] as f32;
                let p11 = enhanced[(y0 + 1) * WIDTH + x0 + 1] as f32;
                let top = p00 + (p10 - p00) * fx;
                let bot = p01 + (p11 - p01) * fx;
                top + (bot - top) * fy
            } else {
                0.0
            };
            let idx = v * 112 + u;
            out[idx] = val;
            out[plane + idx] = val;
            out[2 * plane + idx] = val;
        }
    }
    out
}

fn embed_sface(sface: &Plan, aligned: Vec<f32>) -> Result<Vec<f32>, String> {
    let tensor: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, 112, 112), aligned)
        .map_err(|e| e.to_string())?
        .into();
    let outputs = sface.run(tvec!(tensor.into())).map_err(|e| format!("SFace run: {}", e))?;
    let view = outputs[0].to_array_view::<f32>().map_err(|e| e.to_string())?;
    Ok(view.iter().copied().collect())
}

fn cosine_sim(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return -1.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for i in 0..a.len() {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    let d = (na.sqrt() * nb.sqrt()).max(1e-9);
    dot / d
}

fn detect_and_embed(
    models: &FaceModels,
    diff: &[u8],
    enhanced: &[u8],
    min_ir_delta: f32,
) -> (Option<Vec<f32>>, f32, f32) {
    let Ok(faces) = detect_yunet(&models.yunet, enhanced) else {
        return (None, 0.0, 0.0);
    };
    let Some(face) = faces.into_iter().max_by(|a, b| {
        (a.w * a.h).partial_cmp(&(b.w * b.h)).unwrap_or(std::cmp::Ordering::Equal)
    }) else {
        return (None, 0.0, 0.0);
    };

    let x0 = (face.x as isize).clamp(0, WIDTH as isize) as usize;
    let y0 = (face.y as isize).clamp(0, HEIGHT as isize) as usize;
    let x1 = ((face.x + face.w) as isize).clamp(0, WIDTH as isize) as usize;
    let y1 = ((face.y + face.h) as isize).clamp(0, HEIGHT as isize) as usize;
    if x1 <= x0 || y1 <= y0 {
        return (None, face.score, 0.0);
    }

    let mut sum = 0u64;
    let mut cnt = 0u64;
    for y in y0..y1 {
        let row = &diff[y * WIDTH..];
        for x in x0..x1 {
            sum += row[x] as u64;
            cnt += 1;
        }
    }
    let face_ir_delta = sum as f32 / cnt.max(1) as f32;
    if face_ir_delta < min_ir_delta {
        return (None, face.score, face_ir_delta);
    }

    let aligned = align_crop_112(enhanced, &face.kps);
    match embed_sface(&models.sface, aligned) {
        Ok(emb) => (Some(emb), face.score, face_ir_delta),
        Err(_) => (None, face.score, face_ir_delta),
    }
}

fn save_sealed(user: &str, payload: &SealedFace) -> Result<(), String> {
    let _ = fs::create_dir_all(CRED_DIR);
    let _ = fs::set_permissions(CRED_DIR, fs::Permissions::from_mode(0o700));
    let path = cred_path(user);
    let raw = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let mut child = Command::new("systemd-creds")
        .args(["encrypt", "--with-key=tpm2", "--tpm2-pcrs=7", "-", &path])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("systemd-creds spawn: {}", e))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&raw);
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("TPM2 seal failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn load_sealed(user: &str) -> Option<SealedFace> {
    let path = cred_path(user);
    if !Path::new(&path).is_file() {
        return None;
    }
    let out = Command::new("systemd-creds")
        .args(["decrypt", &path, "-"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

pub fn cmd_face(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "test" => face_test(),
        "fetch-models" => face_fetch_models(),
        "enroll" => face_enroll(rest),
        "verify" => face_verify(rest),
        "status" => face_status(),
        "enable" | "pam-enable" => face_pam_enable(),
        "disable" | "pam-disable" => face_pam_disable(),
        _ => {
            eprintln!("Unknown face subcommand '{}'. Run: a16-ctl face -h", sub);
            1
        }
    }
}

fn face_test() -> i32 {
    if resolve_model_path(YUNET_FILE).is_err() || resolve_model_path(SFACE_FILE).is_err() {
        if face_fetch_models() != 0 {
            return 1;
        }
    }

    let mut vdev = setup_pipeline(false);
    let t0 = Instant::now();
    let models = match load_models() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("Model load failed: {}", e);
            return 1;
        }
    };
    let t_load = t0.elapsed().as_secs_f64();

    let t1 = Instant::now();
    let Some((diff, enhanced, mean_dark, mean_lit)) = capture_active_ir(&mut vdev) else {
        eprintln!("IR capture failed");
        return 1;
    };
    let t_cap = t1.elapsed().as_secs_f64();

    let t2 = Instant::now();
    let (emb, fscore, fdelta) = detect_and_embed(&models, &diff, &enhanced, 4.0);
    let t_inf = t2.elapsed().as_secs_f64() * 1000.0;

    println!(
        "Active-IR YuNet+SFace (Rust) OK: load={:.2}s cap={:.2}s infer={:.1}ms | \
         dark={:.1} lit={:.1} delta={:+.1} | face_detected={} score={:.2} face_ir_delta={:.1}",
        t_load, t_cap, t_inf, mean_dark, mean_lit, mean_lit - mean_dark,
        emb.is_some(), fscore, fdelta
    );
    0
}

fn face_enroll(args: &[String]) -> i32 {
    let mut user = "alarm".to_string();
    let mut samples = 5usize;
    let mut min_ir_delta = 6.0f32;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--samples" if i + 1 < args.len() => { samples = args[i + 1].parse().unwrap_or(5); i += 1; }
            "--min-ir-delta" if i + 1 < args.len() => { min_ir_delta = args[i + 1].parse().unwrap_or(6.0); i += 1; }
            other => user = other.to_string(),
        }
        i += 1;
    }

    if resolve_model_path(YUNET_FILE).is_err() || resolve_model_path(SFACE_FILE).is_err() {
        if face_fetch_models() != 0 {
            return 1;
        }
    }

    let mut vdev = setup_pipeline(false);
    let models = match load_models() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("Model load failed: {}", e);
            return 1;
        }
    };

    println!("Enrolling Active-IR neural face embeddings (Rust YuNet+SFace) for {} ({} samples).", user, samples);
    println!("Look at the top camera bezel; slightly vary angle/distance between captures.");

    let mut embeddings: Vec<Vec<f32>> = Vec::new();
    let max_attempts = samples * 6;
    let mut attempts = 0;
    while embeddings.len() < samples && attempts < max_attempts {
        attempts += 1;
        let Some((diff, enhanced, _, _)) = capture_active_ir(&mut vdev) else {
            continue;
        };
        let (emb, fscore, fdelta) = detect_and_embed(&models, &diff, &enhanced, min_ir_delta);
        let Some(emb) = emb else {
            println!("  [retry {}] No live IR face detected (score={:.2}, ir_delta={:.1})", attempts, fscore, fdelta);
            thread::sleep(Duration::from_millis(300));
            continue;
        };
        embeddings.push(emb);
        println!("  [{}/{}] Captured (det={:.2}, face_ir={:.1})", embeddings.len(), samples, fscore, fdelta);
        if embeddings.len() < samples {
            thread::sleep(Duration::from_millis(600));
        }
    }

    if embeddings.len() < samples {
        eprintln!("ERROR: Only captured {}/{} valid faces", embeddings.len(), samples);
        return 1;
    }

    let payload = SealedFace {
        version: 2,
        backend: "active-ir-yunet-sface".to_string(),
        user: user.clone(),
        embeddings,
    };
    if let Err(e) = save_sealed(&user, &payload) {
        eprintln!("{}", e);
        return 1;
    }
    println!("Sealed {} x 128-D embeddings to TPM 2.0 (PCR 7) -> {}", samples, cred_path(&user));
    0
}

fn face_verify(args: &[String]) -> i32 {
    let mut user: Option<String> = None;
    let mut threshold = 0.42f32;
    let mut min_ir_delta = 6.0f32;
    let mut attempts = 3usize;
    let mut verbose = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-v" | "--verbose" => verbose = true,
            "--threshold" if i + 1 < args.len() => { threshold = args[i + 1].parse().unwrap_or(0.42); i += 1; }
            "--min-ir-delta" if i + 1 < args.len() => { min_ir_delta = args[i + 1].parse().unwrap_or(6.0); i += 1; }
            "--attempts" if i + 1 < args.len() => { attempts = args[i + 1].parse().unwrap_or(3); i += 1; }
            other => user = Some(other.to_string()),
        }
        i += 1;
    }

    let user = user
        .or_else(|| std::env::var("PAM_USER").ok())
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_default();
    if user.is_empty() || !Path::new(&cred_path(&user)).is_file() {
        return 1;
    }

    let Some(data) = load_sealed(&user) else {
        return 1;
    };
    if data.version != 2 || data.embeddings.is_empty() {
        return 1;
    }

    if resolve_model_path(YUNET_FILE).is_err() || resolve_model_path(SFACE_FILE).is_err() {
        if face_fetch_models() != 0 {
            return 1;
        }
    }

    let mut vdev = setup_pipeline(false);
    let Ok(models) = load_models() else {
        return 1;
    };

    let mut best_score = -1.0f32;
    for _ in 0..attempts {
        let Some((diff, enhanced, _, _)) = capture_active_ir(&mut vdev) else {
            continue;
        };
        let (Some(emb), fscore, fdelta) = detect_and_embed(&models, &diff, &enhanced, min_ir_delta) else {
            continue;
        };
        let score = data
            .embeddings
            .iter()
            .map(|r| cosine_sim(&emb, r))
            .fold(-1.0f32, f32::max);
        if score > best_score {
            best_score = score;
        }
        if score >= threshold {
            if verbose {
                println!("MATCH (cos={:.3} >= {:.2}, det={:.2}, face_ir={:.1})", score, threshold, fscore, fdelta);
            }
            return 0;
        }
    }
    if verbose {
        println!("NO MATCH (best_cos={:.3} < {:.2})", best_score, threshold);
    }
    1
}

fn face_status() -> i32 {
    let _ = Command::new("ls").args(["-la", CRED_DIR]).status();
    let (rc1, o1, _) = run_capture("grep", &["-n", "a16-face-pam-helper", "/etc/pam.d/sudo"]);
    println!("{}", if rc1 == 0 { o1 } else { "PAM sudo hook: disabled".to_string() });
    let (rc2, o2, _) = run_capture("grep", &["-n", "a16-face-pam-helper", "/etc/pam.d/login"]);
    println!("{}", if rc2 == 0 { o2 } else { "PAM login (lock screen) hook: disabled".to_string() });
    0
}

fn face_pam_enable() -> i32 {
    let hook_sudo = format!("auth\t\tsufficient\tpam_exec.so quiet {}", PAM_HELPER);
    let hook_login = format!("auth       sufficient   pam_exec.so quiet {}", PAM_HELPER);
    if let Ok(s) = fs::read_to_string("/etc/pam.d/sudo") {
        if !s.contains("a16-face-pam-helper") {
            let mut lines: Vec<&str> = s.lines().collect();
            lines.insert(1.min(lines.len()), hook_sudo.as_str());
            let _ = fs::write("/etc/pam.d/sudo", lines.join("\n") + "\n");
        }
    }
    if let Ok(s) = fs::read_to_string("/etc/pam.d/login") {
        if !s.contains("a16-face-pam-helper") {
            let mut out = Vec::new();
            for l in s.lines() {
                out.push(l);
                if l.contains("pam_nologin.so") {
                    out.push(hook_login.as_str());
                }
            }
            let _ = fs::write("/etc/pam.d/login", out.join("\n") + "\n");
        }
    }
    println!("Enabled IR face unlock (sufficient) in /etc/pam.d/sudo and /etc/pam.d/login");
    0
}

fn face_pam_disable() -> i32 {
    for p in ["/etc/pam.d/sudo", "/etc/pam.d/login"] {
        if let Ok(s) = fs::read_to_string(p) {
            let filtered: Vec<&str> = s.lines().filter(|l| !l.contains("a16-face-")).collect();
            let _ = fs::write(p, filtered.join("\n") + "\n");
        }
    }
    println!("Disabled IR face unlock in /etc/pam.d/sudo and /etc/pam.d/login");
    0
}
