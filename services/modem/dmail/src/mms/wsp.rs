//! WSP encoding (WAP-230-WSP) as MMS uses it: integers, strings, header
//! values, content types, the push PDU and multipart bodies.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    /// Not a WSP push (0x06) or confirmed push (0x07): carries the type.
    NotPush(u8),
    Malformed(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated => f.write_str("truncated"),
            Error::NotPush(t) => write!(f, "WSP PDU type {t:#04x}, not a push"),
            Error::Malformed(what) => write!(f, "malformed {what}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Reads WSP values off the front of a byte slice.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn peek(&self) -> Option<u8> {
        self.0.first().copied()
    }

    pub fn u8(&mut self) -> Result<u8> {
        let (&b, rest) = self.0.split_first().ok_or(Error::Truncated)?;
        self.0 = rest;
        Ok(b)
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(Error::Truncated)?;
        self.0 = rest;
        Ok(head)
    }

    /// uintvar: 7 bits an octet, most significant first, high bit set on
    /// all but the last; at most 5 octets.
    pub fn uintvar(&mut self) -> Result<u32> {
        let mut v: u32 = 0;
        for _ in 0..5 {
            let b = self.u8()?;
            v = (v << 7) | u32::from(b & 0x7f);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Error::Malformed("uintvar"))
    }

    /// Value-length: a short length (0 to 30), or 31 and a uintvar.
    pub fn value_length(&mut self) -> Result<usize> {
        match self.u8()? {
            n @ 0..=30 => Ok(n.into()),
            31 => Ok(self.uintvar()? as usize),
            _ => Err(Error::Malformed("value length")),
        }
    }

    /// Text-string: to the NUL, without a leading quote (0x7f).
    pub fn text(&mut self) -> Result<&'a [u8]> {
        let end = self
            .0
            .iter()
            .position(|&b| b == 0)
            .ok_or(Error::Truncated)?;
        let s = &self.0[..end];
        self.0 = &self.0[end + 1..];
        Ok(s.strip_prefix(&[0x7f]).unwrap_or(s))
    }

    /// Long-integer: a short length (up to 30) and that many octets, most
    /// significant first; at most 8 are kept.
    pub fn long_integer(&mut self) -> Result<u64> {
        let n = self.u8()?;
        if n > 30 {
            return Err(Error::Malformed("long integer"));
        }
        let bytes = self.take(n.into())?;
        Ok(bytes.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b)))
    }

    /// Integer-value: a short integer (high bit set) or a long integer.
    pub fn integer(&mut self) -> Result<u64> {
        match self.peek().ok_or(Error::Truncated)? {
            b if b & 0x80 != 0 => {
                self.u8()?;
                Ok(u64::from(b & 0x7f))
            }
            _ => self.long_integer(),
        }
    }

    /// Skips one header value of any kind (WSP 8.4.1.2): a short integer, a
    /// length and its octets, or a text string.
    pub fn skip_value(&mut self) -> Result<()> {
        match self.peek().ok_or(Error::Truncated)? {
            0..=31 => {
                let n = self.value_length()?;
                self.take(n).map(|_| ())
            }
            32..=127 => self.text().map(|_| ()),
            _ => self.u8().map(|_| ()),
        }
    }

    /// Encoded-string-value: a text string, or a length, a charset and a
    /// text string in it.
    pub fn encoded_string(&mut self) -> Result<String> {
        match self.peek().ok_or(Error::Truncated)? {
            0..=31 => {
                let n = self.value_length()?;
                let mut inner = Reader(self.take(n)?);
                let charset = inner.integer()?;
                let text = inner.text().unwrap_or(inner.0);
                Ok(decode_charset(charset, text))
            }
            _ => Ok(decode_charset(CHARSET_UTF8, self.text()?)),
        }
    }
}

/// IANA MIBenum values MMS uses.
pub const CHARSET_UTF8: u64 = 106;
const CHARSET_LATIN1: u64 = 4;
const CHARSET_UCS2: u64 = 1000;
const CHARSET_UTF16: u64 = 1015;

/// Text in a charset, as a string with no NULs (it may go on the bus).
pub fn decode_charset(charset: u64, text: &[u8]) -> String {
    let mut s = match charset {
        CHARSET_LATIN1 => text.iter().map(|&b| char::from(b)).collect(),
        CHARSET_UCS2 | CHARSET_UTF16 => {
            let body = text.strip_prefix(&[0xfe, 0xff]).unwrap_or(text);
            let units: Vec<u16> = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c))
                .collect();
            String::from_utf16_lossy(&units)
        }
        // ASCII (CHARSET_ASCII), UTF-8 and anything unknown: UTF-8, lossily.
        _ => String::from_utf8_lossy(text).into_owned(),
    };
    s.retain(|c| c != '\0');
    s
}

/// WSP's well-known content types (WAP-230 table 40), the ones MMS meets.
fn well_known_type(code: u8) -> Option<&'static str> {
    Some(match code {
        0x00 => "*/*",
        0x01 => "text/*",
        0x02 => "text/html",
        0x03 => "text/plain",
        0x06 => "text/x-vCalendar",
        0x07 => "text/x-vCard",
        0x0c => "multipart/mixed",
        0x0f => "multipart/alternative",
        0x1c => "image/*",
        0x1d => "image/gif",
        0x1e => "image/jpeg",
        0x1f => "image/tiff",
        0x20 => "image/png",
        0x21 => "image/vnd.wap.wbmp",
        0x23 => "application/vnd.wap.multipart.mixed",
        0x26 => "application/vnd.wap.multipart.alternative",
        0x27 => "application/xml",
        0x28 => "text/xml",
        0x33 => "application/vnd.wap.multipart.related",
        0x3e => "application/vnd.wap.mms-message",
        _ => return None,
    })
}

/// A content type and the parameters MMS needs of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentType {
    pub media: String,
    pub charset: Option<u64>,
    /// `name`, the part's file name as the sender gave it.
    pub name: Option<String>,
    /// `start` and `type` of a multipart/related.
    pub start: Option<String>,
    pub kind: Option<String>,
}

impl ContentType {
    pub fn is_multipart(&self) -> bool {
        self.media.starts_with("multipart/")
            || self.media.starts_with("application/vnd.wap.multipart.")
    }
}

fn media(r: &mut Reader) -> Result<String> {
    match r.peek().ok_or(Error::Truncated)? {
        b if b & 0x80 != 0 => {
            r.u8()?;
            Ok(well_known_type(b & 0x7f)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("application/x-wsp-{:#04x}", b & 0x7f)))
        }
        _ => Ok(decode_charset(CHARSET_UTF8, r.text()?).to_ascii_lowercase()),
    }
}

/// Content-type-value: a constrained media (well-known or text), or a length
/// with a media type and parameters.
pub fn content_type(r: &mut Reader) -> Result<ContentType> {
    if r.peek().ok_or(Error::Truncated)? > 31 {
        return Ok(ContentType {
            media: media(r)?,
            ..Default::default()
        });
    }
    let n = r.value_length()?;
    let mut inner = Reader(r.take(n)?);
    let mut ct = ContentType {
        media: media(&mut inner)?,
        ..Default::default()
    };
    while !inner.is_empty() {
        let token = inner.peek().ok_or(Error::Truncated)?;
        if token & 0x80 != 0 {
            inner.u8()?;
            match token & 0x7f {
                // Charset (well-known: an integer)
                0x01 => ct.charset = Some(inner.integer()?),
                // Type (multipart/related): constrained encoding or text
                0x09 => {
                    ct.kind = Some(match inner.peek().ok_or(Error::Truncated)? {
                        b if b & 0x80 != 0 => media(&mut inner)?,
                        _ => decode_charset(CHARSET_UTF8, inner.text()?),
                    })
                }
                // Start (1.2 0x0a, 1.4 0x19)
                0x0a | 0x19 => ct.start = Some(decode_charset(CHARSET_UTF8, inner.text()?)),
                // Name (1.1 0x05, 1.4 0x17)
                0x05 | 0x17 => ct.name = Some(decode_charset(CHARSET_UTF8, inner.text()?)),
                _ => inner.skip_value()?,
            }
        } else {
            // Untyped: a token text, then an integer or text value
            let name = decode_charset(CHARSET_UTF8, inner.text()?).to_ascii_lowercase();
            let value = match inner.peek().ok_or(Error::Truncated)? {
                b if b & 0x80 != 0 || b <= 30 => {
                    inner.integer()?;
                    None
                }
                _ => Some(decode_charset(CHARSET_UTF8, inner.text()?)),
            };
            match name.as_str() {
                "name" => ct.name = value.or(ct.name),
                "start" => ct.start = value.or(ct.start),
                "type" => ct.kind = value.or(ct.kind),
                _ => {}
            }
        }
    }
    Ok(ct)
}

/// A WSP push: its content type and body.
#[derive(Debug, PartialEq, Eq)]
pub struct Push<'a> {
    pub content_type: ContentType,
    pub body: &'a [u8],
}

/// A connectionless WSP push as WDP over SMS carries it: transaction id,
/// PDU type, headers' length, the content type and headers, the body.
pub fn push(data: &[u8]) -> Result<Push<'_>> {
    let mut r = Reader(data);
    let _tid = r.u8()?;
    match r.u8()? {
        0x06 | 0x07 => {}
        t => return Err(Error::NotPush(t)),
    }
    let n = r.uintvar()? as usize;
    let mut headers = Reader(r.take(n)?);
    let content_type = content_type(&mut headers)?;
    Ok(Push {
        content_type,
        body: r.0,
    })
}

/// One part of a multipart body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub content_type: ContentType,
    pub content_id: Option<String>,
    pub content_location: Option<String>,
    pub data: Vec<u8>,
}

/// Header codes in a part's headers (WAP-230 table 39).
const HEADER_CONTENT_LOCATION: u8 = 0x0e;
const HEADER_CONTENT_ID: u8 = 0x40;

/// A multipart body (WAP-230 8.5): a count, then each part's headers'
/// length, data length, content type and headers, data.
pub fn multipart(body: &[u8]) -> Result<Vec<Part>> {
    let mut r = Reader(body);
    let count = r.uintvar()?;
    let mut parts = Vec::new();
    for _ in 0..count {
        let headers_len = r.uintvar()? as usize;
        let data_len = r.uintvar()? as usize;
        let mut headers = Reader(r.take(headers_len)?);
        let data = r.take(data_len)?.to_vec();
        let content_type = content_type(&mut headers)?;
        let mut part = Part {
            content_type,
            content_id: None,
            content_location: None,
            data,
        };
        while !headers.is_empty() {
            let code = headers.peek().ok_or(Error::Truncated)?;
            if code & 0x80 == 0 {
                // Application header: a name and a text value
                headers.text()?;
                headers.text()?;
                continue;
            }
            headers.u8()?;
            match code & 0x7f {
                HEADER_CONTENT_LOCATION => {
                    part.content_location = Some(decode_charset(CHARSET_UTF8, headers.text()?))
                }
                HEADER_CONTENT_ID => {
                    let id = decode_charset(CHARSET_UTF8, headers.text()?);
                    part.content_id = Some(id.trim_matches(['<', '>', '"']).to_owned());
                }
                _ => headers.skip_value()?,
            }
        }
        parts.push(part);
    }
    Ok(parts)
}

pub fn put_uintvar(out: &mut Vec<u8>, mut v: u32) {
    let mut bytes = vec![(v & 0x7f) as u8];
    v >>= 7;
    while v != 0 {
        bytes.push((v & 0x7f) as u8 | 0x80);
        v >>= 7;
    }
    bytes.reverse();
    out.extend_from_slice(&bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_uintvars() {
        assert_eq!(Reader(&[0x00]).uintvar(), Ok(0));
        assert_eq!(Reader(&[0x81, 0x00]).uintvar(), Ok(128));
        assert_eq!(Reader(&[0x87, 0xff, 0x7f]).uintvar(), Ok(0x1ffff));
        assert_eq!(Reader(&[0xff, 0xff, 0x7f]).uintvar(), Ok(0x1fffff));
        let mut out = Vec::new();
        put_uintvar(&mut out, 0x1fffff);
        assert_eq!(out, [0xff, 0xff, 0x7f]);
    }

    #[test]
    fn reads_an_mms_push() {
        // As Verizon sends it: MMS message, X-Wap-Application-Id mms.ua
        let data = [0x00, 0x06, 0x03, 0xbe, 0xaf, 0x84, 0x8c, 0x82];
        let p = push(&data).unwrap();
        assert_eq!(p.content_type.media, "application/vnd.wap.mms-message");
        assert_eq!(p.body, [0x8c, 0x82]);
        assert_eq!(push(&[0x00, 0x01, 0x00]), Err(Error::NotPush(0x01)));
    }

    #[test]
    fn reads_content_types() {
        // multipart/related; type="application/smil"; start="<smil>"
        let mut v = vec![];
        let mut inner = vec![0xb3, 0x89];
        inner.extend_from_slice(b"application/smil\0");
        inner.push(0x8a);
        inner.extend_from_slice(b"<smil>\0");
        v.push(inner.len() as u8);
        v.extend_from_slice(&inner);
        let ct = content_type(&mut Reader(&v)).unwrap();
        assert_eq!(ct.media, "application/vnd.wap.multipart.related");
        assert_eq!(ct.kind.as_deref(), Some("application/smil"));
        assert_eq!(ct.start.as_deref(), Some("<smil>"));
        assert!(ct.is_multipart());
        // image/jpeg; name="a.jpg" (1.1 name)
        let mut inner = vec![0x9e, 0x85];
        inner.extend_from_slice(b"a.jpg\0");
        let mut v = vec![inner.len() as u8];
        v.extend_from_slice(&inner);
        let ct = content_type(&mut Reader(&v)).unwrap();
        assert_eq!(
            (ct.media.as_str(), ct.name.as_deref()),
            ("image/jpeg", Some("a.jpg"))
        );
        // text/plain; charset=utf-8, then a text type
        let ct = content_type(&mut Reader(&[0x03, 0x83, 0x81, 0xea])).unwrap();
        assert_eq!((ct.media.as_str(), ct.charset), ("text/plain", Some(106)));
        let ct = content_type(&mut Reader(b"Image/HEIC\0")).unwrap();
        assert_eq!(ct.media, "image/heic");
    }

    #[test]
    fn reads_a_multipart_body() {
        let mut body = vec![0x02];
        // text/plain, Content-ID "<t>", "hi"
        let mut h = vec![0x83, 0xc0];
        h.extend_from_slice(b"\"<t>\0");
        body.push(h.len() as u8);
        body.push(2);
        body.extend_from_slice(&h);
        body.extend_from_slice(b"hi");
        // image/png, Content-Location "p.png", an unknown header, 3 octets
        let mut h = vec![0xa0, 0x8e];
        h.extend_from_slice(b"p.png\0");
        h.extend_from_slice(&[0xae, 0x02, 0x81, 0x00]);
        body.push(h.len() as u8);
        body.push(3);
        body.extend_from_slice(&h);
        body.extend_from_slice(&[1, 2, 3]);
        let parts = multipart(&body).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].content_type.media, "text/plain");
        assert_eq!(parts[0].content_id.as_deref(), Some("t"));
        assert_eq!(parts[0].data, b"hi");
        assert_eq!(parts[1].content_type.media, "image/png");
        assert_eq!(parts[1].content_location.as_deref(), Some("p.png"));
        assert_eq!(parts[1].data, [1, 2, 3]);
        assert_eq!(multipart(&body[..body.len() - 1]), Err(Error::Truncated));
    }

    #[test]
    fn decodes_charsets() {
        assert_eq!(decode_charset(106, "é".as_bytes()), "é");
        assert_eq!(decode_charset(4, &[0xe9]), "é");
        assert_eq!(decode_charset(1000, &[0x00, 0x41, 0x00, 0x00]), "A");
        let mut r = Reader(&[0x03, 0xea, b'h', 0x00]);
        assert_eq!(r.encoded_string(), Ok("h".into()));
    }
}
