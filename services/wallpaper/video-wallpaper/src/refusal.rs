//! Why a video cannot be the wallpaper, in a sentence for the person who
//! picked it: `check` and `still` say it, and Settings shows it.

use std::fmt;
use std::io;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Missing,
    Unreadable,
    NotAVideo,
    NoVideo,
    Damaged,
    Fragmented,
    Codec(String),
    BitDepth(u8),
    Chroma,
    Profile,
    TooLarge(u32, u32),
    TooSmall(u32, u32),
    TooLong,
    FormatChanges,
    NoDecoder(&'static str),
    NotDecoded,
    Timeout,
    NotSaved,
}

impl Refusal {
    /// The sentence, in Chinese when `chinese`, else in English.
    pub fn sentence(&self, chinese: bool) -> String {
        let (english, translated) = match self {
            Self::Missing => (
                "This video is no longer there.".into(),
                "此视频已不存在。".into(),
            ),
            Self::Unreadable => (
                "This file cannot be opened.".into(),
                "无法打开此文件。".into(),
            ),
            Self::NotAVideo => (
                "This file is not an MP4 or MOV video.".into(),
                "此文件不是 MP4 或 MOV 视频。".into(),
            ),
            Self::NoVideo => (
                "There is no video in this file.".into(),
                "此文件中没有视频。".into(),
            ),
            Self::Damaged => (
                "This video is damaged or incomplete.".into(),
                "此视频已损坏或不完整。".into(),
            ),
            Self::Fragmented => (
                "This video is stored in fragments, as for streaming, and cannot be the wallpaper."
                    .into(),
                "此视频以流媒体分段格式存储，无法用作壁纸。".into(),
            ),
            Self::Codec(name) => (
                format!("{name} video cannot be the wallpaper. H.264 and HEVC can."),
                format!("{name} 视频无法用作壁纸，请使用 H.264 或 HEVC 视频。"),
            ),
            Self::BitDepth(bits) => (
                format!("This device cannot play {bits}-bit video as the wallpaper."),
                format!("此设备无法将 {bits} 位视频用作壁纸。"),
            ),
            Self::Chroma => (
                "This device cannot play this video's color format, only 4:2:0.".into(),
                "此设备无法播放此视频的色彩格式，仅支持 4:2:0。".into(),
            ),
            Self::Profile => (
                "This device cannot play this kind of video.".into(),
                "此设备无法播放此类视频。".into(),
            ),
            Self::TooLarge(width, height) => (
                format!("This video is too large for this device: {width} by {height} pixels."),
                format!("此视频对此设备而言过大：{width} × {height} 像素。"),
            ),
            Self::TooSmall(width, height) => (
                format!("This video is too small for this device: {width} by {height} pixels."),
                format!("此视频对此设备而言过小：{width} × {height} 像素。"),
            ),
            Self::TooLong => (
                "This video is too long to be the wallpaper.".into(),
                "此视频过长，无法用作壁纸。".into(),
            ),
            Self::FormatChanges => (
                "This video changes its format partway and cannot be the wallpaper.".into(),
                "此视频中途改变格式，无法用作壁纸。".into(),
            ),
            Self::NoDecoder(codec) => (
                format!("This device has no hardware decoder for {codec} video."),
                format!("此设备没有 {codec} 视频的硬件解码器。"),
            ),
            Self::NotDecoded => (
                "This device could not decode this video.".into(),
                "此设备无法解码此视频。".into(),
            ),
            Self::Timeout => (
                "The video decoder did not answer in time.".into(),
                "视频解码器未及时响应。".into(),
            ),
            Self::NotSaved => (
                "The picture of this video could not be saved.".into(),
                "无法保存此视频的画面。".into(),
            ),
        };
        if chinese { translated } else { english }
    }

    /// What an error of opening or reading the file means.
    pub fn of_file(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Self::Missing,
            io::ErrorKind::UnexpectedEof => Self::Damaged,
            _ => Self::Unreadable,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sentence(false))
    }
}

impl std::error::Error for Refusal {}

/// A decoder's refusal travels as the error of opening it.
impl From<Refusal> for io::Error {
    fn from(refusal: Refusal) -> Self {
        Self::new(io::ErrorKind::Unsupported, refusal)
    }
}

/// Whether the person's language is Chinese, from the locale the program
/// was started with.
pub fn chinese() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .is_some_and(|locale| locale.to_string_lossy().starts_with("zh"))
}
