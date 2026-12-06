//! SMS on a Shannon modem. While the CP's IMS stack is registered, messages
//! go over IMS (the AIMS requests): on networks without circuit-switched
//! service, such as Verizon's LTE, that is the only way. Otherwise they go
//! over SIT's own SMS requests. Messages come in on either path and are
//! acknowledged on the one they came by.
//!
//! The layouts are the stock RIL's, as the ModemManager Shannon plugin
//! (Nura) found them:
//!
//! - SEND_SMS (259 bytes): u8 domain (0 any), u8 SMSC length, SMSC[12]
//!   (the RP address with its own length byte), u8 TPDU length, TPDU[244].
//!   Response: u8 message reference at 0, u32 RP/CMS cause at 0xf9 (0 sent).
//! - AIMS_SEND_SMS (260 bytes): the same without the domain, then u8 SMS
//!   type and u8 geolocation, both 0. Response: message reference at 0, u32
//!   error at 249 (0 sent).
//! - The new-message indications, both paths: u8 transaction id, u8 PDU
//!   length, the PDU, usually with the SMSC address in front.
//! - Acks (9 bytes): u32 1 taken / 0 refused, u8 transaction id, u32 cause.
//! - SEND_SMS_MEM_STATUS u32 1: room for messages; the CP then delivers what
//!   it held. GET_SMSC_ADDR: u8 length, the SIM's SMSC address.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::msg::id;
use super::port::{Error as SitError, Port};
use crate::bus::Bus;
use crate::daemon::log;
use crate::sms::pdu;
use crate::sms::store::Store;

const SMSC_MAX: usize = 12;
const TPDU_MAX: usize = 244;
const SEND_LEN: usize = 3 + SMSC_MAX + TPDU_MAX;
const AIMS_SEND_LEN: usize = SEND_LEN + 1;
const SEND_CAUSE_AT: usize = 0xf9;
const AIMS_SEND_ERROR_AT: usize = 249;
/// Sending waits for the network, as on QMI.
const SEND_TIMEOUT: Duration = Duration::from_secs(90);
const ASK: Duration = Duration::from_secs(10);
/// TP-FCS "unspecified error cause", for a PDU dmail cannot read.
const CAUSE_UNSPECIFIED: u8 = 0xff;

/// SEND_SMS_MEM_STATUS: there is room.
pub const MEMORY_AVAILABLE: [u8; 4] = [1, 0, 0, 0];

/// One message from a new-message indication.
#[derive(Debug, PartialEq, Eq)]
pub struct Incoming<'a> {
    pub tpid: u8,
    /// Over IMS: acked with AIMS_SEND_SMS_ACK.
    pub ims: bool,
    pub pdu: &'a [u8],
}

/// The message in a new-message or status-report indication; `None` for
/// any other indication.
pub fn incoming(ind: u16, p: &[u8]) -> Option<Result<Incoming<'_>, &'static str>> {
    let ims = match ind {
        id::IND_NEW_SMS | id::IND_NEW_SMS_STATUS_REPORT => false,
        id::IND_AIMS_NEW_SMS | id::IND_AIMS_NEW_SMS_STATUS_REPORT => true,
        _ => return None,
    };
    Some(match p {
        [tpid, len, rest @ ..] if *len > 0 && rest.len() >= *len as usize => Ok(Incoming {
            tpid: *tpid,
            ims,
            pdu: &rest[..*len as usize],
        }),
        [_, _, ..] => Err("truncated"),
        _ => Err("short"),
    })
}

/// The TPDU in an incoming PDU: past the SMSC address in front, or the PDU
/// as it is when that does not decode (some indications have none).
pub fn tpdu(pdu: &[u8]) -> Option<&[u8]> {
    pdu::skip_smsc(pdu)
        .ok()
        .filter(|t| pdu::decode(t).is_ok())
        .or_else(|| pdu::decode(pdu).is_ok().then_some(pdu))
}

/// The ack for a message, on the path it came by.
pub fn ack(m: &Incoming<'_>, taken: bool) -> (u16, [u8; 9]) {
    let mut p = [0; 9];
    p[0] = taken.into();
    p[4] = m.tpid;
    if !taken {
        p[5] = CAUSE_UNSPECIFIED;
    }
    let req = if m.ims {
        id::AIMS_SEND_SMS_ACK
    } else {
        id::SEND_SMS_ACK
    };
    (req, p)
}

/// The SIM's SMSC address from GET_SMSC_ADDR, with its length byte in front
/// as an RP address has it. The CP gives it either with or without.
pub fn smsc(p: &[u8]) -> Option<Vec<u8>> {
    let (&n, rest) = p.split_first()?;
    let n = n as usize;
    if n == 0 || n > SMSC_MAX || rest.len() < n {
        return None;
    }
    let addr = &rest[..n];
    if addr[0] as usize == n - 1 {
        return Some(addr.to_vec());
    }
    if n + 1 > SMSC_MAX {
        return None;
    }
    let mut out = vec![n as u8];
    out.extend_from_slice(addr);
    Some(out)
}

/// The request that sends one part: its id and payload. `more`: parts
/// follow. `smsc`: the RP address, or `None` for the CP's default.
pub fn submit(ims: bool, more: bool, smsc: Option<&[u8]>, tpdu: &[u8]) -> Option<(u16, Vec<u8>)> {
    let smsc = smsc.unwrap_or(&[0]);
    if smsc.is_empty() || smsc.len() > SMSC_MAX || tpdu.is_empty() || tpdu.len() > TPDU_MAX {
        return None;
    }
    // The block both requests share: SMSC, then TPDU, at fixed places.
    let mut block = vec![0; 2 + SMSC_MAX + TPDU_MAX];
    block[0] = smsc.len() as u8;
    block[1..1 + smsc.len()].copy_from_slice(smsc);
    block[1 + SMSC_MAX] = tpdu.len() as u8;
    block[2 + SMSC_MAX..2 + SMSC_MAX + tpdu.len()].copy_from_slice(tpdu);
    Some(if ims {
        // SMS type 0 (no emergency callback mode), no geolocation.
        block.extend_from_slice(&[0, 0]);
        debug_assert_eq!(block.len(), AIMS_SEND_LEN);
        let req = if more {
            id::AIMS_SEND_SMS_EXPECT_MORE
        } else {
            id::AIMS_SEND_SMS
        };
        (req, block)
    } else {
        // Domain 0: whichever the CP picks.
        let mut p = vec![0];
        p.extend_from_slice(&block);
        debug_assert_eq!(p.len(), SEND_LEN);
        let req = if more {
            id::SEND_SMS_EXPECT_MORE
        } else {
            id::SEND_SMS
        };
        (req, p)
    })
}

/// A send response: the message reference, or why it was not sent.
pub fn sent(ims: bool, p: &[u8]) -> Result<u8, String> {
    let at = if ims {
        AIMS_SEND_ERROR_AT
    } else {
        SEND_CAUSE_AT
    };
    let cause = p
        .get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    match (cause, p.first()) {
        (0, Some(&reference)) => Ok(reference),
        (0, None) => Err("an empty answer".into()),
        (cause, _) if ims => Err(format!("error {cause} over IMS")),
        (cause, _) => Err(format!("network cause {cause}")),
    }
}

/// What sends messages: one at a time, so that the parts of two never
/// interleave.
pub struct Sender {
    port: Rc<Port>,
    bus: Bus,
    store: Arc<Mutex<Store>>,
    /// IMS registered: sends go over IMS.
    ims: Rc<Cell<bool>>,
    smsc: Option<Vec<u8>>,
}

impl Sender {
    pub fn new(port: Rc<Port>, bus: Bus, store: Arc<Mutex<Store>>, ims: Rc<Cell<bool>>) -> Self {
        Self {
            port,
            bus,
            store,
            ims,
            smsc: None,
        }
    }

    /// Sends what comes in on `queue`, (id, with status reports), until it
    /// closes or the port goes.
    pub async fn run(mut self, queue: async_channel::Receiver<(u64, bool)>) {
        while let Ok((id, report)) = queue.recv().await {
            let gone = self.send(id, report).await;
            if gone {
                // The rest fail: the port is not coming back in this life.
                crate::daemon::fail_send(&self.bus, &self.store, id).await;
                while let Ok((id, _)) = queue.try_recv() {
                    crate::daemon::fail_send(&self.bus, &self.store, id).await;
                }
                return;
            }
        }
    }

    /// Sends one stored message and settles its state. True if the port
    /// went away.
    async fn send(&mut self, id: u64, report: bool) -> bool {
        let message = self.store.lock().unwrap().outgoing(id);
        let parts = match message {
            Ok(Some((peer, text))) => {
                pdu::encode_submit(&peer, &text, (crate::bus::now() & 0xff) as u8, report)
                    .map_err(|e| e.to_string())
            }
            Ok(None) => return false,
            Err(e) => Err(e.to_string()),
        };
        let sent = match parts {
            Ok(parts) => self.send_parts(id, &parts, report).await,
            Err(e) => Err(Some(e)),
        };
        let state = match sent {
            Ok(()) => "sent",
            Err(None) => return true,
            Err(Some(e)) => {
                log(format!("SMS {id} not sent: {e}"));
                "failed"
            }
        };
        if let Err(e) = self.store.lock().unwrap().set_state(id, state) {
            log(format!("SMS {id}: {e}"));
        }
        self.bus.message_changed(id, state);
        false
    }

    /// `Err(None)`: the port went away.
    async fn send_parts(
        &mut self,
        id: u64,
        parts: &[Vec<u8>],
        report: bool,
    ) -> Result<(), Option<String>> {
        if self.smsc.is_none() {
            self.smsc = self.read_smsc().await?;
        }
        // Over IMS when registered as the first part goes: a message does
        // not change paths halfway.
        let ims = self.ims.get();
        for (i, part) in parts.iter().enumerate() {
            let tpdu = pdu::skip_smsc(part).map_err(|e| Some(e.to_string()))?;
            let more = i + 1 < parts.len();
            let (req, payload) = submit(ims, more, self.smsc.as_deref(), tpdu)
                .ok_or_else(|| Some("a part too long for the modem".to_string()))?;
            let answer = match self.port.request(req, &payload, SEND_TIMEOUT).await {
                Ok(answer) => answer,
                Err(SitError::Gone) => return Err(None),
                Err(e) => return Err(Some(e.to_string())),
            };
            let reference = sent(ims, &answer).map_err(Some)?;
            if report
                && let Err(e) = self
                    .store
                    .lock()
                    .unwrap()
                    .await_report(id, reference.into())
            {
                log(format!("SMS {id}: {e}"));
            }
        }
        log(format!(
            "SMS {id} sent{}, {} part(s)",
            if ims { " over IMS" } else { "" },
            parts.len()
        ));
        Ok(())
    }

    /// The SIM's SMSC; `None` leaves it to the CP, which may refuse.
    async fn read_smsc(&self) -> Result<Option<Vec<u8>>, Option<String>> {
        match self.port.request(id::GET_SMSC_ADDR, &[], ASK).await {
            Ok(p) => {
                let smsc = smsc(&p);
                if smsc.is_none() {
                    log("SMS: the SIM's service centre address is unreadable");
                }
                Ok(smsc)
            }
            Err(SitError::Gone) => Err(None),
            Err(e) => {
                log(format!("SMS: reading the service centre address: {e}"));
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_messages() {
        let p = [7, 3, 0xaa, 0xbb, 0xcc, 0xdd];
        assert_eq!(
            incoming(id::IND_AIMS_NEW_SMS, &p),
            Some(Ok(Incoming {
                tpid: 7,
                ims: true,
                pdu: &[0xaa, 0xbb, 0xcc]
            }))
        );
        assert_eq!(
            incoming(id::IND_NEW_SMS, &[1, 5, 0]),
            Some(Err("truncated"))
        );
        assert_eq!(incoming(id::IND_NEW_SMS, &[1]), Some(Err("short")));
        assert_eq!(incoming(id::IND_SIGNAL_STRENGTH, &p), None);
    }

    #[test]
    fn acks() {
        let m = Incoming {
            tpid: 9,
            ims: true,
            pdu: &[],
        };
        assert_eq!(
            ack(&m, true),
            (id::AIMS_SEND_SMS_ACK, [1, 0, 0, 0, 9, 0, 0, 0, 0])
        );
        let m = Incoming { ims: false, ..m };
        assert_eq!(
            ack(&m, false),
            (id::SEND_SMS_ACK, [0, 0, 0, 0, 9, 0xff, 0, 0, 0])
        );
    }

    #[test]
    fn smsc_addresses() {
        // With its length byte, and without.
        let with = [8, 7, 0x91, 0x21, 0x43, 0x65, 0x87, 0x09, 0xf1];
        assert_eq!(smsc(&with), Some(with[1..].to_vec()));
        let without = [7, 0x91, 0x21, 0x43, 0x65, 0x87, 0x09, 0xf1];
        assert_eq!(smsc(&without), Some(with[1..].to_vec()));
        assert_eq!(smsc(&[0]), None);
        assert_eq!(smsc(&[5, 1, 2]), None);
    }

    #[test]
    fn submits() {
        let smsc = [7, 0x91, 0x21, 0x43, 0x65, 0x87, 0x09, 0xf1];
        let tpdu = [0x01, 0x00, 0x03, 0x81, 0x21, 0xf3, 0x00, 0x00, 0x01, 0x31];
        let (req, p) = submit(false, true, Some(&smsc), &tpdu).unwrap();
        assert_eq!(req, id::SEND_SMS_EXPECT_MORE);
        assert_eq!(p.len(), 259);
        assert_eq!(&p[..3], &[0, 8, 7]);
        assert_eq!(p[2 + SMSC_MAX], tpdu.len() as u8);
        assert_eq!(&p[3 + SMSC_MAX..3 + SMSC_MAX + tpdu.len()], &tpdu);
        let (req, p) = submit(true, false, None, &tpdu).unwrap();
        assert_eq!(req, id::AIMS_SEND_SMS);
        assert_eq!(p.len(), 260);
        assert_eq!(&p[..2], &[1, 0]);
        assert_eq!(p[1 + SMSC_MAX], tpdu.len() as u8);
        assert_eq!(&p[2 + SMSC_MAX..2 + SMSC_MAX + tpdu.len()], &tpdu);
        assert!(submit(true, false, None, &[0; 245]).is_none());
    }

    #[test]
    fn send_answers() {
        let mut p = vec![0; 260];
        p[0] = 42;
        assert_eq!(sent(true, &p), Ok(42));
        p[AIMS_SEND_ERROR_AT] = 5;
        assert!(sent(true, &p).is_err());
        let mut p = vec![0; 253];
        p[0] = 3;
        assert_eq!(sent(false, &p), Ok(3));
        p[SEND_CAUSE_AT] = 98;
        assert_eq!(sent(false, &p), Err("network cause 98".into()));
    }
}
