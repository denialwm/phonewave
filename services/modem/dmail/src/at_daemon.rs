//! MediaTek / AT modem backend for dmail.
//!
//! Speaks AT over a character device (e.g. `/dev/ttyC0` from `mtk_ccci`) and
//! brings up raw-IP mobile data on a pre-created netdev (e.g. `ccmni0` over
//! DPMAIF), publishing the exact same D-Bus interfaces as the QMI backend.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use async_io::{Async, Timer};
use async_lock::Mutex;
use futures_lite::{StreamExt, future};

use crate::bus::{Call, Command, Error, LocationProps, ModemProps, now};
use crate::clock::Moment;
use crate::config::{self, AtConfig};
use crate::daemon::{Daemon, ONE_SLOT, one_sim};
use crate::netlink::{self, Netlink, RouteWatch};
use crate::phonebook::{self, File, Phonebook, Records};
use crate::sms::pdu;
use crate::{apn, resolved};

const MODEM_READY_WAIT: Duration = Duration::from_secs(30);
const AT_TIMEOUT: Duration = Duration::from_secs(8);
const AT_ACTIVATE_TIMEOUT: Duration = Duration::from_secs(25);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const ROUTE_METRIC: u32 = 10000;
const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);
const RADIO_OFF: Duration = Duration::from_secs(2);
const DEFAULT_MTU: u32 = 1416;

fn log(what: impl std::fmt::Display) {
    eprintln!("dmail(at): {what}");
}

#[derive(Debug)]
enum Urc {
    Line(String),
    SmsPdu(String),
    StatusReportPdu(String),
}

#[derive(Debug)]
enum AtResult {
    Ok(Vec<String>),
    Err(String),
    Prompt,
}

enum PendingKind {
    Final,
    PromptOrFinal,
}

struct PendingCmd {
    kind: PendingKind,
    lines: Vec<String>,
    reply: Sender<AtResult>,
}

struct AtClient {
    tx_fd: Async<OwnedFd>,
    cmd_tx: Sender<PendingCmd>,
    urc_rx: Receiver<Urc>,
    /// Held from a command to its answer: the port takes one at a time.
    turn: Mutex<()>,
}

impl AtClient {
    fn open(ex: &async_executor::LocalExecutor<'static>, port: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(port)?;
        let rx_fd: OwnedFd = file.into();
        let tx_raw = unsafe { libc::fcntl(rx_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if tx_raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let tx_fd = unsafe { std::os::fd::FromRawFd::from_raw_fd(tx_raw) };

        let rx_async = Async::new(rx_fd)?;
        let tx_async = Async::new(tx_fd)?;
        let (cmd_tx, cmd_rx) = async_channel::bounded::<PendingCmd>(4);
        let (urc_tx, urc_rx) = async_channel::unbounded::<Urc>();

        ex.spawn(reader_task(rx_async, cmd_rx, urc_tx)).detach();

        Ok(Self {
            tx_fd: tx_async,
            cmd_tx,
            urc_rx,
            turn: Mutex::new(()),
        })
    }

    async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let n = self
                .tx_fd
                .write_with(|fd| {
                    let ret =
                        unsafe { libc::write(fd.as_raw_fd(), data.as_ptr().cast(), data.len()) };
                    if ret < 0 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(ret as usize)
                    }
                })
                .await?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "short AT write"));
            }
            data = &data[n..];
        }
        Ok(())
    }

    async fn cmd_timeout(&self, cmd: &str, timeout: Duration) -> Result<Vec<String>, String> {
        let _turn = self.turn.lock().await;
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(PendingCmd {
                kind: PendingKind::Final,
                lines: Vec::new(),
                reply: reply_tx,
            })
            .await
            .map_err(|_| "AT reader stopped".to_string())?;

        let wire = format!("{cmd}\r\n");
        self.write_all(wire.as_bytes())
            .await
            .map_err(|e| format!("write {cmd}: {e}"))?;

        let res = future::or(async { Some(reply_rx.recv().await) }, async {
            Timer::after(timeout).await;
            None
        })
        .await;

        match res {
            Some(Ok(AtResult::Ok(lines))) => Ok(lines),
            Some(Ok(AtResult::Err(e))) => Err(e),
            Some(Ok(AtResult::Prompt)) => Err("unexpected prompt".into()),
            Some(Err(_)) => Err("AT reader closed".into()),
            None => Err(format!("timeout waiting for {cmd}")),
        }
    }

    async fn cmd(&self, cmd: &str) -> Result<Vec<String>, String> {
        self.cmd_timeout(cmd, AT_TIMEOUT).await
    }

    async fn send_sms_pdu(&self, tpdu_len: usize, pdu_hex: &str) -> Result<u8, String> {
        let _turn = self.turn.lock().await;
        let (prompt_tx, prompt_rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(PendingCmd {
                kind: PendingKind::PromptOrFinal,
                lines: Vec::new(),
                reply: prompt_tx,
            })
            .await
            .map_err(|_| "AT reader stopped".to_string())?;

        let wire = format!("AT+CMGS={tpdu_len}\r");
        self.write_all(wire.as_bytes())
            .await
            .map_err(|e| format!("write CMGS: {e}"))?;

        let got = future::or(async { Some(prompt_rx.recv().await) }, async {
            Timer::after(AT_TIMEOUT).await;
            None
        })
        .await;

        match got {
            Some(Ok(AtResult::Prompt)) => {}
            Some(Ok(AtResult::Err(e))) => return Err(e),
            Some(Ok(AtResult::Ok(_))) => return Err("CMGS completed without prompt".into()),
            Some(Err(_)) => return Err("AT reader closed".into()),
            None => return Err("timeout waiting for CMGS prompt".into()),
        }

        let (done_tx, done_rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(PendingCmd {
                kind: PendingKind::Final,
                lines: Vec::new(),
                reply: done_tx,
            })
            .await
            .map_err(|_| "AT reader stopped".to_string())?;

        let mut body = pdu_hex.as_bytes().to_vec();
        body.push(0x1a); // Ctrl-Z
        self.write_all(&body)
            .await
            .map_err(|e| format!("write CMGS body: {e}"))?;

        let res = future::or(async { Some(done_rx.recv().await) }, async {
            Timer::after(AT_ACTIVATE_TIMEOUT).await;
            None
        })
        .await;

        match res {
            Some(Ok(AtResult::Ok(lines))) => {
                for l in &lines {
                    if let Some(rest) = l.strip_prefix("+CMGS:")
                        && let Some(first) = rest.split(',').next()
                        && let Ok(mr) = first.trim().parse::<u8>()
                    {
                        return Ok(mr);
                    }
                }
                Ok(0)
            }
            Some(Ok(AtResult::Err(e))) => Err(e),
            Some(Ok(AtResult::Prompt)) => Err("unexpected prompt".into()),
            Some(Err(_)) => Err("AT reader closed".into()),
            None => Err("timeout waiting for CMGS result".into()),
        }
    }
}

enum ExpectPdu {
    None,
    Sms,
    StatusReport,
}

fn is_final_error(line: &str) -> bool {
    line == "ERROR"
        || line.starts_with("+CME ERROR:")
        || line.starts_with("+CMS ERROR:")
        || line == "NO CARRIER"
        || line == "BUSY"
        || line == "NO ANSWER"
}

fn is_always_urc(line: &str) -> bool {
    line.starts_with("+EIMSGEO:")
        || line.starts_with("+EWIFIRSSITHRCFG:")
        || line.starts_with("+EDMFAPP:")
        || line.starts_with("+EIND:")
        || line.starts_with("+EUSIM:")
        || line.starts_with("+ESIMIND:")
        || line.starts_with("+ESMLSTATUS:")
        || line.starts_with("+ESIMECC:")
        || line.starts_with("+ECAPABILITY:")
        || line.starts_with("+EGMSS:")
        || line.starts_with("+EPDN:")
        || line.starts_with("+EDRETRY:")
        || line.starts_with("+EIF:")
        || line.starts_with("+CGEV:")
        || line.starts_with("+ECPI:")
        || line.starts_with("+CLIP:")
        || line.starts_with("+CIREPI:")
        || line.starts_with("+CNEMS1:")
        || line.starts_with("+CNEMIU:")
        || line.starts_with("+EWIFIPDNACT:")
        || line.starts_with("+EDSBP:")
        || line.starts_with("+ESBPID:")
        || line.starts_with("+ETESTSIM:")
        || line.starts_with("+ECPIN:")
        || line.starts_with("+ESIMAPP:")
        || line.starts_with("+EPOK:")
        || line.starts_with("+ECEMODE:")
        || line == "RING"
}

async fn reader_task(rx_fd: Async<OwnedFd>, cmd_rx: Receiver<PendingCmd>, urc_tx: Sender<Urc>) {
    let mut pending: Option<PendingCmd> = None;
    let mut expect_pdu = ExpectPdu::None;
    let mut raw_buf = Vec::<u8>::with_capacity(4096);
    let mut chunk = [0u8; 4096];

    loop {
        if pending.is_none()
            && let Ok(cmd) = cmd_rx.try_recv()
        {
            pending = Some(cmd);
        }

        enum Step {
            Read(io::Result<usize>),
            Cmd(Result<PendingCmd, async_channel::RecvError>),
        }

        let step = if pending.is_none() {
            future::or(
                async {
                    Step::Read(
                        rx_fd
                            .read_with(|fd| {
                                let n = unsafe {
                                    libc::read(
                                        fd.as_raw_fd(),
                                        chunk.as_mut_ptr().cast(),
                                        chunk.len(),
                                    )
                                };
                                if n < 0 {
                                    Err(io::Error::last_os_error())
                                } else {
                                    Ok(n as usize)
                                }
                            })
                            .await,
                    )
                },
                async { Step::Cmd(cmd_rx.recv().await) },
            )
            .await
        } else {
            Step::Read(
                rx_fd
                    .read_with(|fd| {
                        let n = unsafe {
                            libc::read(fd.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len())
                        };
                        if n < 0 {
                            Err(io::Error::last_os_error())
                        } else {
                            Ok(n as usize)
                        }
                    })
                    .await,
            )
        };

        match step {
            Step::Cmd(Ok(cmd)) => {
                pending = Some(cmd);
                continue;
            }
            Step::Cmd(Err(_)) => break,
            Step::Read(Ok(0)) => {
                Timer::after(Duration::from_millis(50)).await;
                continue;
            }
            Step::Read(Err(e)) => {
                log(format!("AT read error: {e}"));
                break;
            }
            Step::Read(Ok(n)) => {
                raw_buf.extend_from_slice(&chunk[..n]);
            }
        }

        // Check for CMGS `> ` prompt before full line termination
        if let Some(p) = &pending
            && matches!(p.kind, PendingKind::PromptOrFinal)
            && (raw_buf.ends_with(b"> ") || raw_buf.ends_with(b"\n>") || raw_buf == b">")
        {
            raw_buf.clear();
            let p = pending.take().unwrap();
            let _ = p.reply.try_send(AtResult::Prompt);
            continue;
        }

        while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n' || b == b'\r') {
            let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
            if line.is_empty() {
                continue;
            }

            // Pair second line of +CMT / +CDS with its header
            match expect_pdu {
                ExpectPdu::Sms => {
                    expect_pdu = ExpectPdu::None;
                    let _ = urc_tx.try_send(Urc::SmsPdu(line));
                    continue;
                }
                ExpectPdu::StatusReport => {
                    expect_pdu = ExpectPdu::None;
                    let _ = urc_tx.try_send(Urc::StatusReportPdu(line));
                    continue;
                }
                ExpectPdu::None => {}
            }

            if line.starts_with("+CMT:") {
                expect_pdu = ExpectPdu::Sms;
                continue;
            }
            if line.starts_with("+CDS:") {
                expect_pdu = ExpectPdu::StatusReport;
                continue;
            }

            if let Some(p) = pending.as_mut() {
                if line == "OK" {
                    let p = pending.take().unwrap();
                    let _ = p.reply.try_send(AtResult::Ok(p.lines));
                } else if is_final_error(&line) {
                    let p = pending.take().unwrap();
                    let _ = p.reply.try_send(AtResult::Err(line));
                } else if is_always_urc(&line) {
                    let _ = urc_tx.try_send(Urc::Line(line));
                } else {
                    p.lines.push(line);
                }
            } else {
                let _ = urc_tx.try_send(Urc::Line(line));
            }
        }
    }
}

/* ---------- AT response parsers ---------- */

fn parse_quoted(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn csq_to_percent(rssi: u32) -> u8 {
    if rssi == 99 || rssi > 31 {
        0
    } else {
        ((rssi * 100) / 31).min(100) as u8
    }
}

fn act_to_tech(act: u32) -> &'static str {
    match act {
        0 | 1 | 3 => "2g",
        2 | 4 | 5 | 6 => "3g",
        7 | 9 => "4g",
        10..=13 => "5g",
        _ => "none",
    }
}

/// Parses `+CREG:` / `+CEREG:` / `+C5GREG:` response -> `(stat, act)`.
fn parse_reg(lines: &[String], prefix: &str) -> Option<(u32, Option<u32>)> {
    for l in lines {
        if let Some(rest) = l.strip_prefix(prefix) {
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            if parts.len() >= 2
                && let Ok(stat) = parts[1].parse::<u32>()
            {
                let act = parts.get(4).and_then(|s| s.parse::<u32>().ok());
                return Some((stat, act));
            }
        }
    }
    None
}

/// Parses `+COPS: <mode>[,<format>,<oper>[,<AcT>]]`.
fn parse_cops(lines: &[String]) -> Option<(String, Option<u32>)> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("+COPS:") {
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            if parts.len() >= 3 {
                let oper = parse_quoted(parts[2]);
                let act = parts.get(3).and_then(|s| s.parse::<u32>().ok());
                return Some((oper, act));
            }
        }
    }
    None
}

fn parse_csq(lines: &[String]) -> Option<u8> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("+CSQ:")
            && let Some(first) = rest.split(',').next()
            && let Ok(rssi) = first.trim().parse::<u32>()
        {
            return Some(csq_to_percent(rssi));
        }
    }
    None
}

fn dbm_to_percent(dbm: i32, low: i32, high: i32) -> u8 {
    ((dbm - low) * 100 / (high - low)).clamp(0, 100) as u8
}

/// Parses 3GPP TS 27.007 `+CESQ: rxlev,ber,rscp,ecno,rsrq,rsrp[,ss_rsrq,ss_rsrp,ss_sinr]`.
/// Returns 0..=100 from LTE RSRP (-140..-98 dBm) or 5G NR SS-RSRP (-140..-98 dBm).
fn parse_cesq(lines: &[String]) -> Option<u8> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("+CESQ:") {
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            // LTE RSRP: 0..=97 -> -140 + val dBm (255 = unknown)
            if let Some(rsrp) = parts.get(5).and_then(|s| s.parse::<u32>().ok())
                && rsrp <= 97
            {
                return Some(dbm_to_percent(-140 + rsrp as i32, -140, -98));
            }
            // 5G NR SS-RSRP: 0..=126 -> -156 + val dBm (255 = unknown)
            if let Some(ss_rsrp) = parts.get(7).and_then(|s| s.parse::<u32>().ok())
                && ss_rsrp <= 126
            {
                return Some(dbm_to_percent(-156 + ss_rsrp as i32, -140, -98));
            }
            // UMTS RSCP: 0..=96 -> -120 + val dBm (255 = unknown)
            if let Some(rscp) = parts.get(2).and_then(|s| s.parse::<u32>().ok())
                && rscp <= 96
            {
                return Some(dbm_to_percent(-120 + rscp as i32, -120, -75));
            }
        }
    }
    None
}

/// Parses MediaTek `+ERAT: <current_rat>,<gprs_status>,<rat_mode>,...` -> `rat_mode`.
fn parse_erat_mode(lines: &[String]) -> Option<u32> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("+ERAT:") {
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            if let Some(mode) = parts.get(2).and_then(|s| s.parse::<u32>().ok()) {
                return Some(mode);
            }
        }
    }
    None
}

/// Parses MediaTek `+EIF: <eif_id>, ifup, <ip_type>, <ipv4>, ...` -> `(eif_id, ccmni_idx, ipv4)`.
/// MediaTek encodes `eif_id = trans_id * 100 + ccmni_idx` (e.g. 1001 -> ccmni1, 1100 -> ccmni0).
fn parse_eif_ifup(line: &str) -> Option<(u32, u32, Option<Ipv4Addr>)> {
    let rest = line.strip_prefix("+EIF:")?;
    let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
    if parts.len() >= 2 && parts[1] == "ifup" {
        let eif_id = parts[0].parse::<u32>().ok()?;
        let ip = parts
            .get(3)
            .and_then(|s| parse_quoted(s).parse::<Ipv4Addr>().ok());
        return Some((eif_id, eif_id % 100, ip));
    }
    None
}

/// Parses MediaTek `+EIF: <eif_id>, ifdown, ...` -> `eif_id`.
fn parse_eif_ifdown(line: &str) -> Option<u32> {
    let rest = line.strip_prefix("+EIF:")?;
    let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
    if parts.len() >= 2 && parts[1] == "ifdown" {
        return parts[0].parse::<u32>().ok();
    }
    None
}

/// Derives the netdev name for DPMAIF channel `idx` from the configured base
/// interface (e.g. `"ccmni0"` + `1` -> `"ccmni1"`).
fn iface_for_eif(base_iface: &str, idx: u32) -> String {
    let prefix = base_iface.trim_end_matches(|c: char| c.is_ascii_digit());
    if prefix.is_empty() {
        base_iface.to_string()
    } else {
        format!("{prefix}{idx}")
    }
}

/// Parses `AT+CMGL=4` PDU-mode listing -> `Vec<(storage_index, pdu_hex)>`.
fn parse_cmgl(lines: &[String]) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let mut pending_idx: Option<u32> = None;
    for l in lines {
        if let Some(rest) = l.strip_prefix("+CMGL:") {
            pending_idx = rest
                .split(',')
                .next()
                .and_then(|s| s.trim().parse::<u32>().ok());
        } else if let Some(idx) = pending_idx.take() {
            let trimmed = l.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                out.push((idx, trimmed.to_string()));
            }
        }
    }
    out
}

fn parse_cgpaddr(lines: &[String]) -> Option<Ipv4Addr> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("+CGPADDR:") {
            for field in rest.split(',').skip(1) {
                let ip = parse_quoted(field);
                if let Ok(addr) = ip.parse::<Ipv4Addr>() {
                    return Some(addr);
                }
            }
        }
    }
    None
}

/// Parses `+CGCONTRDP: <cid>,<bearer>,<apn>,<ip>,<gw>,<dns1>,<dns2>,...,<mtu>`.
fn parse_cgcontrdp(lines: &[String]) -> (Vec<Ipv4Addr>, Option<u32>) {
    let mut dns = Vec::new();
    let mut mtu = None;
    for l in lines {
        if let Some(rest) = l.strip_prefix("+CGCONTRDP:") {
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            for idx in [5usize, 6usize] {
                if let Some(f) = parts.get(idx)
                    && let Ok(ip) = parse_quoted(f).parse::<Ipv4Addr>()
                    && !dns.contains(&ip)
                {
                    dns.push(ip);
                }
            }
            if let Some(f) = parts.get(11)
                && let Ok(m) = f.parse::<u32>()
                && (576..=3000).contains(&m)
            {
                mtu = Some(m);
            }
        }
    }
    (dns, mtu)
}

fn parse_cnum(lines: &[String]) -> Option<String> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("+CNUM:") {
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            if let Some(num_field) = parts.get(1) {
                let mut num = parse_quoted(num_field);
                let num_type = parts
                    .get(2)
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(129);
                if !num.is_empty() {
                    if num_type == 145 && !num.starts_with('+') {
                        num.insert(0, '+');
                    }
                    return Some(num);
                }
            }
        }
    }
    None
}

fn parse_epinc(lines: &[String]) -> Option<u32> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("+EPINC:")
            && let Some(first) = rest.split(',').next()
            && let Ok(retries) = first.trim().parse::<u32>()
        {
            return Some(retries);
        }
    }
    None
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let s = hex.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let pair = std::str::from_utf8(&bytes[i..i + 2]).ok()?;
        out.push(u8::from_str_radix(pair, 16).ok()?);
    }
    Some(out)
}

fn encode_hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len() * 2);
    for b in data {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02X}");
    }
    s
}

/// Friendly operator name from `serviceproviders.xml` when `AT+COPS?` returns numeric PLMN.
fn operator_name_from_plmn(plmn: &str) -> Option<String> {
    if plmn.len() < 5 || !plmn.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mcc: u16 = plmn[..3].parse().ok()?;
    let mnc: u16 = plmn[3..].parse().ok()?;
    let xml = fs::read_to_string(apn::PROVIDERS).ok()?;
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(&xml, options).ok()?;
    for gsm in doc.descendants().filter(|n| n.has_tag_name("gsm")) {
        let matches = gsm
            .children()
            .filter(|n| n.has_tag_name("network-id"))
            .any(|id| {
                id.attribute("mcc").and_then(|v| v.parse::<u16>().ok()) == Some(mcc)
                    && id.attribute("mnc").and_then(|v| v.parse::<u16>().ok()) == Some(mnc)
            });
        if matches
            && let Some(name) = gsm
                .parent()
                .and_then(|p| p.children().find(|n| n.has_tag_name("name")))
                .and_then(|n| n.text())
        {
            return Some(name.to_string());
        }
    }
    None
}

/* ---------- Voice call tracking ---------- */

#[derive(Clone, Debug)]
struct TrackedCall {
    id: u8,
    number: String,
    incoming: bool,
    state: String,
    started: Moment,
    connected: Moment,
    declined: bool,
}

fn clcc_state_name(stat: u8) -> &'static str {
    match stat {
        0 => "active",
        1 => "held",
        2 => "dialing",
        3 => "alerting",
        4 => "incoming",
        5 => "waiting",
        _ => "ending",
    }
}

fn parse_clcc(lines: &[String]) -> Vec<(u8, bool, String, String)> {
    let mut out = Vec::new();
    for l in lines {
        if let Some(rest) = l.strip_prefix("+CLCC:") {
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            if parts.len() >= 4
                && let (Ok(id), Ok(dir), Ok(stat)) = (
                    parts[0].parse::<u8>(),
                    parts[1].parse::<u8>(),
                    parts[2].parse::<u8>(),
                )
            {
                let mut number = parts.get(5).map(|s| parse_quoted(s)).unwrap_or_default();
                let ntype = parts
                    .get(6)
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(129);
                if ntype == 145 && !number.is_empty() && !number.starts_with('+') {
                    number.insert(0, '+');
                }
                out.push((id, dir == 1, clcc_state_name(stat).to_string(), number));
            }
        }
    }
    out
}

fn to_bus_call(t: &TrackedCall) -> Call {
    (
        t.id,
        t.number.clone(),
        if t.incoming { "in" } else { "out" }.to_string(),
        t.state.clone(),
        t.connected,
    )
}

/* ---------- SIM files ---------- */

/// The SIM's files over AT+CRSM (TS 27.007 8.18).
struct SimFiles(Rc<AtClient>);

const CRSM_READ_RECORD: u8 = 178;
const CRSM_GET_RESPONSE: u8 = 192;
const CRSM_UPDATE_RECORD: u8 = 220;

/// `path` is the last parameter, from the MF; data comes before it, empty
/// when there is none.
fn crsm(command: u8, file: File, p: [u8; 3], data: &[u8]) -> String {
    let path: String = file.path.iter().map(|dir| format!("{dir:04X}")).collect();
    let [p1, p2, p3] = p;
    let data = match data {
        [] => String::new(),
        data => format!("\"{}\"", encode_hex(data)),
    };
    format!(
        "AT+CRSM={command},{},{p1},{p2},{p3},{data},\"3F00{path}\"",
        file.id
    )
}

/// The card's status words and data.
fn parse_crsm(lines: &[String]) -> Option<(u16, Vec<u8>)> {
    let mut fields = lines
        .iter()
        .find_map(|l| l.strip_prefix("+CRSM:"))?
        .split(',')
        .map(str::trim);
    let mut word = || fields.next()?.parse::<u8>().ok();
    let status = u16::from_be_bytes([word()?, word()?]);
    let data = fields.next().unwrap_or_default().trim_matches('"');
    Some((status, decode_hex(data)?))
}

impl SimFiles {
    async fn call(&self, command: String) -> Result<(u16, Vec<u8>), String> {
        let lines = self.0.cmd(&command).await?;
        parse_crsm(&lines).ok_or_else(|| "malformed +CRSM".into())
    }
}

/// 9000, or the ways a card says there is more.
fn crsm_done(status: u16) -> bool {
    status == 0x9000 || matches!(status >> 8, 0x91 | 0x9f)
}

impl phonebook::Card for SimFiles {
    async fn records(&self, file: File) -> Result<Option<Records>, String> {
        // 15 bytes is a 2G card's answer; the modem returns a UICC's whole.
        let answer = self
            .call(crsm(CRSM_GET_RESPONSE, file, [0, 0, 15], &[]))
            .await
            .map_err(|e| format!("{file}: {e}"))?;
        match answer {
            (0x6a82 | 0x9404, _) => Ok(None),
            (status, data) if crsm_done(status) => Ok(phonebook::parse_select(&data)),
            (status, _) => Err(format!("{file}: card status {status:04X}")),
        }
    }

    async fn read(&self, file: File, record: u8, size: u8) -> Result<Vec<u8>, String> {
        let failed = |e| format!("reading {file} record {record}: {e}");
        // P2 4: the record P1 names.
        let command = crsm(CRSM_READ_RECORD, file, [record, 4, size], &[]);
        match self.call(command).await.map_err(failed)? {
            (status, data) if crsm_done(status) && data.len() == usize::from(size) => Ok(data),
            (status, _) => Err(failed(format!("card status {status:04X}"))),
        }
    }

    async fn write(&self, file: File, record: u8, data: &[u8]) -> Result<(), String> {
        let failed = |e| format!("writing {file} record {record}: {e}");
        let command = crsm(
            CRSM_UPDATE_RECORD,
            file,
            [record, 4, data.len() as u8],
            data,
        );
        match self.call(command).await.map_err(failed)? {
            (status, _) if crsm_done(status) => Ok(()),
            (status, _) => Err(failed(format!("card status {status:04X}"))),
        }
    }
}

/* ---------- Data session state ---------- */

struct DataSession {
    iface: String,
    eif_id: Option<u32>,
    apn: String,
    address: Ipv4Addr,
    dns: Vec<Ipv4Addr>,
    mtu: u32,
    since: Moment,
}

struct AtLife {
    cfg: AtConfig,
    at: Rc<AtClient>,
    nl: Netlink,
    props: ModemProps,
    imsi: Option<String>,
    rat_configured: bool,
    pending_urcs: VecDeque<Urc>,
    session: Option<DataSession>,
    dns_default: Option<bool>,
    retry_delay: Duration,
    retry_at: Option<Instant>,
    calls: Vec<TrackedCall>,
    /// The open SIM's.
    phonebook: Option<Phonebook>,
}

enum End {
    Stop,
    Restart,
}

async fn wait_modem_ready(sysfs: &str) -> Result<(), String> {
    let state_path = Path::new(sysfs).join("state");
    let deadline = Instant::now() + MODEM_READY_WAIT;
    loop {
        if let Ok(s) = fs::read_to_string(&state_path)
            && s.trim() == "ready"
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "modem did not reach ready at {}",
                state_path.display()
            ));
        }
        Timer::after(Duration::from_millis(250)).await;
    }
}

pub async fn run(mut d: Daemon<'_>) -> Result<(), String> {
    let cfg = d.device.at.clone().expect("at config present");
    d.bus
        .update_location(|p| *p = LocationProps::with_state("unavailable"));

    let mut crashes = VecDeque::new();
    loop {
        match life(&mut d, &cfg).await {
            Ok(End::Stop) => return Ok(()),
            Ok(End::Restart) => {
                log("restarting modem backend as asked");
                crashes.clear();
            }
            Err(e) => {
                log(format!("failed: {e}"));
                let props = ModemProps {
                    state: "failed".into(),
                    ..ModemProps::starting(ONE_SLOT)
                };
                d.bus.publish_modem(&props);
                d.bus.update_data(|p| {
                    p.end_session();
                    p.state = "failed".into();
                });
                let now_i = Instant::now();
                crashes.push_back(now_i);
                crashes.retain(|&t| now_i.duration_since(t) < Duration::from_secs(600));
                let wait = if crashes.len() >= 3 {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(3)
                };
                let stop = future::or(
                    async {
                        Timer::after(wait).await;
                        false
                    },
                    async {
                        d.signals.next().await;
                        true
                    },
                )
                .await;
                if stop {
                    return Ok(());
                }
            }
        }
    }
}

async fn life(d: &mut Daemon<'_>, cfg: &AtConfig) -> Result<End, String> {
    let mut props = ModemProps::starting(ONE_SLOT);
    d.bus.publish_modem(&props);
    d.bus.update_data(|p| {
        p.enabled = d.settings.data_enabled;
        p.end_session();
        p.state = if d.settings.data_enabled {
            "connecting"
        } else {
            "off"
        }
        .into();
    });

    if let Some(sysfs) = &cfg.modem_sysfs {
        log(format!("waiting for modem ready ({sysfs})"));
        wait_modem_ready(sysfs).await?;
    }

    let at = AtClient::open(d.ex, &cfg.port).map_err(|e| format!("open {}: {e}", cfg.port))?;
    let at = Rc::new(at);
    let nl = Netlink::new().map_err(|e| format!("netlink: {e}"))?;
    let mut routes = RouteWatch::new().ok();

    log(format!(
        "opened AT port {}, interface {}",
        cfg.port, cfg.interface
    ));

    // Basic AT initialization
    for init in [
        "ATE0",
        "AT+CMEE=2",
        "AT+CEMODE=2",
        "AT+CREG=2",
        "AT+CEREG=2",
        "AT+C5GREG=2",
        "AT+CMGF=0",
        "AT+CNMI=2,2,0,1,0",
        "AT+CLIP=1",
        "AT+COPS=3,0",
    ] {
        if let Err(e) = at.cmd(init).await {
            log(format!("init {init}: {e}"));
        }
    }

    // Bring RF online (or off if airplane mode was saved)
    if let Ok(lines) = at.cmd("AT+CFUN?").await {
        let is_on = lines.iter().any(|l| l.contains("+CFUN: 1"));
        if d.settings.radio_enabled && !is_on {
            if let Err(e) = at.cmd_timeout("AT+CFUN=1", Duration::from_secs(10)).await {
                log(format!("AT+CFUN=1: {e}"));
            }
        } else if !d.settings.radio_enabled && is_on {
            if let Err(e) = at.cmd_timeout("AT+CFUN=4", Duration::from_secs(10)).await {
                log(format!("AT+CFUN=4: {e}"));
            }
        }
    }

    props.radio_powered = d.settings.radio_enabled;
    props.state = if d.settings.radio_enabled {
        "starting"
    } else {
        "off"
    }
    .into();
    let mut st = AtLife {
        cfg: cfg.clone(),
        at,
        nl,
        props,
        imsi: None,
        rat_configured: false,
        pending_urcs: VecDeque::new(),
        session: None,
        dns_default: None,
        retry_delay: FIRST_RETRY,
        retry_at: None,
        calls: Vec::new(),
        phonebook: None,
    };

    st.refresh_modem(d).await;
    st.maybe_connect_data(d).await;

    enum Ev {
        Urc(Urc),
        Cmd(Command),
        Routes,
        Tick,
        Stop,
    }

    loop {
        if let Some(urc) = st.pending_urcs.pop_front() {
            st.on_urc(d, urc).await;
            continue;
        }

        let tick_dur = match st.retry_at {
            Some(at_t) => at_t
                .saturating_duration_since(Instant::now())
                .min(POLL_INTERVAL),
            None => POLL_INTERVAL,
        };

        let ev = {
            let urc_rx = &st.at.urc_rx;
            let commands = &d.commands;
            let signals = &mut d.signals;
            let routes_ref = &mut routes;

            future::or(
                future::or(
                    async { urc_rx.recv().await.map_or(Ev::Stop, Ev::Urc) },
                    async { commands.recv().await.map_or(Ev::Stop, Ev::Cmd) },
                ),
                future::or(
                    async {
                        signals.next().await;
                        Ev::Stop
                    },
                    future::or(
                        async {
                            match routes_ref {
                                Some(r) => {
                                    let _ = r.changed().await;
                                    Ev::Routes
                                }
                                None => future::pending().await,
                            }
                        },
                        async {
                            Timer::after(tick_dur).await;
                            Ev::Tick
                        },
                    ),
                ),
            )
            .await
        };

        match ev {
            Ev::Stop => {
                st.disconnect_data(d, "off").await;
                return Ok(End::Stop);
            }
            Ev::Routes => {
                st.sync_dns(d).await;
            }
            Ev::Tick => {
                st.refresh_modem(d).await;
                if let Some(at_t) = st.retry_at
                    && Instant::now() >= at_t
                {
                    st.retry_at = None;
                }
                st.maybe_connect_data(d).await;
            }
            Ev::Urc(urc) => {
                st.on_urc(d, urc).await;
            }
            Ev::Cmd(cmd) => {
                if let Some(end) = st.on_command(d, cmd).await {
                    return Ok(end);
                }
            }
        }
    }
}

impl AtLife {
    /// The SIM is gone, or locked: so is what was read from it.
    fn close_sim(&mut self, d: &Daemon<'_>) {
        self.imsi = None;
        if self.phonebook.take().is_some() {
            d.bus.contacts_changed();
        }
    }

    async fn refresh_modem(&mut self, d: &Daemon<'_>) {
        self.props.radio_powered = d.settings.radio_enabled;
        if !d.settings.radio_enabled {
            self.props.state = "off".into();
            self.props.technology = "none".into();
            self.props.signal = 0;
            self.props.operator.clear();
            self.props.roaming = false;
            self.props.attached = false;
            d.bus.publish_modem(&self.props);
            return;
        }
        // 1. SIM presence & PIN state
        let sim_present = match self.at.cmd("AT+ESIMS?").await {
            Ok(lines) => lines
                .iter()
                .find_map(|l| {
                    l.strip_prefix("+ESIMS:")
                        .and_then(|r| r.trim().parse::<u32>().ok())
                })
                .is_some_and(|v| v == 1),
            Err(_) => true,
        };

        if !sim_present {
            self.props.state = "no-sim".into();
            self.props.technology = "none".into();
            self.props.signal = 0;
            self.props.operator.clear();
            self.props.roaming = false;
            self.props.attached = false;
            self.props.pin_retries = 0;
            self.props.number.clear();
            self.close_sim(d);
            self.rat_configured = false;
            d.bus.publish_modem(&self.props);
            if self.session.is_some() {
                self.disconnect_data(d, "disconnected").await;
            }
            return;
        }

        let cpin = self.at.cmd("AT+CPIN?").await.ok();
        let pin_line = cpin
            .as_ref()
            .and_then(|ls| ls.iter().find(|l| l.starts_with("+CPIN:")));

        if let Some(l) = pin_line {
            if l.contains("SIM PIN") || l.contains("SIM PUK") {
                self.close_sim(d);
                self.props.state = "locked".into();
                self.props.attached = false;
                if let Ok(ep) = self.at.cmd("AT+EPINC?").await
                    && let Some(r) = parse_epinc(&ep)
                {
                    self.props.pin_retries = r;
                }
                d.bus.publish_modem(&self.props);
                return;
            }
        }

        self.props.pin_retries = 0;

        // Read IMSI, own number, and drain any stored SMS once after SIM ready
        if self.imsi.is_none() {
            if let Ok(lines) = self.at.cmd("AT+CIMI").await
                && let Some(imsi) = lines
                    .iter()
                    .find(|l| l.len() >= 14 && l.bytes().all(|b| b.is_ascii_digit()))
            {
                log(format!("SIM ready, IMSI prefix {}...", &imsi[..5]));
                self.imsi = Some(imsi.clone());
                let files = SimFiles(self.at.clone());
                self.phonebook = Some(Phonebook::open(d.ex, d.bus.clone(), files));
                d.bus.contacts_changed();
            }
            if let Ok(lines) = self.at.cmd("AT+CNUM").await
                && let Some(num) = parse_cnum(&lines)
            {
                self.props.number = num;
            }
            self.drain_stored_sms(d).await;
        }

        // Configure initial EPS attach APN and enable 5G/4G/3G/2G RAT mode once
        if self.imsi.is_some() && !self.rat_configured {
            self.rat_configured = true;
            let apn_name = self.pick_apn();
            if !apn_name.is_empty() {
                let _ = self
                    .at
                    .cmd(&format!(r#"AT+CGDCONT=0,"IP","{apn_name}""#))
                    .await;
            }
            let current_mode = self
                .at
                .cmd("AT+ERAT?")
                .await
                .ok()
                .and_then(|l| parse_erat_mode(&l));
            if current_mode != Some(22) {
                if self.at.cmd("AT+ERAT=22").await.is_ok() {
                    log("enabled 5G/4G/3G/2G RAT mode (AT+ERAT=22)");
                } else if self.at.cmd("AT+ERAT=6").await.is_ok() {
                    log("enabled 4G/3G/2G RAT mode (AT+ERAT=6)");
                }
            }
        }

        // 2. Registration status (5G -> 4G -> 2G/3G)
        let reg_5g = self
            .at
            .cmd("AT+C5GREG?")
            .await
            .ok()
            .and_then(|l| parse_reg(&l, "+C5GREG:"));
        let reg_4g = self
            .at
            .cmd("AT+CEREG?")
            .await
            .ok()
            .and_then(|l| parse_reg(&l, "+CEREG:"));
        let reg_cs = self
            .at
            .cmd("AT+CREG?")
            .await
            .ok()
            .and_then(|l| parse_reg(&l, "+CREG:"));

        let is_reg = |r: Option<(u32, Option<u32>)>| matches!(r, Some((1 | 5, _)));
        let (registered, roaming, reg_act) = if is_reg(reg_5g) {
            let (s, a) = reg_5g.unwrap();
            (true, s == 5, a.or(Some(12)))
        } else if is_reg(reg_4g) {
            let (s, a) = reg_4g.unwrap();
            (true, s == 5, a.or(Some(7)))
        } else if is_reg(reg_cs) {
            let (s, a) = reg_cs.unwrap();
            (true, s == 5, a)
        } else {
            (false, false, None)
        };

        self.props.state = if registered {
            "registered"
        } else {
            "searching"
        }
        .into();
        self.props.roaming = roaming;
        self.props.attached = is_reg(reg_5g) || is_reg(reg_4g) || is_reg(reg_cs);

        // 3. Operator & technology
        if let Ok(lines) = self.at.cmd("AT+COPS?").await
            && let Some((oper, act)) = parse_cops(&lines)
        {
            self.props.operator = operator_name_from_plmn(&oper).unwrap_or(oper);
            if let Some(a) = act.or(reg_act) {
                self.props.technology = act_to_tech(a).into();
            }
        } else if let Some(a) = reg_act {
            self.props.technology = act_to_tech(a).into();
        } else if !registered {
            self.props.technology = "none".into();
        }

        // 4. Signal strength (prefer +CESQ RSRP/SS-RSRP on 4G/5G, fall back to +CSQ)
        let cesq_sig = self
            .at
            .cmd("AT+CESQ")
            .await
            .ok()
            .and_then(|l| parse_cesq(&l));
        if let Some(sig) = cesq_sig {
            self.props.signal = sig;
        } else if let Ok(lines) = self.at.cmd("AT+CSQ").await
            && let Some(sig) = parse_csq(&lines)
        {
            self.props.signal = sig;
        }

        d.bus.publish_modem(&self.props);
    }

    async fn drain_stored_sms(&self, d: &Daemon<'_>) {
        let Ok(lines) = self.at.cmd("AT+CMGL=4").await else {
            return;
        };
        let stored = parse_cmgl(&lines);
        for (idx, hex) in stored {
            log(format!("draining stored SIM SMS index {idx}"));
            self.handle_incoming_pdu(d, &hex, false).await;
            let _ = self.at.cmd(&format!("AT+CMGD={idx}")).await;
        }
    }

    fn pick_apn(&self) -> String {
        if let Ok(Some(ov)) = config::apn_override(Path::new(config::APN_FILE)) {
            return ov;
        }
        if let Some(imsi) = &self.imsi
            && imsi.len() >= 5
            && let Ok(mcc) = imsi[..3].parse::<u16>()
        {
            // Try 2-digit MNC first, then 3-digit MNC
            if let Ok(mnc2) = imsi[3..5].parse::<u16>()
                && let Some(found) = apn::lookup(mcc, mnc2, None)
            {
                return found;
            }
            if imsi.len() >= 6
                && let Ok(mnc3) = imsi[3..6].parse::<u16>()
                && let Some(found) = apn::lookup(mcc, mnc3, None)
            {
                return found;
            }
        }
        String::new()
    }

    async fn maybe_connect_data(&mut self, d: &Daemon<'_>) {
        if !d.settings.data_enabled || !d.settings.radio_enabled {
            if self.session.is_some() {
                self.disconnect_data(d, "off").await;
            }
            return;
        }
        if self.session.is_some() || self.retry_at.is_some() {
            return;
        }
        if self.props.state != "registered" {
            return;
        }

        let apn_name = self.pick_apn();
        log(format!("starting mobile data (apn={apn_name:?})"));
        d.bus.update_data(|p| {
            p.state = "connecting".into();
            p.apn = apn_name.clone();
            p.retry_at = Moment::NEVER;
        });

        match self.activate_pdp(&apn_name).await {
            Ok(sess) => {
                if let Err(e) = self.configure_interface(d, &sess).await {
                    log(format!("interface setup failed: {e}"));
                    let _ = self.at.cmd("AT+CGACT=0,1").await;
                    self.schedule_retry(d, &e);
                    return;
                }
                log(format!(
                    "data connected on {} ip={} mtu={} dns={:?}",
                    sess.iface, sess.address, sess.mtu, sess.dns
                ));
                self.retry_delay = FIRST_RETRY;
                self.retry_at = None;
                d.bus.update_data(|p| {
                    p.state = "connected".into();
                    p.interface = sess.iface.clone();
                    p.apn = sess.apn.clone();
                    p.address = sess.address.to_string();
                    p.dns = sess.dns.iter().map(ToString::to_string).collect();
                    p.mtu = sess.mtu;
                    p.since = sess.since;
                    p.retry_at = Moment::NEVER;
                });
                self.session = Some(sess);
                self.sync_dns(d).await;
            }
            Err(e) => {
                log(format!("PDP activation failed: {e}"));
                self.schedule_retry(d, &e);
            }
        }
    }

    async fn activate_pdp(&mut self, apn_name: &str) -> Result<DataSession, String> {
        // Deactivate any leftover PDP context on cid 1 (e.g. after a dmail restart)
        // before reconfiguring CGDCONT, otherwise MOLY returns +CME ERROR: 5847.
        // When cid 1 was actually active, wait briefly for MD1's async LHIF/EIF
        // teardown to finish before reactivating, or the new bearer has no RX path.
        if self.at.cmd("AT+CGACT=0,1").await.is_ok() {
            Timer::after(Duration::from_millis(800)).await;
        }
        // Drain any stale +EIF URCs queued before this activation while preserving
        // non-EIF URCs (such as incoming SMS or calls) for the main event loop.
        while let Ok(urc) = self.at.urc_rx.try_recv() {
            let is_stale_eif = matches!(&urc, Urc::Line(l) if l.starts_with("+EIF:"));
            if !is_stale_eif {
                self.pending_urcs.push_back(urc);
            }
        }
        let _ = self
            .at
            .cmd(&format!(r#"AT+CGDCONT=0,"IP","{apn_name}""#))
            .await;
        self.at
            .cmd(&format!(r#"AT+CGDCONT=1,"IP","{apn_name}""#))
            .await?;

        self.at
            .cmd_timeout("AT+CGACT=1,1", AT_ACTIVATE_TIMEOUT)
            .await?;

        // MediaTek MOLY announces which ccmni<N> channel received the bearer via
        // `+EIF: <trans*100 + N>, ifup, 1, <ip>, 0` either just before or shortly
        // after AT+CGACT=1,1 completes. Wait up to 600 ms to capture it.
        let mut chosen_eif: Option<(u32, u32)> = None;
        let deadline = Instant::now() + Duration::from_millis(600);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let next = future::or(async { Some(self.at.urc_rx.recv().await) }, async {
                Timer::after(rem).await;
                None
            })
            .await;
            match next {
                Some(Ok(Urc::Line(line))) => {
                    if let Some((eif_id, idx, _ip)) = parse_eif_ifup(&line) {
                        chosen_eif = Some((eif_id, idx));
                        break;
                    }
                    if !line.starts_with("+EIF:") {
                        self.pending_urcs.push_back(Urc::Line(line));
                    }
                }
                Some(Ok(other)) => self.pending_urcs.push_back(other),
                _ => break,
            }
        }

        let addr_lines = self.at.cmd("AT+CGPADDR=1").await?;
        let address =
            parse_cgpaddr(&addr_lines).ok_or_else(|| "no IPv4 address in +CGPADDR".to_string())?;

        let (dns, mtu) = match self.at.cmd("AT+CGCONTRDP=1").await {
            Ok(lines) => parse_cgcontrdp(&lines),
            Err(_) => (Vec::new(), None),
        };

        let (iface, eif_id) = match chosen_eif {
            Some((id, idx)) => {
                let name = iface_for_eif(&self.cfg.interface, idx);
                log(format!("+EIF {id} mapped bearer to {name}"));
                (name, Some(id))
            }
            None => (self.cfg.interface.clone(), None),
        };

        Ok(DataSession {
            iface,
            eif_id,
            apn: apn_name.to_string(),
            address,
            dns,
            mtu: mtu.unwrap_or(DEFAULT_MTU),
            since: Moment::now(),
        })
    }

    async fn configure_interface(
        &mut self,
        d: &Daemon<'_>,
        sess: &DataSession,
    ) -> Result<(), String> {
        let _ = self.nl.no_ipv6_addresses(&sess.iface);
        self.nl
            .set_up(&sess.iface, Some(sess.mtu))
            .map_err(|e| format!("link up {}: {e}", sess.iface))?;
        self.nl
            .add_address(&sess.iface, sess.address, 32)
            .map_err(|e| format!("add addr {}: {e}", sess.iface))?;
        self.nl
            .add_default_route(&sess.iface, ROUTE_METRIC)
            .map_err(|e| format!("add default route {}: {e}", sess.iface))?;

        if let Ok(idx) = netlink::index(&sess.iface) {
            self.dns_default = None;
            let dns: Vec<IpAddr> = sess.dns.iter().copied().map(IpAddr::V4).collect();
            if let Err(e) = resolved::set_link(d.bus.connection(), idx, &dns).await {
                log(format!("resolved set_link: {e}"));
            }
        }
        Ok(())
    }

    async fn disconnect_data(&mut self, d: &Daemon<'_>, new_state: &str) {
        if let Some(sess) = self.session.take() {
            if let Ok(idx) = netlink::index(&sess.iface) {
                let _ = resolved::set_default_route(d.bus.connection(), idx, false).await;
                let _ = resolved::set_link(d.bus.connection(), idx, &[]).await;
            }
            let _ = self.nl.del_address(&sess.iface, sess.address, 32);
            let _ = self.nl.set_down(&sess.iface);
            let _ = self.at.cmd("AT+CGACT=0,1").await;
            self.dns_default = None;
        }
        d.bus.update_data(|p| {
            p.end_session();
            p.state = new_state.into();
            p.retry_at = Moment::NEVER;
        });
    }

    fn schedule_retry(&mut self, d: &Daemon<'_>, reason: &str) {
        let delay = self.retry_delay;
        self.retry_delay = (self.retry_delay * 2).min(LAST_RETRY);
        self.retry_at = Some(Instant::now() + delay);
        let at = Moment::now() + delay;
        d.bus.update_data(|p| {
            p.end_session();
            p.state = "disconnected".into();
            p.drops = p.drops.saturating_add(1);
            p.retry_at = at;
            p.last_failure = (reason.to_string(), Moment::now());
        });
    }

    async fn sync_dns(&mut self, d: &Daemon<'_>) {
        let Some(sess) = &self.session else {
            return;
        };
        let Ok(index) = netlink::index(&sess.iface) else {
            return;
        };
        let routes = match self.nl.default_routes() {
            Ok(r) => r,
            Err(e) => return log(format!("reading routes: {e}")),
        };
        let ours = routes.iter().find(|&&(oif, _)| oif == index);
        let best = ours.is_some_and(|&(_, metric)| {
            routes
                .iter()
                .all(|&(oif, other)| oif == index || other > metric)
        });
        if self.dns_default == Some(best) {
            return;
        }
        match resolved::set_default_route(d.bus.connection(), index, best).await {
            Ok(()) => {
                log(format!(
                    "cellular DNS: {}",
                    if best { "every lookup" } else { "no lookups" }
                ));
                self.dns_default = Some(best);
            }
            Err(e) => log(format!("cellular DNS: {e}")),
        }
    }

    async fn on_urc(&mut self, d: &Daemon<'_>, urc: Urc) {
        match urc {
            Urc::SmsPdu(hex) => self.handle_incoming_pdu(d, &hex, true).await,
            Urc::StatusReportPdu(hex) => self.handle_incoming_pdu(d, &hex, true).await,
            Urc::Line(line) => {
                if line == "RING" || line.starts_with("+CLIP:") || line.starts_with("+ECPI:") {
                    self.refresh_calls(d).await;
                } else if line.starts_with("+CGEV: NW PDN DEACT")
                    || parse_eif_ifdown(&line).is_some()
                {
                    if let Some(sess) = &self.session {
                        // Ignore stale ifdown for a different EIF transaction ID
                        if let Some(down_id) = parse_eif_ifdown(&line)
                            && let Some(cur_id) = sess.eif_id
                            && down_id != cur_id
                        {
                            return;
                        }
                        // Confirm cid 1 is actually deactivated (ignore stale ifdown
                        // queued by our own AT+CGACT=0,1 during activation).
                        let still_active = self
                            .at
                            .cmd("AT+CGACT?")
                            .await
                            .ok()
                            .is_some_and(|ls| ls.iter().any(|l| l.trim() == "+CGACT: 1,1"));
                        if !still_active {
                            log(format!("data dropped by network ({line})"));
                            self.disconnect_data(d, "disconnected").await;
                            if d.settings.data_enabled {
                                self.schedule_retry(d, "network deactivated PDP");
                            }
                        }
                    }
                } else if line.starts_with("+CREG:")
                    || line.starts_with("+CEREG:")
                    || line.starts_with("+C5GREG:")
                    || line.starts_with("+EUSIM:")
                    || line.starts_with("+ESIMIND:")
                {
                    self.refresh_modem(d).await;
                    self.maybe_connect_data(d).await;
                }
            }
        }
    }

    async fn handle_incoming_pdu(&self, d: &Daemon<'_>, hex: &str, need_cnma: bool) {
        let Some(raw) = decode_hex(hex) else {
            log("incoming SMS: invalid hex PDU");
            if need_cnma {
                let _ = self.at.cmd("AT+CNMA").await;
            }
            return;
        };
        let tpdu = match pdu::skip_smsc(&raw) {
            Ok(t) => t,
            Err(e) => {
                log(format!("incoming SMS skip_smsc: {e}"));
                if need_cnma {
                    let _ = self.at.cmd("AT+CNMA").await;
                }
                return;
            }
        };
        match pdu::decode(tpdu) {
            Ok(pdu::Tpdu::Deliver(m)) => {
                let ts = now();
                let done = {
                    let mut store = d.store.lock().unwrap();
                    store.receive(tpdu, &m, ONE_SLOT, ts).and_then(|done| {
                        let stale = store.flush_stale_parts(ts)?;
                        Ok(done.into_iter().chain(stale).collect::<Vec<_>>())
                    })
                };
                match done {
                    Ok(messages) => {
                        for (id, peer) in messages {
                            log(format!("SMS received id={id} from {peer}"));
                            d.bus.message_received(id, &peer);
                        }
                    }
                    Err(e) => log(format!("storing SMS: {e}")),
                }
            }
            Ok(pdu::Tpdu::StatusReport(r)) => {
                if let Some(outcome) = r.outcome() {
                    let settled = d.store.lock().unwrap().report(
                        &r.recipient,
                        r.reference,
                        outcome,
                        ONE_SLOT,
                    );
                    if let Ok(Some((id, state))) = settled {
                        d.bus.message_changed(id, &state);
                    }
                }
            }
            Ok(pdu::Tpdu::PortData(p)) => {
                crate::daemon::port_data(&mut d.store.lock().unwrap(), tpdu, &p, now())
            }
            Err(e) => log(format!("undecodable SMS PDU: {e}")),
        }
        // Phase 2+ (+CSMS: 1) requires RP-ACK after +CMT / +CDS so the network
        // does not redeliver the message.
        if need_cnma {
            let _ = self.at.cmd("AT+CNMA").await;
        }
    }

    async fn send_sms(&self, d: &Daemon<'_>, id: u64) {
        let report = d.settings.delivery_reports;
        let msg = d.store.lock().unwrap().outgoing(id);
        let parts = match msg {
            Ok(Some(m)) => pdu::encode_submit(&m.peer, &m.text, (now() & 0xff) as u8, report)
                .map_err(|e| e.to_string()),
            Ok(None) => return,
            Err(e) => Err(e.to_string()),
        };

        let sent = match parts {
            Ok(parts) => {
                let mut res = Ok(());
                for part in &parts {
                    // pdu::encode_submit already starts with 0x00 (use SIM SMSC);
                    // AT+CMGS length is the TPDU length excluding the 1-byte SMSC header.
                    let tpdu_len = part.len().saturating_sub(1);
                    let hex = encode_hex(part);
                    match self.at.send_sms_pdu(tpdu_len, &hex).await {
                        Ok(mr) => {
                            if report
                                && let Err(e) = d.store.lock().unwrap().await_report(id, mr.into())
                            {
                                log(format!("SMS {id} await_report: {e}"));
                            }
                        }
                        Err(e) => {
                            res = Err(e);
                            break;
                        }
                    }
                }
                res
            }
            Err(e) => Err(e),
        };

        let state = match sent {
            Ok(()) => "sent",
            Err(e) => {
                log(format!("SMS {id} failed: {e}"));
                "failed"
            }
        };
        let _ = d.store.lock().unwrap().set_state(id, state);
        d.bus.message_changed(id, state);
    }

    async fn refresh_calls(&mut self, d: &Daemon<'_>) {
        let Ok(lines) = self.at.cmd("AT+CLCC").await else {
            return;
        };
        let listed = parse_clcc(&lines);
        let mut kept = Vec::new();
        let mut ended = Vec::new();

        for (id, incoming, state, mut number) in listed {
            let was = self.calls.iter().find(|t| t.id == id);
            if number.is_empty() {
                number = was.map(|t| t.number.clone()).unwrap_or_default();
            }
            let mut connected = was.map_or(Moment::NEVER, |t| t.connected);
            if connected == Moment::NEVER && state == "active" {
                connected = Moment::now();
            }
            kept.push(TrackedCall {
                id,
                number,
                incoming,
                state,
                started: was.map_or_else(Moment::now, |t| t.started),
                connected,
                declined: was.is_some_and(|t| t.declined),
            });
        }

        for old in &self.calls {
            if kept.iter().all(|k| k.id != old.id) {
                ended.push(old.clone());
            }
        }

        self.calls = kept;
        d.bus.publish_calls(
            self.calls
                .iter()
                .map(|t| (to_bus_call(t), ONE_SLOT))
                .collect(),
        );

        for t in &ended {
            d.bus.call_ended(&to_bus_call(t));
            let outcome = match (t.incoming, t.connected != Moment::NEVER, t.declined) {
                (_, true, _) => "answered",
                (true, false, true) => "declined",
                (true, false, false) => "missed",
                (false, false, _) => "unanswered",
            };
            let times = (t.started.date(), t.connected.date(), now());
            if let Ok(Some(log_id)) = d
                .store
                .lock()
                .unwrap()
                .log_call(&t.number, t.incoming, outcome, ONE_SLOT, times)
            {
                d.bus.call_logged(log_id);
            }
        }
    }

    async fn on_command(&mut self, d: &mut Daemon<'_>, cmd: Command) -> Option<End> {
        match cmd {
            Command::UnlockPin(_, pin, reply) => {
                let res = self
                    .at
                    .cmd_timeout(&format!(r#"AT+CPIN="{pin}""#), Duration::from_secs(10))
                    .await;
                match res {
                    Ok(_) => {
                        let _ = reply.try_send(Ok(()));
                        Timer::after(Duration::from_millis(800)).await;
                        self.refresh_modem(d).await;
                        self.maybe_connect_data(d).await;
                    }
                    Err(e) => {
                        self.refresh_modem(d).await;
                        let _ = reply.try_send(Err(Error::WrongPin(e)));
                    }
                }
            }
            Command::SetData(on, reply) => {
                d.settings.data_enabled = on;
                let _ = config::save(&d.state_dir, config::DATA_ENABLED, u8::from(on));
                d.bus.update_data(|p| p.enabled = on);
                let _ = reply.try_send(Ok(()));
                if on {
                    self.retry_delay = FIRST_RETRY;
                    self.retry_at = None;
                    self.maybe_connect_data(d).await;
                } else {
                    self.retry_at = None;
                    self.disconnect_data(d, "off").await;
                }
            }
            Command::Reconnect(reply) => {
                let _ = reply.try_send(Ok(()));
                self.disconnect_data(d, "connecting").await;
                Timer::after(Duration::from_millis(800)).await;
                self.retry_delay = FIRST_RETRY;
                self.retry_at = None;
                self.maybe_connect_data(d).await;
            }
            Command::SetRadioPower(powered, reply) => {
                d.settings.radio_enabled = powered;
                let _ = config::save(&d.state_dir, config::RADIO_ENABLED, powered.into());
                self.props.radio_powered = powered;
                if !powered {
                    self.retry_at = None;
                    self.disconnect_data(d, "off").await;
                    let r = self
                        .at
                        .cmd_timeout("AT+CFUN=4", Duration::from_secs(10))
                        .await
                        .map(|_| ())
                        .map_err(Error::Failed);
                    self.refresh_modem(d).await;
                    let _ = reply.try_send(r);
                } else {
                    let r = self
                        .at
                        .cmd_timeout("AT+CFUN=1", Duration::from_secs(10))
                        .await
                        .map(|_| ())
                        .map_err(Error::Failed);
                    let _ = reply.try_send(r);
                    self.refresh_modem(d).await;
                    self.maybe_connect_data(d).await;
                }
            }
            Command::RestartRadio(reply) => {
                if !d.settings.radio_enabled {
                    let _ = reply.try_send(Err(Error::NotReady("the radio is off".into())));
                    return None;
                }
                if !self.calls.is_empty() {
                    let _ = reply.try_send(Err(Error::Failed("call in progress".into())));
                    return None;
                }
                self.disconnect_data(d, "disconnected").await;
                let _ = self.at.cmd("AT+CFUN=0").await;
                Timer::after(RADIO_OFF).await;
                let r = self
                    .at
                    .cmd_timeout("AT+CFUN=1", Duration::from_secs(10))
                    .await
                    .map(|_| ())
                    .map_err(Error::Failed);
                let _ = reply.try_send(r);
                self.refresh_modem(d).await;
                self.maybe_connect_data(d).await;
            }
            Command::SetPreferredMode(_, reply) => {
                let _ = reply.try_send(Err(Error::NotSupported(
                    "preferred network mode is not implemented on AT modems".into(),
                )));
            }
            Command::Restart(reply) => {
                if !self.calls.is_empty() {
                    let _ = reply.try_send(Err(Error::Failed("call in progress".into())));
                    return None;
                }
                self.disconnect_data(d, "disconnected").await;
                let _ = reply.try_send(Ok(()));
                return Some(End::Restart);
            }
            Command::SetSimSlot(slot, reply) => {
                let _ = reply.try_send(one_sim(slot, true));
            }
            Command::SetSimEnabled(slot, on, reply) => {
                let _ = reply.try_send(one_sim(slot, on));
            }
            Command::SetCallSlot(slot, reply) => d.set_call_slot(slot, reply),
            Command::SetMessageSlot(slot, reply) => d.set_message_slot(slot, reply),
            Command::SetDeliveryReports(on, reply) => {
                d.settings.delivery_reports = on;
                let _ = config::save(&d.state_dir, config::DELIVERY_REPORTS, u8::from(on));
                d.bus.publish_delivery_reports(on);
                let _ = reply.try_send(Ok(()));
            }
            Command::Send(id) => {
                self.send_sms(d, id).await;
            }
            Command::Dial(_, number, reply) => match self.at.cmd(&format!("ATD{number};")).await {
                Ok(_) => {
                    self.refresh_calls(d).await;
                    let id = self.calls.last().map_or(1, |c| c.id);
                    let _ = reply.try_send(Ok(id));
                }
                Err(e) => {
                    let _ = reply.try_send(Err(Error::Failed(e)));
                }
            },
            Command::Answer(_id, reply) => {
                let r = self.at.cmd("ATA").await.map(|_| ()).map_err(Error::Failed);
                let _ = reply.try_send(r);
                self.refresh_calls(d).await;
            }
            Command::Hangup(id, reply) => {
                if let Some(c) = self.calls.iter_mut().find(|c| c.id == id)
                    && c.incoming
                    && c.connected == Moment::NEVER
                {
                    c.declined = true;
                }
                let r = self
                    .at
                    .cmd("AT+CHUP")
                    .await
                    .or(self.at.cmd("ATH").await)
                    .map(|_| ())
                    .map_err(Error::Failed);
                let _ = reply.try_send(r);
                self.refresh_calls(d).await;
            }
            Command::Hold(_, _, reply) => {
                let _ = reply.try_send(Err(Error::NotSupported(
                    "this modem's calls are not held yet".into(),
                )));
            }
            Command::SendDtmf(_id, digits, reply) => {
                let mut res = Ok(());
                for ch in digits.chars() {
                    if let Err(e) = self.at.cmd(&format!(r#"AT+VTS="{ch}""#)).await {
                        res = Err(Error::Failed(e));
                        break;
                    }
                }
                let _ = reply.try_send(res);
            }
            Command::LocationStart(_, reply) => {
                let _ = reply.try_send(Err(Error::NotSupported("modem has no GNSS engine".into())));
            }
            Command::LocationStop(_, reply) => {
                let _ = reply.try_send(Ok(()));
            }
            Command::Contacts(request) => match &self.phonebook {
                Some(book) => book.ask(request),
                None => request.refuse_closed(),
            },
            Command::NameLost(_) | Command::Unlocked => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_file_commands() {
        let file = File {
            path: &[0x7f10, 0x5f3a],
            id: 0x4f3a,
        };
        assert_eq!(
            crsm(CRSM_READ_RECORD, file, [7, 4, 28], &[]),
            r#"AT+CRSM=178,20282,7,4,28,,"3F007F105F3A""#
        );
        assert_eq!(
            crsm(CRSM_UPDATE_RECORD, file, [7, 4, 2], &[0x41, 0xff]),
            r#"AT+CRSM=220,20282,7,4,2,"41FF","3F007F105F3A""#
        );
        let line = |l: &str| parse_crsm(&[l.to_string()]);
        assert_eq!(
            line(r#"+CRSM: 144,0,"41FF""#),
            Some((0x9000, vec![0x41, 0xff]))
        );
        assert_eq!(line("+CRSM: 106,130"), Some((0x6a82, vec![])));
        assert_eq!(line(r#"+CRSM: 106,130,"""#), Some((0x6a82, vec![])));
    }

    #[test]
    fn parses_mtk_responses() {
        let lines = vec![r#"+CGPADDR: 1,"10.78.11.147","""#.to_string()];
        assert_eq!(parse_cgpaddr(&lines), Some(Ipv4Addr::new(10, 78, 11, 147)));

        let rdp = vec![
            r#"+CGCONTRDP: 1,5,"iliad","","","83.158.240.241","83.158.240.240","","",0,,1416,,,,,,,,,,,,0"#
                .to_string(),
        ];
        let (dns, mtu) = parse_cgcontrdp(&rdp);
        assert_eq!(
            dns,
            vec![
                Ipv4Addr::new(83, 158, 240, 241),
                Ipv4Addr::new(83, 158, 240, 240)
            ]
        );
        assert_eq!(mtu, Some(1416));

        let cnum = vec![r#"+CNUM: "My Number","393518513652",145,0,4"#.to_string()];
        assert_eq!(parse_cnum(&cnum).as_deref(), Some("+393518513652"));

        let reg = vec![r#"+CEREG: 3,1,"EB28","02E40D56",2,0,0"#.to_string()];
        assert_eq!(parse_reg(&reg, "+CEREG:"), Some((1, Some(2))));

        // +CESQ: LTE RSRP = 25 (-115 dBm -> 59%)
        let cesq_lte = vec!["+CESQ: 99,99,255,255,11,25,59,40,54".to_string()];
        assert_eq!(parse_cesq(&cesq_lte), Some(59));
        // +CESQ: 5G SA NR SS-RSRP = 56 (-100 dBm -> 95%)
        let cesq_nr = vec!["+CESQ: 99,99,255,255,255,255,80,56,40".to_string()];
        assert_eq!(parse_cesq(&cesq_nr), Some(95));
        // +CESQ: unknown (2G fallback to +CSQ)
        let cesq_none = vec!["+CESQ: 20,0,255,255,255,255,255,255,255".to_string()];
        assert_eq!(parse_cesq(&cesq_none), None);

        // +ERAT
        let erat = vec!["+ERAT: 13,0,22,0,0".to_string()];
        assert_eq!(parse_erat_mode(&erat), Some(22));

        // +EIF dynamic ccmniN mapping
        assert_eq!(
            parse_eif_ifup("+EIF: 1001, ifup, 1, 10.93.200.165, 0"),
            Some((1001, 1, Some(Ipv4Addr::new(10, 93, 200, 165))))
        );
        assert_eq!(
            parse_eif_ifup("+EIF: 1100, ifup, 1, 10.93.200.165, 0"),
            Some((1100, 0, Some(Ipv4Addr::new(10, 93, 200, 165))))
        );
        assert_eq!(parse_eif_ifdown("+EIF: 1001, ifdown, 0"), Some(1001));
        assert_eq!(iface_for_eif("ccmni0", 1), "ccmni1");
        assert_eq!(iface_for_eif("ccmni0", 0), "ccmni0");

        // +CMGL stored SMS parsing
        let cmgl = vec![
            "+CMGL: 3,0,,24".to_string(),
            "07919353090000F0040B919353811563F200006221501200004005C8329BFD06".to_string(),
        ];
        let stored = parse_cmgl(&cmgl);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].0, 3);

        // pdu::encode_submit already starts with 0x00 (empty SMSC)
        let parts = pdu::encode_submit("+393518513652", "test", 1, false).unwrap();
        assert_eq!(parts[0][0], 0x00);
        assert!(parts[0].len() > 1);
    }
}
