//! The running kernel's boot image tail while its partition is written.
//!
//! The early userspace mounts the tail (the kernel's modules, the phone's
//! firmware and what services read about the hardware) at /usr/lib/modules
//! straight from the boot partition. Writing that partition replaces the
//! files under the running system, which needs them until it restarts:
//! fprintd starts anew for every use, Wi-Fi may load its firmware again
//! after a sleep. So the running tail moves to memory first, a tmpfs over
//! the same folder, and the restart drops it.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MODULES: &str = "/usr/lib/modules";
const STAGING: &str = "/run/phonewave-boot/tail";

/// Call before writing the block device `dev`: when the running `kernel`'s
/// tail is mounted from it, the system uses a copy in memory from here on.
pub fn keep(kernel: &str, dev: &Path) -> Result<(), String> {
    let device = fs::metadata(dev)
        .map_err(|error| format!("{}: {error}", dev.display()))?
        .rdev();
    cover(&Path::new(MODULES).join(kernel), device, Path::new(STAGING))
}

/// Mounts a copy of `tail` over it, when it is on the filesystem of
/// `device`. A tail that is covered already, that another partition holds
/// or that is not there needs nothing.
///
/// It goes over the release folder, not over /usr/lib/modules: a service
/// that runs with a bind of that folder, as fprintd does, gets it too.
fn cover(tail: &Path, device: u64, staging: &Path) -> Result<(), String> {
    if fs::metadata(tail).map(|found| found.dev()).ok() != Some(device) {
        return Ok(());
    }
    fs::create_dir_all(staging).map_err(|error| format!("{}: {error}", staging.display()))?;
    // Private: taking the staging mount away leaves the copy's own mounts.
    run(Command::new("mount")
        .args(["--make-private", "-t", "tmpfs"])
        .args(["-o", "mode=755,nosuid,nodev", "tmpfs"])
        .arg(staging))?;
    let covered = fill(tail, staging)
        .and_then(|()| run(Command::new("mount").arg("--rbind").args([staging, tail])));
    let _ = run(Command::new("umount")
        .args(["--recursive", "--lazy"])
        .arg(staging));
    covered
}

/// The tail's own files, read-only as they were, and over them again what
/// is mounted inside the tail: the stock firmware of the phone's partitions
/// (image/stock-firmware), which is bound and not copied.
fn fill(tail: &Path, staging: &Path) -> Result<(), String> {
    // New timestamps: udevd keeps the module index mapped from the old
    // files, and reads it anew only when their times change.
    run(Command::new("cp")
        .args(["--archive", "--one-file-system"])
        .arg("--no-preserve=timestamps")
        .args([&tail.join("."), staging]))?;
    run(Command::new("mount")
        .args(["-o", "remount,bind,ro"])
        .arg(staging))?;
    let mounts = fs::read_to_string("/proc/self/mountinfo").map_err(|error| error.to_string())?;
    for inside in mounts_inside(&mounts, tail) {
        run(Command::new("mount")
            .arg("--rbind")
            .args([tail.join(&inside), staging.join(&inside)]))?;
    }
    Ok(())
}

/// The mount points below `dir`, relative to it, without those below
/// another one: a recursive bind takes them along.
fn mounts_inside(mountinfo: &str, dir: &Path) -> Vec<PathBuf> {
    let mut points: Vec<&Path> = mountinfo
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .filter_map(|point| Path::new(point).strip_prefix(dir).ok())
        .filter(|point| !point.as_os_str().is_empty())
        .collect();
    points.sort_unstable();
    let mut outer: Vec<PathBuf> = Vec::new();
    for point in points {
        if !outer.last().is_some_and(|last| point.starts_with(last)) {
            outer.push(point.to_owned());
        }
    }
    outer
}

fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "{program}: {}",
        said.lines().next().unwrap_or("failed")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_inside_the_tail_are_found_once() {
        let mountinfo = "\
22 1 8:3 / / rw shared:1 - ext4 /dev/sda3 rw
40 22 8:12 / /usr/lib/modules ro shared:9 - erofs /dev/sda12 ro
41 40 8:20 /image /usr/lib/modules/7.4.0/firmware/qcom/dsp ro shared:10 - vfat /dev/sda20 ro
42 41 8:21 / /usr/lib/modules/7.4.0/firmware/qcom/dsp/more ro shared:11 - vfat /dev/sda21 ro
43 40 0:30 /a /usr/lib/modules/7.4.0/firmware/mediatek ro - overlay overlay ro
44 43 0:31 /a /usr/lib/modules/7.4.0/firmware/mediatek ro - overlay overlay ro
45 40 0:32 / /usr/lib/modules/7.4.0-other/firmware ro - tmpfs tmpfs ro
";
        assert_eq!(
            mounts_inside(mountinfo, Path::new("/usr/lib/modules/7.4.0")),
            [
                Path::new("firmware/mediatek"),
                Path::new("firmware/qcom/dsp")
            ]
        );
    }

    /// Runs `covers_the_tail` in a mount namespace of its own, where it may
    /// mount.
    #[test]
    fn the_tail_outlives_its_partition() {
        let namespaced = |program: &Path, args: &[&str]| {
            Command::new("unshare")
                .args(["--map-root-user", "--mount", "--propagation", "shared"])
                .arg(program)
                .args(args)
                .output()
        };
        if !namespaced(Path::new("true"), &[]).is_ok_and(|output| output.status.success()) {
            eprintln!("skipped: no user namespaces here");
            return;
        }
        let output = namespaced(
            &std::env::current_exe().unwrap(),
            &["--exact", "tail::tests::covers_the_tail", "--ignored"],
        )
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    #[ignore = "mounts: the_tail_outlives_its_partition runs it in a namespace"]
    fn covers_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let mount = |args: &[&str], at: &[PathBuf]| {
            run(Command::new("mount").args(args).args(at)).unwrap();
        };
        for name in ["modules", "partition", "stock", "service", "staging"] {
            fs::create_dir(path(name)).unwrap();
        }

        // A partition with a tail, seen by itself and at modules/.
        mount(
            &["--make-private", "-t", "tmpfs", "tmpfs"],
            &[path("partition")],
        );
        let written = path("partition/7.4.0");
        fs::create_dir_all(written.join("firmware/stock")).unwrap();
        fs::write(written.join("modules.dep"), "dep").unwrap();
        fs::write(written.join("firmware/wifi.bin"), "wifi").unwrap();
        fs::write(written.join("firmware/fpc.mdt"), "").unwrap();
        mount(&["--bind"], &[path("partition"), path("modules")]);
        mount(&["--make-shared"], &[path("modules")]);
        let tail = path("modules/7.4.0");

        // The stock firmware bound inside it, a folder and a file.
        mount(&["-t", "tmpfs", "tmpfs"], &[path("stock")]);
        fs::write(path("stock/adsp.mdt"), "adsp").unwrap();
        mount(&["--bind"], &[path("stock"), tail.join("firmware/stock")]);
        mount(
            &["--bind"],
            &[path("stock/adsp.mdt"), tail.join("firmware/fpc.mdt")],
        );

        // A service that runs with the release folder bound, as systemd
        // binds it: it gets the system's mounts and gives none back.
        mount(&["--rbind"], &[tail.clone(), path("service")]);
        mount(&["--make-rslave"], &[path("service")]);

        let device = fs::metadata(&tail).unwrap().dev();
        let mounts = || fs::read_to_string("/proc/self/mountinfo").unwrap();

        // Another partition is written: nothing happens.
        let before = mounts();
        cover(&tail, device + 1, &path("staging")).unwrap();
        cover(&path("modules/7.5.0"), device, &path("staging")).unwrap();
        assert_eq!(mounts(), before);

        cover(&tail, device, &path("staging")).unwrap();
        assert_ne!(fs::metadata(&tail).unwrap().dev(), device);
        fs::write(written.join("modules.dep"), "overwritten").unwrap();
        fs::remove_file(written.join("firmware/wifi.bin")).unwrap();
        for seen in [tail.clone(), path("service")] {
            let read = |name: &str| fs::read_to_string(seen.join(name)).unwrap();
            assert_eq!(read("modules.dep"), "dep");
            assert_eq!(read("firmware/wifi.bin"), "wifi");
            assert_eq!(read("firmware/stock/adsp.mdt"), "adsp");
            assert_eq!(read("firmware/fpc.mdt"), "adsp");
            assert!(fs::write(seen.join("modules.dep"), "").is_err());
        }
        // The staging mount is gone, and a second write covers nothing more.
        assert_eq!(fs::read_dir(path("staging")).unwrap().count(), 0);
        let covered = mounts();
        cover(&tail, device, &path("staging")).unwrap();
        assert_eq!(mounts(), covered);
    }
}
