//! The receiver's two firmware files, both Broadcom's, from the phone's own
//! stock vendor partition (dmail ships neither):
//!
//! - `SensorHub.patch`, the stock file as is: text keys, among them
//!   `<PatchAddress=0x…>`, the entry point, and `<Blob=…>`, hex for a run of
//!   records `f1 | len u16 | addr u32 | data`, each a write to the
//!   receiver's memory.
//! - `gll-patch-4776_A0.bin`, the ESW patch, cut out of stock `gpsd`:
//!   `BCMGLLP1 | siglen u16 | sig | n u32 | n × (addr u32 | size u32 | data)`.
//!
//! dmail looks for them where the kernel looks for firmware: the running
//! release's own firmware first (on the Pixel 6, the boot image's tail),
//! then the system's.

use std::path::{Path, PathBuf};

/// Under a firmware folder.
pub const SUBDIR: &str = "brcm/bcm4776";
pub const SENSORHUB: &str = "SensorHub.patch";
pub const ESW: &str = "gll-patch-4776_A0.bin";

/// One write to the receiver's memory.
#[derive(Debug, PartialEq)]
pub struct Write {
    pub addr: u32,
    pub data: Vec<u8>,
}

pub struct SensorHub {
    pub entry: u32,
    pub writes: Vec<Write>,
}

/// The most one SensorHub record writes.
const MAX_RECORD: usize = 4096;
/// The most segments an ESW patch has.
const MAX_SEGMENTS: usize = 8;

/// The first firmware folder that has both files, if any.
pub fn find() -> Option<PathBuf> {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    [
        Path::new("/usr/lib/modules")
            .join(release.trim())
            .join("firmware"),
        PathBuf::from("/usr/lib/firmware"),
    ]
    .into_iter()
    .map(|d| d.join(SUBDIR))
    .find(|d| d.join(SENSORHUB).is_file() && d.join(ESW).is_file())
}

pub fn load(dir: &Path) -> Result<(SensorHub, Vec<Write>), String> {
    let read = |name: &str| {
        let path = dir.join(name);
        std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let hub = sensorhub(&read(SENSORHUB)?).ok_or(format!("{SENSORHUB}: not a SensorHub patch"))?;
    let esw = esw(&read(ESW)?).ok_or(format!("{ESW}: not an ESW patch"))?;
    Ok((hub, esw))
}

fn sensorhub(file: &[u8]) -> Option<SensorHub> {
    let text = std::str::from_utf8(file).ok()?;
    let value = |key: &str| {
        let start = text.find(key)? + key.len();
        Some(&text[start..start + text[start..].find('>')?])
    };
    let entry = value("<PatchAddress=")?;
    let entry = u32::from_str_radix(entry.trim().trim_start_matches("0x"), 16).ok()?;
    let digits: Vec<u8> = value("<Blob=")?
        .bytes()
        .filter_map(|c| (c as char).to_digit(16).map(|d| d as u8))
        .collect();
    let blob: Vec<u8> = digits
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[hi, lo]| hi << 4 | lo)
        .collect();

    let mut writes = Vec::new();
    let mut rest = &blob[..];
    while !rest.is_empty() {
        let [0xf1, l0, l1, tail @ ..] = rest else {
            return None;
        };
        let len = usize::from(u16::from_le_bytes([*l0, *l1]));
        if len < 4 || len - 4 > MAX_RECORD || tail.len() < len {
            return None;
        }
        writes.push(Write {
            addr: u32::from_le_bytes(tail[..4].try_into().ok()?),
            data: tail[4..len].to_vec(),
        });
        rest = &tail[len..];
    }
    (!writes.is_empty()).then_some(SensorHub { entry, writes })
}

fn esw(file: &[u8]) -> Option<Vec<Write>> {
    let rest = file.strip_prefix(b"BCMGLLP1")?;
    let u32_at = |b: &[u8], i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    let sig = usize::from(u16::from_le_bytes(rest.get(..2)?.try_into().ok()?));
    let mut rest = rest.get(2 + sig..)?;
    let n = u32_at(rest, 0)? as usize;
    if n == 0 || n > MAX_SEGMENTS {
        return None;
    }
    rest = &rest[4..];
    let mut segments = Vec::new();
    for _ in 0..n {
        let addr = u32_at(rest, 0)?;
        let size = u32_at(rest, 4)? as usize;
        if size == 0 || !size.is_multiple_of(4) {
            return None;
        }
        segments.push(Write {
            addr,
            data: rest.get(8..8 + size)?.to_vec(),
        });
        rest = &rest[8 + size..];
    }
    Some(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_sensorhub_patch() {
        let file = b"<Version=1>\n<PatchAddress=0x0012ab>\n<Blob=f1 0600 78563412 aabb\nf10500 00010000 cc>";
        let hub = sensorhub(file).unwrap();
        assert_eq!(hub.entry, 0x12ab);
        assert_eq!(
            hub.writes,
            vec![
                Write {
                    addr: 0x1234_5678,
                    data: vec![0xaa, 0xbb]
                },
                Write {
                    addr: 0x100,
                    data: vec![0xcc]
                },
            ]
        );
        assert!(sensorhub(b"<PatchAddress=0x10><Blob=f2 0400 00000000>").is_none());
        assert!(sensorhub(b"<PatchAddress=0x10><Blob=f1 0900 00000000>").is_none());
    }

    #[test]
    fn reads_an_esw_patch() {
        let mut file = b"BCMGLLP1".to_vec();
        file.extend([3, 0, 9, 9, 9]);
        file.extend(1u32.to_le_bytes());
        file.extend(0x6000u32.to_le_bytes());
        file.extend(8u32.to_le_bytes());
        file.extend([1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            esw(&file),
            Some(vec![Write {
                addr: 0x6000,
                data: (1..=8).collect()
            }])
        );
        file.pop();
        assert_eq!(esw(&file), None);
    }

    #[test]
    fn refuses_an_empty_esw_segment() {
        let mut file = b"BCMGLLP1".to_vec();
        file.extend([0, 0]);
        file.extend(1u32.to_le_bytes());
        file.extend(0x6000u32.to_le_bytes());
        file.extend(0u32.to_le_bytes());
        assert_eq!(esw(&file), None);
    }
}
