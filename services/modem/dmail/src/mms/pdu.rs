//! MMS PDUs (OMA-TS-MMS_ENC): the notice of a new message
//! (m-notification-ind), the message fetched (m-retrieve.conf), and the
//! answer to the notice (m-notifyresp-ind).

use super::wsp::{self, ContentType, Error, Part, Reader, Result};

/// X-Mms-Message-Type values.
pub const NOTIFICATION_IND: u8 = 0x82;
pub const NOTIFYRESP_IND: u8 = 0x83;
pub const RETRIEVE_CONF: u8 = 0x84;
pub const DELIVERY_IND: u8 = 0x86;

/// Header field codes, without the high bit.
const BCC: u8 = 0x01;
const CC: u8 = 0x02;
const CONTENT_LOCATION: u8 = 0x03;
const CONTENT_TYPE: u8 = 0x04;
const DATE: u8 = 0x05;
const EXPIRY: u8 = 0x08;
const FROM: u8 = 0x09;
const MESSAGE_ID: u8 = 0x0b;
const MESSAGE_TYPE: u8 = 0x0c;
const MMS_VERSION: u8 = 0x0d;
const MESSAGE_SIZE: u8 = 0x0e;
const STATUS: u8 = 0x15;
const SUBJECT: u8 = 0x16;
const TO: u8 = 0x17;
const TRANSACTION_ID: u8 = 0x18;
const RETRIEVE_STATUS: u8 = 0x19;

/// X-Mms-Status of a notifyresp.
pub const STATUS_RETRIEVED: u8 = 0x81;
pub const STATUS_DEFERRED: u8 = 0x83;

/// MMS 1.2, what the answer claims.
const VERSION_1_2: u8 = 0x92;

/// The headers dmail reads, of any MMS PDU.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
    pub message_type: u8,
    pub transaction_id: Option<String>,
    pub content_location: Option<String>,
    pub from: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: Option<String>,
    pub message_id: Option<String>,
    /// Unix seconds.
    pub date: Option<i64>,
    pub size: Option<u64>,
    /// Absolute (Unix seconds) or relative (seconds from receipt).
    pub expiry: Option<Expiry>,
    pub retrieve_status: Option<u8>,
    pub content_type: Option<ContentType>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expiry {
    At(i64),
    After(u64),
}

/// An address as MMS writes it, `+15551234567/TYPE=PLMN`: the number or
/// e-mail address alone.
pub fn address(raw: &str) -> String {
    raw.split_once("/TYPE=")
        .map_or(raw, |(a, _)| a)
        .trim()
        .to_owned()
}

/// Reads the headers, up to and with the content type, which ends them.
/// Returns them and what follows (the body).
pub fn headers(pdu: &[u8]) -> Result<(Headers, &[u8])> {
    let mut r = Reader(pdu);
    let mut h = Headers::default();
    while let Some(code) = r.peek() {
        if code & 0x80 == 0 {
            // Application header: name and value as text
            r.text()?;
            r.text()?;
            continue;
        }
        r.u8()?;
        match code & 0x7f {
            MESSAGE_TYPE => h.message_type = r.u8()?,
            TRANSACTION_ID => h.transaction_id = Some(text(&mut r)?),
            CONTENT_LOCATION => h.content_location = Some(text(&mut r)?),
            MESSAGE_ID => h.message_id = Some(text(&mut r)?),
            SUBJECT => h.subject = Some(r.encoded_string()?),
            TO => h.to.push(address(&r.encoded_string()?)),
            CC => h.cc.push(address(&r.encoded_string()?)),
            BCC => {
                r.encoded_string()?;
            }
            FROM => {
                let n = r.value_length()?;
                let mut inner = Reader(r.take(n)?);
                // 0x80 address present, 0x81 insert address (none here)
                if inner.u8()? == 0x80 {
                    h.from = Some(address(&inner.encoded_string()?));
                }
            }
            DATE => h.date = Some(r.long_integer()? as i64),
            MESSAGE_SIZE => h.size = Some(r.long_integer()?),
            EXPIRY => {
                let n = r.value_length()?;
                let mut inner = Reader(r.take(n)?);
                h.expiry = Some(match inner.u8()? {
                    0x80 => Expiry::At(inner.long_integer()? as i64),
                    _ => Expiry::After(inner.integer()?),
                });
            }
            RETRIEVE_STATUS => h.retrieve_status = Some(r.u8()?),
            MMS_VERSION | STATUS => {
                r.u8()?;
            }
            CONTENT_TYPE => {
                h.content_type = Some(wsp::content_type(&mut r)?);
                return Ok((h, r.0));
            }
            _ => r.skip_value()?,
        }
    }
    Ok((h, r.0))
}

fn text(r: &mut Reader) -> Result<String> {
    Ok(wsp::decode_charset(wsp::CHARSET_UTF8, r.text()?))
}

/// A notice of a new message to fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub transaction_id: String,
    pub location: String,
    pub from: Option<String>,
    pub subject: Option<String>,
    pub size: Option<u64>,
    pub expiry: Option<Expiry>,
}

/// An m-notification-ind; Ok(None) for another MMS PDU (a delivery report).
pub fn notification(pdu: &[u8]) -> Result<Option<Notification>> {
    let (h, _) = headers(pdu)?;
    if h.message_type != NOTIFICATION_IND {
        return Ok(None);
    }
    Ok(Some(Notification {
        transaction_id: h
            .transaction_id
            .ok_or(Error::Malformed("notice without a transaction id"))?,
        location: h
            .content_location
            .ok_or(Error::Malformed("notice without a location"))?,
        from: h.from,
        subject: h.subject,
        size: h.size,
        expiry: h.expiry,
    }))
}

/// A fetched message: its headers and parts. A body that is not multipart
/// is one part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub headers: Headers,
    pub parts: Vec<Part>,
}

/// X-Mms-Retrieve-Status Ok, and what an absent one means.
const RETRIEVE_OK: u8 = 0x80;

pub fn retrieve_conf(pdu: &[u8]) -> Result<Message> {
    let (headers, body) = headers(pdu)?;
    if headers.message_type != RETRIEVE_CONF {
        return Err(Error::Malformed("message type, not m-retrieve.conf"));
    }
    if headers.retrieve_status.is_some_and(|s| s != RETRIEVE_OK) {
        return Err(Error::Malformed("retrieve status, not Ok"));
    }
    let content_type = headers.content_type.clone().unwrap_or_default();
    let parts = if content_type.is_multipart() {
        wsp::multipart(body)?
    } else {
        vec![Part {
            content_type,
            content_id: None,
            content_location: None,
            data: body.to_vec(),
        }]
    };
    Ok(Message { headers, parts })
}

/// m-notifyresp-ind: the message was fetched (`STATUS_RETRIEVED`) or will be
/// later (`STATUS_DEFERRED`).
pub fn notifyresp(transaction_id: &str, status: u8) -> Vec<u8> {
    let mut p = vec![0x80 | MESSAGE_TYPE, NOTIFYRESP_IND, 0x80 | TRANSACTION_ID];
    p.extend_from_slice(transaction_id.as_bytes());
    p.push(0);
    p.extend_from_slice(&[0x80 | MMS_VERSION, VERSION_1_2, 0x80 | STATUS, status]);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A notice laid out as Verizon's (its addresses replaced).
    fn verizon_notice() -> Vec<u8> {
        let mut p = vec![0x8c, 0x82, 0x98];
        p.extend_from_slice(b"0D0000000000000000000000AB\0");
        p.extend_from_slice(&[0x8d, 0x90, 0x8a, 0x80, 0x8e, 0x02, 0x3a, 0x6f]);
        p.extend_from_slice(&[0x88, 0x05, 0x81, 0x03, 0x06, 0x97, 0x7f]);
        p.push(0x83);
        p.extend_from_slice(b"http://192.0.2.1/servlets/mms?message-id=\0");
        let from = b"5550001111/TYPE=PLMN\0";
        p.extend_from_slice(&[0x89, from.len() as u8 + 1, 0x80]);
        p.extend_from_slice(from);
        p
    }

    #[test]
    fn reads_a_verizon_notice() {
        let n = notification(&verizon_notice()).unwrap().unwrap();
        assert_eq!(n.transaction_id, "0D0000000000000000000000AB");
        assert_eq!(n.location, "http://192.0.2.1/servlets/mms?message-id=");
        assert_eq!(n.from.as_deref(), Some("5550001111"));
        assert_eq!(n.size, Some(0x3a6f));
        assert_eq!(n.expiry, Some(Expiry::After(0x06977f)));
    }

    #[test]
    fn passes_over_other_pdus() {
        assert_eq!(notification(&[0x8c, DELIVERY_IND, 0x8d, 0x90]), Ok(None));
        assert!(notification(&[0x8c, 0x82, 0x8d, 0x90]).is_err());
    }

    #[test]
    fn reads_a_fetched_message() {
        let mut p = vec![0x8c, 0x84, 0x8d, 0x92, 0x85, 0x04, 0x65, 0x00, 0x00, 0x00];
        // Subject: length 5, UTF-8, "Pic"
        p.extend_from_slice(&[0x96, 0x05, 0xea]);
        p.extend_from_slice(b"Pic\0");
        p.push(0x97);
        p.extend_from_slice(b"+15550002222/TYPE=PLMN\0");
        // Content-Type: multipart.mixed, one part image/jpeg of 2 octets
        p.extend_from_slice(&[0x84, 0xa3]);
        p.extend_from_slice(&[0x01, 0x01, 0x02, 0x9e, 0xff, 0xd8]);
        let m = retrieve_conf(&p).unwrap();
        assert_eq!(m.headers.date, Some(0x6500_0000));
        assert_eq!(m.headers.subject.as_deref(), Some("Pic"));
        assert_eq!(m.headers.to, ["+15550002222"]);
        assert_eq!(m.parts.len(), 1);
        assert_eq!(m.parts[0].content_type.media, "image/jpeg");
        assert_eq!(m.parts[0].data, [0xff, 0xd8]);
    }

    #[test]
    fn refuses_a_failed_fetch() {
        // Retrieve-Status 0xc0, permanent failure
        assert!(retrieve_conf(&[0x8c, 0x84, 0x99, 0xc0, 0x83, 0x00]).is_err());
    }

    #[test]
    fn writes_the_answer() {
        assert_eq!(
            notifyresp("T1", STATUS_RETRIEVED),
            [0x8c, 0x83, 0x98, b'T', b'1', 0, 0x8d, 0x92, 0x95, 0x81]
        );
    }
}
