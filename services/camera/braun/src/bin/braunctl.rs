//! braunctl: what braun finds, and a preview frame or a photo through it.

use std::os::fd::AsFd;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use braun::camera;
use braun::client::{self, Session};
use braun::encode::{self, Codec, Encoder, Settings};
use braun::proto::{RECORDING, Recording, Reply, Request};

const USAGE: &str = "usage:
  braunctl list               the cameras, found here without the daemon
  braunctl cameras            the cameras braun offers
  braunctl preview ID FILE    one preview frame, as a PPM
  braunctl shot ID FILE [full] a photo, as a JPEG; full: at the sensor's
                              full resolution
  braunctl encoders           the video encoders found here
  braunctl encode FILE [hevc] a test pattern, 1080p30 for 2 s, as a raw stream
  braunctl record ID FILE [SECONDS] [hevc] [WIDTHxHEIGHT] [FPS fps] [MBIT mbit]
                              video, as MP4 (10 s, H.264 1080p30 unless asked)";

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
        ["shot", id, file] => shot(id, file, false),
        ["shot", id, file, "full"] => shot(id, file, true),
        ["encoders"] => {
            encoders();
            Ok(())
        }
        ["encode", file] => encode_pattern(file, Codec::H264),
        ["encode", file, "hevc"] => encode_pattern(file, Codec::Hevc),
        ["record", id, file, rest @ ..] => record(id, file, rest),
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
            "  modes {}{}",
            camera
                .modes
                .iter()
                .map(|(width, height)| format!("{width}x{height}"))
                .collect::<Vec<_>>()
                .join(" "),
            camera.full.map_or(String::new(), |(width, height)| format!(
                ", photos in full resolution {width}x{height}"
            ))
        );
        println!(
            "  lines of {:.3} us, {} to {} by {}",
            camera.line_us, camera.min_lines, camera.max_lines, camera.line_step
        );
        println!("  black {}, clipped from {}", camera.black, camera.clip);
        if let Some(hdr) = &camera.hdr {
            println!(
                "  video in {}-bit HDR {}: black {}, clipped from {}, gain from {}x",
                hdr.bits,
                hdr.modes
                    .iter()
                    .map(|(width, height)| format!("{width}x{height}"))
                    .collect::<Vec<_>>()
                    .join(" "),
                hdr.black,
                hdr.clip,
                hdr.min_gain
            );
        }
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

fn shot(id: &str, file: &str, full: bool) -> Result<(), String> {
    let mut session = Session::connect().map_err(|error| format!("braun: {error}"))?;
    session
        .send(&Request::FullResolution(full), &[])
        .map_err(|error| error.to_string())?;
    settled(&mut session, id)?;
    let jpeg = std::fs::File::create(file).map_err(|error| format!("{file}: {error}"))?;
    let started = Instant::now();
    session
        .send(&Request::Shoot(1, None), &[jpeg.as_fd()])
        .map_err(|error| error.to_string())?;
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

fn encoders() {
    let found = encode::find();
    if found.is_empty() {
        println!("no V4L2 encoder");
    }
    for encoder in found {
        println!(
            "{}: {} ({}), {}, {}",
            encoder.path.display(),
            encoder.card,
            encoder.driver,
            encoder
                .codecs
                .iter()
                .map(|codec| codec.name())
                .collect::<Vec<_>>()
                .join(" "),
            if encoder.contiguous { "NV12" } else { "NV12M" }
        );
    }
}

/// Encodes a moving test pattern to `file` as an Annex B stream.
fn encode_pattern(file: &str, codec: Codec) -> Result<(), String> {
    const FRAMES: u32 = 60;
    let (width, height, fps) = (1920, 1080, 30);
    let settings = Settings {
        codec,
        width,
        height,
        fps,
        bitrate: Settings::default_bitrate(codec, width, height, fps),
    };
    let mut encoder = Encoder::open(&settings).map_err(|error| error.to_string())?;
    let layout = encoder.layout();
    eprintln!(
        "braunctl: {} on {}: stride {}, {} rows, {} bytes a frame",
        codec.name(),
        encoder.name(),
        layout.stride,
        layout.height,
        layout.bytes
    );
    for note in encoder.notes() {
        eprintln!("braunctl: note: {note}");
    }
    let started = Instant::now();
    let mut packets = Vec::new();
    let mut sent = 0;
    while sent < FRAMES {
        let Some(index) = encoder.input().map_err(|error| error.to_string())? else {
            packets.extend(encoder.packets(100).map_err(|error| error.to_string())?);
            continue;
        };
        let planes = encoder.planes(index);
        for y in 0..height as usize {
            let row = &mut planes.y[y * layout.stride..][..width as usize];
            for (x, pixel) in row.iter_mut().enumerate() {
                *pixel = (((x + sent as usize * 8) / 64 + y / 64) % 2 * 160 + 40) as u8;
            }
        }
        for y in 0..height as usize / 2 {
            let row = &mut planes.uv[y * layout.stride..][..width as usize];
            for (x, pixel) in row.iter_mut().enumerate() {
                *pixel = if x % 2 == 0 {
                    (x / 8) as u8
                } else {
                    (y / 4) as u8
                };
            }
        }
        encoder
            .submit(index, sent as i64 * 1_000_000 / fps as i64)
            .map_err(|error| error.to_string())?;
        sent += 1;
        packets.extend(encoder.packets(0).map_err(|error| error.to_string())?);
    }
    packets.extend(encoder.finish().map_err(|error| error.to_string())?);
    let elapsed = started.elapsed().as_secs_f32();
    let mut out = Vec::new();
    let keys = packets.iter().filter(|packet| packet.key).count();
    for packet in &packets {
        out.extend(encode::annexb(packet, encoder.headers()));
    }
    std::fs::write(file, &out).map_err(|error| format!("{file}: {error}"))?;
    eprintln!(
        "braunctl: {sent} frames in, {} packets out ({keys} key), {} headers, {} bytes, {elapsed:.2} s",
        packets.len(),
        encoder.headers().len(),
        out.len()
    );
    Ok(())
}

/// Records `seconds` of camera `id` into `file`.
fn record(id: &str, file: &str, options: &[&str]) -> Result<(), String> {
    let mut seconds = 10.0f32;
    let mut recording = Recording::default();
    let mut words = options.iter();
    while let Some(&word) = words.next() {
        if word == "hevc" {
            recording.hevc = true;
        } else if let Some((width, height)) = word.split_once('x') {
            recording.width = width.parse().map_err(|_| USAGE.to_string())?;
            recording.height = height.parse().map_err(|_| USAGE.to_string())?;
        } else if let Ok(number) = word.parse::<f32>() {
            match words.as_slice().first() {
                Some(&"fps") => {
                    recording.fps = number as u32;
                    words.next();
                }
                Some(&"mbit") => {
                    recording.bitrate = (number * 1e6) as u32;
                    words.next();
                }
                _ => seconds = number,
            }
        } else {
            return Err(USAGE.to_string());
        }
    }
    let mut session = Session::connect().map_err(|error| format!("braun: {error}"))?;
    settled(&mut session, id)?;
    let video = std::fs::File::create(file).map_err(|error| format!("{file}: {error}"))?;
    session
        .send(&Request::Record(recording), &[video.as_fd()])
        .map_err(|error| error.to_string())?;
    drop(video);
    let mut started = None;
    let mut stopping = false;
    loop {
        if let Some(at) = started
            && !stopping
            && Instant::now().duration_since(at) >= Duration::from_secs_f32(seconds)
        {
            session
                .send(&Request::StopRecording, &[])
                .map_err(|error| error.to_string())?;
            stopping = true;
        }
        match session.next(true).map_err(|error| error.to_string())? {
            Some(Reply::Frame { slot, .. }) => session
                .send(&Request::Release(slot), &[])
                .map_err(|error| error.to_string())?,
            Some(Reply::Recording {
                width,
                height,
                fps,
                encoder,
            }) => {
                eprintln!("braunctl: recording {width}x{height} at {fps} fps on {encoder}");
                started = Some(Instant::now());
            }
            Some(Reply::Recorded {
                frames,
                dropped,
                bytes,
            }) => {
                let elapsed = started.map_or(0.0, |at| at.elapsed().as_secs_f32());
                eprintln!(
                    "braunctl: {file}: {frames} frames, {dropped} dropped, {bytes} bytes, {elapsed:.2} s"
                );
                return Ok(());
            }
            Some(Reply::Failed(RECORDING, error)) => return Err(error),
            Some(Reply::Failed(0, error)) => return Err(error),
            Some(_) | None => {}
        }
    }
}
