//! Fetching one MMS: GET the message from the notice's location, write its
//! parts to files, answer the notice (m-notifyresp-ind, Retrieved). Blocking:
//! the SIT life runs it on a thread while the MMS call is up.

use std::fs;
use std::io;
use std::net::IpAddr;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::http;
use super::pdu::{self, Message};
use crate::sms::store::MmsPart;

const MMS_TYPE: &str = "application/vnd.wap.mms-message";
const ACCEPT: &str = "Accept: */*, application/vnd.wap.mms-message, application/vnd.wap.sic";
const USER_AGENT: &str = "User-Agent: Android-Mms/2.0";

/// What a fetch needs, all owned: it runs on another thread.
#[derive(Clone, Debug)]
pub struct Job {
    pub transaction_id: String,
    pub location: String,
    /// Where the answer goes: the location or the MMSC.
    pub notify_url: Option<String>,
    pub append_transaction_id: bool,
    pub proxy: Option<String>,
    pub headers: Vec<String>,
    pub link: &'static str,
    pub dns: Vec<IpAddr>,
    /// Where the parts go: a directory of this message's own.
    pub dir: PathBuf,
}

/// A fetched message, its parts written.
#[derive(Debug)]
pub struct Fetched {
    pub sender: Option<String>,
    pub date: Option<i64>,
    /// The text parts, joined, and the subject in front.
    pub text: String,
    pub parts: Vec<MmsPart>,
}

#[derive(Debug)]
pub enum Failure {
    /// Worth trying again later: the network, the server's 5xx.
    Again(String),
    /// Not: the server said no, or the message is unreadable.
    Never(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Again(e) => write!(f, "{e} (will try again)"),
            Failure::Never(e) => write!(f, "{e}"),
        }
    }
}

/// The URL to GET for a notice.
pub fn message_url(location: &str, transaction_id: &str, append: bool) -> String {
    if append && location.ends_with('=') {
        format!("{location}{transaction_id}")
    } else {
        location.to_owned()
    }
}

/// A carrier's header templates with the phone's number filled in; those
/// that need a number dmail does not have are left out.
pub fn headers(templates: &[String], number: Option<&str>) -> Vec<String> {
    let digits: Option<String> = number.map(|n| n.chars().filter(char::is_ascii_digit).collect());
    let national = digits.as_deref().map(|d| match number {
        // +1 and ten digits: the national number is the last ten
        Some(n) if n.starts_with("+1") && d.len() == 11 => d[1..].to_owned(),
        _ => d.to_owned(),
    });
    templates
        .iter()
        .filter_map(|t| {
            if t.contains("##LINE1NOCOUNTRYCODE##") {
                Some(t.replace("##LINE1NOCOUNTRYCODE##", national.as_deref()?))
            } else if t.contains("##LINE1##") {
                Some(t.replace("##LINE1##", digits.as_deref()?))
            } else {
                Some(t.clone())
            }
        })
        .collect()
}

fn get(job: &Job, url: &str) -> Result<Vec<u8>, Failure> {
    let mut headers = vec![ACCEPT.to_owned(), USER_AGENT.to_owned()];
    headers.extend(job.headers.iter().cloned());
    let r = send(job, "GET", url, &headers, None)?;
    match r.status {
        200 => Ok(r.body),
        s @ 500.. => Err(Failure::Again(format!("HTTP {s}"))),
        s => Err(Failure::Never(format!("HTTP {s}"))),
    }
}

fn send(
    job: &Job,
    method: &str,
    url: &str,
    headers: &[String],
    body: Option<(&str, &[u8])>,
) -> Result<http::Response, Failure> {
    let proxy = job.proxy.as_deref();
    http::request(method, url, headers, body, job.link, &job.dns, proxy)
        .map_err(|e| Failure::Again(format!("{method}: {e}")))
}

/// File names from senders are not trusted: letters, digits, dot, dash and
/// underscore, no leading dot, at most 64.
fn safe_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    while s.starts_with('.') {
        s.remove(0);
    }
    s
}

fn extension(media: &str) -> &'static str {
    match media {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/heic" => "heic",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "video/mp4" => "mp4",
        "video/3gpp" => "3gp",
        "audio/amr" => "amr",
        "audio/mp4" | "audio/m4a" => "m4a",
        "audio/mpeg" => "mp3",
        "text/plain" => "txt",
        "text/x-vcard" | "text/x-vCard" | "text/vcard" => "vcf",
        "application/smil" => "smil",
        _ => "bin",
    }
}

fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

/// Writes the parts that people see: not the SMIL layout. Text parts are
/// joined into the message text instead of files.
fn keep(message: &Message, dir: &Path) -> io::Result<(String, Vec<MmsPart>)> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let mut texts = Vec::new();
    let mut parts = Vec::new();
    for (i, part) in message.parts.iter().enumerate() {
        let media = part.content_type.media.to_ascii_lowercase();
        if media == "application/smil" {
            continue;
        }
        if media == "text/plain" {
            let charset = part
                .content_type
                .charset
                .unwrap_or(super::wsp::CHARSET_UTF8);
            let text = super::wsp::decode_charset(charset, &part.data);
            if !text.trim().is_empty() {
                texts.push(text);
            }
            continue;
        }
        let given = part
            .content_type
            .name
            .as_deref()
            .or(part.content_location.as_deref())
            .map(safe_name)
            .filter(|n| !n.is_empty() && n.contains('.'))
            .unwrap_or_else(|| format!("part.{}", extension(&media)));
        let name = format!("{i}-{given}");
        let path = dir.join(&name);
        write_private(&path, &part.data)?;
        parts.push((
            media,
            given,
            path.display().to_string(),
            part.data.len() as u64,
        ));
    }
    let mut text = texts.join("\n");
    if let Some(subject) = message.headers.subject.as_deref().filter(|s| !s.is_empty()) {
        text = if text.is_empty() {
            subject.to_owned()
        } else {
            format!("{subject}\n{text}")
        };
    }
    Ok((text, parts))
}

/// Fetches, keeps and answers one message.
pub fn run(job: &Job) -> Result<Fetched, Failure> {
    let url = message_url(
        &job.location,
        &job.transaction_id,
        job.append_transaction_id,
    );
    let raw = get(job, &url)?;
    let message = pdu::retrieve_conf(&raw).map_err(|e| Failure::Never(format!("message: {e}")))?;
    // A fetch cut short before: whatever it left is stale.
    let _ = fs::remove_dir_all(&job.dir);
    let (text, parts) =
        keep(&message, &job.dir).map_err(|e| Failure::Again(format!("writing parts: {e}")))?;
    // The answer: failing it only means the MMSC may send the notice again,
    // which the store knows.
    if let Some(to) = &job.notify_url {
        let answer = pdu::notifyresp(&job.transaction_id, pdu::STATUS_RETRIEVED);
        let mut headers = vec![USER_AGENT.to_owned()];
        headers.extend(job.headers.iter().cloned());
        match send(job, "POST", to, &headers, Some((MMS_TYPE, &answer))) {
            Ok(r) if r.status / 100 == 2 => {}
            Ok(r) => crate::daemon::log(format!("MMS answer: HTTP {}", r.status)),
            Err(e) => crate::daemon::log(format!("MMS answer: {e}")),
        }
    }
    Ok(Fetched {
        sender: message.headers.from.clone(),
        date: message.headers.date,
        text,
        parts,
    })
}

/// A directory name for a transaction id: hex of its bytes, so nothing in it
/// can climb out.
pub fn dir_for(base: &Path, transaction_id: &str) -> PathBuf {
    let name: String = transaction_id
        .bytes()
        .take(64)
        .map(|b| format!("{b:02x}"))
        .collect();
    base.join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_url() {
        assert_eq!(
            message_url("http://m/x?message-id=", "T1", true),
            "http://m/x?message-id=T1"
        );
        assert_eq!(
            message_url("http://m/x?message-id=", "T1", false),
            "http://m/x?message-id="
        );
        assert_eq!(message_url("http://m/abc", "T1", true), "http://m/abc");
    }

    #[test]
    fn fills_in_the_number() {
        let t = vec![
            "X-VzW-MDN: 1##LINE1NOCOUNTRYCODE##".to_owned(),
            "X-Line: ##LINE1##".to_owned(),
            "X-Plain: yes".to_owned(),
        ];
        assert_eq!(
            headers(&t, Some("+15550001111")),
            [
                "X-VzW-MDN: 15550001111",
                "X-Line: 15550001111",
                "X-Plain: yes"
            ]
        );
        assert_eq!(headers(&t, None), ["X-Plain: yes"]);
    }

    #[test]
    fn keeps_names_safe() {
        assert_eq!(safe_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_name(".hidden.jpg"), "hidden.jpg");
        assert_eq!(safe_name("IMG 1.jpg"), "IMG_1.jpg");
        let d = dir_for(Path::new("/s"), "a/../b");
        assert_eq!(d, Path::new("/s/612f2e2e2f62"));
    }

    #[test]
    fn keeps_parts_and_text() {
        use super::super::wsp::{ContentType, Part};
        let ct = |m: &str| ContentType {
            media: m.into(),
            ..Default::default()
        };
        let message = Message {
            headers: pdu::Headers {
                subject: Some("Look".into()),
                ..Default::default()
            },
            parts: vec![
                Part {
                    content_type: ct("application/smil"),
                    content_id: None,
                    content_location: None,
                    data: b"<smil/>".to_vec(),
                },
                Part {
                    content_type: ct("text/plain"),
                    content_id: None,
                    content_location: None,
                    data: b"hello".to_vec(),
                },
                Part {
                    content_type: ct("image/jpeg"),
                    content_id: None,
                    content_location: Some("../IMG 1.jpg".into()),
                    data: vec![0xff, 0xd8, 0xff],
                },
            ],
        };
        let dir = std::env::temp_dir().join(format!("dmail-mms-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (text, parts) = keep(&message, &dir).unwrap();
        assert_eq!(text, "Look\nhello");
        assert_eq!(parts.len(), 1);
        assert_eq!(
            (parts[0].0.as_str(), parts[0].1.as_str(), parts[0].3),
            ("image/jpeg", "_IMG_1.jpg", 3)
        );
        assert_eq!(fs::read(&parts[0].2).unwrap(), [0xff, 0xd8, 0xff]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
