//! Cast V2 sender for the currently selected local media file.
//! Discovery stays off until requested; the HTTP relay exposes one file to one selected LAN IP.
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde_json::{Value, json};

const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const MEDIA: &str = "urn:x-cast:com.google.cast.media";
const RECEIVER_ID: &str = "CC1AD845";
const MAX_MESSAGE: usize = 64 * 1024;
const MAX_HTTP_LINE: u64 = 8192;
const MAX_HTTP_HEADERS: usize = 32 * 1024;
const CAST_CONTROL_IDLE: Duration = Duration::from_secs(30);
const CAST_STARTUP_LIMIT: Duration = Duration::from_secs(75);
const CAST_MEDIA_POLL_INTERVAL: Duration = Duration::from_secs(3);
const CAST_MEDIA_POLL_RETRY: Duration = Duration::from_secs(8);

#[derive(Clone, Debug)]
pub(super) struct Device {
    pub(super) label: String,
    pub(super) address: Ipv4Addr,
}

fn private_host(address: Ipv4Addr) -> bool { address.is_private() || address.is_link_local() }

pub(super) fn manual_device(text: &str) -> Result<Device> {
    let address = text.trim().parse::<Ipv4Addr>()
        .ok().filter(|&address| private_host(address))
        .context("Enter a private LAN IPv4 address, such as 192.168.1.25.")?;
    Ok(Device { label: address.to_string(), address })
}

fn discovery_label(name: &str, fallback: &str) -> String {
    fn clean(text: &str) -> String {
        text.chars().filter(|c| !c.is_control()).take(70).collect::<String>().trim().to_owned()
    }
    let label = clean(name);
    if label.is_empty() { clean(fallback) } else { label }
}

#[derive(Default)]
struct Discovery {
    announcements: std::collections::BTreeMap<String, (String, Vec<Ipv4Addr>)>,
}

impl Discovery {
    fn event(&mut self, event: mdns_sd::ServiceEvent) {
        use mdns_sd::ServiceEvent;
        match event {
            ServiceEvent::ServiceResolved(info) => {
                let key = info.get_fullname().to_ascii_lowercase();
                if info.get_port() != 8009 {
                    self.announcements.remove(&key);
                    return;
                }
                let name = info.get_property_val_str("fn").unwrap_or_default();
                let label = discovery_label(name, info.get_fullname());
                let mut addresses: Vec<_> = info.get_addresses_v4().into_iter()
                    .copied().filter(|&a| private_host(a)).collect();
                addresses.sort_unstable();
                // mDNS resolves the complete cached address set for this service.
                self.announcements.insert(key, (label, addresses));
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                self.announcements.remove(&fullname.to_ascii_lowercase());
            }
            _ => (),
        }
    }

    fn devices(self) -> Vec<Device> {
        let mut used = std::collections::BTreeSet::new();
        let mut result = Vec::new();
        for (_, (label, addresses)) in self.announcements {
            for address in addresses {
                if used.insert(address) {
                    result.push(Device { label: label.clone(), address });
                }
            }
        }
        result.sort_unstable_by(|a, b| a.label.cmp(&b.label).then(a.address.cmp(&b.address)));
        let mut counts = std::collections::HashMap::new();
        for device in &result { *counts.entry(device.label.to_ascii_lowercase()).or_insert(0) += 1; }
        for device in &mut result {
            if counts[&device.label.to_ascii_lowercase()] > 1 {
                device.label = format!("{} ({})", device.label, device.address);
            }
        }
        result
    }
}

pub(super) fn discover() -> Result<Vec<Device>> {
    use mdns_sd::ServiceDaemon;
    let mdns = ServiceDaemon::new()?;
    let kind = "_googlecast._tcp.local.";
    let result = (|| {
        let events = mdns.browse(kind)?;
        let until = Instant::now() + Duration::from_secs(3);
        let mut discovered = Discovery::default();
        while let Ok(event) = events.recv_timeout(until.saturating_duration_since(Instant::now())) {
            discovered.event(event);
            if Instant::now() >= until { break; }
        }
        Ok(discovered.devices())
    })();
    let _ = mdns.stop_browse(kind);
    let _ = mdns.shutdown();
    result
}

/// A Cast device normally presents a self-signed TLS certificate. Check handshake signatures,
/// but do not claim discovery verifies who owns a device. Users must explicitly choose it.
#[derive(Debug)]
struct LanCastTls(WebPkiSupportedAlgorithms);
impl ServerCertVerifier for LanCastTls {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime)
        -> Result<ServerCertVerified, rustls::Error>
    { Ok(ServerCertVerified::assertion()) }
    fn verify_tls12_signature(&self, bytes: &[u8], cert: &CertificateDer<'_>, signature: &DigitallySignedStruct)
        -> Result<HandshakeSignatureValid, rustls::Error>
    { verify_tls12_signature(bytes, cert, signature, &self.0) }
    fn verify_tls13_signature(&self, bytes: &[u8], cert: &CertificateDer<'_>, signature: &DigitallySignedStruct)
        -> Result<HandshakeSignatureValid, rustls::Error>
    { verify_tls13_signature(bytes, cert, signature, &self.0) }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.0.supported_schemes() }
}

fn connect(address: Ipv4Addr) -> Result<StreamOwned<ClientConnection, TcpStream>> {
    if !private_host(address) { bail!("The receiver is not on the local network."); }
    let provider = rustls::crypto::ring::default_provider();
    let verifier = LanCastTls(provider.signature_verification_algorithms);
    let config = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?.dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth();
    let socket = TcpStream::connect_timeout(&SocketAddr::new(address.into(), 8009), Duration::from_secs(4))?;
    socket.set_read_timeout(Some(Duration::from_millis(400)))?;
    socket.set_write_timeout(Some(Duration::from_secs(3)))?;
    let tls = ClientConnection::new(Arc::new(config), ServerName::IpAddress(address.into()))?;
    Ok(StreamOwned::new(tls, socket))
}

fn put_varint(out: &mut Vec<u8>, mut value: usize) {
    while value >= 128 { out.push((value as u8) | 128); value >>= 7; }
    out.push(value as u8);
}
fn take_varint(input: &mut &[u8]) -> Option<usize> {
    let mut value = 0usize;
    for shift in (0..32).step_by(7) {
        let (&part, rest) = input.split_first()?;
        *input = rest;
        value |= (usize::from(part) & 127) << shift;
        if part < 128 { return Some(value); }
    }
    None
}
fn write_field(out: &mut Vec<u8>, tag: u8, bytes: &[u8]) {
    out.push(tag << 3 | 2);
    put_varint(out, bytes.len());
    out.extend_from_slice(bytes);
}
fn send(out: &mut impl Write, dest: &str, ns: &str, payload: Value) -> Result<()> {
    let mut bytes = vec![8, 0]; // Cast V2 1.0
    write_field(&mut bytes, 2, b"sender-0");
    write_field(&mut bytes, 3, dest.as_bytes());
    write_field(&mut bytes, 4, ns.as_bytes());
    bytes.extend([40, 0]); // STRING payload
    write_field(&mut bytes, 6, &serde_json::to_vec(&payload)?);
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}
fn decode(mut bytes: &[u8]) -> Option<(&str, &str, Value)> {
    let (mut source, mut ns, mut payload) = (None, None, None);
    while !bytes.is_empty() {
        let field = take_varint(&mut bytes)?;
        match field & 7 {
            0 => { take_varint(&mut bytes)?; }
            1 => { bytes = bytes.get(8..)?; }
            5 => { bytes = bytes.get(4..)?; }
            2 => {
                let count = take_varint(&mut bytes)?;
                let data = bytes.get(..count)?;
                bytes = bytes.get(count..)?;
                match field >> 3 {
                    2 => source = std::str::from_utf8(data).ok(),
                    4 => ns = std::str::from_utf8(data).ok(),
                    6 => payload = serde_json::from_slice(data).ok(),
                    _ => (),
                }
            }
            _ => return None,
        }
    }
    Some((source?, ns?, payload?))
}

#[derive(Default)]
struct Incoming(Vec<u8>);
impl Incoming {
    fn pump(&mut self, io: &mut impl Read) -> Result<()> {
        let mut chunk = [0u8; 8192];
        match io.read(&mut chunk) {
            Ok(0) => bail!("Receiver disconnected."),
            Ok(n) => self.0.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => (),
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
    fn take(&mut self) -> Result<Option<(String, String, Value)>> {
        loop {
            let Some(len) = self.0.get(..4) else { return Ok(None) };
            let size = u32::from_be_bytes(len.try_into()?) as usize;
            if size == 0 || size > MAX_MESSAGE { bail!("Invalid Cast frame size."); }
            let Some(bytes) = self.0.get(4..4+size) else { return Ok(None) };
            let item = decode(bytes).map(|(source, ns, payload)| (source.to_string(), ns.to_string(), payload));
            self.0.drain(..4+size);
            if item.is_some() { return Ok(item); }
        }
    }
}

fn mime(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        _ => return None,
    })
}

fn nonce() -> Result<String> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut key = [0u8; 24];
    // SAFETY: null algorithm handle with the system RNG flag; key is valid writable memory.
    unsafe { BCryptGenRandom(None, &mut key, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    Ok(key.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn range(value: Option<&str>, length: u64) -> Option<(u64, u64)> {
    if length == 0 { return None; }
    let Some(value) = value else { return Some((0, length - 1)); };
    let (unit, bounds) = value.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") { return None; }
    let (start, end) = bounds.split_once('-')?;
    if !start.bytes().chain(end.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (start, end) = if start.is_empty() {
        let count = end.parse::<u64>().ok()?;
        (length.saturating_sub(count), length - 1)
    } else {
        let start = start.parse().ok()?;
        let end = if end.is_empty() { length - 1 } else { end.parse::<u64>().ok()?.min(length - 1) };
        (start, end)
    };
    (start <= end && end < length).then_some((start, end))
}

fn http_line(reader: &mut BufReader<TcpStream>, deadline: Instant, stop: &AtomicBool) -> io::Result<String> {
    let mut line = Vec::new();
    loop {
        if stop.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
        reader.get_mut().set_read_timeout(Some(remaining))?;
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() { return Err(io::ErrorKind::UnexpectedEof.into()); }
        let end = chunk.iter().position(|&byte| byte == b'\n');
        let n = end.map_or(chunk.len(), |end| end + 1);
        if line.len() + n > MAX_HTTP_LINE as usize { return Err(io::ErrorKind::InvalidData.into()); }
        line.extend_from_slice(&chunk[..n]);
        reader.consume(n);
        if end.is_some() { return String::from_utf8(line).map_err(|_| io::ErrorKind::InvalidData.into()); }
    }
}


/// Hold the exact opened file throughout the cast. A replacement at the same pathname
/// must not become accessible through an existing session.
struct Asset { file: Mutex<std::fs::File>, len: u64 }

fn relay(peer: TcpStream, asset: &Asset, token: &str, content_type: &str, stop: &AtomicBool) -> Result<()> {
    peer.set_write_timeout(Some(Duration::from_secs(4)))?;
    let mut buf = BufReader::new(peer);
    let deadline = Instant::now() + Duration::from_secs(3);
    let line = http_line(&mut buf, deadline, stop)?;
    let mut request = line.split_ascii_whitespace();
    let method = request.next().unwrap_or_default();
    if !matches!(method, "GET" | "HEAD" | "OPTIONS")
        || request.next() != Some(token)
        || !matches!(request.next(), Some("HTTP/1.0" | "HTTP/1.1"))
        || request.next().is_some()
    {
        buf.get_mut().write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    }
    let mut bytes = None;
    let mut complete = false;
    let mut header_bytes = line.len();
    let mut private_network = false;
    for _ in 0..64 {
        let line = http_line(&mut buf, deadline, stop)?;
        header_bytes += line.len();
        if header_bytes > MAX_HTTP_HEADERS { bail!("HTTP headers are too large."); }
        if line == "\r\n" || line == "\n" { complete = true; break; }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("range") {
                if bytes.is_some() { bail!("Repeated byte range."); }
                bytes = Some(value.trim().to_string());
            } else if key.eq_ignore_ascii_case("access-control-request-private-network") {
                private_network = value.trim().eq_ignore_ascii_case("true");
            }
        }
    }
    if !complete { bail!("Too many HTTP headers."); }
    let mut stream = buf.into_inner();
    if method == "OPTIONS" {
        stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range\r\n")?;
        // Only the selected receiver IP and this session's unpredictable URL
        // reach this response. Some Cast web runtimes request a PNA preflight.
        if private_network { stream.write_all(b"Access-Control-Allow-Private-Network: true\r\n")?; }
        stream.write_all(b"\r\n")?;
        return Ok(());
    }
    let len = asset.len;
    let Some((first, last)) = range(bytes.as_deref(), len) else {
        write!(stream, "HTTP/1.1 416 Range Not Satisfiable\r\nConnection: close\r\nContent-Range: bytes */{len}\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    };
    let size = last + 1 - first;
    let code = if bytes.is_some() { "206 Partial Content" } else { "200 OK" };
    write!(stream, "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\nContent-Length: {size}\r\n")?;
    if bytes.is_some() { write!(stream, "Content-Range: bytes {first}-{last}/{len}\r\n")?; }
    stream.write_all(b"\r\n")?;
    if method == "GET" {
        let mut buffer = vec![0; 64 * 1024];
        let mut next = first;
        while next <= last && !stop.load(Ordering::Relaxed) {
            let count = (last - next + 1).min(buffer.len() as u64) as usize;
            let read = {
                // Windows' cloned file handles can share a cursor. Serialize each short
                // seek/read, never hold the lock during network writes.
                let mut file = asset.file.lock().map_err(|_| io::Error::other("Cast file unavailable"))?;
                file.seek(SeekFrom::Start(next))?;
                file.read(&mut buffer[..count])?
            };
            if read == 0 || stop.load(Ordering::Relaxed) { break; }
            stream.write_all(&buffer[..read])?;
            next += read as u64;
        }
    }
    Ok(())
}

struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) { self.0.store(true, Ordering::Relaxed); }
}

fn serve(asset: Arc<Asset>, bind: IpAddr, allowed: IpAddr, content_type: &'static str, stop: Arc<AtomicBool>) -> Result<String> {
    let token = format!("/{}", nonce()?);
    let listener = TcpListener::bind(SocketAddr::new(bind, 0))?;
    listener.set_nonblocking(true)?;
    let address = format!("http://{}{token}", listener.local_addr()?);
    std::thread::Builder::new().name("directlook-cast-relay".into()).spawn(move || {
        use std::sync::atomic::AtomicUsize;
        let slots = Arc::new(AtomicUsize::new(0));
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((peer, origin)) if origin.ip() == allowed && slots.load(Ordering::Relaxed) < 3 => {
                    let (slots, asset, token, stop) = (slots.clone(), asset.clone(), token.clone(), stop.clone());
                    slots.fetch_add(1, Ordering::Relaxed);
                    let session = slots.clone();
                    if std::thread::Builder::new().name("directlook-cast-file".into()).spawn(move || {
                        let _ = relay(peer, &asset, &token, content_type, &stop);
                        session.fetch_sub(1, Ordering::Relaxed);
                    }).is_err() { slots.fetch_sub(1, Ordering::Relaxed); }
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(40)),
                Err(_) => break,
            }
        }
    })?;
    Ok(address)
}

fn local_cast_path(file: &Path) -> bool {
    !crate::look::stream::is_network(file)
        && file.to_str().is_none_or(|path| !path.contains("://") && !path.starts_with("hdstream:\\"))
}

pub(super) fn can_cast(file: &Path) -> bool {
    local_cast_path(file) && mime(file).is_some()
}

// Do not inherit network headers, sessions, local relay URLs, queries, or
// credentials. This route only hands a user-selected public URL to the receiver;
// it does not fetch, probe, rehost, or extract media from that site.
fn remote_source(path: &Path) -> Option<(String, String, &'static str)> {
    let (url, _) = crate::look::stream::parse_network(path)?;
    if url.len() > 1024 { return None; }
    let uri = url.parse::<ureq::http::Uri>().ok()?;
    if uri.scheme_str()? != "https" || uri.query().is_some()
        || uri.port_u16().is_some_and(|port| port != 443)
        || uri.authority()?.as_str().contains('@')
    { return None; }
    let host = uri.host()?.to_ascii_lowercase();
    let labels: Vec<_> = host.split('.').collect();
    let tld = *labels.last()?;
    if labels.len() < 2 || labels.iter().any(|label| {
        label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) || tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic())
        || matches!(tld, "local" | "localhost" | "internal" | "lan" | "home" | "test" | "invalid" | "onion")
        || host.ends_with(".home.arpa")
    { return None; }
    let mime = mime(Path::new(uri.path().rsplit('/').next()?))?;
    Some((url, host, mime))
}

pub(super) fn can_cast_network(path: &Path) -> bool { remote_source(path).is_some() }

fn public_dns_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            // Globally routable unicast only; reject private, shared carrier,
            // link-local, test, special-purpose and multicast ranges.
            !matches!((a, b, c),
                (0 | 10 | 127 | 224..=255, _, _) | (100, 64..=127, _) | (169, 254, _) |
                (172, 16..=31, _) | (192, 0, 0 | 2) | (192, 88, 99) |
                (192, 168, _) | (198, 18 | 19, _) | (198, 51, 100) | (203, 0, 113))
        }
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() { return public_dns_address(v4.into()); }
            let [a, b, ..] = ip.segments();
            (a & 0xe000) == 0x2000 && !matches!((a, b), (0x2001, 0..=0x1ff | 0x0db8) | (0x2002 | 0x3fff, _))
        }
    }
}

fn checked_dns(host: String, stop: &AtomicBool) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new().name("directlook-cast-public-dns".into()).spawn(move || {
        let passed = (host.as_str(), 443).to_socket_addrs().is_ok_and(|mut addresses| {
            addresses.next().is_some_and(|first| public_dns_address(first.ip()))
                && addresses.all(|address| public_dns_address(address.ip()))
        });
        let _ = tx.send(passed);
    })?;
    let until = Instant::now() + Duration::from_secs(4);
    while !stop.load(Ordering::Relaxed) && Instant::now() < until {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(true) => return Ok(()),
            Ok(false) => bail!("The media host could not be resolved to public addresses only."),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
    bail!("Could not verify the public media host in time.")
}

pub(super) fn run_network(
    device: Device, path: PathBuf, title: String, position: f64, autoplay: bool,
    stop: Arc<AtomicBool>, commands: mpsc::Receiver<Command>, events: mpsc::Sender<Event>,
) {
    let stopped = Stop(stop.clone());
    let result = (|| {
        let (url, host, content_type) = remote_source(&path)
            .context("Public URL casting requires a direct HTTPS media link without a query or sign-in.")?;
        if stop.load(Ordering::Relaxed) { return Ok(()); }
        checked_dns(host, &stop)?;
        if stop.load(Ordering::Relaxed) { return Ok(()); }
        let mut wire = receiver_wire(device.address)?;
        drive(&mut wire, &url, content_type, &title, position, autoplay, &stop, &commands, &events)
    })();
    let event = match result {
        Err(error) if !stop.load(Ordering::Relaxed) => Event::Failed(error.to_string()),
        _ => Event::Finished,
    };
    drop(stopped);
    let _ = events.send(event);
}

// Compatibility is an explicit, separate action. Do not invoke URL inputs
// (including playlist/demuxer indirections) or download a helper here.
pub(super) fn can_cast_compatible(file: &Path) -> bool {
    use std::path::{Component, Prefix};
    if !local_cast_path(file) || matches!(file.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..) | Prefix::DeviceNS(_)))
    {
        return false;
    }
    mime(file).is_some() || file.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
        matches!(ext.to_ascii_lowercase().as_str(), "mkv" | "mov" | "avi" | "mpeg" | "mpg" |
            "ts" | "m2ts" | "mts" | "flv" | "wmv" | "asf" | "ogv" | "mka" | "wma")
    })
}
const MAX_COMPAT_BYTES: u64 = 512 * 1024 * 1024;
const COMPAT_MARGIN: u64 = 8 * 1024 * 1024;
const COMPAT_TIME: Duration = Duration::from_secs(8 * 60);

struct CompatibleCopy(PathBuf);
impl Drop for CompatibleCopy {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}

struct ConversionChild(std::process::Child);
impl Drop for ConversionChild {
    fn drop(&mut self) {
        // A stopped/error conversion must not keep the output file busy.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn compatible_copy(
    ffmpeg: &Path, source: &Path, stop: &AtomicBool, budget: Duration,
) -> Result<Option<CompatibleCopy>> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command as Process, Stdio};
    if stop.load(Ordering::Relaxed) { return Ok(None); }
    anyhow::ensure!(ffmpeg.is_absolute() && ffmpeg.is_file(),
        "Install the optional FFmpeg pack to cast a compatible copy.");
    anyhow::ensure!(can_cast_compatible(source) && source.is_absolute()
        && source.metadata().is_ok_and(|m| m.is_file() && m.len() > 0),
        "A compatible copy requires a readable local audio or video file.");
    let ext = source.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    let copy_ext = if mime(source).is_some_and(|m| m.starts_with("audio/"))
        || matches!(ext.as_str(), "mka" | "wma") { "m4a" } else { "mp4" };
    let path = std::env::temp_dir().join(format!("DirectLook-Cast-{}.{copy_ext}", nonce()?));
    // Reserve the exact name before starting the child. An unexpected existing
    // file is left untouched (the nonce is also not reused for the relay).
    drop(std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
        .context("Could not reserve a temporary cast copy.")?);
    let output = CompatibleCopy(path);
    let mut ffmpeg = Process::new(ffmpeg);
    ffmpeg.creation_flags(0x0800_4000); // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
    ffmpeg.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    ffmpeg.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-xerror", "-y",
        "-max_alloc", "268435456",
        "-protocol_whitelist", "file",
        "-format_whitelist", "mov,matroska,avi,mpegts,mpeg,flv,asf,ogg,mp3,wav,flac,aac",
        "-i"]).arg(source)
        .args(["-map", "0:V:0?", "-map", "0:a:0?", "-map_metadata", "-1", "-map_chapters", "-1",
            "-sn", "-dn", "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
            "-vf", "scale=w='min(1920,iw)':h='min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
            "-c:a", "aac", "-ac", "2", "-ar", "48000", "-b:a", "160k",
            "-crf", "23", "-maxrate", "4M", "-bufsize", "8M",
            "-threads", "4", "-filter_threads", "2", "-movflags", "+faststart", "-fs"])
        .arg(MAX_COMPAT_BYTES.to_string()).args(["-f", "mp4"]).arg(&output.0);
    let started = Instant::now();
    let mut child = ConversionChild(ffmpeg.spawn().context("Could not open the optional FFmpeg pack.")?);
    loop {
        if stop.load(Ordering::Relaxed) { return Ok(None); }
        if started.elapsed() >= budget { bail!("The compatible copy took too long to prepare."); }
        if output.0.metadata().is_ok_and(|m| m.len() >= MAX_COMPAT_BYTES - COMPAT_MARGIN) {
            bail!("The compatible copy would exceed the 512 MiB limit.");
        }
        if let Some(result) = child.0.try_wait()? {
            // Re-check after an exit between the poll and the last metadata
            // read: FFmpeg can exit successfully at -fs even on truncated output.
            let len = output.0.metadata().map(|m| m.len()).unwrap_or(0);
            anyhow::ensure!(len < MAX_COMPAT_BYTES - COMPAT_MARGIN,
                "The compatible copy would exceed the 512 MiB limit.");
            anyhow::ensure!(result.success() && len > 0,
                "Could not prepare a compatible cast copy from this media.");
            return Ok(Some(output));
        }
        std::thread::sleep(Duration::from_millis(75));
    }
}

pub(super) fn run_compatible(
    device: Device, path: PathBuf, title: String, position: f64, autoplay: bool,
    ffmpeg: PathBuf, stop: Arc<AtomicBool>, commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
) {
    match compatible_copy(&ffmpeg, &path, &stop, COMPAT_TIME) {
        Ok(Some(copy)) => run(device, copy.0.clone(), title, position, autoplay, stop, commands, events),
        Ok(None) => { stop.store(true, Ordering::Relaxed); let _ = events.send(Event::Finished); }
        Err(err) => {
            let cancelled = stop.swap(true, Ordering::Relaxed);
            let _ = events.send(if cancelled { Event::Finished } else { Event::Failed(err.to_string()) });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Status {
    pub(super) paused: bool,
    pub(super) position: Option<f64>,
    pub(super) duration: Option<f64>,
    pub(super) volume: Option<f64>,
    pub(super) muted: Option<bool>,
    pub(super) can_pause: bool,
    pub(super) can_seek: bool,
    pub(super) can_volume: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Command { Toggle, SeekBy(f64), SeekTo(f64), VolumeBy(f64), ToggleMute }

pub(super) enum Event { Status(Status), Finished, Failed(String) }

/// Worker stops on app shutdown or Stop. No unrelated files are available on the relay.
pub(super) fn run(
    device: Device, path: PathBuf, title: String, position: f64, autoplay: bool,
    stop: Arc<AtomicBool>, commands: mpsc::Receiver<Command>, events: mpsc::Sender<Event>,
) {
    let stopped = Stop(stop.clone());
    let result = session(device, path, title, position, autoplay, stop.clone(), &commands, &events);
    let event = match result {
        Err(error) if !stop.load(Ordering::Relaxed) => Event::Failed(error.to_string()),
        _ => Event::Finished,
    };
    drop(stopped);
    let _ = events.send(event);
}

fn session(
    device: Device, path: PathBuf, title: String, position: f64, autoplay: bool,
    stop: Arc<AtomicBool>, commands: &mpsc::Receiver<Command>, events: &mpsc::Sender<Event>,
) -> Result<()> {
    let content_type = mime(&path).context("This file type cannot be cast directly.")?;
    let file = std::fs::File::open(path).context("Could not open the selected media file.")?;
    let metadata = file.metadata().context("Could not read the selected media file.")?;
    if !metadata.is_file() || metadata.len() == 0 { bail!("No media data available."); }
    let asset = Arc::new(Asset { len: metadata.len(), file: Mutex::new(file) });
    if stop.load(Ordering::Relaxed) { return Ok(()); }
    let mut wire = receiver_wire(device.address)?;
    if stop.load(Ordering::Relaxed) { return Ok(()); }
    let address = serve(asset, wire.sock.local_addr()?.ip(), device.address.into(), content_type, stop.clone())
        .context("Could not start the local media relay.")?;
    drive(&mut wire, &address, content_type, &title, position, autoplay, &stop, commands, events)
}

fn receiver_wire(address: Ipv4Addr) -> Result<StreamOwned<ClientConnection, TcpStream>> {
    let mut wire = connect(address).context("Could not connect to the receiver. Check that it is on the same network.")?;
    wire.sock.set_read_timeout(Some(Duration::from_secs(3)))?;
    wire.conn.complete_io(&mut wire.sock)
        .context("Could not establish a secure connection with the receiver.")?;
    wire.sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    Ok(wire)
}

fn seconds(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| v.is_finite() && *v >= 0.0)
}

fn volume_level(value: &Value) -> Option<f64> {
    seconds(&value["level"]).filter(|v| *v <= 1.)
}

fn usable_id(id: &str) -> bool { !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control) }

/// A device on CEC or with fixed volume can report a level without supporting
/// device volume writes. Keep both the level and its control type.
#[derive(Clone, Copy)]
struct DeviceVolume {
    level: Option<f64>,
    writable: bool,
    muted: Option<bool>,
}

fn receiver_volume(value: &Value, previous: Option<DeviceVolume>) -> Option<DeviceVolume> {
    if !value.is_object() { return previous; }
    Some(DeviceVolume {
        level: volume_level(value).or_else(|| previous.and_then(|prior| prior.level)),
        writable: value["controlType"].as_str().map_or(previous.is_none_or(|prior| prior.writable), |ty| ty != "fixed"),
        muted: value["muted"].as_bool().or_else(|| previous.and_then(|prior| prior.muted)),
    })
}

fn apply_receiver_volume(value: Option<DeviceVolume>, report: &mut Status) {
    report.volume = value.and_then(|volume| volume.level);
    report.muted = value.and_then(|volume| volume.muted);
    report.can_volume = value.is_some_and(|volume| volume.writable);
}

fn emit_status(events: &mpsc::Sender<Event>, status: &mut Option<Status>, value: Status) {
    if *status != Some(value) { let _ = events.send(Event::Status(value)); }
    *status = Some(value);
}

fn drive(
    wire: &mut (impl Read + Write), address: &str, content_type: &str, title: &str,
    position: f64, autoplay: bool, stop: &AtomicBool, commands: &mpsc::Receiver<Command>,
    events: &mpsc::Sender<Event>,
) -> Result<()> {
    let mut input = Incoming::default();
    send(wire, "receiver-0", CONNECTION, json!({"type":"CONNECT","origin":{}}))?;
    send(wire, "receiver-0", RECEIVER, json!({"type":"LAUNCH","appId":RECEIVER_ID,"requestId":1}))?;
    let mut startup_until = Instant::now() + Duration::from_secs(20);
    let mut control_until = Instant::now() + CAST_CONTROL_IDLE;
    let mut media_until = None;
    let mut ping = Instant::now() + Duration::from_secs(4);
    let mut poll = Instant::now();
    let mut app: Option<(String, String)> = None;
    let mut media_session = None;
    let mut media_poll_request = None;
    let mut missing_from_poll = false;
    let mut status: Option<Status> = None;
    let mut requested = None;
    let mut device_volume = None;
    let mut receiver_poll = Instant::now() + Duration::from_secs(3);
    let mut request = 9u64;
    let mut cancel_until = None;
    loop {
        let now = Instant::now();
        if stop.load(Ordering::Relaxed) {
            // If LOAD is already on the wire, a receiver can start after Cancel. Wait
            // briefly for our own session ID; never STOP an unidentified session.
            if media_session.is_some() || app.is_none()
                || now >= *cancel_until.get_or_insert(now + Duration::from_secs(1))
            {
                break;
            }
        }
        let cancelling = cancel_until.is_some();
        if status.is_none() && now >= startup_until {
            bail!("The receiver did not confirm playback. Check the connection and codec support.");
        }
        if now >= control_until {
            bail!("Lost the connection to the receiver.");
        }
        if status.is_some() && media_until.is_some_and(|until| now >= until) {
            bail!("The receiver stopped reporting playback status.");
        }
        if !cancelling && now >= ping {
            send(wire, "receiver-0", HEARTBEAT, json!({"type":"PING"}))?;
            ping = now + Duration::from_secs(4);
        }
        if let (Some((transport, _)), Some(id), Some(mut current)) =
            (&app, media_session, requested.or(status))
        {
            if now >= poll {
                request += 1;
                send(wire, transport, MEDIA, json!({"type":"GET_STATUS","requestId":request,"mediaSessionId":id}))?;
                media_poll_request = Some(request);
                // Keep one poll outstanding long enough for a congested receiver to answer.
                // Retrying later replaces the old request; its late answer is then ignored.
                poll = now + CAST_MEDIA_POLL_RETRY;
            }
            if now >= receiver_poll {
                request += 1;
                send(wire, "receiver-0", RECEIVER, json!({"type":"GET_STATUS","requestId":request}))?;
                receiver_poll = now + Duration::from_secs(8);
            }
            for command in commands.try_iter().take(8) {
                request += 1;
                let (destination, namespace, payload) = match command {
                    Command::Toggle if current.can_pause || current.paused => {
                        let command = if current.paused { "PLAY" } else { "PAUSE" };
                        current.paused = !current.paused;
                        (transport.as_str(), MEDIA, json!({"type":command,"requestId":request,"mediaSessionId":id}))
                    }
                    Command::SeekBy(delta) if current.can_seek && let Some(at) = current.position => {
                        if !delta.is_finite() { continue; }
                        let at = (at + delta).clamp(0., current.duration.unwrap_or(f64::MAX));
                        current.position = Some(at);
                        (transport.as_str(), MEDIA, json!({"type":"SEEK","requestId":request,"mediaSessionId":id,"currentTime":at}))
                    }
                    Command::SeekTo(at) if current.can_seek && at.is_finite() => {
                        let at = at.clamp(0., current.duration.unwrap_or(f64::MAX));
                        current.position = Some(at);
                        (transport.as_str(), MEDIA, json!({"type":"SEEK","requestId":request,"mediaSessionId":id,"currentTime":at}))
                    }
                    Command::ToggleMute if current.can_volume && let Some(muted) = current.muted => {
                        current.muted = Some(!muted);
                        ("receiver-0", RECEIVER, json!({"type":"SET_VOLUME","requestId":request,"volume":{"muted":!muted}}))
                    }
                    Command::VolumeBy(delta) if current.can_volume && let Some(volume) = current.volume => {
                        if !delta.is_finite() { continue; }
                        let level = (volume + delta).clamp(0., 1.);
                        current.volume = Some(level);
                        ("receiver-0", RECEIVER, json!({"type":"SET_VOLUME","requestId":request,"volume":{"level":level}}))
                    }
                    _ => continue,
                };
                send(wire, destination, namespace, payload)?;
                requested = Some(current);
            }
        }
        input.pump(wire)?;
        while let Some((from, channel, msg)) = input.take()? {
            let kind = msg["type"].as_str().unwrap_or_default();
            if channel == HEARTBEAT && matches!(kind, "PING" | "PONG") && from == "receiver-0" {
                if kind == "PING" { send(wire, "receiver-0", HEARTBEAT, json!({"type":"PONG"}))?; }
                control_until = Instant::now() + CAST_CONTROL_IDLE;
            }
            if channel == RECEIVER && from == "receiver-0" {
                if kind == "LAUNCH_ERROR" && msg["requestId"].as_u64() == Some(1) { bail!("Could not launch Chromecast's media receiver."); }
                if kind != "RECEIVER_STATUS" { continue; }
                control_until = Instant::now() + CAST_CONTROL_IDLE;
                if let Some(reported_volume) = receiver_volume(&msg["status"]["volume"], device_volume)
                    && msg["status"]["volume"].is_object()
                {
                    device_volume = Some(reported_volume);
                    if let Some(mut current) = status {
                        apply_receiver_volume(device_volume, &mut current);
                        emit_status(events, &mut status, current);
                        if let Some(pending) = &mut requested {
                            pending.volume = current.volume;
                            pending.muted = current.muted;
                            pending.can_volume = current.can_volume;
                        }
                    }
                }
                let found = msg["status"]["applications"].as_array().and_then(|apps| apps.iter().find_map(|row| {
                    let transport = row["transportId"].as_str()?;
                    let session = row["sessionId"].as_str()?;
                    (row["appId"].as_str()? == RECEIVER_ID && usable_id(transport) && usable_id(session))
                        .then_some((transport, session))
                }));
                if let Some((transport, session_id)) = &app {
                    if msg["status"]["applications"].is_array()
                        && found != Some((transport.as_str(), session_id.as_str()))
                        && status.is_some()
                    {
                        // An app switch ends only our session; never STOP the other app.
                        return Ok(());
                    }
                } else if !stop.load(Ordering::Relaxed)
                    && let Some((transport, session_id)) = found
                    && msg["requestId"].as_u64().is_none_or(|id| id == 0 || id == 1)
                {
                    send(wire, transport, CONNECTION, json!({"type":"CONNECT","origin":{}}))?;
                    send(wire, transport, MEDIA, json!({
                        "type":"LOAD","requestId":2,"sessionId":session_id,"autoplay":autoplay,
                        "currentTime":if position.is_finite() { position.max(0.) } else { 0. },
                        "media":{"contentId":address,"contentType":content_type,"streamType":"BUFFERED",
                                 "metadata":{"metadataType":0,"title":title}}
                    }))?;
                    app = Some((transport.into(), session_id.into()));
                    startup_until = Instant::now() + CAST_STARTUP_LIMIT;
                }
            }
            if channel != MEDIA || app.as_ref().is_none_or(|(id, _)| from != *id) { continue; }
            if matches!(kind, "LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST")
                && msg["requestId"].as_u64().is_none_or(|id| id == 2) && status.is_none()
            {
                bail!("The receiver could not play this file as-is. Try a compatible codec or convert a copy.");
            }
            if kind != "MEDIA_STATUS" { continue; }
            let response_id = msg["requestId"].as_u64();
            if stop.load(Ordering::Relaxed) && media_session.is_none() && response_id != Some(2) { continue; }
            let current_poll = media_poll_request.is_some() && response_id == media_poll_request;
            let rows = msg["status"].as_array();
            if current_poll && rows.is_some() {
                media_poll_request = None;
                poll = Instant::now() + CAST_MEDIA_POLL_INTERVAL;
            }
            let Some(row) = rows.and_then(|rows| rows.iter().find(|row| {
                if let Some(id) = media_session {
                    return row["mediaSessionId"].as_i64() == Some(id)
                        && row["media"]["contentId"].as_str().is_none_or(|loaded| loaded == address);
                }
                // A receiver may have already been playing something before our LOAD.
                match row["media"]["contentId"].as_str() {
                    Some(loaded) => loaded == address,
                    None => msg["requestId"].as_u64() == Some(2),
                }
            })) else {
                // React to an explicit status snapshot for our poll, not to an
                // out-of-order unsolicited broadcast about other media.
                if status.is_some() && rows.is_some() && current_poll {
                    // Some receivers briefly return an empty snapshot while changing state.
                    // Require a second fresh negative snapshot unless a terminal state or app
                    // switch was explicit; duplicate replies cannot count twice.
                    if missing_from_poll { return Ok(()); }
                    missing_from_poll = true;
                }
                continue;
            };
            let Some(id) = row["mediaSessionId"].as_i64().filter(|id| *id > 0) else { continue; };
            media_session = Some(id);
            if stop.load(Ordering::Relaxed) { break; }
            missing_from_poll = false;
            control_until = Instant::now() + CAST_CONTROL_IDLE;
            media_until = Some(control_until);
            match row["playerState"].as_str() {
                Some("IDLE") => match row["idleReason"].as_str() {
                    Some("ERROR") => bail!("Chromecast could not decode this media. Try a compatible codec or convert a copy."),
                    Some("FINISHED" | "INTERRUPTED" | "CANCELLED") => return Ok(()),
                    _ => (),
                },
                Some(state @ ("PLAYING" | "PAUSED")) => {
                    let supported = row["supportedMediaCommands"].as_u64();
                    let mut reported = Status {
                        paused: state == "PAUSED",
                        position: seconds(&row["currentTime"]).or_else(|| status.and_then(|s| s.position)),
                        duration: seconds(&row["media"]["duration"]).or_else(|| status.and_then(|s| s.duration)),
                        volume: None,
                        muted: None,
                        can_pause: supported.map_or(status.is_none_or(|s| s.can_pause), |bits| bits & 1 != 0),
                        can_seek: supported.map_or(status.is_none_or(|s| s.can_seek), |bits| bits & 2 != 0),
                        can_volume: false,
                    };
                    apply_receiver_volume(device_volume, &mut reported);
                    emit_status(events, &mut status, reported);
                    requested = None;
                }
                _ => (),
            }
        }
    }
    if let (Some((transport, _)), Some(id)) = (app, media_session) {
        let _ = send(wire, &transport, MEDIA, json!({"type":"STOP","requestId":request+1,"mediaSessionId":id}));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_preserves_reachable_alternatives_and_discards_withdrawn_or_invalid_entries() {
        use mdns_sd::{ServiceEvent, ServiceInfo};
        const KIND: &str = "_googlecast._tcp.local.";
        let register = |name, host, ipv4, port, label| ServiceEvent::ServiceResolved(
            ServiceInfo::new(KIND, name, host, ipv4, port, &[("fn", label)][..]).unwrap()
        );
        let mut discovery = Discovery::default();
        discovery.event(register("old", "old.local.", "192.168.1.99", 8009, "Old"));
        discovery.event(register("screen", "screen.local.",
            "10.0.0.90,192.168.1.20,8.8.8.8,::1", 8009, "Living room"));
        discovery.event(register("dup", "dup.local.", "192.168.1.20", 8009, "Living room"));
        discovery.event(register("wrong", "wrong.local.", "192.168.1.80", 8008, "Wrong port"));
        discovery.event(ServiceEvent::ServiceRemoved(KIND.into(), format!("OLD.{KIND}")));
        let devices = discovery.devices();
        let found: Vec<_> = devices.iter().map(|d| (d.address.to_string(), d.label.as_str())).collect();
        assert_eq!(found, [("10.0.0.90".into(), "Living room (10.0.0.90)"),
                           ("192.168.1.20".into(), "Living room (192.168.1.20)")]);
    }

    #[test]
    fn manual_receiver_accepts_only_bare_private_ipv4() {
        let manual = manual_device(" 192.168.1.50 ").unwrap();
        assert_eq!(manual.label, "192.168.1.50");
        for input in ["localhost", "127.0.0.1", "8.8.8.8", "100.64.0.1",
                      "192.168.1.50:8009", "http://192.168.1.50", "fe80::1", ""] {
            assert!(manual_device(input).is_err(), "{input}");
        }
        assert!(manual_device("172.28.20.10").is_ok());
        assert!(manual_device("169.254.13.5").is_ok());
    }

    #[test]
    fn cast_v2_framing_and_network_bounds() {
        let mut packet = Vec::new();
        send(&mut packet, "receiver-0", HEARTBEAT, json!({"type":"PING"})).unwrap();
        let mut reader = Incoming(packet[..3].to_vec());
        assert!(reader.take().unwrap().is_none());
        reader.0.extend_from_slice(&packet[3..]);
        assert_eq!(reader.take().unwrap().unwrap(), ("sender-0".into(), HEARTBEAT.into(), json!({"type":"PING"})));
        assert!(reader.take().unwrap().is_none());
        assert!(private_host(Ipv4Addr::new(192, 168, 1, 2)));
        assert!(!private_host(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn loopback_relay_serves_only_its_token_and_byte_range() {
        let local = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let path = std::env::temp_dir().join(format!("directlook-cast-test-{}.bin", nonce().unwrap()));
        std::fs::write(&path, b"0123456789").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let closing = Stop(stop.clone());
        let address = serve(Arc::new(Asset { file: Mutex::new(file), len: 10 }), local, local, "video/mp4", stop).unwrap();
        let (host, token) = address.trim_start_matches("http://").split_once('/').unwrap();
        let get = |token: &str| -> String {
            let mut req = TcpStream::connect(host).unwrap();
            req.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            write!(req, "GET /{token} HTTP/1.1\r\nHost: {host}\r\nRange: bytes=2-6\r\n\r\n").unwrap();
            let mut response = String::new();
            req.read_to_string(&mut response).unwrap();
            response
        };
        let request = |method: &str, headers: &str| -> String {
            let mut peer = TcpStream::connect(host).unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            write!(peer, "{method} /{token} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n").unwrap();
            let mut result = String::new();
            peer.read_to_string(&mut result).unwrap();
            result
        };
        let head = request("HEAD", "Range: BYTES=-4\r\n");
        assert!(head.starts_with("HTTP/1.1 206"));
        assert!(head.contains("Content-Range: bytes 6-9/10"));
        assert!(head.ends_with("\r\n\r\n"));
        let options = request("OPTIONS", "Access-Control-Request-Private-Network: true\r\n");
        assert!(options.contains("Access-Control-Allow-Private-Network: true"));
        assert!(options.ends_with("\r\n\r\n"));
        let invalid = request("GET", "Range: bytes=10-\r\n");
        assert!(invalid.starts_with("HTTP/1.1 416"));
        assert!(invalid.contains("Content-Range: bytes */10"));
        let denied = get("not-the-token");
        assert!(denied.starts_with("HTTP/1.1 404"));
        assert!(!denied.contains("23456"));
        let permitted = get(token);
        assert!(permitted.starts_with("HTTP/1.1 206"));
        assert!(permitted.contains("Content-Range: bytes 2-6/10"));
        assert!(permitted.ends_with("\r\n\r\n23456"));
        drop(closing);
        // File is opened with standard Windows FILE_SHARE_DELETE by std::fs.
        std::fs::remove_file(path).unwrap();
    }

    fn receive(socket: &mut TcpStream) -> (String, Value) {
        let mut len = [0; 4];
        socket.read_exact(&mut len).unwrap();
        let mut bytes = vec![0; u32::from_be_bytes(len) as usize];
        socket.read_exact(&mut bytes).unwrap();
        let (_, ns, payload) = decode(&bytes).unwrap();
        (ns.to_string(), payload)
    }

    fn send_fixture(socket: &mut TcpStream, source: &str, ns: &str, value: Value) {
        let mut bytes = vec![8, 0];
        write_field(&mut bytes, 2, source.as_bytes());
        write_field(&mut bytes, 3, b"sender-0");
        write_field(&mut bytes, 4, ns.as_bytes());
        bytes.extend([40, 0]);
        write_field(&mut bytes, 6, &serde_json::to_vec(&value).unwrap());
        // Deliberately fragment the header across writes.
        let len = (bytes.len() as u32).to_be_bytes();
        socket.write_all(&len[..2]).unwrap();
        socket.write_all(&len[2..]).unwrap();
        socket.write_all(&bytes).unwrap();
    }

    fn launch_fixture(socket: &mut TcpStream) -> Value {
        assert_eq!(receive(socket).1["type"], "CONNECT");
        assert_eq!(receive(socket).1["type"], "LAUNCH");
        send_fixture(socket, "receiver-0", RECEIVER, json!({"type":"RECEIVER_STATUS","requestId":1,"status":{"applications":[
            {"appId":RECEIVER_ID,"transportId":"media-1","sessionId":"session-1"}],
            "volume":{"level":0.8,"controlType":"master","muted":false}}}));
        assert_eq!(receive(socket).1["type"], "CONNECT");
        receive(socket).1
    }

    #[test]
    fn cancelling_an_unconfirmed_load_stops_only_the_confirmed_new_session() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = stop.clone();
        let (_command_out, commands) = mpsc::channel();
        let (event_out, events) = mpsc::channel();
        let client = std::thread::spawn(move || {
            let mut socket = TcpStream::connect(address).unwrap();
            socket.set_read_timeout(Some(Duration::from_millis(40))).unwrap();
            drive(&mut socket, "https://example.org/video.mp4", "video/mp4", "Fixture",
                  0., true, &worker, &commands, &event_out)
        });
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(launch_fixture(&mut socket)["type"], "LOAD");
        stop.store(true, Ordering::Relaxed);
        send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"MEDIA_STATUS","requestId":0,"status":[
            {"mediaSessionId":19,"playerState":"PLAYING","media":{"contentId":"https://example.org/video.mp4"}}
        ]}));
        send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"MEDIA_STATUS","requestId":2,"status":[
            {"mediaSessionId":20,"playerState":"BUFFERING"}
        ]}));
        let (ns, message) = receive(&mut socket);
        assert_eq!(ns, MEDIA);
        assert_eq!(message["type"], "STOP");
        assert_eq!(message["mediaSessionId"], 20);
        assert!(client.join().unwrap().is_ok());
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn full_loopback_handoff_controls_and_stop() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = stop.clone();
        let (send_command, commands) = mpsc::sync_channel(16);
        let (event_out, events) = mpsc::channel();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            drive(&mut stream, "http://127.0.0.1:1234/asset", "video/mp4", "Fixture", 32., false, &worker, &commands, &event_out)
        });
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let load = launch_fixture(&mut socket);
        assert_eq!(load["type"], "LOAD");
        assert_eq!(load["currentTime"], 32.);
        assert_eq!(load["autoplay"], false);
        // An unrelated broadcast must not take over local controls.
        send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"MEDIA_STATUS","requestId":0,"status":[
            {"playerState":"PLAYING","mediaSessionId":7,"media":{"contentId":"http://stale"}}]}));
        send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"MEDIA_STATUS","requestId":2,"status":[
            {"playerState":"PAUSED","mediaSessionId":17,"currentTime":32.,"media":{"duration":60.},
             "volume":{"level":0.8},"supportedMediaCommands":7}]}));
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Status(Status { paused: true, position: Some(32.), duration: Some(60.), .. })
        ));
        send_command.send(Command::Toggle).unwrap();
        send_command.send(Command::SeekBy(50.)).unwrap();
        send_command.send(Command::VolumeBy(0.5)).unwrap();
        send_command.send(Command::SeekTo(3.25)).unwrap();
        send_command.send(Command::ToggleMute).unwrap();
        for (index, (command, detail)) in [("PLAY", None), ("SEEK", Some(60.)), ("SET_VOLUME", None),
            ("SEEK", Some(3.25)), ("SET_VOLUME", None)].into_iter().enumerate() {
            let (_, message) = receive(&mut socket);
            let message = if message["type"] == "GET_STATUS" { receive(&mut socket).1 } else { message };
            assert_eq!(message["type"], command);
            if command == "SET_VOLUME" {
                if index == 2 { assert_eq!(message["volume"]["level"], 1.); }
                else { assert_eq!(message["volume"]["muted"], true); }
                assert!(message.get("mediaSessionId").is_none());
            } else {
                assert_eq!(message["mediaSessionId"], 17);
            }
            if let Some(at) = detail { assert_eq!(message["currentTime"], at); }
        }
        stop.store(true, Ordering::Relaxed);
        let (_, end) = receive(&mut socket);
        assert_eq!(end["type"], "STOP");
        assert_eq!(end["mediaSessionId"], 17);
        assert!(client.join().unwrap().is_ok());
    }

    #[test]
    fn playback_survives_one_missing_poll_but_ends_on_two_fresh_missing_replies() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (_commands_out, commands) = mpsc::channel();
        let (event_out, events) = mpsc::channel();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.set_read_timeout(Some(Duration::from_millis(40))).unwrap();
            drive(&mut stream, "https://example.org/movie.mp4", "video/mp4", "Fixture",
                  0., true, &AtomicBool::new(false), &commands, &event_out)
        });
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
        assert_eq!(launch_fixture(&mut socket)["type"], "LOAD");
        send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"MEDIA_STATUS","requestId":2,"status":[
            {"mediaSessionId":17,"playerState":"PLAYING","currentTime":0.}
        ]}));
        assert!(matches!(events.recv_timeout(Duration::from_secs(2)).unwrap(), Event::Status(_)));
        let mut exchanges = Vec::new();
        for i in 0..4 {
            let id = loop {
                let (ns, msg) = receive(&mut socket);
                if ns == MEDIA && msg["type"] == "GET_STATUS" { break msg["requestId"].as_u64().unwrap(); }
            };
            exchanges.push(id);
            let snapshot = if i == 1 {
                json!([{"mediaSessionId":17,"playerState":"PLAYING","currentTime":3.}])
            } else {
                json!([])
            };
            send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"MEDIA_STATUS","requestId":id,"status":snapshot}));
            if i == 0 {
                send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"MEDIA_STATUS","requestId":id,"status":[]}));
            }
            if i == 1 {
                assert!(matches!(events.recv_timeout(Duration::from_secs(2)).unwrap(),
                    Event::Status(Status { position: Some(3.), .. })));
            }
        }
        assert!(exchanges.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(matches!(events.recv_timeout(Duration::from_secs(2)), Err(mpsc::RecvTimeoutError::Disconnected)));
        assert!(client.join().unwrap().is_ok());
    }

    #[test]
    fn device_volume_is_supported_even_without_stream_volume() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = stop.clone();
        let (send_command, commands) = mpsc::channel();
        let (event_out, events) = mpsc::channel();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            drive(&mut stream, "http://127.0.0.1/asset", "video/mp4", "Fixture",
                0., true, &worker, &commands, &event_out)
        });
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let _ = launch_fixture(&mut socket);
        send_fixture(&mut socket, "receiver-0", RECEIVER, json!({
            "type":"RECEIVER_STATUS","status":{"applications":[
                {"appId":RECEIVER_ID,"transportId":"media-1","sessionId":"session-1"}],
                "volume":{"level":0.35,"controlType":"master"}}}));
        // A superficially valid reply for a different URL cannot claim playback.
        send_fixture(&mut socket, "media-1", MEDIA, json!({
            "type":"MEDIA_STATUS","requestId":2,"status":[
                {"playerState":"PLAYING","mediaSessionId":7,"media":{"contentId":"http://old"}}]}));
        send_fixture(&mut socket, "media-1", MEDIA, json!({
            "type":"MEDIA_STATUS","requestId":2,"status":[
                {"playerState":"PLAYING","mediaSessionId":17,"currentTime":4.,"supportedMediaCommands":3}]}));
        assert!(matches!(events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Status(Status { position: Some(4.), volume: Some(0.35), can_volume: true, .. })));
        send_command.send(Command::VolumeBy(0.05)).unwrap();
        send_command.send(Command::VolumeBy(0.05)).unwrap();
        for expected in [0.4, 0.45] {
            let (namespace, message) = loop {
                let pair = receive(&mut socket);
                if pair.1["type"] != "GET_STATUS" { break pair; }
            };
            assert_eq!(namespace, RECEIVER);
            assert_eq!(message["type"], "SET_VOLUME");
            assert!(message.get("mediaSessionId").is_none());
            assert!((message["volume"]["level"].as_f64().unwrap() - expected).abs() < 1e-12);
        }
        // Hardware that reports a fixed output must not show writable controls.
        send_fixture(&mut socket, "receiver-0", RECEIVER, json!({
            "type":"RECEIVER_STATUS","status":{"volume":{"level":0.45,"controlType":"fixed"}}}));
        assert!(matches!(events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Status(Status { volume: Some(0.45), can_volume: false, .. })));
        // A receiver status without an applications field is not an app switch.
        assert!(!client.is_finished());
        stop.store(true, Ordering::Relaxed);
        let (_, end) = receive(&mut socket);
        assert_eq!(end["type"], "STOP");
        assert_eq!(end["mediaSessionId"], 17);
        assert!(client.join().unwrap().is_ok());
    }

    #[test]
    fn rejected_load_never_claims_remote_playback() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (_send_command, commands) = mpsc::sync_channel(16);
        let (event_out, events) = mpsc::channel();
        let client = std::thread::spawn(move || {
            let mut socket = TcpStream::connect(address).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            drive(&mut socket, "http://127.0.0.1:1234/asset", "video/mp4", "Fixture", 0., true,
                &AtomicBool::new(false), &commands, &event_out)
        });
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(launch_fixture(&mut socket)["type"], "LOAD");
        send_fixture(&mut socket, "media-1", MEDIA, json!({"type":"LOAD_FAILED","requestId":2}));
        assert!(client.join().unwrap().unwrap_err().to_string().contains("as-is"));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn public_url_cast_accepts_only_direct_uncredentialed_https() {
        use crate::look::stream::network_path;
        for (url, mime) in [("https://media.example.com/a.mp4", "video/mp4"),
            ("https://a.example.com:443/a%20b.MP3", "audio/mpeg")] {
            let path = network_path(url).unwrap();
            let (target, _, actual_mime) = remote_source(&path).unwrap();
            assert_eq!(target, url);
            assert_eq!(actual_mime, mime);
        }
        for url in ["http://media.example.com/a.mp4", "https://a.example.com:444/a.mp4",
            "https://a.example.com/a.mp4?token=x", "https://127.0.0.1/a.mp4",
            "https://0x7f.0.0.1/a.mp4", "https://localhost/a.mp4", "https://printer.local/a.mp4",
            "https://r.home.arpa/a.mp4", "https://a.example.com/page.html", "https://a.example.com/a.m3u8"] {
            assert!(!can_cast_network(&network_path(url).unwrap()), "{url}");
        }
        for address in ["127.0.0.1","100.64.1.5","10.0.13.7","192.168.1.1","169.254.169.254",
            "224.0.0.1","192.0.2.4","::1","::ffff:10.0.0.1","fd00::25","fe80::5","2001:db8::5","2002::42"] {
            assert!(!public_dns_address(address.parse().unwrap()), "{address}");
        }
        for address in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public_dns_address(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn compatibility_conversion_requires_local_regular_media() {
        assert!(can_cast_compatible(Path::new(r"C:\Videos\movie.mkv")));
        assert!(can_cast_compatible(Path::new(r"C:\Music\album.flac")));
        for path in [r"\\nas\videos\movie.mkv", "https://example.com/video.mp4",
            r"C:\Videos\links.m3u8", r"C:\Videos\concat.txt"] {
            assert!(!can_cast_compatible(Path::new(path)), "{path}");
        }
        assert!(compatible_copy(Path::new(""), Path::new(""), &AtomicBool::new(true),
            Duration::ZERO).unwrap().is_none());
    }

    #[test]
    #[ignore = "Needs an explicitly selected local FFmpeg and private generated fixtures."]
    fn optional_ffmpeg_writes_a_compatible_temp_copy_and_cleans_up() {
        let path = |key| PathBuf::from(std::env::var_os(key).expect("fixture path"));
        let ffmpeg = path("DIRECTLOOK_CAST_QA_FFMPEG");
        let stop = AtomicBool::new(false);
        for (fixture, expected) in [("DIRECTLOOK_CAST_QA_VIDEO", "mp4"),
            ("DIRECTLOOK_CAST_QA_AUDIO", "m4a")] {
            let source = path(fixture);
            let original = std::fs::read(&source).unwrap();
            let output = compatible_copy(&ffmpeg, &source, &stop, Duration::from_secs(20))
                .unwrap().unwrap();
            let output_path = output.0.clone();
            assert_eq!(output_path.extension().unwrap(), expected);
            let bytes = std::fs::read(&output_path).unwrap();
            assert_eq!(&bytes[4..8], b"ftyp");
            let moov = bytes.windows(4).position(|x| x == b"moov").unwrap();
            let mdat = bytes.windows(4).position(|x| x == b"mdat").unwrap();
            assert!(moov < mdat, "receiver should get the MP4 index first");
            if expected == "mp4" { assert!(bytes.windows(4).any(|x| x == b"avc1")); }
            assert!(bytes.windows(4).any(|x| x == b"mp4a"));
            drop(output);
            assert!(!output_path.exists());
            assert_eq!(std::fs::read(&source).unwrap(), original);
            assert!(compatible_copy(&ffmpeg, &source, &stop, Duration::ZERO).is_err());
        }
    }

    #[test]
    fn http_range_is_bounded() {
        for (value, expected) in [
            (None, Some((0, 99))), (Some("bytes=7-12"), Some((7, 12))),
            (Some("bytes=7-"), Some((7, 99))), (Some("bytes=-7"), Some((93, 99))),
            (Some("bytes=-150"), Some((0, 99))), (Some("bytes=-0"), None),
            (Some("bytes=100-"), None), (Some("bytes=0-3,5-7"), None),
        ] {
            assert_eq!(range(value, 100), expected);
        }
    }
}
