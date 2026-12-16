//! A recording: the camera's frames turned to NV12, encoded, and written as
//! fragmented MP4 by a thread of its own, so a slow file never holds up the
//! camera. With a GPU that imports both, the frames go from the camera's
//! buffers to the encoder's on it, without a copy; otherwise the CPU turns
//! them.

use std::fs::File;
use std::io::{self, BufWriter};
use std::os::fd::RawFd;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use crate::camera::Camera;
use crate::encode::{Codec, Encoder, Packet, Settings};
use crate::gpu::{Gpu, GpuVideo, VideoTarget};
use crate::isp::{self, Rendering, Tone};
use crate::mp4::{self, Track};
use crate::proto::Recording;

/// What braun records when the client leaves it to braun.
const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const FPS: u32 = 30;

enum Message {
    /// The encoder's parameter sets, once it has given them all.
    Headers(Vec<Vec<u8>>),
    Packet(Packet),
    Stop,
}

/// What a finished recording was.
pub struct Summary {
    pub frames: u64,
    pub dropped: u64,
    pub bytes: u64,
}

/// The size `recording` asks for, or braun's.
pub fn wanted(recording: &Recording) -> (u32, u32) {
    if recording.width > 0 && recording.height > 0 {
        (recording.width, recording.height)
    } else {
        (WIDTH, HEIGHT)
    }
}

/// The frame rate `recording` asks for, or braun's.
pub fn fps(recording: &Recording) -> u32 {
    if recording.fps > 0 {
        recording.fps
    } else {
        FPS
    }
}

pub struct Recorder {
    encoder: Encoder,
    width: usize,
    height: usize,
    pub fps: u32,
    sender: Sender<Message>,
    writer: Option<JoinHandle<io::Result<(u64, u64)>>>,
    pub dropped: u64,
    pub submitted: u64,
    /// The last frame's count from the camera.
    sequence: Option<u32>,
    gpu: Option<GpuVideo>,
    /// The encoder buffer the GPU is writing, and its frame's time.
    pending: Option<(usize, i64)>,
    /// The parameter sets went to the writer.
    headers_sent: bool,
}

/// The camera's side of a GPU recording: its GPU, its buffers' DMA-BUFs
/// and their row length.
pub struct Source<'a> {
    pub gpu: &'a std::sync::Arc<Gpu>,
    pub dmabufs: &'a [Option<(RawFd, usize)>],
    pub stride: usize,
}

/// The size to record from a camera whose frame is `cells_x` x `cells_y`
/// cells, as near `wanted` as fits, 16:9: whole macroblocks across and an
/// even height.
pub fn fit(wanted: (u32, u32), cells_x: u32, cells_y: u32) -> (u32, u32) {
    let (mut width, mut height) = wanted;
    if width > cells_x || height > cells_y {
        width = cells_x.min(cells_y * 16 / 9) & !15;
        height = (width * 9 / 16) & !1;
    }
    (width & !15, height & !1)
}

impl Recorder {
    /// Starts recording `camera`'s frames into `file`.
    pub fn start(
        camera: &Camera,
        recording: &Recording,
        file: File,
        source: Option<Source<'_>>,
    ) -> io::Result<Self> {
        let codec = if recording.hevc {
            Codec::Hevc
        } else {
            Codec::H264
        };
        let (width, height) = fit(wanted(recording), camera.width / 2, camera.height / 2);
        if width == 0 || height == 0 {
            return Err(io::Error::other(
                "the camera's frame is too small to record",
            ));
        }
        let fps = if recording.fps > 0 {
            recording.fps
        } else {
            FPS
        };
        let bitrate = if recording.bitrate > 0 {
            recording.bitrate
        } else {
            Settings::default_bitrate(codec, width, height, fps)
        };
        let encoder = Encoder::open(&Settings {
            codec,
            width,
            height,
            fps,
            bitrate,
        })?;
        let layout = encoder.layout();
        let gpu = source.and_then(|source| {
            let target = VideoTarget {
                width,
                height,
                stride: layout.stride,
                uv_offset: layout.uv_offset,
            };
            source
                .gpu
                .open_video(source.dmabufs, source.stride, &encoder.dmabufs(), target)
                .inspect_err(|reason| {
                    eprintln!("braun: {}: video on the CPU ({reason})", camera.id)
                })
                .ok()
        });
        let track = Track {
            codec,
            width,
            height,
            rotation: camera.rotation,
        };
        let (sender, receiver) = mpsc::channel();
        let writer = std::thread::Builder::new()
            .name("braun mp4".into())
            .spawn(move || write(receiver, BufWriter::with_capacity(1 << 20, file), track))?;
        Ok(Self {
            encoder,
            width: width as usize,
            height: height as usize,
            fps,
            sender,
            writer: Some(writer),
            dropped: 0,
            submitted: 0,
            sequence: None,
            gpu,
            pending: None,
            headers_sent: false,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width as u32, self.height as u32)
    }

    pub fn encoder_name(&self) -> String {
        self.encoder.name()
    }

    pub fn notes(&self) -> &[String] {
        self.encoder.notes()
    }

    /// Whether the GPU turns the frames.
    pub fn on_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// Hands the frame the GPU was turning to the encoder, once it is
    /// done: before its camera buffer goes back to the camera.
    pub fn settle(&mut self) -> io::Result<()> {
        if let Some((index, pts_us)) = self.pending.take() {
            if let Some(gpu) = &mut self.gpu {
                gpu.wait_last().map_err(io::Error::other)?;
            }
            self.encoder.submit(index, pts_us)?;
            self.submitted += 1;
        }
        Ok(())
    }

    /// Turns raw frame `data` (camera buffer `raw`), taken at `pts_us`
    /// and counted `sequence` by the camera, to NV12 and hands it to the
    /// encoder: on the GPU, it starts there and goes to the encoder at the
    /// next `settle`. A frame the encoder has no room for is dropped, and
    /// so were the ones the count skips.
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        raw: usize,
        data: &[u8],
        stride: usize,
        camera: &Camera,
        rendering: &Rendering,
        digital: f32,
        tone: &Tone,
        pts_us: i64,
        sequence: u32,
    ) -> io::Result<()> {
        if let Some(last) = self.sequence {
            self.dropped += u64::from(sequence.wrapping_sub(last).saturating_sub(1));
        }
        self.sequence = Some(sequence);
        self.settle()?;
        match self.encoder.input()? {
            Some(index) if self.gpu.is_some() => {
                let gpu = self.gpu.as_mut().expect("a GPU");
                gpu.submit(raw, index, camera, rendering, digital)
                    .map_err(io::Error::other)?;
                self.pending = Some((index, pts_us));
            }
            Some(index) => {
                let layout = self.encoder.layout();
                let planes = self.encoder.planes(index);
                isp::video(
                    data,
                    stride,
                    camera,
                    rendering,
                    digital,
                    tone,
                    (self.width, self.height),
                    planes.y,
                    planes.uv,
                    layout.stride,
                );
                self.encoder.submit(index, pts_us)?;
                self.submitted += 1;
            }
            None => self.dropped += 1,
        }
        self.collect(0)
    }

    /// Passes the encoded frames ready to the writer.
    fn collect(&mut self, wait_ms: i32) -> io::Result<()> {
        let packets = self.encoder.packets(wait_ms)?;
        self.send(packets)
    }

    fn send(&mut self, packets: Vec<Packet>) -> io::Result<()> {
        let stopped = |_| io::Error::other("the MP4 writer stopped");
        // The encoder gives its parameter sets with or before the first
        // key frame, and keeps the first of each.
        if !self.headers_sent && !packets.is_empty() && !self.encoder.headers().is_empty() {
            self.sender
                .send(Message::Headers(self.encoder.headers().to_vec()))
                .map_err(stopped)?;
            self.headers_sent = true;
        }
        for packet in packets {
            self.sender.send(Message::Packet(packet)).map_err(stopped)?;
        }
        Ok(())
    }

    /// Drains the encoder and closes the file.
    pub fn stop(mut self) -> io::Result<Summary> {
        let drained = self.settle().and_then(|()| self.encoder.finish());
        let sent = drained.and_then(|packets| self.send(packets));
        let _ = self.sender.send(Message::Stop);
        let written = self
            .writer
            .take()
            .map(|writer| {
                writer
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("the MP4 writer panicked")))
            })
            .unwrap_or(Ok((0, 0)));
        sent?;
        let (frames, bytes) = written?;
        // Frames that went in but never came out are lost too.
        let lost = self.submitted.saturating_sub(frames);
        Ok(Summary {
            frames,
            dropped: self.dropped + lost,
            bytes,
        })
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Stop);
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn write(
    receiver: Receiver<Message>,
    out: BufWriter<File>,
    track: Track,
) -> io::Result<(u64, u64)> {
    let mut writer = mp4::Writer::new(out, track);
    let mut headers = Vec::new();
    loop {
        match receiver.recv() {
            Ok(Message::Headers(sets)) => headers = sets,
            Ok(Message::Packet(packet)) => writer.add(packet, &headers)?,
            Ok(Message::Stop) | Err(_) => break,
        }
    }
    let started = writer.started();
    let (_, frames, bytes) = writer.finish()?;
    if !started {
        return Err(io::Error::other("no key frame from the encoder"));
    }
    Ok((frames, bytes))
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn sizes() {
        assert_eq!(fit((1920, 1080), 2048, 1536), (1920, 1080));
        assert_eq!(fit((1920, 1080), 1640, 1232), (1632, 918));
    }
}
