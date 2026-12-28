use super::*;
use std::path::PathBuf;

const SOON: Duration = Duration::from_secs(20);

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/tones")
        .join(name)
}

/// A file of this test alone, gone with it.
struct Temporary(PathBuf);

impl Temporary {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("tone-decoder-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn wav(rate: u32, channels: u16, pcm: &[i16]) -> Vec<u8> {
    let bytes = (pcm.len() * 2) as u32;
    let frame = channels * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0");
    out.extend(channels.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * u32::from(frame)).to_le_bytes());
    out.extend(frame.to_le_bytes());
    out.extend(b"\x10\0data");
    out.extend(bytes.to_le_bytes());
    out.extend(pcm.iter().flat_map(|x| x.to_le_bytes()));
    out
}

/// The whole tone and its rate.
fn whole(path: &Path) -> Result<(u32, Vec<i16>), String> {
    let tone = Tone::open(path);
    let rate = tone.ready(Instant::now() + SOON)?;
    let mut state = tone.shared.state();
    while !state.done {
        state = tone.shared.changed.wait(state).unwrap();
    }
    Ok((rate, state.pcm.clone()))
}

/// How often a side crosses zero upwards in a second.
fn pitch(rate: u32, pcm: &[i16]) -> f32 {
    let left: Vec<i16> = pcm.iter().step_by(2).copied().collect();
    let crossings = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    crossings as f32 * rate as f32 / left.len() as f32
}

fn check_sine(name: &str, rate: u32) {
    let (found, pcm) = whole(&sample(name)).unwrap();
    assert_eq!(found, rate, "{name}");
    let seconds = pcm.len() as f32 / 2.0 / rate as f32;
    assert!((seconds - 1.6).abs() < 0.005, "{name}: {seconds} s");
    let pitch = pitch(rate, &pcm);
    assert!((pitch - 440.0).abs() < 4.0, "{name}: {pitch} Hz");
    let peak = pcm.iter().map(|x| x.unsigned_abs()).max().unwrap();
    assert!((2_500..5_000).contains(&peak), "{name}: peak {peak}");
    assert!(
        pcm.chunks_exact(2).all(|f| f[0].abs_diff(f[1]) < 400),
        "{name}: sides"
    );
}

#[test]
fn decodes_every_kind() {
    check_sine("sine.flac", 44_100);
    check_sine("sine.mp3", 44_100);
    check_sine("sine.ogg", 44_100);
    if opus::available() {
        check_sine("sine.opus", 48_000);
    } else {
        assert!(whole(&sample("sine.opus")).is_err());
        eprintln!("no libopus.so.0 here: Opus not tested");
    }
}

#[test]
fn a_wav_plays_as_it_is_and_loops() {
    let pcm: Vec<i16> = (0..32_000).map(|i| (i % 1_000) as i16).collect();
    let file = Temporary::new("loop.wav", &wav(8_000, 2, &pcm));
    assert_eq!(whole(&file.0).unwrap(), (8_000, pcm.clone()));

    let tone = Tone::open(&file.0);
    whole(&file.0).unwrap();
    tone.ready(Instant::now() + SOON).unwrap();
    while !tone.shared.state().done {
        std::thread::yield_now();
    }
    let (mut at, mut out) = (31_998, [0; 6]);
    tone.read(&mut at, &mut out);
    assert_eq!(
        out,
        [pcm[31_998], pcm[31_999], pcm[0], pcm[1], pcm[2], pcm[3]]
    );
    assert_eq!(at, 4);
}

#[test]
fn more_and_fewer_channels_become_two() {
    let mut stereo = Vec::new();
    to_stereo(&[5, -6], 1, &mut stereo);
    assert_eq!(stereo, [5, 5, -6, -6]);
    to_stereo(&[1_700, 0, 1_700, 99, 99, 99], 6, &mut stereo);
    assert_eq!(stereo, [1_700, 700]);
    to_stereo(&[i16::MIN; 3], 3, &mut stereo);
    assert_eq!(stereo, [i16::MIN; 2]);
}

#[test]
fn a_blip_is_spaced_out() {
    let file = Temporary::new("blip.wav", &wav(8_000, 1, &[900; 800]));
    let (rate, pcm) = whole(&file.0).unwrap();
    assert_eq!((rate, pcm.len()), (8_000, 32_000));
    assert!(pcm[..1_600].iter().all(|&x| x == 900));
    assert!(pcm[1_600..].iter().all(|&x| x == 0));
}

#[test]
fn a_long_file_is_cut_and_fades_out() {
    let file = Temporary::new("long.wav", &wav(8_000, 1, &vec![9_000; 8_000 * 90]));
    let (rate, pcm) = whole(&file.0).unwrap();
    assert_eq!((rate, pcm.len()), (8_000, 60 * 8_000 * 2));
    assert_eq!(pcm[58 * 16_000], 9_000);
    assert_eq!(pcm[pcm.len() - 1], 0);
    assert!(
        pcm.windows(4)
            .skip(58 * 16_000)
            .all(|w| w[0].abs_diff(w[2]) < 10)
    );
    // More samples a second fit less long.
    let shared = Shared::default();
    let second = vec![1; 192_000 * 2];
    assert_eq!(
        (0..99)
            .take_while(|_| shared.append(192_000, &second))
            .count(),
        14
    );
    assert_eq!(shared.state().pcm.len(), FRAMES * 2);
}

#[test]
fn what_cannot_be_played_is_an_error_at_once() {
    let noise = Temporary::new("noise.mp3", &[0x55; 5_000]);
    let empty = Temporary::new("empty.ogg", b"");
    let silent = Temporary::new("silent.wav", &wav(48_000, 2, &[]));
    let began = Instant::now();
    for path in [
        Path::new("/nonexistent/tone.ogg"),
        Path::new("/dev/zero"),
        Path::new("/"),
        &noise.0,
        &empty.0,
        &silent.0,
    ] {
        let error = whole(path).unwrap_err();
        assert!(
            !error.is_empty() && error != "not decoded in time",
            "{path:?}"
        );
    }
    assert!(began.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_pipe_is_refused_not_waited_for() {
    let path = std::env::temp_dir().join(format!("tone-decoder-{}-pipe", std::process::id()));
    let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: name is NUL-terminated.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let error = whole(&path).unwrap_err();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(error, "not a regular file");
}

#[test]
fn a_damaged_end_keeps_what_came_before() {
    let mut bytes = std::fs::read(sample("sine.mp3")).unwrap();
    bytes.truncate(bytes.len() * 3 / 4);
    let file = Temporary::new("cut.mp3", &bytes);
    let (_, pcm) = whole(&file.0).unwrap();
    assert!(pcm.len() > 44_100);
}

#[test]
fn waiting_ends_at_the_deadline() {
    let tone = Tone {
        shared: Arc::default(),
    };
    let began = Instant::now();
    let error = tone.ready(began + Duration::from_millis(30)).unwrap_err();
    assert_eq!(error, "not decoded in time");
    assert!(began.elapsed() < Duration::from_secs(2));
    // And what is not decoded yet is silence, not the start again.
    assert!(tone.shared.append(48_000, &[7, 7]));
    let (mut at, mut out) = (0, [1; 6]);
    tone.read(&mut at, &mut out);
    assert_eq!((at, out), (2, [7, 7, 0, 0, 0, 0]));
}

#[test]
fn a_tone_played_once_ends_without_the_silence_of_a_loop() {
    let pcm: Vec<i16> = (1..=2_000).collect();
    let file = Temporary::new("once.wav", &wav(48_000, 2, &pcm));
    let tone = Tone::open(&file.0);
    tone.ready(Instant::now() + SOON).unwrap();
    let (mut at, mut heard) = (0, Vec::new());
    loop {
        let mut out = [7i16; 600];
        let more = tone.read_once(&mut at, &mut out);
        heard.extend(out);
        if !more {
            break;
        }
    }
    assert_eq!(heard[..2_000], pcm);
    assert_eq!(heard.len(), 2_400);
    assert!(heard[2_000..].iter().all(|&x| x == 0));
}
