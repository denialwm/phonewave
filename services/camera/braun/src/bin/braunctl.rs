//! braunctl: what braun finds, and a preview frame or a photo through it.

use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use braun::camera::{self, Bayer, Camera, Colour, Facing, Pipeline};
use braun::client::{self, Session};
use braun::gpu::Gpu;
use braun::isp::{self, Rendering};
use braun::photo::{self, DevelopOptions, Group};
use braun::profile;
use braun::proto::{NpuDenoise, Reply, Request};

const USAGE: &str = "usage:
  braunctl list                          the cameras, found here without the daemon
  braunctl cameras                       the cameras braun offers
  braunctl preview ID FILE               one preview frame, as a PPM
  braunctl shot ID FILE                  a photo, as a JPEG
  braunctl shot-raw ID JPEG RAW NOTES    a photo plus raw sensor dump and notes
  braunctl develop RAW NOTES OUT [OPTS]  develop a saved raw frame offline
    options: --cpu  --dro  --brighten  --denoise  --npu-denoise  --calibration FILE.toml  --rotation DEG";

/// Frames to stream before a preview or a photo, so exposure, white
/// balance and focus have settled.
const SETTLE_FRAMES: u32 = 60;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["list"] => {
            list();
            Ok(())
        }
        ["cameras"] => cameras(),
        ["preview", id, file] => preview(id, file),
        ["shot", id, file] => shot(id, file, None),
        ["shot-raw", id, jpeg, raw, notes] => shot(id, jpeg, Some((raw, notes))),
        ["develop", raw, notes, out, rest @ ..] => develop_offline(raw, notes, out, rest),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("braunctl: {error}");
            ExitCode::FAILURE
        }
    }
}

fn list() {
    let discovery = camera::discover();
    for camera in &discovery.cameras {
        println!("{} ({})", camera.id, camera.entity);
        println!(
            "  {} camera{}{}",
            camera.facing.name(),
            camera
                .role
                .map_or(String::new(), |role| format!(", {}", role.name())),
            camera.zoom.map_or(String::new(), |zoom| format!(
                ", sees as the main camera at {zoom}x"
            ))
        );
        println!(
            "  {}x{} {:?} through {}, turned {} clockwise{}",
            camera.width,
            camera.height,
            camera.bayer,
            camera.phy,
            camera.rotation,
            if camera.mirror { ", mirrored" } else { "" }
        );
        println!(
            "  lines of {:.3} us, {} to {} by {}",
            camera.line_us, camera.min_lines, camera.max_lines, camera.line_step
        );
        println!("  black {}, clipped from {}", camera.black, camera.clip);
        match camera.gain {
            Some(model) => println!(
                "  gain codes {}..={} ({}x to {}x), auto exposure to {}x",
                camera.gain_codes.start(),
                camera.gain_codes.end(),
                model.gain(*camera.gain_codes.start()),
                model.gain(*camera.gain_codes.end()),
                camera.max_gain
            ),
            None => println!("  gain not known"),
        }
        match &camera.lens {
            Some(lens) => println!(
                "  lens {}: sweeps {}..={}, starts at {}",
                lens.entity,
                lens.travel.start(),
                lens.travel.end(),
                lens.start
            ),
            None => println!("  fixed focus"),
        }
        if let Some(ois) = &camera.ois {
            println!("  ois {ois}");
        }
        println!(
            "  {}",
            if camera.tuned {
                format!(
                    "tuned: {} locus points, {} matrices, {} shading maps",
                    camera.colour.locus.len(),
                    camera.colour.ccms.len(),
                    camera.colour.shading.len()
                )
            } else {
                "untuned".to_string()
            }
        );
        for note in &camera.notes {
            println!("  note: {note}");
        }
    }
    for skipped in &discovery.skipped {
        println!("skipped {skipped}");
    }
}

fn cameras() -> Result<(), String> {
    for camera in client::cameras().map_err(|error| format!("braun: {error}"))? {
        println!(
            "{}: {} {}{}{} {}x{}{}{}",
            camera.id,
            camera.name,
            camera.facing,
            if camera.role.is_empty() {
                String::new()
            } else {
                format!(" {}", camera.role)
            },
            camera
                .zoom
                .map_or(String::new(), |zoom| format!(" {zoom}x")),
            camera.width,
            camera.height,
            if camera.lens { ", focus" } else { "" },
            if camera.tuned { ", tuned" } else { "" }
        );
    }
    Ok(())
}

/// Opens camera `id` and streams it until it has settled; the last frame,
/// BGRA, and its size.
fn settled(session: &mut Session, id: &str) -> Result<(Vec<u8>, u32, u32), String> {
    session
        .send(&Request::Open(id.to_string()), &[])
        .map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut frames = 0;
    loop {
        match session.next(true).map_err(|error| error.to_string())? {
            Some(Reply::Opened {
                width,
                height,
                lens,
                ..
            }) => {
                eprintln!(
                    "braunctl: {id} open after {:.2} s: {width}x{height}{}",
                    started.elapsed().as_secs_f32(),
                    if lens { ", focus" } else { "" }
                );
            }
            Some(Reply::Frame {
                slot,
                width,
                height,
                ..
            }) => {
                let pixels = session.frame(slot, width, height).map(<[u8]>::to_vec);
                session
                    .send(&Request::Release(slot), &[])
                    .map_err(|error| error.to_string())?;
                frames += 1;
                if frames == SETTLE_FRAMES {
                    eprintln!(
                        "braunctl: {frames} frames in {:.2} s",
                        started.elapsed().as_secs_f32()
                    );
                    return pixels
                        .map(|pixels| (pixels, width, height))
                        .ok_or("a frame outside its slot".into());
                }
            }
            Some(Reply::Failed(_, error)) => return Err(error),
            Some(_) | None => {}
        }
    }
}

fn preview(id: &str, file: &str) -> Result<(), String> {
    let mut session = Session::connect().map_err(|error| format!("braun: {error}"))?;
    let (pixels, width, height) = settled(&mut session, id)?;
    let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
    for bgra in pixels.chunks_exact(4) {
        ppm.extend_from_slice(&[bgra[2], bgra[1], bgra[0]]);
    }
    std::fs::write(file, ppm).map_err(|error| format!("{file}: {error}"))
}

fn shot(id: &str, file: &str, raw_dump: Option<(&str, &str)>) -> Result<(), String> {
    let mut session = Session::connect().map_err(|error| format!("braun: {error}"))?;
    settled(&mut session, id)?;
    let jpeg = std::fs::File::create(file).map_err(|error| format!("{file}: {error}"))?;
    let started = Instant::now();
    if let Some((raw_path, notes_path)) = raw_dump {
        let raw =
            std::fs::File::create(raw_path).map_err(|error| format!("{raw_path}: {error}"))?;
        let notes =
            std::fs::File::create(notes_path).map_err(|error| format!("{notes_path}: {error}"))?;
        session
            .send(
                &Request::Shoot(1, None),
                &[jpeg.as_fd(), raw.as_fd(), notes.as_fd()],
            )
            .map_err(|error| error.to_string())?;
    } else {
        session
            .send(&Request::Shoot(1, None), &[jpeg.as_fd()])
            .map_err(|error| error.to_string())?;
    }
    drop(jpeg);
    let deadline = started + Duration::from_secs(60);
    while Instant::now() < deadline {
        match session.next(true).map_err(|error| error.to_string())? {
            Some(Reply::Frame { slot, .. }) => session
                .send(&Request::Release(slot), &[])
                .map_err(|error| error.to_string())?,
            Some(Reply::Captured(1)) => eprintln!(
                "braunctl: burst in after {:.2} s",
                started.elapsed().as_secs_f32()
            ),
            Some(Reply::Saved(1)) => {
                eprintln!(
                    "braunctl: {file} after {:.2} s",
                    started.elapsed().as_secs_f32()
                );
                return Ok(());
            }
            Some(Reply::Failed(_, error)) => return Err(error),
            Some(_) | None => {}
        }
    }
    Err("no photo after a minute".into())
}

/// Parsed metadata from a `braun` raw dump notes file.
struct RawNotes {
    sensor: String,
    camera_id: Option<String>,
    width: u32,
    height: u32,
    stride: usize,
    bayer: Bayer,
    black: f32,
    clip: f32,
    rotation: u32,
    is_mtk: bool,
    mode: Option<String>,
    brighten: bool,
    base_exposure: Option<f32>,
    gain: f32,
    digital: f32,
    exposure_us: f32,
    wb: [f32; 3],
    light: f32,
    ct: f32,
    ccm: [f32; 9],
    /// Multi-frame burst layout `(group_exposure, frame_count)`. Empty for
    /// legacy single-frame dumps.
    groups: Vec<(f32, usize)>,
}

fn parse_notes(text: &str) -> Result<RawNotes, String> {
    let mut sensor = String::from("offline");
    let mut camera_id = None;
    let mut width = None;
    let mut height = None;
    let mut stride = None;
    let mut bayer = None;
    let mut black = 64.0f32;
    let mut clip = 1000.0f32;
    let mut rotation = 0u32;
    let mut pipeline_mtk: Option<bool> = None;
    let mut mode = None;
    let mut brighten = false;
    let mut base_exposure = None;
    let mut gain = 1.0f32;
    let mut digital = 1.0f32;
    let mut exposure_us = 10_000.0f32;
    let mut wb = [2.0f32, 1.0, 1.6];
    let mut light = 5500.0f32;
    let mut ct = 5500.0f32;
    let mut ccm = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let mut groups = Vec::new();

    for (line_no, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let val = val.trim();
        let bad = |msg: &str| format!("notes line {}: {msg}", line_no + 1);
        match key {
            "sensor" => sensor = val.to_string(),
            "camera_id" => camera_id = Some(val.to_string()),
            "width" => width = Some(val.parse().map_err(|_| bad("bad width"))?),
            "height" => height = Some(val.parse().map_err(|_| bad("bad height"))?),
            "stride" => stride = Some(val.parse().map_err(|_| bad("bad stride"))?),
            "bayer" => {
                bayer = Some(match val.to_ascii_lowercase().as_str() {
                    "rggb" => Bayer::Rggb,
                    "bggr" => Bayer::Bggr,
                    "grbg" => Bayer::Grbg,
                    "gbrg" => Bayer::Gbrg,
                    _ => return Err(bad("unknown bayer pattern")),
                });
            }
            "black" => black = val.parse().map_err(|_| bad("bad black"))?,
            "clip" => clip = val.parse().map_err(|_| bad("bad clip"))?,
            "rotation" => rotation = val.parse().map_err(|_| bad("bad rotation"))?,
            "pipeline" => pipeline_mtk = Some(val.eq_ignore_ascii_case("mtk")),
            "mode" => mode = Some(val.to_ascii_lowercase()),
            "brighten" => brighten = val == "1" || val.eq_ignore_ascii_case("true"),
            "base_exposure" => {
                base_exposure = Some(val.parse().map_err(|_| bad("bad base_exposure"))?)
            }
            "gain" => gain = val.parse().map_err(|_| bad("bad gain"))?,
            "digital" => digital = val.parse().map_err(|_| bad("bad digital"))?,
            "exposure_us" => exposure_us = val.parse().map_err(|_| bad("bad exposure_us"))?,
            "light" => light = val.parse().map_err(|_| bad("bad light"))?,
            "ct" => ct = val.parse().map_err(|_| bad("bad ct"))?,
            "group" => {
                let parts: Vec<&str> = val.split_whitespace().collect();
                if parts.len() != 2 {
                    return Err(bad("group expects <exposure> <count>"));
                }
                let exp: f32 = parts[0].parse().map_err(|_| bad("bad group exposure"))?;
                let count: usize = parts[1].parse().map_err(|_| bad("bad group count"))?;
                if count > 0 {
                    groups.push((exp.max(1e-6), count));
                }
            }
            "wb" => {
                let parts: Vec<f32> = val
                    .split_whitespace()
                    .map(|p| p.parse::<f32>())
                    .collect::<Result<_, _>>()
                    .map_err(|_| bad("bad wb"))?;
                if parts.len() != 3 {
                    return Err(bad("wb expects 3 floats"));
                }
                wb = [parts[0], parts[1], parts[2]];
            }
            "ccm" => {
                let parts: Vec<f32> = val
                    .split_whitespace()
                    .map(|p| p.parse::<f32>())
                    .collect::<Result<_, _>>()
                    .map_err(|_| bad("bad ccm"))?;
                if parts.len() != 9 {
                    return Err(bad("ccm expects 9 floats"));
                }
                ccm.copy_from_slice(&parts);
            }
            _ => {}
        }
    }

    let width = width.ok_or("notes missing width")?;
    let height = height.ok_or("notes missing height")?;
    let stride = stride.ok_or("notes missing stride")?;
    let bayer = bayer.ok_or("notes missing bayer")?;
    let is_mtk = pipeline_mtk.unwrap_or(stride >= width as usize * 2);

    Ok(RawNotes {
        sensor,
        camera_id,
        width,
        height,
        stride,
        bayer,
        black,
        clip,
        rotation,
        is_mtk,
        mode,
        brighten,
        base_exposure,
        gain: gain.max(1.0),
        digital: digital.max(1.0),
        exposure_us: exposure_us.max(1.0),
        wb,
        light,
        ct,
        ccm,
        groups,
    })
}

fn develop_offline(
    raw_path: &str,
    notes_path: &str,
    out_path: &str,
    opts: &[&str],
) -> Result<(), String> {
    let mut force_cpu = false;
    let mut dro = false;
    let mut brighten = false;
    let mut denoise = false;
    let mut npu_denoise = NpuDenoise::Off;
    let mut cal_path: Option<PathBuf> = None;
    let mut rot_override: Option<u32> = None;

    let mut i = 0;
    while i < opts.len() {
        match opts[i] {
            "--cpu" => force_cpu = true,
            "--dro" => dro = true,
            "--brighten" => brighten = true,
            "--denoise" => denoise = true,
            "--npu-denoise" => npu_denoise = NpuDenoise::On,
            "--calibration" => {
                i += 1;
                let Some(p) = opts.get(i) else {
                    return Err("--calibration requires a path".into());
                };
                cal_path = Some(PathBuf::from(p));
            }
            "--rotation" => {
                i += 1;
                let Some(deg) = opts.get(i) else {
                    return Err("--rotation requires degrees (0, 90, 180, 270)".into());
                };
                let parsed: u32 = deg.parse().map_err(|_| format!("bad rotation: {deg}"))?;
                rot_override = Some(parsed % 360);
            }
            flag => return Err(format!("unknown option: {flag}\n{USAGE}")),
        }
        i += 1;
    }

    let raw = std::fs::read(raw_path).map_err(|e| format!("{raw_path}: {e}"))?;
    let notes_text =
        std::fs::read_to_string(notes_path).map_err(|e| format!("{notes_path}: {e}"))?;
    let notes = parse_notes(&notes_text)?;
    let expected = notes.stride * notes.height as usize;
    if raw.len() < expected {
        return Err(format!(
            "{raw_path}: {} bytes, need at least {expected} ({}x{} stride {})",
            raw.len(),
            notes.width,
            notes.height,
            notes.stride
        ));
    }

    let mut colour = Colour::untuned();
    let mut rotation = notes.rotation;
    if let Some(ref p) = cal_path {
        let cal = profile::load_calibration(p)?;
        colour = cal.colour()?;
        if let Some(r) = cal.rotation {
            rotation = r;
        }
    }
    if let Some(r) = rot_override {
        rotation = r;
    }

    let camera = Camera {
        id: "offline".into(),
        model: notes.sensor.clone(),
        name: notes.sensor.clone(),
        entity: "offline".into(),
        media: PathBuf::new(),
        phy: "offline".into(),
        pipeline: if notes.is_mtk {
            Pipeline::MtkSeninf {
                camsv: "camsv0".into(),
                video: "/dev/video0".into(),
            }
        } else {
            Pipeline::QcomCamss
        },
        facing: Facing::Back,
        role: None,
        zoom: None,
        width: notes.width,
        height: notes.height,
        bayer: notes.bayer,
        black: notes.black,
        clip: notes.clip,
        line_us: 10.0,
        min_lines: 4,
        max_lines: 100_000,
        line_step: 1,
        gain: None,
        gain_codes: 0..=0,
        max_gain: 64.0,
        rotation,
        mirror: false,
        lens: None,
        ois: None,
        colour: colour.clone(),
        tuned: cal_path.is_some(),
        notes: Vec::new(),
    };

    let mut rendering = Rendering::neutral(&colour);
    rendering.processing.denoise = denoise;
    if cal_path.is_some() {
        isp::balance_manual(notes.ct, &mut rendering, &colour, notes.digital);
    } else {
        rendering.wb = notes.wb;
        rendering.ccm = notes.ccm;
        rendering.light = notes.light;
        rendering.ct = notes.ct;
    }

    let gpu = if force_cpu {
        None
    } else {
        match Gpu::new() {
            Ok(g) => Some(g),
            Err(err) => {
                eprintln!("braunctl: Vulkan unavailable ({err}); using CPU");
                None
            }
        }
    };
    let backend = gpu
        .as_ref()
        .map_or("cpu".to_string(), |g| format!("gpu ({})", g.device_name()));

    let base = notes
        .base_exposure
        .unwrap_or(notes.exposure_us * notes.gain);
    let frame_bytes = notes.stride * notes.height as usize;
    let groups: Vec<Group> = if !notes.groups.is_empty() {
        let total_frames: usize = notes.groups.iter().map(|(_, c)| *c).sum();
        let need = total_frames * frame_bytes;
        if raw.len() < need {
            return Err(format!(
                "{raw_path}: {} bytes, burst notes expect {total_frames} frames ({need} bytes)",
                raw.len()
            ));
        }
        let mut offset = 0usize;
        let mut out = Vec::with_capacity(notes.groups.len());
        for &(exp, count) in &notes.groups {
            let mut frames = Vec::with_capacity(count);
            for _ in 0..count {
                frames.push(raw[offset..offset + frame_bytes].to_vec());
                offset += frame_bytes;
            }
            out.push(Group {
                exposure: exp,
                frames,
            });
        }
        out
    } else {
        vec![Group {
            exposure: base,
            frames: vec![raw[..frame_bytes].to_vec()],
        }]
    };
    let n_frames: usize = groups.iter().map(|g| g.frames.len()).sum();
    let dro = dro || notes.mode.as_deref() == Some("dro");
    let brighten_low_light = brighten || notes.brighten;
    let dev_opts = DevelopOptions {
        quality: 94,
        mirror: false,
        dro,
        brighten_low_light,
        npu_denoise,
        exif: None,
        sensor_gain: notes.gain,
        gpu,
    };

    let out_file =
        std::fs::File::create(out_path).map_err(|error| format!("{out_path}: {error}"))?;
    let started = Instant::now();
    photo::develop_with_options(
        &groups,
        &camera,
        notes.stride,
        base,
        notes.digital,
        1.0,
        None,
        &rendering,
        &dev_opts,
        out_file,
    )
    .map_err(|error| format!("develop failed: {error}"))?;
    let cam_tag = notes.camera_id.as_deref().unwrap_or(&notes.sensor);
    eprintln!(
        "braunctl: developed {cam_tag} {}x{} ({n_frames} frames, {} groups) via {backend} in {:.1} ms -> {}",
        notes.width,
        notes.height,
        groups.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        Path::new(out_path).display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_notes_and_offline_develop_round_trip() {
        let notes_text = "\
sensor OVX9500
width 128
height 96
stride 160
bayer Rggb
black 64
clip 1000
rotation 90
pipeline qcom
lines 1000
gain 2.0
digital 1.0
exposure_us 10000
wb 2.0 1.0 1.6
light 5200
ct 5200
ccm 1 0 0 0 1 0 0 0 1
";
        let parsed = parse_notes(notes_text).expect("notes parse");
        assert_eq!(parsed.width, 128);
        assert_eq!(parsed.height, 96);
        assert_eq!(parsed.stride, 160);
        assert!(!parsed.is_mtk);
        assert_eq!(parsed.rotation, 90);

        let dir = std::env::temp_dir().join(format!("braunctl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw_path = dir.join("scene.raw");
        let notes_path = dir.join("scene.notes");
        let out_path = dir.join("scene.jpg");
        std::fs::write(&raw_path, vec![0x40u8; 160 * 96]).unwrap();
        std::fs::write(&notes_path, notes_text).unwrap();

        develop_offline(
            raw_path.to_str().unwrap(),
            notes_path.to_str().unwrap(),
            out_path.to_str().unwrap(),
            &["--cpu", "--dro"],
        )
        .expect("offline develop should succeed");

        let jpg = std::fs::read(&out_path).unwrap();
        assert!(jpg.starts_with(&[0xff, 0xd8]), "output must be valid JPEG");

        // Multi-group HDR burst round-trip.
        let burst_notes = format!(
            "{notes_text}camera_id ovx9500\nmode hdr\nbase_exposure 20000\ngroup 40000 2\ngroup 5000 1\n"
        );
        let burst_raw = dir.join("burst.raw");
        let burst_txt = dir.join("burst.txt");
        let burst_out = dir.join("burst.jpg");
        std::fs::write(&burst_raw, vec![0x40u8; 160 * 96 * 3]).unwrap();
        std::fs::write(&burst_txt, &burst_notes).unwrap();
        let parsed_b = parse_notes(&burst_notes).expect("burst notes parse");
        assert_eq!(parsed_b.camera_id.as_deref(), Some("ovx9500"));
        assert_eq!(parsed_b.groups.len(), 2);
        assert_eq!(parsed_b.groups[0].1, 2);
        develop_offline(
            burst_raw.to_str().unwrap(),
            burst_txt.to_str().unwrap(),
            burst_out.to_str().unwrap(),
            &["--cpu"],
        )
        .expect("offline burst develop should succeed");
        let bjpg = std::fs::read(&burst_out).unwrap();
        assert!(bjpg.starts_with(&[0xff, 0xd8]), "burst output must be JPEG");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
