//! Settings › Network › DNS: DNS-over-HTTPS (RFC 8484) resolution.
//!
//! When enabled, ytm-rs resolves hostnames through the chosen DoH provider instead of
//! the OS resolver: HTTP clients (`reqwest`), Listen together's WebSocket, and (via
//! `proxy`'s loopback CONNECT relay) the sign-in webview windows and `yt-dlp`.
//!
//! Presets carry bootstrap IP addresses so reaching the DoH server itself never depends
//! on the system resolver. The setting is read once at launch; a change applies after a
//! restart, and the Network page's connection test tries the selected setting before
//! restarting.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};

/// DNS wire-format constants (RFC 1035 / RFC 8484).
const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;
const CLASS_IN: u16 = 1;
const DOH_MIME: &str = "application/dns-message";

/// TTL bounds and cache cap so memory stays small over long sessions.
const MIN_TTL: u64 = 30;
const MAX_TTL: u64 = 3600;
const DEFAULT_TTL: u64 = 300;
const MAX_CACHE_ENTRIES: usize = 512;

/// Timeouts for a single DoH lookup.
const DOH_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DOH_TIMEOUT: Duration = Duration::from_secs(8);

const CLOUDFLARE_URL: &str = "https://cloudflare-dns.com/dns-query";
const CLOUDFLARE_BOOTSTRAP: &[IpAddr] = &[
    IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
    IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1)),
    IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
    IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1001)),
];

const GOOGLE_URL: &str = "https://dns.google/dns-query";
const GOOGLE_BOOTSTRAP: &[IpAddr] = &[
    IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
    IpAddr::V4(Ipv4Addr::new(8, 8, 4, 4)),
    IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888)),
    IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8844)),
];

const QUAD9_URL: &str = "https://dns.quad9.net/dns-query";
const QUAD9_BOOTSTRAP: &[IpAddr] = &[
    IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)),
    IpAddr::V4(Ipv4Addr::new(149, 112, 112, 112)),
    IpAddr::V6(Ipv6Addr::new(0x2620, 0x00fe, 0, 0, 0, 0, 0, 0x00fe)),
    IpAddr::V6(Ipv6Addr::new(0x2620, 0x00fe, 0, 0, 0, 0, 0, 0x0009)),
];

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Setting {
    #[default]
    System,
    Cloudflare,
    Google,
    Quad9,
    Custom(String),
}

impl Setting {
    pub fn label(&self) -> &'static str {
        match self {
            Setting::System => crate::tr!("settings-dns-system"),
            Setting::Cloudflare => crate::tr!("settings-dns-cloudflare"),
            Setting::Google => crate::tr!("settings-dns-google"),
            Setting::Quad9 => crate::tr!("settings-dns-quad9"),
            Setting::Custom(_) => crate::tr!("settings-custom"),
        }
    }

    /// All choices shown in Settings › Network › DNS.
    pub fn choices() -> [Setting; 5] {
        [
            Setting::System,
            Setting::Cloudflare,
            Setting::Google,
            Setting::Quad9,
            Setting::Custom(String::new()),
        ]
    }

    /// The DoH endpoint this setting uses, or `None` for the OS resolver.
    pub fn endpoint(&self) -> Option<Endpoint> {
        match self {
            Setting::System => None,
            Setting::Cloudflare => Some(Endpoint {
                url: url::Url::parse(CLOUDFLARE_URL).expect("valid preset DoH URL"),
                bootstrap: CLOUDFLARE_BOOTSTRAP,
            }),
            Setting::Google => Some(Endpoint {
                url: url::Url::parse(GOOGLE_URL).expect("valid preset DoH URL"),
                bootstrap: GOOGLE_BOOTSTRAP,
            }),
            Setting::Quad9 => Some(Endpoint {
                url: url::Url::parse(QUAD9_URL).expect("valid preset DoH URL"),
                bootstrap: QUAD9_BOOTSTRAP,
            }),
            Setting::Custom(u) => parse(u).ok().map(|url| Endpoint { url, bootstrap: &[] }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub url: url::Url,
    pub bootstrap: &'static [IpAddr],
}

static ACTIVE: OnceLock<Setting> = OnceLock::new();
static RESOLVER: OnceLock<Option<Resolver>> = OnceLock::new();

/// Read the DNS setting once at launch. Call before `proxy::init` so HTTP clients pick it up.
pub fn init(data_dir: &Path) {
    let s = load(data_dir);
    if let Some(ep) = s.endpoint() {
        log::info!("dns: DoH ({})", ep.url);
    }
    let _ = ACTIVE.set(s);
}

/// The setting in effect for this run.
pub fn active() -> &'static Setting {
    ACTIVE.get_or_init(Setting::default)
}

/// Whether this run uses a custom DoH resolver instead of the OS resolver.
pub fn in_use() -> bool {
    active().endpoint().is_some()
}

/// The shared DoH resolver for this run, or `None` when using system DNS.
pub fn resolver() -> Option<Resolver> {
    RESOLVER
        .get_or_init(|| {
            let ep = active().endpoint()?;
            match Resolver::new(ep) {
                Ok(r) => Some(r),
                Err(e) => {
                    log::warn!("dns: couldn't build DoH resolver, falling back to system DNS: {e:#}");
                    None
                }
            }
        })
        .clone()
}

/// Build a one-off resolver for `s` (used by the Settings › Network connection test).
pub fn resolver_for(s: &Setting) -> anyhow::Result<Option<Resolver>> {
    if let Setting::Custom(u) = s {
        parse(u)?;
    }
    let Some(ep) = s.endpoint() else {
        return Ok(None);
    };
    Ok(Some(Resolver::new(ep)?))
}

pub fn load(data_dir: &Path) -> Setting {
    let text = std::fs::read_to_string(data_dir.join("dns")).unwrap_or_default();
    let mut lines = text.lines();
    match lines.next().unwrap_or_default().trim() {
        "cloudflare" => Setting::Cloudflare,
        "google" => Setting::Google,
        "quad9" => Setting::Quad9,
        "custom" => {
            let url = lines.next().unwrap_or_default().trim();
            if parse(url).is_ok() {
                Setting::Custom(url.to_owned())
            } else {
                Setting::System
            }
        }
        _ => Setting::System,
    }
}

pub fn save(data_dir: &Path, s: &Setting) -> anyhow::Result<()> {
    let content = match s {
        Setting::System => "system".to_owned(),
        Setting::Cloudflare => "cloudflare".to_owned(),
        Setting::Google => "google".to_owned(),
        Setting::Quad9 => "quad9".to_owned(),
        Setting::Custom(u) => {
            let u = u.trim();
            parse(u)?;
            format!("custom\n{u}")
        }
    };
    std::fs::write(data_dir.join("dns"), content)?;
    Ok(())
}

/// Check a custom DoH URL: must be `https://` with a host and no embedded credentials.
pub fn parse(s: &str) -> anyhow::Result<url::Url> {
    let s = s.trim();
    anyhow::ensure!(!s.is_empty(), BadAddress::NotOne);
    let u = url::Url::parse(s).map_err(|_| BadAddress::NotOne)?;
    anyhow::ensure!(u.scheme() == "https", BadAddress::Scheme);
    anyhow::ensure!(u.host_str().is_some_and(|h| !h.is_empty()), BadAddress::NoHost);
    anyhow::ensure!(u.username().is_empty() && u.password().is_none(), BadAddress::NotOne);
    Ok(u)
}

/// Why a custom DoH address is invalid, formatted in the active language only when shown.
#[derive(Debug, PartialEq)]
pub enum BadAddress {
    NotOne,
    Scheme,
    NoHost,
}

impl std::fmt::Display for BadAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotOne => crate::tr!("settings-dns-not-an-address"),
            Self::Scheme => crate::tr!("settings-dns-scheme"),
            Self::NoHost => crate::tr!("settings-dns-no-host"),
        })
    }
}

impl std::error::Error for BadAddress {}

struct CacheEntry {
    ips: Vec<IpAddr>,
    expires: Instant,
}

struct Inner {
    endpoint: Endpoint,
    http: reqwest::Client,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

/// A DNS-over-HTTPS resolver with an in-memory TTL cache. Cheaply cloneable.
#[derive(Clone)]
pub struct Resolver(Arc<Inner>);

impl Resolver {
    pub fn new(endpoint: Endpoint) -> anyhow::Result<Self> {
        let mut b = crate::proxy::tls(reqwest::Client::builder())
            .no_proxy()
            .connect_timeout(DOH_CONNECT_TIMEOUT)
            .timeout(DOH_TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(60));
        if !endpoint.bootstrap.is_empty()
            && let Some(host) = endpoint.url.host_str()
        {
            let port = endpoint.url.port_or_known_default().unwrap_or(443);
            let addrs: Vec<SocketAddr> = endpoint.bootstrap.iter().map(|&ip| SocketAddr::new(ip, port)).collect();
            b = b.resolve_to_addrs(host, &addrs);
        }
        let http = b.build().context("building DoH HTTP client")?;
        Ok(Self(Arc::new(Inner {
            endpoint,
            http,
            cache: Mutex::new(HashMap::new()),
        })))
    }

    /// Resolve `host` to one or more IP addresses (IPv4 first, then IPv6).
    pub async fn lookup(&self, host: &str) -> anyhow::Result<Vec<IpAddr>> {
        let clean = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty() {
            bail!("empty hostname");
        }
        if let Ok(ip) = clean.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }
        if clean == "localhost" {
            return Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)]);
        }
        // Local-network names (mDNS / AirPlay) can only be answered locally.
        if clean.ends_with(".local") {
            let addrs: Vec<IpAddr> = tokio::net::lookup_host((clean.as_str(), 0)).await?.map(|a| a.ip()).collect();
            ensure!(!addrs.is_empty(), "no local addresses found for {clean}");
            return Ok(addrs);
        }

        let now = Instant::now();
        if let Some(ips) = self.cached(&clean, now) {
            return Ok(ips);
        }

        let (v4, v6) = tokio::join!(self.query(&clean, TYPE_A), self.query(&clean, TYPE_AAAA));
        let mut ips = Vec::new();
        let mut ttl = MAX_TTL;
        let mut had_ok = false;
        let mut first_err = None;

        for (kind, res) in [("A", v4), ("AAAA", v6)] {
            match res {
                Ok((addrs, t)) => {
                    had_ok = true;
                    if !addrs.is_empty() {
                        ttl = ttl.min(t);
                        ips.extend(addrs);
                    }
                }
                Err(e) => {
                    log::debug!("dns: {kind} lookup for {clean} failed: {e:#}");
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }

        if ips.is_empty() {
            if !had_ok && let Some(e) = first_err {
                return Err(e);
            }
            bail!("no DNS records found for {clean}");
        }

        let ttl = ttl.clamp(MIN_TTL, MAX_TTL);
        self.insert_cache(clean, ips.clone(), now + Duration::from_secs(ttl));
        Ok(ips)
    }

    fn cached(&self, host: &str, now: Instant) -> Option<Vec<IpAddr>> {
        let guard = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(host).filter(|e| e.expires > now).map(|e| e.ips.clone())
    }

    fn insert_cache(&self, host: String, ips: Vec<IpAddr>, expires: Instant) {
        let mut guard = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if guard.len() >= MAX_CACHE_ENTRIES {
            guard.retain(|_, v| v.expires > now);
            if guard.len() >= MAX_CACHE_ENTRIES
                && let Some(oldest) = guard.iter().min_by_key(|(_, v)| v.expires).map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        guard.insert(host, CacheEntry { ips, expires });
    }

    async fn query(&self, host: &str, qtype: u16) -> anyhow::Result<(Vec<IpAddr>, u64)> {
        let wire = encode_query(host, qtype)?;
        let resp = self
            .0
            .http
            .post(self.0.endpoint.url.clone())
            .header(reqwest::header::CONTENT_TYPE, DOH_MIME)
            .header(reqwest::header::ACCEPT, DOH_MIME)
            .body(wire)
            .send()
            .await
            .context("DoH request failed")?
            .error_for_status()
            .context("DoH server returned an HTTP error")?;
        let bytes = resp.bytes().await.context("reading DoH response")?;
        decode_response(&bytes)
    }
}

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let resolver = self.clone();
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let ips = resolver.lookup(&host).await.map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
            let addrs: reqwest::dns::Addrs = Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

/// Encode a single-question RFC 1035 DNS query for `(host, qtype)`.
fn encode_query(host: &str, qtype: u16) -> anyhow::Result<Vec<u8>> {
    let host = host.trim_end_matches('.');
    ensure!(!host.is_empty(), "empty hostname");
    // 12-byte header + labels + root NUL + QTYPE(2) + QCLASS(2).
    let mut out = Vec::with_capacity(12 + host.len() + 6);
    // ID = 0 (recommended by RFC 8484 §4.1), Flags = 0x0100 (RD = 1), QDCOUNT = 1.
    out.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    let name_start = out.len();
    for label in host.split('.') {
        let b = label.as_bytes();
        ensure!(!b.is_empty() && b.len() <= 63, "invalid DNS label in {host:?}");
        ensure!(b.is_ascii(), "non-ASCII DNS label in {host:?}");
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    }
    out.push(0x00);
    ensure!(out.len() - name_start <= 255, "DNS name too long: {host:?}");
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&CLASS_IN.to_be_bytes());
    Ok(out)
}

/// Skip a DNS name starting at `off`, supporting RFC 1035 compression pointers.
fn skip_name(buf: &[u8], mut off: usize) -> anyhow::Result<usize> {
    for _ in 0..128 {
        let len = *buf.get(off).ok_or_else(|| anyhow!("truncated DNS name"))?;
        if len == 0 {
            return Ok(off + 1);
        }
        match len & 0xC0 {
            0x00 => {
                off = off.checked_add(1 + len as usize).ok_or_else(|| anyhow!("DNS name overflow"))?;
                ensure!(off <= buf.len(), "truncated DNS label");
            }
            0xC0 => {
                ensure!(off + 2 <= buf.len(), "truncated DNS compression pointer");
                return Ok(off + 2);
            }
            _ => bail!("invalid DNS label tag 0x{len:02x}"),
        }
    }
    bail!("DNS name exceeded maximum label count")
}

/// Decode an RFC 1035 DNS wire-format response, returning `(addresses, min_ttl_secs)`.
fn decode_response(buf: &[u8]) -> anyhow::Result<(Vec<IpAddr>, u64)> {
    ensure!(buf.len() >= 12, "truncated DNS header");
    ensure!((buf[2] & 0x80) != 0, "DNS message is not a response");
    let rcode = buf[3] & 0x0F;
    if rcode == 3 {
        // NXDOMAIN: valid negative answer, no addresses.
        return Ok((Vec::new(), MIN_TTL));
    }
    ensure!(rcode == 0, "DNS server returned error code {rcode}");
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]) as usize;

    let mut off = 12;
    for _ in 0..qdcount {
        off = skip_name(buf, off)?;
        ensure!(off + 4 <= buf.len(), "truncated DNS question");
        off += 4;
    }

    let mut ips = Vec::new();
    let mut min_ttl: Option<u64> = None;

    for _ in 0..ancount {
        off = skip_name(buf, off)?;
        ensure!(off + 10 <= buf.len(), "truncated DNS answer header");
        let rtype = u16::from_be_bytes([buf[off], buf[off + 1]]);
        let rclass = u16::from_be_bytes([buf[off + 2], buf[off + 3]]);
        let ttl = u32::from_be_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]) as u64;
        let rdlen = u16::from_be_bytes([buf[off + 8], buf[off + 9]]) as usize;
        off += 10;
        ensure!(off + rdlen <= buf.len(), "truncated DNS answer data");
        let rdata = &buf[off..off + rdlen];
        off += rdlen;

        if rclass == CLASS_IN {
            match (rtype, rdata.len()) {
                (TYPE_A, 4) => {
                    ips.push(IpAddr::V4(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])));
                    min_ttl = Some(min_ttl.map_or(ttl, |m| m.min(ttl)));
                }
                (TYPE_AAAA, 16) => {
                    let octets: [u8; 16] = rdata.try_into().expect("checked 16 bytes");
                    ips.push(IpAddr::V6(Ipv6Addr::from(octets)));
                    min_ttl = Some(min_ttl.map_or(ttl, |m| m.min(ttl)));
                }
                _ => {}
            }
        }
    }

    Ok((ips, min_ttl.unwrap_or(DEFAULT_TTL)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_doh_urls() {
        assert_eq!(parse("https://1.1.1.1/dns-query").unwrap().as_str(), "https://1.1.1.1/dns-query");
        assert_eq!(parse("  https://dns.google/dns-query  ").unwrap().as_str(), "https://dns.google/dns-query");
        assert_eq!(parse("").unwrap_err().downcast::<BadAddress>().unwrap(), BadAddress::NotOne);
        assert_eq!(parse("http://1.1.1.1/dns-query").unwrap_err().downcast::<BadAddress>().unwrap(), BadAddress::Scheme);
        assert_eq!(parse("1.1.1.1").unwrap_err().downcast::<BadAddress>().unwrap(), BadAddress::NotOne);
        assert_eq!(parse("https://user:pass@dns.example.com/dns-query").unwrap_err().downcast::<BadAddress>().unwrap(), BadAddress::NotOne);
    }

    #[test]
    fn encodes_a_and_aaaa_queries() {
        let q = encode_query("music.youtube.com", TYPE_A).unwrap();
        // Header (12) + "\x05music\x07youtube\x03com\x00" (19) + QTYPE(2) + QCLASS(2) = 35
        assert_eq!(q.len(), 35);
        assert_eq!(&q[0..12], &[0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&q[12..31], b"\x05music\x07youtube\x03com\x00");
        assert_eq!(&q[31..35], &[0, 1, 0, 1]);

        let q6 = encode_query("music.youtube.com.", TYPE_AAAA).unwrap();
        assert_eq!(&q6[31..35], &[0, 28, 0, 1]);

        assert!(encode_query("", TYPE_A).is_err());
        assert!(encode_query("a..b", TYPE_A).is_err());
    }

    #[test]
    fn decodes_a_aaaa_cname_and_nxdomain() {
        // Response with 1 question ("example.com") and 3 answers: CNAME (skipped), A, AAAA.
        let mut resp = vec![
            0x00, 0x00, // ID
            0x81, 0x80, // QR=1, RD=1, RA=1, RCODE=0
            0x00, 0x01, // QDCOUNT=1
            0x00, 0x03, // ANCOUNT=3
            0x00, 0x00, // NSCOUNT=0
            0x00, 0x00, // ARCOUNT=0
        ];
        // Question: example.com A IN
        resp.extend_from_slice(b"\x07example\x03com\x00\x00\x01\x00\x01");
        // Answer 1: pointer to offset 12, CNAME (type 5), IN, TTL 600, rdata "\x01a\xC0\x0C"
        resp.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x05, 0x00, 0x01, 0x00, 0x00, 0x02, 0x58, 0x00, 0x04, 0x01, b'a', 0xC0, 0x0C]);
        // Answer 2: pointer, A (type 1), IN, TTL 120, 93.184.216.34
        resp.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x78, 0x00, 0x04, 93, 184, 216, 34]);
        // Answer 3: pointer, AAAA (type 28), IN, TTL 90, 2606:2800:220:1:248:1893:25c8:1946
        let v6 = Ipv6Addr::new(0x2606, 0x2800, 0x0220, 0x0001, 0x0248, 0x1893, 0x25c8, 0x1946);
        resp.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x1C, 0x00, 0x01, 0x00, 0x00, 0x00, 0x5A, 0x00, 0x10]);
        resp.extend_from_slice(&v6.octets());

        let (ips, ttl) = decode_response(&resp).unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), IpAddr::V6(v6)]);
        assert_eq!(ttl, 90);

        // NXDOMAIN (RCODE = 3) returns empty without error.
        let nx = [0x00, 0x00, 0x81, 0x83, 0, 0, 0, 0, 0, 0, 0, 0];
        let (ips, _) = decode_response(&nx).unwrap();
        assert!(ips.is_empty());

        // SERVFAIL (RCODE = 2) returns an error.
        let sf = [0x00, 0x00, 0x81, 0x82, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(decode_response(&sf).is_err());
    }

    #[test]
    fn saves_and_loads_settings() {
        let dir = std::env::temp_dir().join(format!("ytm-rs-dns-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(load(&dir), Setting::System);
        for s in [
            Setting::Cloudflare,
            Setting::Google,
            Setting::Quad9,
            Setting::Custom("https://1.1.1.1/dns-query".into()),
            Setting::System,
        ] {
            save(&dir, &s).unwrap();
            assert_eq!(load(&dir), s);
        }
        assert!(save(&dir, &Setting::Custom("http://insecure/dns-query".into())).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resolver_handles_ip_literals_and_localhost_without_network() {
        let r = Resolver::new(Setting::Cloudflare.endpoint().unwrap()).unwrap();
        assert_eq!(r.lookup("127.0.0.1").await.unwrap(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        assert_eq!(r.lookup("[::1]").await.unwrap(), vec![IpAddr::V6(Ipv6Addr::LOCALHOST)]);
        assert_eq!(
            r.lookup("localhost").await.unwrap(),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)]
        );
    }

    #[tokio::test]
    async fn resolver_queries_doh_and_caches_results() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().await.unwrap();
                server_hits.fetch_add(1, Ordering::SeqCst);
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&req[..pos]);
                        let cl: usize = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
                            .unwrap_or(0);
                        if req.len() >= pos + 4 + cl {
                            let body = &req[pos + 4..pos + 4 + cl];
                            let qtype = u16::from_be_bytes([body[body.len() - 4], body[body.len() - 3]]);
                            let mut wire = vec![0, 0, 0x81, 0x80, 0, 1, 0, if qtype == TYPE_A { 1 } else { 0 }, 0, 0, 0, 0];
                            wire.extend_from_slice(&body[12..]);
                            if qtype == TYPE_A {
                                wire.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 203, 0, 113, 7]);
                            }
                            let reply = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/dns-message\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                wire.len()
                            );
                            s.write_all(reply.as_bytes()).await.unwrap();
                            s.write_all(&wire).await.unwrap();
                            break;
                        }
                    }
                }
            }
        });

        let ep = Endpoint {
            url: url::Url::parse(&format!("http://{addr}/dns-query")).unwrap(),
            bootstrap: &[],
        };
        let r = Resolver::new(ep).unwrap();
        let ips = r.lookup("music.youtube.test").await.unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7))]);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // Second lookup comes from the TTL cache without hitting the server again.
        let cached = r.lookup("music.youtube.test").await.unwrap();
        assert_eq!(cached, ips);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        server.await.unwrap();
    }
}
