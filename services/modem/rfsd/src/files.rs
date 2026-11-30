//! Where the modem's paths land on the phone. Nothing the modem asks for
//! reaches the stock partitions for writing:
//! - NV ids 1, 2 and 3 are the NV files, kept in STATE/nv, seeded from the
//!   stock efs the first time.
//! - Absolute paths that name `confpack` or `carrierconfig` are read from
//!   the images folder (the modem partition, read-only).
//! - Any other absolute path is refused.
//! - Relative paths (under /mnt/vendor/efs on stock) go to STATE/efs, a
//!   copy of the stock efs made on the first start.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// The NV files, by the id the modem gives them.
pub const NV: [(u32, &str); 3] = [
    (1, "nv_normal.bin"),
    (2, "nv_user.bin"),
    (3, "nv_protected.bin"),
];

pub fn nv_name(id: u32) -> Option<&'static str> {
    NV.iter().find(|(i, _)| *i == id).map(|(_, n)| *n)
}

pub struct Store {
    /// The images folder, canonical.
    images: PathBuf,
    efs: PathBuf,
    nv: PathBuf,
}

pub struct Target {
    pub path: PathBuf,
    pub writable: bool,
}

/// A path made only of plain names: no root, no `..`.
fn plain(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(path).components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

impl Store {
    /// Prepares STATE (efs and nv) from the stock efs, the first time.
    pub fn open(images: &Path, stock_efs: &Path, state: &Path) -> io::Result<Store> {
        let images = images.canonicalize()?;
        let efs = state.join("efs");
        let nv = state.join("nv");
        let empty = match fs::read_dir(&efs) {
            Ok(mut d) => d.next().is_none(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => return Err(e),
        };
        if empty {
            fs::create_dir_all(&efs)?;
            copy_tree(stock_efs, &efs)?;
            eprintln!(
                "rfsd: {} copied from {}",
                efs.display(),
                stock_efs.display()
            );
        }
        fs::create_dir_all(&nv)?;
        for (_, name) in NV {
            let (src, dst) = (stock_efs.join(name), nv.join(name));
            if !dst.exists() && src.is_file() {
                copy_file(&src, &dst)?;
            }
        }
        Ok(Store { images, efs, nv })
    }

    /// Where a path the modem opens lands; None: refused.
    pub fn map(&self, id: u32, path: &str) -> Option<Target> {
        if let Some(name) = nv_name(id) {
            return Some(self.nv(name));
        }
        if path.starts_with('/') {
            let at = ["confpack", "carrierconfig"]
                .iter()
                .find_map(|k| path.find(k))?;
            let full = self.images.join(plain(&path[at..])?);
            // Links inside the partition may not lead out of it.
            let real = full.canonicalize().ok()?;
            return real.starts_with(&self.images).then_some(Target {
                path: real,
                writable: false,
            });
        }
        Some(Target {
            path: self.efs.join(plain(path)?),
            writable: true,
        })
    }

    pub fn nv(&self, name: &str) -> Target {
        Target {
            path: self.nv.join(name),
            writable: true,
        }
    }
}

/// A new file with the server's own mode (the umask's), whatever the
/// source's: some stock NV files are read-only.
fn copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    let mut from = File::open(src)?;
    let mut to = File::create(dst)?;
    io::copy(&mut from, &mut to)?;
    to.sync_all()
}

/// Folders and regular files; links and anything else are left out.
fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if kind.is_dir() {
            fs::create_dir_all(&to)?;
            copy_tree(&entry.path(), &to)?;
        } else if kind.is_file() {
            copy_file(&entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Whether a folder is a mount point: its device differs from its parent's.
pub fn is_mount(path: &Path) -> bool {
    match (fs::metadata(path), fs::metadata(path.join(".."))) {
        (Ok(a), Ok(b)) => a.dev() != b.dev(),
        _ => false,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A fresh folder for one test.
    pub fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rfsd-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// images/ with a confpack, a stock efs with NV and a sub-folder, STATE.
    pub fn store(name: &str) -> (PathBuf, Store) {
        let d = scratch(name);
        fs::create_dir_all(d.join("images/confpack")).unwrap();
        fs::write(d.join("images/confpack/cfg.db"), b"cfg").unwrap();
        fs::write(d.join("secret"), b"no").unwrap();
        fs::create_dir_all(d.join("stock/sub")).unwrap();
        fs::write(d.join("stock/nv_normal.bin"), b"normal").unwrap();
        fs::write(d.join("stock/nv_protected.bin"), b"protected").unwrap();
        fs::write(d.join("stock/sub/f"), b"f").unwrap();
        let s = Store::open(&d.join("images"), &d.join("stock"), &d.join("state")).unwrap();
        (d, s)
    }

    #[test]
    fn seeds_efs_and_nv_once() {
        let (d, s) = store("seed");
        assert_eq!(fs::read(d.join("state/efs/sub/f")).unwrap(), b"f");
        assert_eq!(
            fs::read(d.join("state/nv/nv_normal.bin")).unwrap(),
            b"normal"
        );
        assert!(!d.join("state/nv/nv_user.bin").exists());
        // Kept on the next start.
        fs::write(d.join("state/nv/nv_normal.bin"), b"written").unwrap();
        drop(s);
        Store::open(&d.join("images"), &d.join("stock"), &d.join("state")).unwrap();
        assert_eq!(
            fs::read(d.join("state/nv/nv_normal.bin")).unwrap(),
            b"written"
        );
    }

    #[test]
    fn maps_paths() {
        let (d, s) = store("map");
        let t = s.map(1, "/whatever").unwrap();
        assert!(t.writable && t.path.ends_with("state/nv/nv_normal.bin"));
        let t = s
            .map(9, "/mnt/vendor/modem_img/images/default/confpack/cfg.db")
            .unwrap();
        assert!(!t.writable);
        assert_eq!(fs::read(t.path).unwrap(), b"cfg");
        let t = s.map(9, "a/./b").unwrap();
        assert!(t.writable && t.path == d.join("state/efs/a/b"));
        for bad in [
            "/etc/passwd",
            "/x/confpack/../../secret",
            "../secret",
            "a/../../secret",
            "",
            "/x/confpack/missing",
        ] {
            assert!(s.map(9, bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn links_stay_inside_images() {
        let (d, s) = store("links");
        std::os::unix::fs::symlink(d.join("secret"), d.join("images/confpack/out")).unwrap();
        assert!(s.map(9, "/m/confpack/out").is_none());
    }

    #[test]
    fn mount_points() {
        assert!(is_mount(Path::new("/proc")));
        assert!(!is_mount(&scratch("mount")));
    }
}
