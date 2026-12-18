//! A camera as braun knows it. The kernel says most of it: the sensor's
//! format, line time, exposure and gain ranges, which way it faces and how
//! it is mounted, and its lens. The sensor's profile and the device's
//! calibration (`profile`) add the rest.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::media::{self, ENT_F_CAM_SENSOR, ENT_F_LENS, Entity, Graph};
use crate::profile::{self, Calibration, GainModel};
use crate::timing;
use crate::v4l2::{self, cid};

/// Without a sensor profile: the usual 10-bit black level, and clipping a
/// little under full scale.
const BLACK: f32 = 64.0;
const WHITE: f32 = 1000.0;
/// Auto exposure uses at most this much analogue gain.
const MAX_ANALOGUE: f32 = 16.0;
/// The graphs braun can route: Qualcomm CAMSS and MediaTek ISP 6s SENINF+CAMSV.
const CAMSS: &str = "qcom-camss";
const MTK_SENINF: &str = "mtk-seninf";

/// How raw frames are routed and laid out in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pipeline {
    /// Qualcomm CAMSS: the sensor's samples as MIPI packs them (RAW10: 5
    /// bytes per 4 pixels; RAW12: 3 bytes per 2).
    QcomCamss,
    /// MediaTek ISP 6s: unpacked 10-bit left-aligned in 16-bit LE (`S*14`, `>> 4`).
    MtkSeninf { camsv: String, video: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    Front,
    Back,
    External,
}

impl Facing {
    pub fn name(self) -> &'static str {
        match self {
            Facing::Front => "front",
            Facing::Back => "back",
            Facing::External => "external",
        }
    }
}

/// What a camera is for among the phone's cameras.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Main,
    Ultrawide,
    Telephoto,
    /// Depth, macro or monochrome: not a camera to show on its own.
    Auxiliary,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Main => "main",
            Role::Ultrawide => "ultrawide",
            Role::Telephoto => "telephoto",
            Role::Auxiliary => "auxiliary",
        }
    }
}

/// How a raw frame's samples are laid out in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packing {
    /// MIPI RAW10: 4 pixels' high 8 bits, then a byte of their low 2 bits.
    Raw10,
    /// MIPI RAW12: 2 pixels' high 8 bits, then a byte of their low 4 bits.
    Raw12,
    /// 10 bits left-aligned in 14, in 16-bit little-endian words.
    Mtk16,
}

impl Packing {
    /// Sample `x` of `row`.
    #[inline]
    pub fn sample(self, row: &[u8], x: usize) -> u16 {
        match self {
            Packing::Raw10 => {
                let group = x / 4 * 5;
                let low = (row[group + 4] >> (2 * (x % 4))) & 3;
                (row[group + x % 4] as u16) << 2 | low as u16
            }
            Packing::Raw12 => {
                let group = x / 2 * 3;
                let low = (row[group + 2] >> (4 * (x % 2))) & 15;
                (row[group + x % 2] as u16) << 4 | low as u16
            }
            Packing::Mtk16 => (u16::from_le_bytes([row[2 * x], row[2 * x + 1]]) >> 4).min(1023),
        }
    }
}

/// The colour filter layout of the sensor's 2x2 cells.
#[derive(Clone, Copy, Debug)]
pub enum Bayer {
    Bggr,
    Gbrg,
    Grbg,
    Rggb,
}

impl Bayer {
    /// The layout and bits of the 10- and 12-bit Bayer media bus codes.
    pub fn from_code(code: u32) -> Option<(Self, u32)> {
        match code {
            0x3007 => Some((Bayer::Bggr, 10)),
            0x300e => Some((Bayer::Gbrg, 10)),
            0x300a => Some((Bayer::Grbg, 10)),
            0x300f => Some((Bayer::Rggb, 10)),
            0x3008 => Some((Bayer::Bggr, 12)),
            0x3010 => Some((Bayer::Gbrg, 12)),
            0x3011 => Some((Bayer::Grbg, 12)),
            0x3012 => Some((Bayer::Rggb, 12)),
            _ => None,
        }
    }

    /// The media bus code of this layout at `bits` (10 or 12).
    pub fn mbus_code(self, bits: u32) -> u32 {
        match (self, bits) {
            (Bayer::Bggr, 12) => 0x3008,
            (Bayer::Gbrg, 12) => 0x3010,
            (Bayer::Grbg, 12) => 0x3011,
            (Bayer::Rggb, 12) => 0x3012,
            (Bayer::Bggr, _) => 0x3007,
            (Bayer::Gbrg, _) => 0x300e,
            (Bayer::Grbg, _) => 0x300a,
            (Bayer::Rggb, _) => 0x300f,
        }
    }

    /// The MIPI packed pixel format Qualcomm CAMSS writes at `bits`.
    pub fn fourcc(self, bits: u32) -> u32 {
        let code = match (self, bits) {
            (Bayer::Bggr, 12) => *b"pBCC",
            (Bayer::Gbrg, 12) => *b"pGCC",
            (Bayer::Grbg, 12) => *b"pgCC",
            (Bayer::Rggb, 12) => *b"pRCC",
            (Bayer::Bggr, _) => *b"pBAA",
            (Bayer::Gbrg, _) => *b"pGAA",
            (Bayer::Grbg, _) => *b"pgAA",
            (Bayer::Rggb, _) => *b"pRAA",
        };
        u32::from_le_bytes(code)
    }

    /// The unpacked 16-bit LE pixel format MediaTek CAMSV writes (10-bit
    /// sample in bits 13..4, shifted right by 4).
    pub fn fourcc_u16(self) -> u32 {
        let code = match self {
            Bayer::Bggr => *b"BG14",
            Bayer::Gbrg => *b"GB14",
            Bayer::Grbg => *b"GR14",
            Bayer::Rggb => *b"RG14",
        };
        u32::from_le_bytes(code)
    }

    /// Where red, the two greens and blue sit in a cell, as (x, y).
    pub fn cell(self) -> [(usize, usize); 4] {
        match self {
            Bayer::Bggr => [(1, 1), (1, 0), (0, 1), (0, 0)],
            Bayer::Gbrg => [(0, 1), (0, 0), (1, 1), (1, 0)],
            Bayer::Grbg => [(1, 0), (0, 0), (1, 1), (0, 1)],
            Bayer::Rggb => [(0, 0), (1, 0), (0, 1), (1, 1)],
        }
    }
}

impl GainModel {
    pub fn gain(self, code: u32) -> f32 {
        let code = code as f32;
        (self.m0 * code + self.c0) / (self.m1 * code + self.c1)
    }

    pub fn code(self, gain: f32) -> u32 {
        ((self.c1 * gain - self.c0) / (self.m0 - self.m1 * gain))
            .round()
            .max(0.0) as u32
    }
}

/// One point of the illuminant locus: the R/G and B/G of grey under a
/// light of `ct` kelvin.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocusPoint {
    pub ct: f32,
    pub rg: f32,
    pub bg: f32,
}

/// A colour correction matrix from a light of `ct` kelvin on.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ccm {
    pub ct: f32,
    pub m: [f32; 9],
}

/// Lens shading grid nodes across and down the sensor.
pub const SHADING_COLUMNS: usize = 17;
pub const SHADING_ROWS: usize = 13;
pub const SHADING_NODES: usize = SHADING_COLUMNS * SHADING_ROWS;

#[derive(Clone)]
/// The gains, red, green and blue, that undo the lens's fall-off under a
/// light of `ct` kelvin: row by row, corner to corner over the sensor.
pub struct Shading {
    pub ct: f32,
    pub gains: [[f32; SHADING_NODES]; 3],
}

#[derive(Clone)]
pub struct Colour {
    /// Grey under the known illuminants, warm to cool; empty when the
    /// camera has no tuning, which leaves white balance to grey world.
    pub locus: Vec<LocusPoint>,
    /// By colour temperature, warm to cool; one matrix for all lights when
    /// there is one entry.
    pub ccms: Vec<Ccm>,
    /// Lens shading by colour temperature, warm to cool; empty for none.
    pub shading: Vec<Shading>,
}

impl Colour {
    /// No tuning: grey world white balance, the raw colours, no lens
    /// shading.
    pub fn untuned() -> Self {
        Self {
            locus: Vec::new(),
            ccms: vec![Ccm {
                ct: 5000.0,
                m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            }],
            shading: Vec::new(),
        }
    }
}

/// A second readout of the sensor, in a media bus code of its own, that
/// merges a high and a low conversion gain into one frame of more bits:
/// four times the headroom of the normal readout, used for video.
#[derive(Clone, Debug)]
pub struct Hdr {
    pub bayer: Bayer,
    pub bits: u32,
    /// Its 16:9 frame sizes.
    pub modes: Vec<(u32, u32)>,
    pub black: f32,
    pub clip: f32,
    /// Below this analogue gain the sensor stops merging.
    pub min_gain: f32,
    /// Codes over black the same light gives, against the normal readout's.
    pub sensitivity: f32,
}

/// A focus motor.
#[derive(Clone)]
pub struct Lens {
    /// Its media entity.
    pub entity: String,
    /// The positions the focus sweep covers.
    pub travel: RangeInclusive<u32>,
    /// Lens position before the first focus sweep ends.
    pub start: u32,
}

#[derive(Clone)]
pub struct Camera {
    /// How clients name it: the sensor's driver, with its I2C address when
    /// the phone has two of the same sensor. Also its calibration's name.
    pub id: String,
    /// The sensor's driver: its profile's name.
    pub model: String,
    /// Shown in messages: the model in capitals.
    pub name: String,
    /// The sensor's media entity and the graph it is in.
    pub entity: String,
    pub media: PathBuf,
    /// The entity the sensor sends to: its CSIPHY or SENINF.
    pub phy: String,
    pub pipeline: Pipeline,
    pub facing: Facing,
    pub role: Option<Role>,
    /// The zoom at which the main camera shows what this one does; 1 for
    /// the main camera, none when the device does not say.
    pub zoom: Option<f32>,
    /// The mode it streams in: photos and the preview take the one the
    /// sensor was in, video may take another (`Device::open` says which).
    pub width: u32,
    pub height: u32,
    /// The sensor's modes it may stream in: the frame sizes it gives,
    /// without `full`.
    pub modes: Vec<(u32, u32)>,
    /// The mode its sensor profile names for photos in full resolution,
    /// when the sensor gives it.
    pub full: Option<(u32, u32)>,
    pub bayer: Bayer,
    /// Bits a sample: 10, or 12 in the HDR readout.
    pub bits: u32,
    /// In the readout's codes.
    pub black: f32,
    /// A raw sample at or over this is clipped.
    pub clip: f32,
    /// Codes over black the same light gives, against the sensor's normal
    /// readout: 1 there.
    pub sensitivity: f32,
    /// Line time in microseconds of the mode it streams in: exposure lines
    /// to time. Every mode has its own; `Device::open` reads it.
    pub line_us: f32,
    pub min_lines: u32,
    pub max_lines: u32,
    /// Exposure lines are a multiple of this.
    pub line_step: u32,
    /// How gain codes map to gain; none when nothing says, and the gain
    /// stays as it is.
    pub gain: Option<GainModel>,
    pub gain_codes: RangeInclusive<u32>,
    /// The most analogue gain auto exposure uses.
    pub max_gain: f32,
    /// The least: 1, or what the HDR readout needs to merge.
    pub min_gain: f32,
    /// The HDR readout, when the sensor profile declares one and the
    /// sensor gives it in 16:9; none in that readout itself.
    pub hdr: Option<Hdr>,
    /// Clockwise turn that puts the image upright on the phone held
    /// upright.
    pub rotation: u32,
    /// The preview is mirrored, as a mirror would show it; photos are kept
    /// as the scene is.
    pub mirror: bool,
    pub lens: Option<Lens>,
    pub colour: Colour,
    /// The calibration has its colour.
    pub tuned: bool,
    /// What was assumed for it, or left out.
    pub notes: Vec<String>,
}

impl Camera {
    /// The gain code for `gain`, within the sensor's range and at least
    /// `min_gain`; none when the gain is not known.
    pub fn gain_code(&self, gain: f32) -> Option<u32> {
        let (start, end) = (*self.gain_codes.start(), *self.gain_codes.end());
        self.gain.map(|model| {
            let code = model.code(gain.max(self.min_gain)).clamp(start, end);
            if model.gain(code) >= self.min_gain {
                return code;
            }
            // Rounded under the least gain: the next code that is not.
            [code.saturating_add(1), code.saturating_sub(1)]
                .into_iter()
                .map(|next| next.clamp(start, end))
                .find(|&next| model.gain(next) >= self.min_gain)
                .unwrap_or(code)
        })
    }

    /// The gain the sensor really applies when asked for `gain`.
    pub fn applied_gain(&self, gain: f32) -> f32 {
        match (self.gain, self.gain_code(gain)) {
            (Some(model), Some(code)) => model.gain(code),
            _ => 1.0,
        }
    }

    /// How its frames' samples are laid out.
    pub fn packing(&self) -> Packing {
        match (&self.pipeline, self.bits) {
            (Pipeline::MtkSeninf { .. }, _) => Packing::Mtk16,
            (Pipeline::QcomCamss, 12) => Packing::Raw12,
            (Pipeline::QcomCamss, _) => Packing::Raw10,
        }
    }

    /// The largest code a sample has: 1023 at 10 bits.
    pub fn full(&self) -> f32 {
        ((1u32 << self.bits) - 1) as f32
    }

    /// Raw codes to light: over black, 1 at full scale.
    pub fn scale(&self) -> f32 {
        1.0 / (self.full() - self.black)
    }

    /// The light the same exposure shows as, against the sensor's normal
    /// readout: an exposure carried from one readout to the other is
    /// divided by it.
    pub fn response(&self) -> f32 {
        self.sensitivity * self.scale() * (1023.0 - BLACK)
    }

    /// Codes below clipping over which a cell goes to white: `CLIP_RAMP`
    /// at 10 bits, as wide in light at more.
    pub fn clip_ramp(&self) -> f32 {
        crate::isp::CLIP_RAMP * self.full() / 1023.0
    }

    /// The sample at `x` of a raw frame row, in the readout's codes.
    #[inline]
    pub fn sample(&self, row: &[u8], x: usize) -> f32 {
        self.packing().sample(row, x) as f32
    }

    /// This camera in its HDR readout, when it has one.
    pub fn in_hdr(&self) -> Option<Camera> {
        let hdr = self.hdr.clone()?;
        let mut camera = self.clone();
        camera.bayer = hdr.bayer;
        camera.bits = hdr.bits;
        camera.modes = hdr.modes;
        camera.black = hdr.black;
        camera.clip = hdr.clip;
        camera.sensitivity = hdr.sensitivity;
        camera.min_gain = hdr.min_gain.min(camera.max_gain);
        camera.hdr = None;
        Some(camera)
    }

    /// The mode for photos and the preview: the one the sensor was in when
    /// braun found it.
    pub fn photo_mode(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The mode to record `width` x `height` from, one cell a pixel, no
    /// larger than the photo mode: the largest 16:9 mode with the cells for
    /// it; without one, a 16:9 mode as wide as the photo mode (it sees as
    /// much, and reads out faster); else the photo mode, whose middle is
    /// cropped to 16:9.
    pub fn video_mode(&self, width: u32, height: u32) -> (u32, u32) {
        let photo = self.photo_mode();
        let wide: Vec<(u32, u32)> = self
            .modes
            .iter()
            .copied()
            .filter(|&(w, h)| wide(w, h) && w <= photo.0 && h <= photo.1)
            .collect();
        let enough: Vec<(u32, u32)> = wide
            .iter()
            .copied()
            .filter(|&(w, h)| w / 2 >= width && h / 2 >= height)
            .collect();
        largest(&enough)
            .or_else(|| largest(&wide).filter(|&(w, _)| w >= photo.0))
            .unwrap_or(photo)
    }

    /// The frame's size once turned upright.
    pub fn upright(&self) -> (u32, u32) {
        let (width, height) = turned(self.width as usize, self.height as usize, self.rotation);
        (width as u32, height as u32)
    }
}

/// Takes the full resolution mode a sensor profile names out of `modes`,
/// with every mode as wide or wider (its 16:9 crop): the preview, video and
/// photos keep to the rest. None, and `modes` as they were, when the profile names
/// none, the sensor does not give it, or nothing would be left.
fn full_resolution(
    modes: &mut Vec<(u32, u32)>,
    named: Option<[u32; 2]>,
    notes: &mut Vec<String>,
) -> Option<(u32, u32)> {
    let [width, height] = named?;
    if !modes.contains(&(width, height)) {
        notes.push(format!(
            "full resolution {width}x{height}: the sensor does not give it"
        ));
        return None;
    }
    let streamed = |&(w, _): &(u32, u32)| w < width;
    if !modes.iter().any(streamed) {
        notes.push(format!(
            "full resolution {width}x{height}: no smaller mode to stream in"
        ));
        return None;
    }
    modes.retain(streamed);
    Some((width, height))
}

fn largest(modes: &[(u32, u32)]) -> Option<(u32, u32)> {
    modes
        .iter()
        .copied()
        .max_by_key(|&(width, height)| width as u64 * height as u64)
}

/// The cameras found, and the sensors that are not cameras braun can open,
/// with why.
pub struct Discovery {
    pub cameras: Vec<Camera>,
    pub skipped: Vec<String>,
}

/// Every camera the media graphs have.
pub fn discover() -> Discovery {
    let mut cameras = Vec::new();
    let mut skipped = Vec::new();
    for path in media::devices() {
        let graph = match Graph::open(&path) {
            Ok(graph) => graph,
            Err(error) => {
                skipped.push(format!("{}: {error}", path.display()));
                continue;
            }
        };
        for entity in graph
            .entities
            .iter()
            .filter(|entity| entity.function == ENT_F_CAM_SENSOR)
        {
            if graph.driver != CAMSS && graph.driver != MTK_SENINF {
                skipped.push(format!(
                    "{}: braun cannot route {} graphs",
                    entity.name, graph.driver
                ));
                continue;
            }
            match probe(&graph, &path, entity) {
                Ok(camera) => cameras.push(camera),
                Err(error) => skipped.push(format!("{}: {error}", entity.name)),
            }
        }
    }
    // Two of the same sensor are told apart by their address, or by their
    // receiver when they share it on two buses.
    let models: Vec<String> = cameras.iter().map(|camera| camera.model.clone()).collect();
    for camera in &mut cameras {
        if models
            .iter()
            .filter(|model| **model == camera.model)
            .count()
            > 1
        {
            let address = camera.entity.rsplit('-').next().unwrap_or_default();
            camera.id = format!("{}-{address}", camera.model);
        }
    }
    let ids: Vec<String> = cameras.iter().map(|camera| camera.id.clone()).collect();
    for camera in &mut cameras {
        if ids.iter().filter(|id| **id == camera.id).count() > 1 {
            let phy = camera.phy.strip_prefix("msm_").unwrap_or(&camera.phy);
            camera.id = format!("{}-{phy}", camera.model);
        }
        match profile::calibration(&camera.id) {
            Ok(Some(calibration)) => calibrate(camera, &calibration),
            Ok(None) => camera.notes.push("no calibration: untuned".into()),
            Err(error) => camera.notes.push(format!("{error}: untuned")),
        }
    }
    Discovery { cameras, skipped }
}

fn error(what: &'static str) -> impl Fn(std::io::Error) -> String {
    move |error| format!("{what}: {error}")
}

/// The kernel's facts about the sensor `entity` and its lens, with its
/// sensor profile.
fn probe(graph: &Graph, media: &Path, entity: &Entity) -> Result<Camera, String> {
    let node = entity.node.as_deref().ok_or("no device node")?;
    let sensor = v4l2::open(node).map_err(error("opening"))?;
    // The mode the sensor's driver starts in, not the active one: that is
    // whatever the last user left, a recording's mode when braun stopped
    // while it recorded. A driver with no TRY format gives the active one.
    let format = match v4l2::subdev_starting_format(&sensor, 0) {
        Ok(format) if format.width > 0 && format.code != 0 => format,
        _ => v4l2::subdev_format(&sensor, 0).map_err(error("format"))?,
    };
    // A sensor left in a 12-bit readout has its 10-bit one too.
    let bayer = Bayer::from_code(format.code)
        .map(|(bayer, _)| bayer)
        .ok_or_else(|| format!("format 0x{:04x} is not 10-bit Bayer", format.code))?;
    let mut modes = v4l2::frame_sizes(&sensor, 0, bayer.mbus_code(10));
    if !modes.contains(&(format.width, format.height)) {
        modes.push((format.width, format.height));
    }
    let exposure = v4l2::range(&sensor, cid::EXPOSURE).map_err(error("exposure"))?;
    let hblank = v4l2::value(&sensor, cid::HBLANK).map_err(error("horizontal blanking"))?;
    let pixel_rate = v4l2::value(&sensor, cid::PIXEL_RATE).map_err(error("pixel rate"))?;
    // The line time of that mode as it is set now; `Device::open` reads it
    // again for the mode it sets.
    let line_us = timing::line_us(format.width, hblank, pixel_rate).ok_or("no pixel rate")?;
    let mut notes = Vec::new();
    let facing = match v4l2::value(&sensor, cid::CAMERA_ORIENTATION) {
        Ok(0) => Facing::Front,
        Ok(2) => Facing::External,
        Ok(_) => Facing::Back,
        Err(_) => {
            notes.push("no orientation: back assumed".into());
            Facing::Back
        }
    };
    let rotation = v4l2::value(&sensor, cid::CAMERA_SENSOR_ROTATION).unwrap_or_else(|_| {
        notes.push("no rotation: none assumed".into());
        0
    });

    let model = entity
        .name
        .split(' ')
        .next()
        .unwrap_or(&entity.name)
        .to_string();
    let sensor_profile = match profile::sensor(&model) {
        Ok(Some(found)) => found,
        Ok(None) => {
            notes.push("no sensor profile".into());
            Default::default()
        }
        Err(error) => {
            notes.push(format!("{error}: ignored"));
            Default::default()
        }
    };
    let gain_range = v4l2::range(&sensor, cid::ANALOGUE_GAIN).ok();
    let gain_codes = gain_range.map_or(0..=0, |range| {
        range.min.max(0) as u32..=range.max.max(0) as u32
    });
    let gain = sensor_profile.analogue_gain.or_else(|| {
        // The usual linear code, with its least as 1x.
        let unit = *gain_codes.start();
        (gain_range.is_some() && unit > 0).then(|| {
            notes.push(format!("gain assumed code / {unit}"));
            GainModel {
                m0: 1.0,
                c0: 0.0,
                m1: 0.0,
                c1: unit as f32,
            }
        })
    });
    if gain.is_none() {
        notes.push("gain unknown: left as it is".into());
    }
    let max_gain = match gain {
        Some(model) => sensor_profile
            .max_gain
            .unwrap_or(MAX_ANALOGUE)
            .min(model.gain(*gain_codes.end()))
            .max(1.0),
        None => 1.0,
    };

    let hdr = sensor_profile
        .hdr
        .as_ref()
        .and_then(|profile| hdr(&sensor, profile, graph.driver == CAMSS, &mut notes));
    // Photos and the preview stream in the mode the sensor is in, as its
    // driver chose it; a full resolution mode the profile names is left for
    // photos asked in it, and the sensor starts in the largest other mode
    // if it was in that one.
    let full = full_resolution(&mut modes, sensor_profile.full_resolution, &mut notes);
    let (width, height) = if full == Some((format.width, format.height)) {
        largest(&modes).unwrap_or((format.width, format.height))
    } else {
        (format.width, format.height)
    };

    let lens = graph
        .ancillaries_of(entity)
        .into_iter()
        .find(|ancillary| ancillary.function == ENT_F_LENS)
        .and_then(|lens| {
            let file = graph.node(&lens.name).ok()?;
            let range = v4l2::range(&file, cid::FOCUS_ABSOLUTE).ok()?;
            let (min, max) = (range.min.max(0) as u32, range.max.max(0) as u32);
            Some(Lens {
                entity: lens.name.clone(),
                travel: min..=max,
                start: min + (max - min) / 2,
            })
        });
    let phy_entity = graph
        .sinks_of(entity)
        .into_iter()
        .next()
        .ok_or("not linked to a receiver")?;
    let phy = phy_entity.name.clone();
    let pipeline = if graph.driver == MTK_SENINF {
        let camsv_entity = graph
            .sinks_of(phy_entity)
            .into_iter()
            .next()
            .ok_or("seninf not linked to a camsv")?;
        let video_entity = graph
            .sinks_of(camsv_entity)
            .into_iter()
            .next()
            .ok_or("camsv not linked to a video node")?;
        Pipeline::MtkSeninf {
            camsv: camsv_entity.name.clone(),
            video: video_entity.name.clone(),
        }
    } else {
        Pipeline::QcomCamss
    };

    Ok(Camera {
        id: model.clone(),
        name: model.to_uppercase(),
        model,
        entity: entity.name.clone(),
        media: media.to_path_buf(),
        phy,
        pipeline,
        facing,
        role: None,
        zoom: None,
        width,
        height,
        modes,
        full,
        bayer,
        bits: 10,
        black: sensor_profile.black.unwrap_or(BLACK),
        clip: sensor_profile.white.unwrap_or(WHITE),
        sensitivity: 1.0,
        line_us,
        min_lines: exposure.min.max(1) as u32,
        max_lines: exposure.max.max(1) as u32,
        line_step: exposure.step.max(1) as u32,
        gain,
        gain_codes,
        max_gain,
        min_gain: 1.0,
        hdr,
        rotation: clockwise(rotation as u32),
        mirror: facing == Facing::Front,
        lens,
        colour: Colour::untuned(),
        tuned: false,
        notes,
    })
}

/// The HDR readout `profile` declares, if the sensor gives its code in a
/// 16:9 size and the pipeline can take it: CAMSS writes 12-bit as it
/// comes, MediaTek's CAMSV path is braun's at 10 bits only.
fn hdr(
    sensor: &std::fs::File,
    profile: &profile::HdrProfile,
    camss: bool,
    notes: &mut Vec<String>,
) -> Option<Hdr> {
    let code = profile.code;
    let Some((bayer, bits)) = Bayer::from_code(code).filter(|&(_, bits)| bits == 12) else {
        notes.push(format!("hdr: 0x{code:04x} is not 12-bit Bayer: no HDR"));
        return None;
    };
    if !camss {
        notes.push("hdr: not on this pipeline".into());
        return None;
    }
    let codes = v4l2::mbus_codes(sensor, 0);
    if !codes.is_empty() && !codes.contains(&code) {
        notes.push(format!("hdr: the sensor does not give 0x{code:04x}"));
        return None;
    }
    let modes: Vec<(u32, u32)> = v4l2::frame_sizes(sensor, 0, code)
        .into_iter()
        .filter(|&(width, height)| wide(width, height))
        .collect();
    if modes.is_empty() {
        notes.push(format!("hdr: no 16:9 size in 0x{code:04x}"));
        return None;
    }
    Some(Hdr {
        bayer,
        bits,
        modes,
        black: profile.black,
        clip: profile.white,
        min_gain: profile.min_gain.unwrap_or(1.0).max(1.0),
        sensitivity: profile.sensitivity.unwrap_or(1.0),
    })
}

/// A 16:9 frame size.
fn wide(width: u32, height: u32) -> bool {
    (width as f32 / height as f32 - 16.0 / 9.0).abs() < 0.03
}

/// The kernel's rotation is the counter-clockwise correction.
fn clockwise(correction: u32) -> u32 {
    (360 - correction % 360) % 360
}

fn calibrate(camera: &mut Camera, calibration: &Calibration) {
    camera.role = calibration.role;
    camera.zoom = calibration
        .zoom
        .or((calibration.role == Some(Role::Main)).then_some(1.0));
    if let Some(rotation) = calibration.rotation {
        camera.rotation = clockwise(rotation);
    }
    if let (Some(lens), Some(focus)) = (&mut camera.lens, &calibration.focus) {
        let (min, max) = (*lens.travel.start(), *lens.travel.end());
        let [from, to] = focus.travel.map(|position| position.clamp(min, max));
        if from < to {
            lens.travel = from..=to;
            lens.start = focus
                .start
                .unwrap_or(from + (to - from) / 2)
                .clamp(from, to);
        } else {
            camera
                .notes
                .push("focus travel empty: the whole travel used".into());
        }
    }
    if calibration.has_colour() {
        match calibration.colour() {
            Ok(colour) => {
                camera.colour = colour;
                camera.tuned = true;
            }
            Err(error) => camera
                .notes
                .push(format!("calibration colour: {error}: untuned")),
        }
    } else {
        camera
            .notes
            .push("calibration has no colour: untuned".into());
    }
}

/// Where pixel (x, y) of a `width` x `height` image lands once turned
/// `rotation` degrees clockwise and mirrored if `mirror`, and the turned
/// image's size.
pub fn place(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    rotation: u32,
    mirror: bool,
) -> (usize, usize) {
    let (out_width, _) = turned(width, height, rotation);
    let (ox, oy) = match rotation {
        90 => (height - 1 - y, x),
        180 => (width - 1 - x, height - 1 - y),
        270 => (y, width - 1 - x),
        _ => (x, y),
    };
    if mirror {
        (out_width - 1 - ox, oy)
    } else {
        (ox, oy)
    }
}

pub fn turned(width: usize, height: usize, rotation: u32) -> (usize, usize) {
    if rotation % 180 == 90 {
        (height, width)
    } else {
        (width, height)
    }
}

#[cfg(test)]
pub(crate) fn tests_camera() -> Camera {
    Camera {
        id: "test".into(),
        model: "test".into(),
        name: "TEST".into(),
        entity: String::new(),
        media: PathBuf::new(),
        phy: String::new(),
        pipeline: Pipeline::QcomCamss,
        facing: Facing::Back,
        role: None,
        zoom: None,
        width: 4096,
        height: 3072,
        modes: Vec::new(),
        full: None,
        bayer: Bayer::Rggb,
        bits: 10,
        black: BLACK,
        clip: WHITE,
        sensitivity: 1.0,
        line_us: 10.0,
        min_lines: 1,
        max_lines: 3000,
        line_step: 1,
        gain: None,
        gain_codes: 0..=0,
        max_gain: 1.0,
        min_gain: 1.0,
        hdr: None,
        rotation: 0,
        mirror: false,
        lens: None,
        colour: Colour::untuned(),
        tuned: false,
        notes: Vec::new(),
    }
}

/// `samples` as MIPI packs them at `bits` (10 or 12), for tests.
#[cfg(test)]
pub(crate) fn pack(samples: &[u16], bits: u32) -> Vec<u8> {
    let mut row = Vec::new();
    if bits == 12 {
        for pair in samples.chunks(2) {
            let (p0, p1) = (pair[0], pair.get(1).copied().unwrap_or(0));
            row.extend([(p0 >> 4) as u8, (p1 >> 4) as u8]);
            row.push((p0 & 15) as u8 | ((p1 & 15) as u8) << 4);
        }
    } else {
        for quad in samples.chunks(4) {
            let mut low = 0u8;
            for (index, &sample) in quad.iter().enumerate() {
                row.push((sample >> 2) as u8);
                low |= ((sample & 3) as u8) << (2 * index);
            }
            row.extend(std::iter::repeat_n(0, 4 - quad.len()));
            row.push(low);
        }
    }
    row
}

#[cfg(test)]
mod tests {
    use super::{Bayer, GainModel, Packing, clockwise, pack};

    #[test]
    fn gain_models() {
        let sony = GainModel {
            m0: 0.0,
            c0: 16384.0,
            m1: -1.0,
            c1: 16384.0,
        };
        assert_eq!(sony.code(1.0), 0);
        assert_eq!(sony.code(16.0), 15360);
        assert!((sony.gain(15360) - 16.0).abs() < 1e-3);
        let linear = GainModel {
            m0: 1.0,
            c0: 0.0,
            m1: 0.0,
            c1: 1024.0,
        };
        assert_eq!(linear.code(16.0), 0x4000);
        assert!((linear.gain(0x0400) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn video_modes() {
        let mut camera = super::tests_camera();
        camera.modes = vec![(4096, 3072), (4096, 2304), (3840, 2160), (2048, 1152)];
        assert_eq!(camera.photo_mode(), (4096, 3072));
        assert_eq!(camera.video_mode(1920, 1080), (4096, 2304));
        (camera.width, camera.height) = (3280, 2464);
        camera.modes = vec![(3280, 2464), (3280, 1856), (3136, 1760), (1632, 1224)];
        assert_eq!(camera.video_mode(1920, 1080), (3280, 1856));
        (camera.width, camera.height) = (4096, 3072);
        camera.modes = vec![(4096, 3072)];
        assert_eq!(camera.video_mode(1920, 1080), (4096, 3072));
    }

    /// The sensors on phones braun already ran on, without
    /// `full_resolution` in their profiles: the mode they are in stays
    /// the photo and preview mode, and video takes nothing larger.
    #[test]
    fn modes_without_full_resolution_stay() {
        let mut notes = Vec::new();
        // roadstr: s5kgnj and s5kjn1 start binned and list their remosaic.
        for (start, all) in [
            ((4096, 3072), vec![(4096, 3072), (8192, 6144)]),
            ((4080, 3072), vec![(4080, 3072), (8160, 6144)]),
            // aston and vili: imx355 starts at 3280x2464, bins to 1640.
            (
                (3280, 2464),
                vec![
                    (3280, 2464),
                    (3268, 2448),
                    (3264, 2448),
                    (1940, 1096),
                    (1936, 1096),
                    (1924, 1080),
                    (1920, 1080),
                    (1640, 1232),
                    (1640, 922),
                    (1300, 736),
                ],
            ),
        ] {
            let mut modes = all.clone();
            assert_eq!(super::full_resolution(&mut modes, None, &mut notes), None);
            assert_eq!(modes, all);
            let mut camera = super::tests_camera();
            (camera.width, camera.height) = start;
            camera.modes = modes;
            assert_eq!(camera.photo_mode(), start);
            let video = camera.video_mode(1920, 1080);
            assert!(video.0 <= start.0 && video.1 <= start.1, "{video:?}");
        }
        assert!(notes.is_empty());
    }

    #[test]
    fn full_resolution_modes_stay_out_of_streaming() {
        let mut notes = Vec::new();
        let mut modes = vec![
            (4096, 3072),
            (4096, 2304),
            (3840, 2160),
            (2048, 1152),
            (8192, 4608),
            (8192, 6144),
        ];
        assert_eq!(
            super::full_resolution(&mut modes, Some([8192, 6144]), &mut notes),
            Some((8192, 6144))
        );
        assert_eq!(
            modes,
            [(4096, 3072), (4096, 2304), (3840, 2160), (2048, 1152)]
        );
        // A mode the sensor does not give, or the only one, is not taken.
        let mut modes = vec![(4096, 3072), (2048, 1152)];
        assert_eq!(
            super::full_resolution(&mut modes, Some([8192, 6144]), &mut notes),
            None
        );
        let mut modes = vec![(8192, 6144)];
        assert_eq!(
            super::full_resolution(&mut modes, Some([8192, 6144]), &mut notes),
            None
        );
        assert_eq!(modes, [(8192, 6144)]);
        assert_eq!(notes.len(), 2);
    }

    #[test]
    fn raw12_unpacks_as_camss_writes_it() {
        // P0 = (b0 << 4) | (b2 & 15), P1 = (b1 << 4) | (b2 >> 4).
        let row = [0xab, 0xcd, 0x21, 0x04, 0xf3, 0x0f];
        assert_eq!(Packing::Raw12.sample(&row, 0), 0xab1);
        assert_eq!(Packing::Raw12.sample(&row, 1), 0xcd2);
        assert_eq!(Packing::Raw12.sample(&row, 2), 0x04f);
        assert_eq!(Packing::Raw12.sample(&row, 3), 0xf30);
        let samples: Vec<u16> = (0..4096).map(|x| (x * 7919 % 4096) as u16).collect();
        let row = pack(&samples, 12);
        assert_eq!(row.len(), 6144);
        for (x, &sample) in samples.iter().enumerate() {
            assert_eq!(Packing::Raw12.sample(&row, x), sample, "{x}");
        }
    }

    #[test]
    fn raw10_unpacks_as_before() {
        let samples: Vec<u16> = (0..4096).map(|x| (x * 7919 % 1024) as u16).collect();
        let row = pack(&samples, 10);
        assert_eq!(row.len(), 5120);
        for (x, &sample) in samples.iter().enumerate() {
            assert_eq!(Packing::Raw10.sample(&row, x), sample, "{x}");
        }
        let words = [0x3ff0u16, 0x0400, 0xfff0];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        assert_eq!(Packing::Mtk16.sample(&bytes, 0), 1023);
        assert_eq!(Packing::Mtk16.sample(&bytes, 1), 64);
        assert_eq!(Packing::Mtk16.sample(&bytes, 2), 1023);
    }

    #[test]
    fn bayer_codes_by_bits() {
        for code in [
            0x3007, 0x300e, 0x300a, 0x300f, 0x3008, 0x3010, 0x3011, 0x3012,
        ] {
            let (bayer, bits) = Bayer::from_code(code).unwrap();
            assert_eq!(bayer.mbus_code(bits), code);
        }
        assert_eq!(Bayer::Rggb.fourcc(12), u32::from_le_bytes(*b"pRCC"));
        assert_eq!(Bayer::Bggr.fourcc(10), u32::from_le_bytes(*b"pBAA"));
        assert!(Bayer::from_code(0x300b).is_none());
    }

    #[test]
    fn hdr_readout_keeps_its_least_gain() {
        let mut camera = super::tests_camera();
        camera.gain = Some(GainModel {
            m0: 0.0,
            c0: 16384.0,
            m1: -1.0,
            c1: 16384.0,
        });
        camera.gain_codes = 0..=15360;
        camera.max_gain = 16.0;
        camera.modes = vec![(4096, 3072), (4096, 2304)];
        assert_eq!(camera.gain_code(1.0), Some(0));
        camera.hdr = Some(super::Hdr {
            bayer: Bayer::Rggb,
            bits: 12,
            modes: vec![(4096, 2304)],
            black: 64.0,
            clip: 3900.0,
            min_gain: 1.33,
            sensitivity: 1.0,
        });
        let hdr = camera.in_hdr().unwrap();
        assert_eq!(
            (hdr.bits, hdr.packing(), hdr.full()),
            (12, Packing::Raw12, 4095.0)
        );
        assert_eq!(hdr.video_mode(1920, 1080), (4096, 2304));
        for gain in [0.5, 1.0, 1.2, 1.33, 1.3301] {
            let code = hdr.gain_code(gain).unwrap();
            assert!(code >= 4065, "{gain}: {code}");
            assert!(hdr.applied_gain(gain) >= 1.33);
        }
        assert_eq!(hdr.gain_code(16.0), Some(15360));
        assert!((hdr.clip_ramp() / hdr.full() - camera.clip_ramp() / camera.full()).abs() < 1e-6);
    }

    #[test]
    fn rotations() {
        assert_eq!(clockwise(270), 90);
        assert_eq!(clockwise(90), 270);
        assert_eq!(clockwise(0), 0);
        assert_eq!(clockwise(180), 180);
    }
}
