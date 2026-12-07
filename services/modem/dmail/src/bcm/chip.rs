//! The conversation with the receiver over its GNSS device: boot it with
//! SensorHub.patch, give it the ESW patch through its ROM loader, and run
//! the on-chip session. The kernel driver powers the receiver while the
//! device is open and puts it in standby when it closes, which loses both
//! patches: every open boots it anew.
//!
//! The receiver reports each state change (MeIf 0x0004) and drops what
//! comes while one is running, then resets its link; so this waits for each
//! report and leaves 5 ms between session messages, as stock `gpsd` does.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::time::{Duration, Instant};

use async_io::{Async, Timer};
use futures_lite::{AsyncReadExt, AsyncWriteExt, future};

use super::firmware::{SensorHub, Write};
use super::link::{self, Deframer, Demeif, Frame, Message};
use super::log;

/// TLVs on the link itself, outside the MeIf stream.
const T_MEMORY_WRITE: u8 = 0x05;
const T_CORE: u8 = 0x1c;
const T_CONFIG: u8 = 0x2b;
const T_MODE: u8 = 0x34;
const T_CALL: u8 = 0x37;
const T_BANNER: u8 = 0x3a;
const T_BANNER_REPLY: u8 = 0x3b;
const T_VERSION: u8 = 0x46;
const T_VERSION_REPLY: u8 = 0x03;
/// A sync reply's payload starts with this.
const SYNC_REPLY: u8 = 0x01;

/// MeIf messages.
const M_REQUEST: u16 = 0x0003;
const M_STATE: u16 = 0x0004;
const M_CONFIG: u16 = 0x0006;
const M_BATCH: u16 = 0x0009;
const M_DEBUG: u16 = 0x000d;
const M_PARAMS: u16 = 0x0010;
const M_ONCHIP: u16 = 0x0017;
const M_PASSTHROUGH: u16 = 0x8002;
pub const M_POSITION: u16 = 0x8101;
const M_NAV_CONFIG: u16 = 0x8183;
const M_TIME: u16 = 0x8187;
const M_INFO: u16 = 0x818e;

/// Session states, as REQUEST asks for them and STATE reports them.
const READY: u16 = 1;
const STOPPED: u16 = 3;
const STARTING: u16 = 4;
const RUNNING: u16 = 5;
const PASSTHROUGH: u16 = 10;
const STATE_GET: u16 = 11;

const ACK_WAIT: Duration = Duration::from_secs(1);
const STATE_WAIT: Duration = Duration::from_secs(2);
const SESSION_GAP: Duration = Duration::from_millis(5);

/// What the on-chip engine is told at the start: its RF front end, which
/// GPS and BeiDou satellites send on which carrier, PPS, and the GPS week to
/// start from. Stock `gpsd`'s values.
const ONCHIP: &str = "lna_mask:3;rf_mode:2;l5Ext_bias:930;gps_carrier_type:\
    32332323331213212311113333312323;bds_carrier_type:\
    222222222222222222333333333333333333333333333333333333322222222;\
    PPS:on:1,0,30000,2000;PWR:on;WN:2216;Auto:BDS|NIC;";
const PARAMS: &str = "lte_band_13:1;meif_4771:1;";

/// GPS time 0 in Unix seconds, and GPS time less UTC.
const GPS_EPOCH: u64 = 315_964_800;
const GPS_LEAP: u64 = 18;
const WEEK_MS: u64 = 604_800_000;

/// The ROM loader keeps the ESW patch across a short standby. These blocks
/// show whether it did: their byte sums match the patch's.
const RETAINED: [(u32, u32); 3] = [(0x5fdf0, 0x200), (0x68000, 0x1000), (0x69000, 0x1000)];
/// Where the loader keeps its retention record, and what stock writes.
const RETENTION: u32 = 0x5fff0;
const RETENTION_RECORD: [u8; 12] = [0, 0, 0, 0, 0, 0, 0x7f, 3, 0, 0, 0, 1];
/// The loader's block for a large segment.
const ESW_BLOCK: usize = 0x3fc;

pub struct Chip {
    dev: Async<File>,
    deframer: Deframer,
    demeif: Demeif,
    seq: u8,
    counter: u8,
    acked: HashSet<u8>,
    tlvs: HashSet<u8>,
    synced: bool,
    meif_seq: u16,
    gap: Option<Duration>,
    /// The last state the receiver reported.
    state: Option<u16>,
    /// While the loader runs: what it answered.
    loader: Option<Vec<u8>>,
    /// Position reports not taken yet.
    reports: Vec<Vec<u8>>,
    /// When the receiver last sent a MeIf message.
    pub heard: Instant,
}

/// A step of the conversation failed.
pub type Result<T = ()> = std::result::Result<T, String>;

impl Chip {
    /// Opens the device, which powers the receiver, and boots it.
    pub async fn start(path: &Path, hub: &SensorHub, esw: &[Write]) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mut chip = Chip {
            dev: Async::new(file).map_err(|e| format!("{}: {e}", path.display()))?,
            deframer: Deframer::default(),
            demeif: Demeif::default(),
            seq: 0,
            counter: 0,
            acked: HashSet::new(),
            tlvs: HashSet::new(),
            synced: false,
            meif_seq: 1,
            gap: None,
            state: None,
            loader: None,
            reports: Vec::new(),
            heard: Instant::now(),
        };
        chip.boot(hub).await?;
        chip.reliable(&link::tlv(T_CORE, &[1])).await?;
        chip.load_esw(esw).await?;
        chip.start_session().await?;
        Ok(chip)
    }

    /// Ends the session and switches the core off; dropping the chip then
    /// closes the device, which puts the receiver in standby.
    pub async fn stop(mut self) {
        if let Err(e) = self.stop_session().await {
            log(format!("stopping the session: {e}"));
        }
        self.pump_for(Duration::from_millis(500)).await;
        let _ = self.reliable(&link::tlv(T_CORE, &[0])).await;
    }

    /// Asks for the reports gathered since the last flush: one position
    /// report comes back.
    pub async fn flush(&mut self) -> Result {
        self.batch_meas(true, 25).await
    }

    /// Reads what the receiver sends until `until`.
    pub async fn pump_until(&mut self, until: Instant) -> Result {
        while self.pump_once(until).await? {}
        Ok(())
    }

    /// Reads once, or waits until `until` if nothing comes: whether
    /// something came.
    async fn pump_once(&mut self, until: Instant) -> Result<bool> {
        let mut buf = [0u8; 4096];
        let read = future::or(async { Some(self.dev.read(&mut buf).await) }, async {
            Timer::at(until).await;
            None
        })
        .await;
        match read {
            None => Ok(false),
            Some(Ok(0)) => Err("the device closed".into()),
            Some(Ok(n)) => {
                self.take(&buf[..n]);
                Ok(true)
            }
            Some(Err(e)) => Err(format!("reading: {e}")),
        }
    }

    /// The position reports read so far.
    pub fn reports(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.reports)
    }

    fn take(&mut self, bytes: &[u8]) {
        let mut frames = Vec::new();
        if self.deframer.push(bytes, &mut frames) > 0 {
            log("a frame with a bad CRC");
        }
        let mut messages = Vec::new();
        for Frame { ack, payload } in frames {
            if let Some(n) = ack {
                self.acked.insert(n);
            }
            if payload.first() == Some(&SYNC_REPLY) {
                self.synced = true;
            }
            for (id, value) in link::tlvs(&payload) {
                self.tlvs.insert(id);
                if id == link::MEIF_IN && value.len() >= 2 {
                    self.demeif.push(&value[2..], &mut messages);
                }
            }
        }
        for m in messages {
            self.on_message(m);
        }
    }

    fn on_message(&mut self, m: Message) {
        self.heard = Instant::now();
        match m.id {
            M_STATE if m.data.len() >= 4 => {
                self.state = Some(u16::from_le_bytes([m.data[2], m.data[3]]));
            }
            M_DEBUG => {}
            M_PASSTHROUGH => {
                if let (Some(answers), Some(n)) = (&mut self.loader, m.data.get(..2)) {
                    let n = usize::from(u16::from_le_bytes([n[0], n[1]]));
                    answers.extend_from_slice(&m.data[2..(2 + n).min(m.data.len())]);
                }
            }
            M_POSITION => self.reports.push(m.data),
            _ => {}
        }
    }

    async fn pump_for(&mut self, d: Duration) {
        let _ = self.pump_until(Instant::now() + d).await;
    }

    /// Reads until `done` holds or `timeout` passes; whether it holds.
    async fn wait(&mut self, timeout: Duration, done: impl Fn(&Self) -> bool) -> bool {
        let end = Instant::now() + timeout;
        while !done(self) {
            if Instant::now() >= end || self.pump_once(end).await.is_err() {
                return false;
            }
        }
        true
    }

    async fn write(&mut self, bytes: &[u8]) -> Result {
        self.dev
            .write_all(bytes)
            .await
            .map_err(|e| format!("writing: {e}"))
    }

    async fn send(&mut self, payload: &[u8], flags: u16) -> Result {
        let wire = link::frame(self.seq, flags, self.counter, payload);
        self.seq = self.seq.wrapping_add(1);
        self.write(&wire).await
    }

    /// Sends a reliable frame and waits for its ack.
    async fn reliable(&mut self, payload: &[u8]) -> Result {
        let n = self.counter;
        self.acked.remove(&n);
        self.send(payload, link::RELIABLE).await?;
        self.counter = n.wrapping_add(1);
        if self.wait(ACK_WAIT, |c| c.acked.contains(&n)).await {
            Ok(())
        } else {
            Err(format!("no ack for reliable frame {n}"))
        }
    }

    async fn sync(&mut self) -> Result {
        self.synced = false;
        self.send(&[0x00, 0x01], link::SYNC).await?;
        if self.wait(ACK_WAIT, |c| c.synced).await {
            Ok(())
        } else {
            Err("no sync reply".into())
        }
    }

    /// A reliable frame, then waits for a TLV of `reply`.
    async fn ask(&mut self, payload: &[u8], reply: u8) -> bool {
        self.tlvs.remove(&reply);
        self.reliable(payload).await.is_ok()
            && self.wait(ACK_WAIT, |c| c.tlvs.contains(&reply)).await
    }

    async fn boot(&mut self, hub: &SensorHub) -> Result {
        // The receiver finds the link's speed from these.
        self.write(&[0x80; 16]).await?;
        Timer::after(Duration::from_millis(140)).await;
        self.write(&[0x80; 36]).await?;
        Timer::after(Duration::from_millis(100)).await;
        self.sync().await?;
        let mut version = link::tlv(T_VERSION, &[0x00, 0x03]);
        version.extend(link::tlv(0x00, &[]));
        if !self.ask(&version, T_VERSION_REPLY).await {
            return Err("no version reply".into());
        }

        let started = Instant::now();
        for w in &hub.writes {
            let mut v = w.addr.to_le_bytes().to_vec();
            v.extend((w.data.len() as u16).to_le_bytes());
            v.extend_from_slice(&w.data);
            self.reliable(&link::tlv(T_MEMORY_WRITE, &v)).await?;
        }
        log(format!(
            "SensorHub patch: {} writes in {:.2} s",
            hub.writes.len(),
            started.elapsed().as_secs_f64()
        ));

        // Start it, as stock `lhd` does: a ROM call, two modes, register
        // writes, then the patch's entry point.
        let call = |addr: u32| {
            let mut v = addr.to_le_bytes().to_vec();
            v.resize(20, 0);
            link::tlv(T_CALL, &v)
        };
        let register = |addr: u32, value: u32| {
            let mut v = addr.to_le_bytes().to_vec();
            v.extend(4u16.to_le_bytes());
            v.extend(value.to_le_bytes());
            link::tlv(T_MEMORY_WRITE, &v)
        };
        let mut start = call(0x0001_4f3d);
        start.extend(link::tlv(T_MODE, &[0, 0]));
        start.extend(link::tlv(T_MODE, &[3, 0]));
        for (addr, value) in [
            (0x4041_00fc, 0xbcbc_600d),
            (0x4041_00e8, 0x0000_0100),
            (0x4041_00ec, 0),
            (0x4041_00e8, 0xffff_ffff),
            (0x4041_00ec, 0xffff_ffff),
            (0x4041_00fc, 0),
        ] {
            start.extend(register(addr, value));
        }
        start.extend(call(hub.entry));
        self.send(&start, 0).await?;
        Timer::after(Duration::from_millis(150)).await;

        // The patch runs and counts reliable frames from 0 again.
        self.counter = 0;
        self.sync().await?;
        if !self.ask(&link::tlv(T_BANNER, &[]), T_BANNER_REPLY).await {
            log("no banner from the SensorHub patch");
        }
        self.send(
            &link::tlv(T_CONFIG, &[0x01, 0x00, 0xff, 0xdf, 0x11, 0x00]),
            0,
        )
        .await?;
        self.reliable(&link::tlv(T_MODE, &[0x07, 0x02])).await
    }

    /// Sends a MeIf message, in pieces of reliable frames.
    async fn meif(&mut self, id: u16, data: &[u8]) -> Result {
        let stream = link::meif(id, data, self.meif_seq & 0xff);
        self.meif_seq = self.meif_seq.wrapping_add(1);
        for piece in stream.chunks(link::MEIF_PIECE) {
            let mut v = (piece.len() as u16).to_le_bytes().to_vec();
            v.extend_from_slice(piece);
            self.reliable(&link::tlv(link::MEIF_OUT, &v)).await?;
        }
        if let Some(gap) = self.gap {
            self.pump_for(gap).await;
        }
        Ok(())
    }

    async fn request(&mut self, state: u16) -> Result {
        self.meif(M_REQUEST, &state.to_le_bytes()).await
    }

    async fn reached(&mut self, state: u16, timeout: Duration) -> Result {
        if self.wait(timeout, |c| c.state == Some(state)).await {
            Ok(())
        } else {
            Err(format!("the receiver did not report state {state}"))
        }
    }

    /// REQUEST a state and wait for its report.
    async fn request_wait(&mut self, state: u16) -> Result {
        self.state = None;
        self.request(state).await?;
        self.reached(state, STATE_WAIT).await
    }

    /// A ROM loader command, through the running patch.
    async fn passthrough(&mut self, raw: &[u8]) -> Result {
        let mut d = (raw.len() as u16).to_le_bytes().to_vec();
        d.extend_from_slice(raw);
        if !d.len().is_multiple_of(2) {
            d.push(0);
        }
        self.meif(M_PASSTHROUGH, &d).await
    }

    /// Asks the loader for the byte sum of a block.
    async fn query_sum(&mut self, addr: u32, len: usize) -> Result {
        let mut q = vec![0xfe, 0x00, 0xfd, 0x4a];
        q.extend(addr.to_le_bytes());
        q.extend((len as u16).to_le_bytes());
        q.push(0xfc);
        self.passthrough(&q).await
    }

    /// The byte sum the loader answered for a block, if it did.
    fn answered_sum(&self, addr: u32) -> Option<u32> {
        let a = self.loader.as_deref()?;
        let mut head = vec![0xfe, 0x00, 0xfd, 0x4a];
        head.extend(addr.to_le_bytes());
        a.windows(13)
            .find(|w| w[..8] == head[..])
            .map(|w| u32::from_le_bytes([w[8], w[9], w[10], 0]))
    }

    async fn sums(&mut self, blocks: &[u32], timeout: Duration) -> bool {
        self.wait(timeout, |c| {
            blocks.iter().all(|&a| c.answered_sum(a).is_some())
        })
        .await
    }

    async fn load_esw(&mut self, esw: &[Write]) -> Result {
        let done = self.load_esw_steps(esw).await;
        self.loader = None;
        done
    }

    async fn load_esw_steps(&mut self, esw: &[Write]) -> Result {
        self.meif_seq = 1;
        self.state = None;
        self.request(PASSTHROUGH).await?;
        if !self.wait(STATE_WAIT, |c| c.state.is_some()).await {
            return Err("no state report for the ROM loader".into());
        }
        self.meif(
            M_CONFIG,
            &[
                1, 0, 1, 0x80, 0x10, 0, 0x7f, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0,
            ],
        )
        .await?;
        self.loader = Some(Vec::new());
        self.passthrough(&[0x80; 16]).await?;
        self.passthrough(&[0xff, 0x00, 0xfd, 0x0f, 0x01, 0x33, 0x0e, 0x10, 0xfc])
            .await?;
        Timer::after(Duration::from_millis(20)).await;
        self.passthrough(&[0xff, 0x00, 0xfd, 0x09, 0x00, 0x00, 0x00, 0xc0, 0xfc])
            .await?;
        self.passthrough(&[0xff, 0x00, 0xfd, 0x09, 0x54, 0x0a, 0x00, 0xc0, 0xfc])
            .await?;

        for (addr, len) in RETAINED {
            self.query_sum(addr, len as usize).await?;
        }
        let blocks: Vec<u32> = RETAINED.iter().map(|b| b.0).collect();
        self.sums(&blocks, STATE_WAIT).await;
        let retained = RETAINED.iter().all(|&(addr, len)| {
            let want = esw.iter().find_map(|s| {
                let off = addr.checked_sub(s.addr)? as usize;
                Some(byte_sum(s.data.get(off..off + len as usize)?))
            });
            want.is_some() && self.answered_sum(addr) == want
        });

        const START: [u8; 9] = [0xff, 0x00, 0xfd, 0x05, 0x55, 0xaa, 0x00, 0xff, 0xfc];
        if retained {
            log("the receiver kept the ESW patch");
            self.passthrough(&START).await?;
        } else {
            let started = Instant::now();
            self.loader = Some(Vec::new());
            let mut written = Vec::new();
            for s in esw {
                let block = if s.data.len() <= 0x210 {
                    s.data.len()
                } else {
                    ESW_BLOCK
                };
                for (i, chunk) in s.data.chunks(block).enumerate() {
                    let addr = s.addr + (i * block) as u32;
                    self.rom_write(addr, chunk).await?;
                    written.push((addr, byte_sum(chunk)));
                }
            }
            self.rom_write(RETENTION, &RETENTION_RECORD).await?;
            self.passthrough(&START).await?;
            let addrs: Vec<u32> = written.iter().map(|w| w.0).collect();
            self.sums(&addrs, Duration::from_secs(3)).await;
            let bad = written
                .iter()
                .filter(|&&(addr, sum)| self.answered_sum(addr) != Some(sum))
                .count();
            log(format!(
                "ESW patch: {} blocks in {:.2} s, {bad} bad",
                written.len(),
                started.elapsed().as_secs_f64()
            ));
            if bad > 0 {
                return Err(format!("{bad} ESW blocks did not arrive whole"));
            }
        }
        // The patch announces itself with e0 00 once it runs.
        let started = self
            .wait(STATE_WAIT, |c| {
                c.loader
                    .as_deref()
                    .is_some_and(|a| a.windows(2).any(|w| w == [0xe0, 0x00]))
            })
            .await;
        if !started {
            log("the ESW patch did not announce itself");
        }
        Ok(())
    }

    /// Writes a block through the loader and asks for its sum.
    async fn rom_write(&mut self, addr: u32, data: &[u8]) -> Result {
        let mut head = vec![0xfe, (data.len() / 4 - 1) as u8, 0xfd, 0x4c];
        head.extend(addr.to_le_bytes());
        self.passthrough(&head).await?;
        self.passthrough(data).await?;
        self.passthrough(&[0xfc]).await?;
        self.query_sum(addr, data.len()).await
    }

    async fn start_session(&mut self) -> Result {
        self.meif_seq = 1;
        self.gap = Some(SESSION_GAP);
        let done = self.start_steps().await;
        self.gap = None;
        done
    }

    async fn start_steps(&mut self) -> Result {
        const INIT: u16 = 0;
        self.state = None;
        self.request(INIT).await?;
        self.reached(READY, Duration::from_secs(1)).await?;
        self.request(STATE_GET).await?;
        self.configure().await?;
        self.meif(M_PARAMS, &padded(&[0x00, 0x80, 0, 0, 0, 0], PARAMS, 4))
            .await?;
        let mut onchip = (ONCHIP.len() as u16).to_le_bytes().to_vec();
        onchip.extend_from_slice(ONCHIP.as_bytes());
        onchip.resize(onchip.len() + 6 - ONCHIP.len() % 4, 0);
        self.meif(M_ONCHIP, &onchip).await?;
        self.request_wait(STARTING).await?;

        self.configure().await?;
        match crate::location::synced_time() {
            Some((unix_ms, uncertainty)) => self.inject_time(unix_ms, uncertainty).await?,
            None => log("the clock is not synchronized: no time for the receiver"),
        }
        self.info(0xffff, false).await?;
        self.info(0x0000, true).await?;
        self.info(0xfffe, true).await?;
        self.nav_config(0x0012_031f).await?;
        self.request(RUNNING).await?;
        self.batching(true).await?;
        self.batch_meas(false, 0).await?;
        self.meas_config(true).await?;
        // RUNNING comes after the measurement config.
        self.reached(RUNNING, Duration::from_secs(1)).await
    }

    async fn stop_session(&mut self) -> Result {
        self.gap = Some(SESSION_GAP);
        let done = async {
            self.info(0xffff, false).await?;
            self.info(0xfffe, false).await?;
            self.nav_config(0x0012_0013).await?;
            self.batching(false).await?;
            self.batch_meas(false, 0).await?;
            self.meas_config(false).await?;
            // The receiver goes to standby anyway: a missing report is no
            // reason to stop here.
            let _ = self.request_wait(STARTING).await;
            self.request_wait(STOPPED).await
        }
        .await;
        self.gap = None;
        done
    }

    /// The session's configuration, stock's values.
    async fn configure(&mut self) -> Result {
        let mut d = vec![
            0x03, 0x00, 0x05, 0x00, 0x10, 0x00, 0xe8, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00,
            0x0a, 0x00, 0x3c, 0x00, 0x06, 0x80, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x80,
            0x10, 0x00, 0x7f, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
        ];
        d.resize(42, 0);
        self.meif(M_CONFIG, &d).await
    }

    /// A measurement every 1000 ms, while `running`.
    async fn meas_config(&mut self, running: bool) -> Result {
        let mut d = vec![
            0x01, 0x00, 0x05, 0x00, 0x10, 0x00, 0xe8, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00,
            0x0a, 0x00, 0x3c, 0x00,
        ];
        d[10] = if running { 2 } else { 0 };
        self.meif(M_CONFIG, &d).await
    }

    /// GPS week, milliseconds into it, and the uncertainty in milliseconds.
    async fn inject_time(&mut self, unix_ms: u64, uncertainty: u32) -> Result {
        let gps = unix_ms - GPS_EPOCH * 1000 + GPS_LEAP * 1000;
        let mut d = ((gps / WEEK_MS) as u16).to_le_bytes().to_vec();
        d.extend(((gps % WEEK_MS) as u32).to_le_bytes());
        d.extend(uncertainty.max(1000).to_le_bytes());
        self.meif(M_TIME, &d).await
    }

    async fn info(&mut self, id: u16, with_args: bool) -> Result {
        let mut d = vec![0u8; 22];
        d[..2].copy_from_slice(&id.to_le_bytes());
        if with_args {
            d[2..10].copy_from_slice(&[0x01, 0x00, 0x01, 0x00, 0x64, 0x00, 0x03, 0x00]);
        }
        self.meif(M_INFO, &d).await
    }

    async fn nav_config(&mut self, flags: u32) -> Result {
        let mut d = vec![0u8; 14];
        d[2..6].copy_from_slice(&flags.to_le_bytes());
        d[8..10].copy_from_slice(&50u16.to_le_bytes());
        self.meif(M_NAV_CONFIG, &d).await
    }

    async fn batching(&mut self, on: bool) -> Result {
        let mut d = vec![0u8; 26];
        d[8..12].copy_from_slice(&0x4004_0001u32.to_le_bytes());
        d[12..14].copy_from_slice(&0x10u16.to_le_bytes());
        d[14] = on.into();
        self.meif(M_BATCH, &d).await
    }

    async fn batch_meas(&mut self, flush: bool, count: u16) -> Result {
        let mut d = vec![0u8; 18];
        d[8..12].copy_from_slice(&0x4005_0001u32.to_le_bytes());
        d[12..14].copy_from_slice(&8u16.to_le_bytes());
        d[14] = flush.into();
        d[16..18].copy_from_slice(&count.to_le_bytes());
        self.meif(M_BATCH, &d).await
    }
}

/// `head`, the text, and zeros up to the next multiple of `align` past it:
/// a full `align` of them when the text already ends on one.
fn padded(head: &[u8], text: &str, align: usize) -> Vec<u8> {
    let mut d = head.to_vec();
    d.extend_from_slice(text.as_bytes());
    d.resize(d.len() + align - text.len() % align, 0);
    d
}

/// The loader's byte sum: 24 bits.
fn byte_sum(data: &[u8]) -> u32 {
    data.iter().fold(0u32, |s, &b| s.wrapping_add(b.into())) & 0xff_ffff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads_text_as_stock() {
        assert_eq!(padded(&[9], "abc", 4), vec![9, b'a', b'b', b'c', 0]);
        assert_eq!(padded(&[], "abcd", 4).len(), 8);
    }

    #[test]
    fn sums_24_bits() {
        assert_eq!(byte_sum(&[0xff; 0x10001]), (0xff * 0x10001) & 0xff_ffff);
    }
}
