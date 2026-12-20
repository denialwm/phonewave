//! Downloads through curl and the list's signature through gpgv: the
//! programs pacman already brings, so nothing here speaks TLS or OpenPGP.

use std::fs;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

/// Downloads `url` to `to`, reporting the percent of `size` that arrived.
/// A partial file is removed.
pub fn download(
    url: &str,
    to: &Path,
    size: u64,
    progress: &mut dyn FnMut(u32),
) -> Result<(), String> {
    let partial = to.with_extension("partial");
    let _ = fs::remove_file(&partial);
    let mut child = Command::new("curl")
        .args(["--fail", "--location", "--silent", "--show-error"])
        .args([
            "--proto",
            "=https,http",
            "--retry",
            "2",
            "--connect-timeout",
            "20",
        ])
        .arg("--output")
        .arg(&partial)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("curl: {error}"))?;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status;
        }
        let have = fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
        progress((have.min(size) * 100 / size.max(1)) as u32);
        thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let _ = fs::remove_file(&partial);
        let mut said = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            use std::io::Read;
            let _ = stderr.read_to_string(&mut said);
        }
        return Err(format!("downloading {url}: {}", said.trim()));
    }
    progress(100);
    fs::rename(&partial, to).map_err(|error| error.to_string())
}

/// Downloads a small file into memory.
pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let output = Command::new("curl")
        .args(["--fail", "--location", "--silent", "--show-error"])
        .args([
            "--proto",
            "=https,http",
            "--retry",
            "2",
            "--connect-timeout",
            "20",
        ])
        .args(["--max-filesize", "4194304"])
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("curl: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "downloading {url}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

/// The text a clear-signed file holds, once gpgv found it signed by a key
/// of `key`, an armored public key such as Denial's repository key, and
/// by nothing else: pacman's keyring trusts more keys than this.
pub fn verify(signed: &[u8], key: &Path, work: &Path) -> Result<Vec<u8>, String> {
    fs::create_dir_all(work).map_err(|error| error.to_string())?;
    let home = work.join("gnupg");
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).map_err(|error| error.to_string())?;
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(&home, fs::Permissions::from_mode(0o700));
    let keyring = work.join("key.gpg");
    let signed_file = work.join("index.asc");
    let result = (|| {
        let dearmor = Command::new("gpg")
            .args(["--batch", "--quiet", "--yes", "--homedir"])
            .arg(&home)
            .arg("--output")
            .arg(&keyring)
            .arg("--dearmor")
            .arg(key)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("gpg: {error}"))?;
        if !dearmor.status.success() {
            return Err(format!(
                "reading {}: {}",
                key.display(),
                String::from_utf8_lossy(&dearmor.stderr).trim()
            ));
        }
        fs::write(&signed_file, signed).map_err(|error| error.to_string())?;
        let output = Command::new("gpgv")
            .arg("--homedir")
            .arg(&home)
            .arg("--keyring")
            .arg(&keyring)
            .args(["--status-fd", "2", "--output", "-"])
            .arg(&signed_file)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("gpgv: {error}"))?;
        let status = String::from_utf8_lossy(&output.stderr);
        let valid = status
            .lines()
            .any(|line| line.starts_with("[GNUPG:] VALIDSIG "));
        if !output.status.success() || !valid {
            return Err("the list's signature is not Denial's: nothing was changed".into());
        }
        Ok(output.stdout)
    })();
    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_file(&keyring);
    let _ = fs::remove_file(&signed_file);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway key in its own home, and its armored public half.
    fn key(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
        let home = dir.join(format!("{name}-home"));
        fs::create_dir_all(&home).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let made = Command::new("gpg")
            .args(["--batch", "--quiet", "--homedir"])
            .arg(&home)
            .args(["--passphrase", "", "--quick-gen-key"])
            .arg(format!("{name} <{name}@example.invalid>"))
            .args(["ed25519", "sign", "never"])
            .status()
            .unwrap();
        assert!(made.success());
        let public = dir.join(format!("{name}.asc"));
        let exported = Command::new("gpg")
            .args(["--batch", "--quiet", "--homedir"])
            .arg(&home)
            .args(["--armor", "--output"])
            .arg(&public)
            .args(["--export", name])
            .status()
            .unwrap();
        assert!(exported.success());
        (home, public)
    }

    fn clearsign(home: &Path, text: &str, dir: &Path) -> Vec<u8> {
        let file = dir.join("list.json");
        fs::write(&file, text).unwrap();
        let signed = dir.join("list.json.asc");
        let _ = fs::remove_file(&signed);
        let status = Command::new("gpg")
            .args(["--batch", "--quiet", "--homedir"])
            .arg(home)
            .args([
                "--passphrase",
                "",
                "--pinentry-mode",
                "loopback",
                "--output",
            ])
            .arg(&signed)
            .arg("--clearsign")
            .arg(&file)
            .status()
            .unwrap();
        assert!(status.success());
        fs::read(signed).unwrap()
    }

    #[test]
    fn a_list_reads_back_only_under_its_own_key() {
        if Command::new("gpgv").arg("--version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (home, public) = key(dir.path(), "denial");
        let (_, stranger) = key(dir.path(), "stranger");
        let text = "{\"format\": 1}\n";
        let signed = clearsign(&home, text, dir.path());
        let work = dir.path().join("work");
        assert_eq!(verify(&signed, &public, &work).unwrap(), text.as_bytes());
        assert!(verify(&signed, &stranger, &work).is_err());
        // One byte changed under the signature.
        let tampered = String::from_utf8(signed)
            .unwrap()
            .replace("\"format\": 1", "\"format\": 2");
        assert!(verify(tampered.as_bytes(), &public, &work).is_err());
    }
}
