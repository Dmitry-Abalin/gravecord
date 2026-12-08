//! Global proxy configuration, SOCKS5/HTTP URL builders, and connectivity testing.
//!
//! Supports `SOCKS5` (`socks5h://` with remote DNS resolution and `UDP ASSOCIATE` for voice/streams) and `HTTP`
//! (`http://` for TCP only). When `fallback_to_direct` is enabled, unreachable proxies fall back to a direct
//! connection so tools like Zapret continue to work seamlessly.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyScheme {
    #[default]
    Socks5,
    Http,
}

impl ProxyScheme {
    pub fn label(self) -> &'static str {
        match self {
            Self::Socks5 => "SOCKS5",
            Self::Http => "HTTP",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    /// When enabled, if the proxy is unreachable or times out, fall back to a direct connection
    /// (useful when Zapret or a direct route is available).
    pub fallback_to_direct: bool,
    pub connect_timeout_ms: u64,
    pub reconnect_interval_ms: u64,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            scheme: ProxyScheme::Socks5,
            host: "127.0.0.1".to_owned(),
            port: 1080,
            username: String::new(),
            password: String::new(),
            fallback_to_direct: true,
            connect_timeout_ms: 5000,
            reconnect_interval_ms: 3000,
        }
    }
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("enabled", &self.enabled)
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field(
                "password",
                &if self.password.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("fallback_to_direct", &self.fallback_to_direct)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("reconnect_interval_ms", &self.reconnect_interval_ms)
            .finish()
    }
}

fn percent_encode_userinfo(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if safe {
            out.push(*byte as char);
        } else {
            out.push('%');
            let hi = (byte >> 4) & 0x0f;
            let lo = byte & 0x0f;
            out.push(char::from_digit(u32::from(hi), 16).unwrap_or('0').to_ascii_uppercase());
            out.push(char::from_digit(u32::from(lo), 16).unwrap_or('0').to_ascii_uppercase());
        }
    }
    out
}

fn format_host(host: &str) -> String {
    let trimmed = host.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        trimmed.to_owned()
    } else if trimmed.parse::<Ipv6Addr>().is_ok() {
        format!("[{trimmed}]")
    } else {
        trimmed.to_owned()
    }
}

impl ProxyConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        if self.host.trim().is_empty() {
            return Err("Proxy host must not be empty");
        }
        if self.port == 0 {
            return Err("Proxy port must be between 1 and 65535");
        }
        if self.connect_timeout_ms < 500 {
            return Err("Connect timeout must be at least 500 ms");
        }
        if self.reconnect_interval_ms < 500 {
            return Err("Reconnect interval must be at least 500 ms");
        }
        Ok(())
    }

    pub fn connect_timeout(&self) -> Duration {
        Duration::from_millis(self.connect_timeout_ms.clamp(500, 60_000))
    }

    pub fn reconnect_interval(&self) -> Duration {
        Duration::from_millis(self.reconnect_interval_ms.clamp(500, 60_000))
    }

    /// Returns the proxy URL (`socks5h://...` or `http://...`) when enabled and valid.
    pub fn proxy_url(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let host = self.host.trim();
        if host.is_empty() || self.port == 0 {
            return None;
        }
        let scheme = match self.scheme {
            // `socks5h` performs DNS resolution on the proxy side.
            ProxyScheme::Socks5 => "socks5h",
            ProxyScheme::Http => "http",
        };
        let host_fmt = format_host(host);
        if self.username.is_empty() && self.password.is_empty() {
            Some(format!("{scheme}://{host_fmt}:{}", self.port))
        } else {
            let user = percent_encode_userinfo(&self.username);
            let pass = percent_encode_userinfo(&self.password);
            Some(format!("{scheme}://{user}:{pass}@{host_fmt}:{}", self.port))
        }
    }

    pub fn wreq_proxy(&self) -> Option<wreq::Proxy> {
        let url = self.proxy_url()?;
        let proxy = wreq::Proxy::all(&url).ok()?;
        Some(proxy.no_proxy(wreq::NoProxy::from_string("localhost,127.0.0.1,::1")))
    }

    pub fn reqwest_proxy(&self) -> Option<reqwest::Proxy> {
        let url = self.proxy_url()?;
        let proxy = reqwest::Proxy::all(&url).ok()?;
        Some(proxy.no_proxy(reqwest::NoProxy::from_string("localhost,127.0.0.1,::1")))
    }

    pub fn summary(&self) -> String {
        if !self.enabled {
            "Direct".to_owned()
        } else {
            format!("{} {}:{}", self.scheme.label(), self.host.trim(), self.port)
        }
    }
}

static CONFIG: OnceLock<RwLock<ProxyConfig>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn config_lock() -> &'static RwLock<ProxyConfig> {
    CONFIG.get_or_init(|| RwLock::new(ProxyConfig::default()))
}

pub fn get() -> ProxyConfig {
    config_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn set(config: ProxyConfig) -> u64 {
    let mut guard = config_lock().write().unwrap_or_else(|e| e.into_inner());
    if *guard != config {
        *guard = config;
        GENERATION.fetch_add(1, Ordering::SeqCst) + 1
    } else {
        GENERATION.load(Ordering::SeqCst)
    }
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

pub fn is_enabled() -> bool {
    config_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .enabled
}

pub fn fallback_to_direct() -> bool {
    config_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .fallback_to_direct
}

pub fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_matches(|c| c == '[' || c == ']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestResult {
    pub tcp_ok: bool,
    pub tcp_ms: Option<u64>,
    pub tcp_error: Option<String>,
    pub udp_ok: Option<bool>,
    pub udp_error: Option<String>,
}

/// Tests both TCP (HTTP GET to Discord experiments) and, for SOCKS5, `UDP ASSOCIATE` handshake.
pub async fn test_connection(config: ProxyConfig) -> TestResult {
    if let Err(err) = config.validate() {
        return TestResult {
            tcp_ok: false,
            tcp_ms: None,
            tcp_error: Some(err.to_owned()),
            udp_ok: None,
            udp_error: None,
        };
    }

    let timeout = config.connect_timeout().max(Duration::from_secs(3));
    let tcp_fut = async {
        let client = crate::chromium::test_client(&config).map_err(|e| e.to_string())?;
        let started = Instant::now();
        let resp = client
            .get("https://discord.com/api/v9/experiments")
            .send()
            .await
            .map_err(|e| crate::redact::text(&e.to_string()).into_owned())?;
        let ms = started.elapsed().as_millis() as u64;
        if resp.status().is_success() || resp.status().as_u16() == 400 || resp.status().as_u16() == 401 {
            Ok(ms)
        } else {
            Err(format!("HTTP {}", resp.status()))
        }
    };

    let (tcp_ok, tcp_ms, tcp_error) = match tokio::time::timeout(Duration::from_secs(10), tcp_fut).await {
        Ok(Ok(ms)) => (true, Some(ms), None),
        Ok(Err(err)) => (false, None, Some(err)),
        Err(_) => (false, None, Some("TCP connection timed out".to_owned())),
    };

    let (udp_ok, udp_error) = if !config.enabled {
        (None, None)
    } else if config.scheme == ProxyScheme::Http {
        (
            Some(false),
            Some("HTTP proxy does not support UDP (voice requires SOCKS5)".to_owned()),
        )
    } else {
        match tokio::time::timeout(timeout, test_socks5_udp_associate(&config)).await {
            Ok(Ok(())) => (Some(true), None),
            Ok(Err(err)) => (Some(false), Some(err)),
            Err(_) => (Some(false), Some("SOCKS5 UDP ASSOCIATE timed out".to_owned())),
        }
    };

    TestResult {
        tcp_ok,
        tcp_ms,
        tcp_error,
        udp_ok,
        udp_error,
    }
}

/// Performs RFC 1928/1929 authentication and `CMD = 0x03 (UDP ASSOCIATE)` against a SOCKS5 server.
pub async fn test_socks5_udp_associate(config: &ProxyConfig) -> Result<(), String> {
    let host = config.host.trim();
    let mut stream = TcpStream::connect((host, config.port))
        .await
        .map_err(|e| format!("SOCKS5 connect failed: {e}"))?;
    let _ = stream.set_nodelay(true);

    let has_auth = !config.username.is_empty() || !config.password.is_empty();
    if has_auth {
        stream
            .write_all(&[0x05, 0x02, 0x00, 0x02])
            .await
            .map_err(|e| format!("SOCKS5 greeting write failed: {e}"))?;
    } else {
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| format!("SOCKS5 greeting write failed: {e}"))?;
    }

    let mut method_resp = [0u8; 2];
    stream
        .read_exact(&mut method_resp)
        .await
        .map_err(|e| format!("SOCKS5 greeting read failed: {e}"))?;
    if method_resp[0] != 0x05 {
        return Err(format!("Unexpected SOCKS version {}", method_resp[0]));
    }
    match method_resp[1] {
        0x00 => {}
        0x02 => {
            if !has_auth {
                return Err("SOCKS5 proxy requires username/password".to_owned());
            }
            let user = config.username.as_bytes();
            let pass = config.password.as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err("SOCKS5 username/password too long (max 255 bytes)".to_owned());
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user);
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass);
            stream
                .write_all(&auth)
                .await
                .map_err(|e| format!("SOCKS5 auth write failed: {e}"))?;
            let mut auth_resp = [0u8; 2];
            stream
                .read_exact(&mut auth_resp)
                .await
                .map_err(|e| format!("SOCKS5 auth read failed: {e}"))?;
            if auth_resp[1] != 0x00 {
                return Err("SOCKS5 authentication failed".to_owned());
            }
        }
        0xFF => return Err("SOCKS5 proxy rejected authentication methods".to_owned()),
        other => return Err(format!("Unsupported SOCKS5 auth method 0x{other:02x}")),
    }

    // UDP ASSOCIATE with 0.0.0.0:0
    stream
        .write_all(&[0x05, 0x03, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await
        .map_err(|e| format!("SOCKS5 UDP ASSOCIATE write failed: {e}"))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| format!("SOCKS5 UDP ASSOCIATE reply failed: {e}"))?;
    if head[0] != 0x05 {
        return Err(format!("Unexpected SOCKS reply version {}", head[0]));
    }
    if head[1] != 0x00 {
        return Err(format!("SOCKS5 UDP ASSOCIATE refused (code 0x{:02x})", head[1]));
    }

    let addr_len = match head[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|e| format!("SOCKS5 domain length read failed: {e}"))?;
            usize::from(len[0])
        }
        other => return Err(format!("Unsupported SOCKS5 address type 0x{other:02x}")),
    };
    let mut rest = vec![0u8; addr_len + 2];
    stream
        .read_exact(&mut rest)
        .await
        .map_err(|e| format!("SOCKS5 relay address read failed: {e}"))?;
    let relay_port = u16::from_be_bytes([rest[addr_len], rest[addr_len + 1]]);
    if relay_port == 0 {
        return Err("SOCKS5 returned relay port 0 for UDP ASSOCIATE".to_owned());
    }
    let _peer: Option<SocketAddr> = stream.peer_addr().ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn proxy_url_formatting_handles_schemes_auth_and_ipv6() {
        let mut cfg = ProxyConfig::default();
        assert_eq!(cfg.proxy_url(), None);

        cfg.enabled = true;
        assert_eq!(cfg.proxy_url().as_deref(), Some("socks5h://127.0.0.1:1080"));

        cfg.scheme = ProxyScheme::Http;
        cfg.host = "::1".to_owned();
        cfg.port = 8080;
        assert_eq!(cfg.proxy_url().as_deref(), Some("http://[::1]:8080"));

        cfg.scheme = ProxyScheme::Socks5;
        cfg.host = "proxy.example.com".to_owned();
        cfg.username = "user@name".to_owned();
        cfg.password = "p@ss:1/2".to_owned();
        assert_eq!(
            cfg.proxy_url().as_deref(),
            Some("socks5h://user%40name:p%40ss%3A1%2F2@proxy.example.com:8080")
        );
    }

    #[test]
    fn validation_and_loopback_detection() {
        let mut cfg = ProxyConfig {
            enabled: true,
            host: "   ".to_owned(),
            ..ProxyConfig::default()
        };
        assert!(cfg.validate().is_err());

        cfg.host = "127.0.0.1".to_owned();
        cfg.port = 0;
        assert!(cfg.validate().is_err());

        cfg.port = 1080;
        assert!(cfg.validate().is_ok());

        assert!(is_loopback_url("http://127.0.0.1:47874/test"));
        assert!(is_loopback_url("ws://localhost:6463/"));
        assert!(is_loopback_url("http://[::1]:8080/"));
        assert!(!is_loopback_url("https://discord.com/api/v9/experiments"));
    }

    #[test]
    fn generation_increments_only_on_change() {
        let original = get();
        let g0 = generation();
        let g1 = set(original.clone());
        assert_eq!(g0, g1);

        let mut modified = original.clone();
        modified.port = modified.port.wrapping_add(1).max(1);
        let g2 = set(modified);
        assert!(g2 > g1);

        // Restore original config so other tests stay clean.
        let _ = set(original);
    }

    #[test]
    fn mock_socks5_udp_associate_no_auth_and_user_pass() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            for require_auth in [false, true] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();

                let server = tokio::spawn(async move {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut greet = [0u8; 4];
                    let n = sock.read(&mut greet).await.unwrap();
                    assert!(n >= 3);
                    assert_eq!(greet[0], 0x05);
                    if require_auth {
                        sock.write_all(&[0x05, 0x02]).await.unwrap();
                        let mut auth = [0u8; 64];
                        let m = sock.read(&mut auth).await.unwrap();
                        assert!(m >= 5);
                        sock.write_all(&[0x01, 0x00]).await.unwrap();
                    } else {
                        sock.write_all(&[0x05, 0x00]).await.unwrap();
                    }
                    let mut req = [0u8; 10];
                    sock.read_exact(&mut req).await.unwrap();
                    assert_eq!(req[0..4], [0x05, 0x03, 0x00, 0x01]);
                    sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0x1F, 0x90])
                        .await
                        .unwrap();
                });

                let cfg = ProxyConfig {
                    enabled: true,
                    scheme: ProxyScheme::Socks5,
                    host: addr.ip().to_string(),
                    port: addr.port(),
                    username: if require_auth { "alice".into() } else { String::new() },
                    password: if require_auth { "secret".into() } else { String::new() },
                    ..ProxyConfig::default()
                };
                test_socks5_udp_associate(&cfg).await.unwrap();
                server.await.unwrap();
            }
        });
    }

    #[test]
    #[ignore = "requires a live local proxy via GRAVECORD_TEST_PROXY=host:port"]
    fn live_proxy_check() {
        let addr = std::env::var("GRAVECORD_TEST_PROXY").expect("GRAVECORD_TEST_PROXY must be set");
        let (host, port_str) = addr.rsplit_once(':').expect("expected host:port");
        let port: u16 = port_str.parse().expect("valid port");
        let cfg = ProxyConfig {
            enabled: true,
            scheme: ProxyScheme::Socks5,
            host: host.to_owned(),
            port,
            fallback_to_direct: false,
            ..ProxyConfig::default()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let res = rt.block_on(test_connection(cfg));
        println!("live_proxy_check({addr}): {res:?}");
        assert!(res.tcp_ok, "TCP check failed: {:?}", res.tcp_error);
        assert_eq!(res.udp_ok, Some(true), "UDP check failed: {:?}", res.udp_error);
    }
}
