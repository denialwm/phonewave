//! What to play and where: `video-wallpaper FILE [OUTPUT]`, else the lines
//! of `$XDG_CONFIG_HOME/denial/video-wallpaper.conf`.

use std::error::Error;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub struct Config {
    pub video: PathBuf,
    /// The connector of the screen to play on, such as DP-4; the
    /// compositor's choice when not given.
    pub output: Option<String>,
}

fn path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|folder| folder.join("denial/video-wallpaper.conf"))
}

/// Forgets the video, so that it does not come back with the next session.
pub fn forget() -> io::Result<()> {
    forget_in(&path().ok_or_else(|| io::Error::other("no HOME"))?)
}

/// The person's own lines, such as the screen to play on, wait in
/// `video-wallpaper.conf.off`, where Settings takes them up for the next
/// video.
fn forget_in(config: &Path) -> io::Result<()> {
    let text = match std::fs::read(config) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if let Some(rest) = without_video(&text) {
        let (resting, new) = (
            config.with_extension("conf.off"),
            config.with_extension("tmp"),
        );
        std::fs::write(&new, rest)?;
        std::fs::rename(&new, &resting)?;
    }
    std::fs::remove_file(config)
}

/// The lines that do not name a video; None when nothing is in them.
fn without_video(text: &[u8]) -> Option<Vec<u8>> {
    let rest: Vec<&[u8]> = text
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| {
            let key = line.split(|byte| *byte == b'=').next().unwrap_or(line);
            key.len() == line.len() || key.trim_ascii() != b"video"
        })
        .collect();
    let blank = rest.iter().all(|line| line.trim_ascii().is_empty());
    (!blank).then(|| rest.concat())
}

impl Config {
    /// The configuration file's; None without the file.
    pub fn read() -> Result<Option<Self>, Box<dyn Error>> {
        let path = path().ok_or("no HOME")?;
        let text = match std::fs::read(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display()).into()),
        };
        Self::parse(&text)
            .map(Some)
            .ok_or_else(|| format!("{}: no `video = PATH` line", path.display()).into())
    }

    /// Lines of `KEY = VALUE`, the first of a key counting. A value is what
    /// lies between the blanks around it, or between one pair of quotes, as
    /// it is: nothing in it is a comment or an escape. So any path fits but
    /// one with a line break in it.
    fn parse(text: &[u8]) -> Option<Self> {
        let value = |wanted: &[u8]| {
            text.split(|byte| *byte == b'\n').find_map(|line| {
                let equals = line.iter().position(|byte| *byte == b'=')?;
                let (key, value) = (&line[..equals], &line[equals + 1..]);
                (key.trim_ascii() == wanted).then(|| {
                    let value = value.trim_ascii();
                    value
                        .strip_prefix(b"\"")
                        .and_then(|value| value.strip_suffix(b"\""))
                        .unwrap_or(value)
                })
            })
        };
        Some(Self {
            video: OsStr::from_bytes(value(b"video").filter(|video| !video.is_empty())?).into(),
            output: value(b"output").map(|output| String::from_utf8_lossy(output).into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(text: &[u8]) -> Option<Vec<u8>> {
        Config::parse(text).map(|config| config.video.as_os_str().as_bytes().to_vec())
    }

    #[test]
    fn names_the_video_and_maybe_the_screen() {
        let config = Config::parse(b"video = \"/a b.mp4\"\noutput = DP-4\n").unwrap();
        assert_eq!(config.video.to_str(), Some("/a b.mp4"));
        assert_eq!(config.output.as_deref(), Some("DP-4"));
        assert!(Config::parse(b"video=/a.mp4").unwrap().output.is_none());
        assert!(Config::parse(b"output = DP-4").is_none());
        assert!(Config::parse(b"video =\n").is_none());
        assert!(Config::parse(b"# video = /a.mp4\n").is_none());
    }

    #[test]
    fn a_forgotten_video_leaves_the_persons_own_lines() {
        let folder = std::env::temp_dir().join(format!("video-config-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let config = folder.join("video-wallpaper.conf");
        let resting = folder.join("video-wallpaper.conf.off");
        // Nothing to forget is as good.
        forget_in(&config).unwrap();

        std::fs::write(&config, "video = \"/a.mp4\"\n").unwrap();
        forget_in(&config).unwrap();
        assert!(!config.exists() && !resting.exists());

        std::fs::write(&config, "# mine\nvideo=/a.mp4\noutput = DP-4\n").unwrap();
        forget_in(&config).unwrap();
        assert!(!config.exists());
        assert_eq!(
            std::fs::read_to_string(&resting).unwrap(),
            "# mine\noutput = DP-4\n"
        );
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn any_path_comes_through_quoted() {
        let paths: [&[u8]; 7] = [
            b"/home/a b/#1 100% = \"best\" \\n.mp4",
            "/home/视频/我的 假期.mov".as_bytes(),
            "/home/\u{3000}.mp4\u{3000}".as_bytes(),
            b"/quoted\"",
            b"/ends in a blank ",
            b"/not utf-8 \xff\xfe.mp4",
            b"\"/both\"",
        ];
        for path in paths {
            let text = [b"video = \"", path, b"\"\r\noutput = DP-1\n"].concat();
            assert_eq!(video(&text).as_deref(), Some(path));
        }
        // Without the quotes too, short of blanks at its ends.
        assert_eq!(video(paths[0]), None);
        let text = [b"video = ", paths[0]].concat();
        assert_eq!(video(&text).as_deref(), Some(paths[0]));
    }
}
