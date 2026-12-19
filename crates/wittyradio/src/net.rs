// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The safe client: everything a feed, a station or a directory sends us is hostile, and what it
//! names must be on the internet, never this machine or the home network. Each connection is
//! checked where it is made (the name is looked up here, and the address that was checked is the
//! one dialled), and so is each redirect. Inside the sandbox the only way out is the host's egress
//! proxy: then the name is the host's to resolve, so what is checked here is what can be seen, the
//! literal address and the shape of the name.

use base64::{Engine, prelude::BASE64_STANDARD};
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Empty};
use hyper::{body::Incoming, header};
use hyper_util::rt::TokioIo;
use std::{
    fmt,
    io::{self},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
    task::JoinHandle,
};
use tokio_rustls::{TlsConnector, rustls};
use url::Url;

/// How long a connection (and the secure handshake) may take to make.
const CONNECT_TIME: Duration = Duration::from_secs(15);
/// The most requests one fetch makes, redirects included.
const MOST_REQUESTS: usize = 8;

/// What went wrong, in plain words and never with the address in it: a private feed's address is a
/// password, and these end up in the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetError(pub String);

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NetError {}

fn err(s: impl Into<String>) -> NetError {
    NetError(s.into())
}

// ---------------------------------------------------------------------------
// Which addresses are the internet
// ---------------------------------------------------------------------------

/// A network: an address and how many of its leading bits count.
#[derive(Debug, Clone, Copy)]
struct Prefix {
    ip: IpAddr,
    bits: u8,
}

impl Prefix {
    fn of(ip: IpAddr, bits: u8) -> Self {
        Self { ip, bits }
    }
    fn parse(s: &str) -> Self {
        let (a, b) = s.split_once('/').expect("a prefix has a length");
        Self { ip: a.parse().expect("an address"), bits: b.parse().expect("a length") }
    }
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.ip, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = if self.bits == 0 { 0 } else { u32::MAX << (32 - u32::from(self.bits.min(32))) };
                u32::from(n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = if self.bits == 0 { 0 } else { u128::MAX << (128 - u32::from(self.bits.min(128))) };
                u128::from(n) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

/// The address ranges that are not the public internet. NAT64 and 6to4 addresses embed an IPv4
/// one and are judged by that.
fn not_internet() -> &'static [Prefix] {
    static NETS: OnceLock<Vec<Prefix>> = OnceLock::new();
    NETS.get_or_init(|| {
        [
            "0.0.0.0/8",
            "10.0.0.0/8",
            "100.64.0.0/10",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "172.16.0.0/12",
            "192.0.0.0/24",
            "192.0.2.0/24",
            "192.88.99.0/24",
            "192.168.0.0/16",
            "198.18.0.0/15",
            "198.51.100.0/24",
            "203.0.113.0/24",
            "224.0.0.0/4",
            "240.0.0.0/4",
            "::/96",
            "::ffff:0:0:0/96",
            "100::/64",
            "2001::/32",
            "2001:db8::/32",
            "64:ff9b:1::/48",
            "fc00::/7",
            "fe80::/10",
            "fec0::/10",
            "ff00::/8",
        ]
        .map(Prefix::parse)
        .into()
    })
}

/// Whether an address is on the public internet.
pub fn internet_addr(ip: IpAddr) -> bool {
    let a = ip.to_canonical();
    if let IpAddr::V6(v6) = a {
        let b = v6.octets();
        if Prefix::parse("64:ff9b::/96").contains(a) {
            return internet_addr(IpAddr::V4(Ipv4Addr::new(b[12], b[13], b[14], b[15])));
        }
        if Prefix::parse("2002::/16").contains(a) {
            return internet_addr(IpAddr::V4(Ipv4Addr::new(b[2], b[3], b[4], b[5])));
        }
    }
    !not_internet().iter().any(|p| p.contains(a))
}

/// This machine's own networks. Its addresses can be global ones, on IPv6 at home or on a rented
/// server, and a host on the internet learns them from the connection: it could then send us to the
/// router beside us, or to ourselves. Looked up at most once a minute.
fn machine_nets() -> Vec<Prefix> {
    static CACHE: Mutex<Option<(Instant, Vec<Prefix>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, nets)) = cache.as_ref()
        && at.elapsed() < Duration::from_secs(60)
    {
        return nets.clone();
    }
    // No answer means nothing extra is refused, and the fixed list still holds.
    let found = if_addrs::get_if_addrs().unwrap_or_default();
    let nets = nets_of_cards(found.iter().map(|i| match &i.addr {
        if_addrs::IfAddr::V4(a) => (IpAddr::V4(a.ip), u32::from(a.netmask).count_ones() as u8),
        if_addrs::IfAddr::V6(a) => (IpAddr::V6(a.ip), u128::from(a.netmask).count_ones() as u8),
    }));
    *cache = Some((Instant::now(), nets.clone()));
    nets
}

/// Each card's network, or only its own address when the network is wider than a neighbourhood.
/// Those already refused by the fixed list need no place here.
fn nets_of_cards(cards: impl Iterator<Item = (IpAddr, u8)>) -> Vec<Prefix> {
    cards
        .filter(|(ip, _)| internet_addr(*ip))
        .map(|(ip, bits)| {
            let ip = ip.to_canonical();
            let (full, narrowest) = if ip.is_ipv6() { (128, 48) } else { (32, 24) };
            Prefix::of(ip, if bits < narrowest { full } else { bits.min(full) })
        })
        .collect()
}

fn on_this_network(ip: IpAddr) -> bool {
    let a = ip.to_canonical();
    machine_nets().iter().any(|p| p.contains(a))
}

/// A first look at a name from a directory or a playlist: it isn't obviously on a private network.
/// What counts is the client, which checks where each connection really goes; this only keeps such
/// entries out of what is shown, and is the only check that can be made on a name in the sandbox.
pub fn public_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return internet_addr(ip);
    }
    if host == "localhost" || !host.contains('.') {
        return false;
    }
    ![".localhost", ".local", ".lan", ".home", ".internal", ".intranet", ".corp", ".home.arpa", ".localdomain"]
        .iter()
        .any(|s| host.ends_with(s))
}

// ---------------------------------------------------------------------------
// Old radio servers
// ---------------------------------------------------------------------------

/// Lets old radio servers be understood: they answer "ICY 200 OK" where HTTP has "HTTP/1.0 200 OK",
/// which is all that differs. Nothing else is touched.
pub struct IcyStream<S> {
    inner: S,
    head: [u8; 4],
    have: usize,
    checking: bool,
    out: Vec<u8>,
    out_at: usize,
}

impl<S> IcyStream<S> {
    /// Wraps a connection.
    pub fn new(inner: S) -> Self {
        Self { inner, head: [0; 4], have: 0, checking: true, out: Vec::new(), out_at: 0 }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for IcyStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        while this.checking {
            let mut part = ReadBuf::new(&mut this.head[this.have..]);
            match Pin::new(&mut this.inner).poll_read(cx, &mut part) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(())) => {}
            }
            let n = part.filled().len();
            this.have += n;
            if n == 0 || this.have == 4 {
                this.checking = false;
                this.out = if &this.head[..this.have] == b"ICY " { b"HTTP/1.0 ".to_vec() } else { this.head[..this.have].to_vec() };
            }
        }
        if this.out_at < this.out.len() {
            let n = (this.out.len() - this.out_at).min(buf.remaining());
            buf.put_slice(&this.out[this.out_at..this.out_at + n]);
            this.out_at += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for IcyStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// The host's egress proxy, from the environment the host sets.
#[derive(Debug, Clone)]
struct Proxy {
    /// `host:port` to dial.
    at: String,
    /// The `Proxy-Authorization` header's value, when the address has a user in it.
    auth: Option<String>,
}

impl Proxy {
    fn from_env() -> Option<Self> {
        let raw = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
            .iter()
            .find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))?;
        let u = Url::parse(&raw).ok()?;
        let at = format!("{}:{}", u.host_str()?, u.port_or_known_default()?);
        let auth = (!u.username().is_empty()).then(|| {
            let pass = u.password().unwrap_or("");
            let user = percent_encoding::percent_decode_str(u.username()).decode_utf8_lossy().into_owned();
            let pass = percent_encoding::percent_decode_str(pass).decode_utf8_lossy().into_owned();
            format!("Basic {}", BASE64_STANDARD.encode(format!("{user}:{pass}")))
        });
        Some(Self { at, auth })
    }
}

/// Fetches from the internet and nowhere else.
pub struct Client {
    /// Addresses a test's own servers are at: the only exception to "the internet only".
    allow: Vec<SocketAddr>,
    proxy: Option<Proxy>,
    tls: OnceLock<TlsConnector>,
    /// How long a server may take to start its answer.
    pub header_time: Duration,
}

impl Client {
    /// The client of this process: through the host's proxy when it set one.
    pub fn new() -> Arc<Self> {
        Arc::new(Self { allow: Vec::new(), proxy: Proxy::from_env(), tls: OnceLock::new(), header_time: Duration::from_secs(30) })
    }

    /// A client that also reaches these addresses, which are a test's own servers on this machine.
    #[cfg(test)]
    pub fn allowing(addrs: &[SocketAddr]) -> Arc<Self> {
        Arc::new(Self { allow: addrs.to_vec(), proxy: None, tls: OnceLock::new(), header_time: Duration::from_secs(30) })
    }

    fn permitted(&self, a: SocketAddr) -> bool {
        self.allow.contains(&a) || (internet_addr(a.ip()) && !on_this_network(a.ip()))
    }

    fn connector(&self) -> TlsConnector {
        self.tls
            .get_or_init(|| {
                // The ring provider's own list has no post-quantum suites; the plain one is all a station needs.
                #[allow(deprecated)]
                let provider = rustls::crypto::ring::default_provider();
                let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
                let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                    .with_safe_default_protocol_versions()
                    .expect("the default protocol versions")
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                TlsConnector::from(Arc::new(cfg))
            })
            .clone()
    }

    /// A connection to the host, checked as it is made.
    async fn dial(&self, url: &Url) -> Result<Box<dyn Io>, NetError> {
        let https = url.scheme() == "https";
        let port = url.port_or_known_default().ok_or_else(|| err("that address has no port"))?;
        let host = url.host().ok_or_else(|| err("that address has no host"))?;
        let name = match &host {
            url::Host::Domain(d) => (*d).to_owned(),
            url::Host::Ipv4(a) => a.to_string(),
            url::Host::Ipv6(a) => a.to_string(),
        };
        let tcp: Box<dyn Io> = match &self.proxy {
            Some(p) => {
                match &host {
                    url::Host::Ipv4(a) if !self.permitted(SocketAddr::new(IpAddr::V4(*a), port)) => return Err(refused(&name)),
                    url::Host::Ipv6(a) if !self.permitted(SocketAddr::new(IpAddr::V6(*a), port)) => return Err(refused(&name)),
                    url::Host::Domain(d) if !public_host(d) => return Err(refused(d)),
                    _ => {}
                }
                Box::new(tunnel(p, &name, port).await?)
            }
            None => {
                let found: Vec<SocketAddr> = match &host {
                    url::Host::Ipv4(a) => vec![SocketAddr::new(IpAddr::V4(*a), port)],
                    url::Host::Ipv6(a) => vec![SocketAddr::new(IpAddr::V6(*a), port)],
                    url::Host::Domain(d) => tokio::time::timeout(CONNECT_TIME, tokio::net::lookup_host((*d, port)))
                        .await
                        .map_err(|_| err("can't be reached: its name wasn't found in time"))?
                        .map_err(|_| err("can't be reached: its name wasn't found"))?
                        .collect(),
                };
                // The address that was checked is the one dialled, so a name can't change its mind.
                let may: Vec<SocketAddr> = found.into_iter().filter(|a| self.permitted(*a)).take(4).collect();
                if may.is_empty() {
                    return Err(refused(&name));
                }
                let mut last = err("can't be reached");
                let mut made = None;
                for a in may {
                    match tokio::time::timeout(CONNECT_TIME, TcpStream::connect(a)).await {
                        Ok(Ok(s)) => {
                            made = Some(s);
                            break;
                        }
                        Ok(Err(_)) => last = err("can't be reached: the connection was refused"),
                        Err(_) => last = err("can't be reached: it didn't answer in time"),
                    }
                }
                let s = made.ok_or(last)?;
                drop(s.set_nodelay(true));
                Box::new(s)
            }
        };
        if !https {
            return Ok(tcp);
        }
        let sni = rustls::pki_types::ServerName::try_from(name.clone()).map_err(|_| err("that address's name can't be used"))?;
        let tls = tokio::time::timeout(CONNECT_TIME, self.connector().connect(sni, tcp))
            .await
            .map_err(|_| err("can't be reached: the secure connection took too long"))?
            .map_err(|_| err("can't be reached: the secure connection failed"))?;
        Ok(Box::new(tls))
    }

    /// One request, without following a redirect.
    async fn once(&self, url: &Url, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        let stream = IcyStream::new(self.dial(url).await?);
        let (mut sender, conn) = hyper::client::conn::http1::Builder::new()
            .ignore_invalid_headers_in_responses(true)
            .allow_obsolete_multiline_headers_in_responses(true)
            .allow_spaces_after_header_name_in_responses(true)
            .max_buf_size(64 << 10)
            .handshake::<_, Empty<Bytes>>(TokioIo::new(stream))
            .await
            .map_err(|_| err("can't be reached: it doesn't speak HTTP"))?;
        let task = tokio::spawn(async move { drop(conn.await) });
        let guard = Guard(task);
        let target = match &url[url::Position::BeforePath..] {
            "" => "/".to_owned(),
            t => t.to_owned(),
        };
        let at = match (url.host_str(), url.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_owned(),
            _ => String::new(),
        };
        let mut req = hyper::Request::builder().method("GET").uri(target).header(header::HOST, at);
        for (n, v) in headers {
            req = req.header(*n, *v);
        }
        let req = req.body(Empty::new()).map_err(|_| err("that request can't be made"))?;
        let res = tokio::time::timeout(self.header_time, sender.send_request(req))
            .await
            .map_err(|_| err("can't be reached: it didn't answer in time"))?
            .map_err(|_| err("can't be reached: it didn't answer properly"))?;
        let (parts, body) = res.into_parts();
        Ok(Response {
            status: parts.status.as_u16(),
            headers: parts.headers,
            url: url.clone(),
            body,
            pending: BytesMut::new(),
            _guard: guard,
            _sender: sender,
        })
    }

    /// Fetches an address, following redirects that lead to the internet.
    pub async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        let mut url = Url::parse(url.trim()).map_err(|_| err("that isn't a web address"))?;
        for _ in 0..MOST_REQUESTS {
            if !matches!(url.scheme(), "http" | "https") {
                return Err(err("too many or unsafe redirects"));
            }
            let res = self.once(&url, headers).await?;
            if matches!(res.status, 301 | 302 | 303 | 307 | 308)
                && let Some(to) = res.headers.get(header::LOCATION).and_then(|v| v.to_str().ok())
            {
                url = url.join(to).map_err(|_| err("too many or unsafe redirects"))?;
                continue;
            }
            return Ok(res);
        }
        Err(err("too many or unsafe redirects"))
    }
}

fn refused(host: &str) -> NetError {
    let _ = host;
    err("refusing to connect (not on the internet)")
}

/// Asks the host's proxy for a way to a host and port.
async fn tunnel(p: &Proxy, host: &str, port: u16) -> Result<TcpStream, NetError> {
    let mut s = tokio::time::timeout(CONNECT_TIME, TcpStream::connect(&p.at))
        .await
        .map_err(|_| err("can't be reached: the way out didn't answer"))?
        .map_err(|_| err("can't be reached: no way out"))?;
    let to = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let auth = p.auth.as_ref().map(|a| format!("Proxy-Authorization: {a}\r\n")).unwrap_or_default();
    s.write_all(format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n{auth}\r\n").as_bytes())
        .await
        .map_err(|_| err("can't be reached: no way out"))?;
    let mut head = Vec::with_capacity(256);
    let mut b = [0u8; 1];
    let read = async {
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 8192 || s.read(&mut b).await? == 0 {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            head.push(b[0]);
        }
        Ok(())
    };
    tokio::time::timeout(CONNECT_TIME, read)
        .await
        .map_err(|_| err("can't be reached: the way out didn't answer"))?
        .map_err(|_| err("can't be reached: no way out"))?;
    let line = String::from_utf8_lossy(&head);
    if line.split(' ').nth(1) != Some("200") {
        return Err(err("can't be reached: it isn't allowed to reach there"));
    }
    Ok(s)
}

/// Ends a connection's task when the answer is let go of.
struct Guard(JoinHandle<()>);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// An answer, whose body is read as it comes.
pub struct Response {
    /// The status code.
    pub status: u16,
    /// The answer's headers.
    pub headers: hyper::HeaderMap,
    /// Where it came from, after redirects.
    pub url: Url,
    body: Incoming,
    pending: BytesMut,
    _guard: Guard,
    _sender: hyper::client::conn::http1::SendRequest<Empty<Bytes>>,
}

impl Response {
    /// A header's value, or nothing when it isn't there or isn't text.
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }

    async fn frame(&mut self) -> Result<Option<Bytes>, NetError> {
        loop {
            match self.body.frame().await {
                None => return Ok(None),
                Some(Err(_)) => return Err(err("the connection broke")),
                Some(Ok(f)) => {
                    if let Ok(d) = f.into_data() {
                        if d.is_empty() {
                            continue;
                        }
                        return Ok(Some(d));
                    }
                }
            }
        }
    }

    /// The next piece of the body, or nothing at its end.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, NetError> {
        if !self.pending.is_empty() {
            return Ok(Some(self.pending.split().freeze()));
        }
        self.frame().await
    }

    /// Up to `n` of the body's first bytes, which are still given by `chunk` afterwards.
    pub async fn peek(&mut self, n: usize) -> Result<&[u8], NetError> {
        while self.pending.len() < n {
            match self.frame().await? {
                Some(d) => self.pending.extend_from_slice(&d),
                None => break,
            }
        }
        Ok(&self.pending[..self.pending.len().min(n)])
    }

    /// The body, at most `limit` bytes of it; true when there was more.
    pub async fn read_limited(&mut self, limit: usize) -> Result<(Vec<u8>, bool), NetError> {
        let mut out = Vec::new();
        while let Some(c) = self.chunk().await? {
            out.extend_from_slice(&c);
            if out.len() > limit {
                out.truncate(limit);
                return Ok((out, true));
            }
        }
        Ok((out, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn only_the_internet_counts_as_the_internet() {
        for (s, want) in [
            ("8.8.8.8", true),
            ("1.1.1.1", true),
            ("2606:4700:4700::1111", true),
            ("127.0.0.1", false),
            ("::1", false),
            ("10.0.0.1", false),
            ("172.16.0.1", false),
            ("192.168.1.1", false),
            ("169.254.169.254", false),
            ("0.0.0.0", false),
            ("0.1.2.3", false),
            ("100.64.0.1", false),
            ("100.127.255.1", false),
            ("198.18.0.1", false),
            ("224.0.0.1", false),
            ("240.0.0.1", false),
            ("fc00::1", false),
            ("fe80::1", false),
            ("ff02::1", false),
            ("::ffff:127.0.0.1", false),
            ("::ffff:192.168.1.1", false),
            ("64:ff9b::7f00:1", false),
            ("::", false),
            ("::ffff:10.0.0.1", false),
            ("64:ff9b::a00:1", false),
            ("2002:a00:1::", false),
        ] {
            assert_eq!(internet_addr(ip(s)), want, "{s}");
        }
        // A public address behind NAT64 or 6to4 is public.
        assert!(internet_addr(ip("64:ff9b::808:808")));
        assert!(internet_addr(ip("2002:808:808::")));
    }

    #[test]
    fn this_machines_own_global_networks_are_refused_too() {
        let nets =
            nets_of_cards([(ip("8.8.8.8"), 24), (ip("192.168.1.5"), 24), (ip("2606:4700::5"), 32), (ip("::ffff:1.2.3.4"), 8)].into_iter());
        // The private card needs no place of its own; a narrow net is kept, a wide one is only the address.
        assert_eq!(nets.len(), 3);
        assert!(nets[0].contains(ip("8.8.8.200")) && !nets[0].contains(ip("8.8.9.1")));
        assert!(nets[1].contains(ip("2606:4700::5")) && !nets[1].contains(ip("2606:4700::6")));
        assert!(nets[2].contains(ip("1.2.3.4")) && !nets[2].contains(ip("1.2.3.5")));
    }

    #[test]
    fn a_first_look_at_a_name_keeps_the_obviously_private_out() {
        assert!(public_host("radio.example") && public_host("93.184.216.34"));
        for h in ["localhost", "router", "nas.local", "10.1.2.3", "[::1]", "a.internal", "x.home.arpa", "printer.lan"] {
            assert!(!public_host(h), "{h}");
        }
    }
}
