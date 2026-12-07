//! Plain HTTP/1.1 to a carrier's MMSC, on the MMS call's link alone: every
//! socket is bound to the link (SO_BINDTODEVICE) before it connects, and
//! names are looked up at the call's own DNS servers, the same way. MMSCs
//! speak http, not https. Blocking: run it off the event loop.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::os::fd::{FromRawFd, OwnedFd};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(60);
const DNS_TIMEOUT: Duration = Duration::from_secs(5);
/// No MMS is bigger: carriers cap them near 1 MB.
const BODY_MAX: usize = 8 << 20;

/// A URL's parts: host, port, path with query.
#[derive(Debug, PartialEq, Eq)]
pub struct Url<'a> {
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
}

pub fn parse_url(url: &str) -> io::Result<Url<'_>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "not an http URL");
    let rest = url.strip_prefix("http://").ok_or_else(bad)?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || p.parse::<u16>().is_ok() => {
            (h, p.parse().map_err(|_| bad())?)
        }
        _ => (authority, 80),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return Err(bad());
    }
    Ok(Url { host, port, path })
}

/// A socket of `kind` for `addr`'s family, bound to `link`.
fn bound_socket(addr: &SocketAddr, kind: i32, link: &str) -> io::Result<OwnedFd> {
    let family = if addr.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    // SAFETY: plain socket(2); the descriptor is owned at once.
    let fd = unsafe { libc::socket(family, kind | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a new descriptor of ours.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let name = link.as_bytes();
    // SAFETY: name outlives the call; the length is its length.
    let r = unsafe {
        libc::setsockopt(
            std::os::fd::AsRawFd::as_raw_fd(&fd),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            name.as_ptr().cast(),
            name.len() as libc::socklen_t,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn connect(addr: SocketAddr, link: &str) -> io::Result<TcpStream> {
    let fd = bound_socket(&addr, libc::SOCK_STREAM, link)?;
    let stream = TcpStream::from(fd);
    // std has no connect for an existing socket: do it by hand, blocking,
    // with the send timeout as the connect timeout.
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    let (storage, len) = sockaddr(&addr);
    // SAFETY: storage holds a valid sockaddr of len bytes.
    let r = unsafe {
        libc::connect(
            std::os::fd::AsRawFd::as_raw_fd(&stream),
            (&raw const storage).cast(),
            len,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stream)
}

fn sockaddr(addr: &SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: an all-zero sockaddr_storage is valid.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let len = match addr {
        SocketAddr::V4(a) => {
            let sin = libc::sockaddr_in {
                sin_family: libc::AF_INET as libc::sa_family_t,
                sin_port: a.port().to_be(),
                sin_addr: libc::in_addr {
                    s_addr: u32::from_ne_bytes(a.ip().octets()),
                },
                sin_zero: [0; 8],
            };
            // SAFETY: sockaddr_storage is larger than sockaddr_in.
            unsafe { std::ptr::write((&raw mut storage).cast(), sin) };
            size_of::<libc::sockaddr_in>()
        }
        SocketAddr::V6(a) => {
            let sin6 = libc::sockaddr_in6 {
                sin6_family: libc::AF_INET6 as libc::sa_family_t,
                sin6_port: a.port().to_be(),
                sin6_flowinfo: 0,
                sin6_addr: libc::in6_addr {
                    s6_addr: a.ip().octets(),
                },
                sin6_scope_id: 0,
            };
            // SAFETY: sockaddr_storage is larger than sockaddr_in6.
            unsafe { std::ptr::write((&raw mut storage).cast(), sin6) };
            size_of::<libc::sockaddr_in6>()
        }
    };
    (storage, len as libc::socklen_t)
}

/// A DNS query for `name`, type A (1) or AAAA (28).
fn dns_query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
    let mut q = id.to_be_bytes().to_vec();
    // Recursion desired, one question
    q.extend_from_slice(&[0x01, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
    for label in name.trim_end_matches('.').split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&1u16.to_be_bytes());
    q
}

/// The addresses in a DNS answer to query `id`.
fn dns_answers(id: u16, p: &[u8]) -> Vec<IpAddr> {
    let mut out = Vec::new();
    if p.len() < 12 || p[0..2] != id.to_be_bytes() || p[3] & 0x0f != 0 {
        return out;
    }
    let questions = u16::from_be_bytes([p[4], p[5]]);
    let answers = u16::from_be_bytes([p[6], p[7]]);
    let mut i = 12;
    let skip_name = |mut i: usize| -> Option<usize> {
        loop {
            let len = *p.get(i)?;
            match len {
                0 => return Some(i + 1),
                l if l & 0xc0 == 0xc0 => return Some(i + 2),
                l => i += 1 + usize::from(l),
            }
        }
    };
    for _ in 0..questions {
        let Some(next) = skip_name(i) else { return out };
        i = next + 4;
    }
    for _ in 0..answers {
        let Some(next) = skip_name(i) else { return out };
        let Some(rr) = p.get(next..next + 10) else {
            return out;
        };
        let kind = u16::from_be_bytes([rr[0], rr[1]]);
        let len = usize::from(u16::from_be_bytes([rr[8], rr[9]]));
        let Some(data) = p.get(next + 10..next + 10 + len) else {
            return out;
        };
        match (kind, len) {
            (1, 4) => out.push(IpAddr::from(<[u8; 4]>::try_from(data).unwrap())),
            (28, 16) => out.push(IpAddr::from(<[u8; 16]>::try_from(data).unwrap())),
            _ => {}
        }
        i = next + 10 + len;
    }
    out
}

/// `host`'s addresses: itself if it is one, else asked of `servers` over
/// `link`, IPv4 first.
pub fn resolve(host: &str, servers: &[IpAddr], link: &str) -> io::Result<Vec<IpAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no DNS servers");
    for &server in servers {
        let server = SocketAddr::new(server, 53);
        let ask = || -> io::Result<Vec<IpAddr>> {
            let socket = UdpSocket::from(bound_socket(&server, libc::SOCK_DGRAM, link)?);
            socket.set_read_timeout(Some(DNS_TIMEOUT))?;
            socket.connect(server)?;
            let mut found = Vec::new();
            for (n, qtype) in [(0x4d01u16, 1u16), (0x4d02, 28)] {
                socket.send(&dns_query(n, host, qtype))?;
                let mut buf = [0u8; 1500];
                if let Ok(len) = socket.recv(&mut buf) {
                    found.extend(dns_answers(n, &buf[..len]));
                }
            }
            Ok(found)
        };
        match ask() {
            Ok(found) if !found.is_empty() => return Ok(found),
            Ok(_) => last = io::Error::new(io::ErrorKind::NotFound, format!("{host}: no address")),
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub struct Response {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// One request; the connection closes after it. `headers` are "Name: value"
/// lines without line ends. Through `proxy` (host:port), the request goes to
/// it and names the whole URL.
pub fn request(
    method: &str,
    url: &str,
    headers: &[String],
    body: Option<(&str, &[u8])>,
    link: &str,
    dns: &[IpAddr],
    proxy: Option<&str>,
) -> io::Result<Response> {
    let u = parse_url(url)?;
    let (to, target) = match proxy {
        Some(p) => (format!("http://{p}"), url),
        None => (url.to_owned(), u.path),
    };
    let via = parse_url(&to)?;
    let addrs = resolve(via.host, dns, link)?;
    let mut stream = None;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for ip in addrs {
        match connect(SocketAddr::new(ip, via.port), link) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e,
        }
    }
    let mut stream = stream.ok_or(last)?;
    let host = if u.port == 80 {
        u.host.to_owned()
    } else {
        format!("{}:{}", u.host, u.port)
    };
    let mut req = format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for h in headers {
        req.push_str(h);
        req.push_str("\r\n");
    }
    if let Some((content_type, data)) = body {
        req.push_str(&format!(
            "Content-Type: {content_type}\r\nContent-Length: {}\r\n",
            data.len()
        ));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    if let Some((_, data)) = body {
        stream.write_all(data)?;
    }
    read_response(BufReader::new(stream))
}

fn read_response(mut r: impl BufRead) -> io::Result<Response> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| bad("status line"))?;
    let (mut length, mut chunked, mut content_type) = (None, false, None);
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Err(bad("headers cut short"));
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        let Some((name, value)) = l.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse::<usize>().ok(),
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "content-type" => content_type = Some(value.to_owned()),
            _ => {}
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            r.read_line(&mut line)?;
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|_| bad("chunk size"))?;
            if size == 0 {
                break;
            }
            if size > BODY_MAX - body.len() {
                return Err(bad("body too big"));
            }
            let start = body.len();
            body.resize(start + size, 0);
            r.read_exact(&mut body[start..])?;
            line.clear();
            r.read_line(&mut line)?;
        }
    } else if let Some(n) = length {
        if n > BODY_MAX {
            return Err(bad("body too big"));
        }
        body.resize(n, 0);
        r.read_exact(&mut body)?;
    } else {
        r.take(BODY_MAX as u64 + 1).read_to_end(&mut body)?;
        if body.len() > BODY_MAX {
            return Err(bad("body too big"));
        }
    }
    Ok(Response {
        status,
        content_type,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls() {
        let u = parse_url("http://192.0.2.1/servlets/mms?message-id=X").unwrap();
        assert_eq!(
            (u.host, u.port, u.path),
            ("192.0.2.1", 80, "/servlets/mms?message-id=X")
        );
        let u = parse_url("http://mms.example:8080").unwrap();
        assert_eq!((u.host, u.port, u.path), ("mms.example", 8080, "/"));
        let u = parse_url("http://[2001:db8::1]:81/m").unwrap();
        assert_eq!((u.host, u.port), ("2001:db8::1", 81));
        assert!(parse_url("https://x/").is_err());
    }

    #[test]
    fn reads_responses() {
        let r = read_response(&b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.wap.mms-message\r\nContent-Length: 3\r\n\r\nabcdef"[..]).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"abc"[..]));
        assert_eq!(
            r.content_type.as_deref(),
            Some("application/vnd.wap.mms-message")
        );
        let r = read_response(&b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n"[..]).unwrap();
        assert_eq!(r.body, b"abcde");
        let r = read_response(&b"HTTP/1.0 404 Not Found\r\n\r\ngone"[..]).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (404, &b"gone"[..]));
        assert!(read_response(&b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc"[..]).is_err());
        // A chunk size near usize::MAX must not wrap the size check.
        assert!(read_response(&b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\nffffffffffffffff\r\nde\r\n0\r\n\r\n"[..]).is_err());
    }

    #[test]
    fn reads_dns_answers() {
        let q = dns_query(7, "mms.example", 1);
        assert_eq!(&q[12..16], b"\x03mms");
        // The query echoed as a response with one A answer (pointer name)
        let mut a = q.clone();
        a[2] = 0x81;
        a[3] = 0x80;
        a[7] = 1;
        a.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, 9]);
        assert_eq!(dns_answers(7, &a), [IpAddr::from([192, 0, 2, 9])]);
        assert!(dns_answers(8, &a).is_empty());
        let mut refused = a.clone();
        refused[3] = 0x85;
        assert!(dns_answers(7, &refused).is_empty());
    }
}
