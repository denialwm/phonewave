//! Reading, hashing and writing boot images and partitions.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

use sha2::{Digest, Sha256};

const CHUNK: usize = 1 << 20;

/// An Android boot image starts with this, a boot, vendor or init_boot
/// image alike.
const BOOT_MAGIC: &[u8; 8] = b"ANDROID!";

pub fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of the first `size` bytes of `path`, for each of `sizes`, in
/// one read: what a partition holds, compared with releases of different
/// sizes. A size past the end gets no hash.
pub fn hash_prefixes(path: &Path, sizes: &[u64]) -> io::Result<BTreeMap<u64, String>> {
    let mut wanted: Vec<u64> = sizes.to_vec();
    wanted.sort_unstable();
    wanted.dedup();
    let mut hashes = BTreeMap::new();
    let Some(&last) = wanted.last() else {
        return Ok(hashes);
    };
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut at = 0u64;
    let mut next = wanted.iter().peekable();
    while at < last {
        let boundary = **next.peek().expect("a size is left while at < last");
        let want = ((boundary - at) as usize).min(CHUNK);
        let got = file.read(&mut buf[..want])?;
        if got == 0 {
            break;
        }
        hasher.update(&buf[..got]);
        at += got as u64;
        while next.peek().is_some_and(|&&size| size == at) {
            hashes.insert(at, hex(&hasher.clone().finalize()));
            next.next();
        }
    }
    Ok(hashes)
}

/// The size and SHA-256 of a whole file.
pub fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut size = 0u64;
    loop {
        let got = file.read(&mut buf)?;
        if got == 0 {
            break;
        }
        hasher.update(&buf[..got]);
        size += got as u64;
    }
    Ok((size, hex(&hasher.finalize())))
}

/// Whether the file starts as a boot image does.
pub fn is_boot_image(path: &Path) -> io::Result<bool> {
    let mut magic = [0u8; 8];
    let mut file = File::open(path)?;
    Ok(file.read_exact(&mut magic).is_ok() && &magic == BOOT_MAGIC)
}

/// Copies the first `size` bytes of `from` to a new file `to`, synced, and
/// returns their SHA-256.
pub fn copy_out(from: &Path, size: u64, to: &Path) -> io::Result<String> {
    let mut input = File::open(from)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut left = size;
    while left > 0 {
        let want = (left as usize).min(CHUNK);
        input.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        output.write_all(&buf[..want])?;
        left -= want as u64;
    }
    output.sync_all()?;
    Ok(hex(&hasher.finalize()))
}

/// Writes `image` over the start of the block device `dev`, syncs it and
/// drops its pages from the cache, so what is read back next comes from
/// the storage. `progress` gets the percent written.
pub fn write_partition(image: &Path, dev: &Path, progress: &mut dyn FnMut(u32)) -> io::Result<()> {
    let mut input = File::open(image)?;
    let total = input.metadata()?.len();
    let mut output = OpenOptions::new().write(true).open(dev)?;
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        let got = input.read(&mut buf)?;
        if got == 0 {
            break;
        }
        output.write_all(&buf[..got])?;
        done += got as u64;
        progress((done * 100 / total.max(1)) as u32);
    }
    output.sync_all()?;
    drop_cache(&output);
    Ok(())
}

/// Forgets the cached pages of `file`, so the next read goes to the device.
pub fn drop_cache(file: &File) {
    // SAFETY: a valid descriptor; advice changes no data.
    unsafe {
        libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
}

/// The SHA-256 of the first `size` bytes of the block device, read from
/// the storage rather than the cache.
pub fn hash_device(dev: &Path, size: u64) -> io::Result<String> {
    drop_cache(&File::open(dev)?);
    hash_prefixes(dev, &[size])?
        .remove(&size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "shorter than the image"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_hash_as_whole_files_do() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..(3 * CHUNK + 123)).map(|i| (i % 251) as u8).collect();
        let whole = dir.path().join("whole");
        std::fs::write(&whole, &data).unwrap();
        let sizes = [10u64, CHUNK as u64, (2 * CHUNK + 7) as u64];
        let hashes = hash_prefixes(&whole, &[sizes[2], sizes[0], sizes[1], 1 << 40]).unwrap();
        for size in sizes {
            let part = dir.path().join(format!("part-{size}"));
            std::fs::write(&part, &data[..size as usize]).unwrap();
            assert_eq!(hashes[&size], hash_file(&part).unwrap().1);
        }
        // Past the end: no hash.
        assert!(!hashes.contains_key(&(1 << 40)));
    }

    #[test]
    fn a_copy_hashes_as_its_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::write(&source, vec![7u8; CHUNK + 5]).unwrap();
        let copy = dir.path().join("copy");
        let hash = copy_out(&source, (CHUNK + 5) as u64, &copy).unwrap();
        assert_eq!(hash, hash_file(&copy).unwrap().1);
        assert_eq!(hash, hash_file(&source).unwrap().1);
    }

    #[test]
    fn writes_report_progress_and_land() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image");
        let mut data = BOOT_MAGIC.to_vec();
        data.resize(2 * CHUNK, 1);
        std::fs::write(&image, &data).unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, vec![0u8; 3 * CHUNK]).unwrap();
        let mut seen = Vec::new();
        write_partition(&image, &target, &mut |percent| seen.push(percent)).unwrap();
        assert_eq!(seen.last(), Some(&100));
        assert_eq!(
            hash_device(&target, data.len() as u64).unwrap(),
            hash_file(&image).unwrap().1
        );
        assert!(is_boot_image(&target).unwrap());
    }
}
