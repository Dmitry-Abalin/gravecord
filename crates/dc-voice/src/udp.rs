//! Voice & Go Live UDP transport: direct `UdpSocket` or RFC 1928/1929 SOCKS5 `UDP ASSOCIATE`.
//!
//! When SOCKS5 is active, a TCP control connection is kept open for the lifetime of the UDP association. If the
//! proxy drops or restarts that TCP stream, `control_closed()` resolves immediately so the voice/stream loop can
//! re-associate automatically without waiting for a media timeout.

use dc_http::proxy::{ProxyConfig, ProxyScheme};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::watch;
use tokio::time::timeout;
use tracing::{debug, warn};

const SOCKS5_HEADER_MAX: usize = 22; // 4 bytes header + 16 bytes IPv6 + 2 bytes port
const STACK_PACKET_CAP: usize = 2048;

pub(crate) struct VoiceUdpSocket {
    inner: Inner,
    proxy_gen: u64,
}

enum Inner {
    Direct(UdpSocket),
    Socks5(Socks5UdpSocket),
}

struct Socks5UdpSocket {
    udp: UdpSocket,
    header: [u8; SOCKS5_HEADER_MAX],
    header_len: usize,
    control_closed: watch::Receiver<bool>,
    _watcher: AbortOnDrop,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn encode_udp_header(peer: SocketAddr) -> ([u8; SOCKS5_HEADER_MAX], usize) {
    let mut header = [0u8; SOCKS5_HEADER_MAX];
    // RSV(2) = 0, FRAG(1) = 0
    match peer {
        SocketAddr::V4(v4) => {
            header[3] = 0x01;
            header[4..8].copy_from_slice(&v4.ip().octets());
            header[8..10].copy_from_slice(&v4.port().to_be_bytes());
            (header, 10)
        }
        SocketAddr::V6(v6) => {
            header[3] = 0x04;
            header[4..20].copy_from_slice(&v6.ip().octets());
            header[20..22].copy_from_slice(&v6.port().to_be_bytes());
            (header, 22)
        }
    }
}

/// Parses a SOCKS5 UDP response header (`RSV`, `FRAG`, `ATYP`, `DST.ADDR`, `DST.PORT`) and returns the payload
/// offset. Rejects fragmented (`FRAG != 0`) or truncated datagrams.
fn parse_udp_header(packet: &[u8]) -> Option<usize> {
    if packet.len() < 4 {
        return None;
    }
    // FRAG != 0: fragmented SOCKS5 UDP packets are not supported by voice RTP.
    if packet[2] != 0x00 {
        return None;
    }
    let offset = match packet[3] {
        0x01 => 4 + 4 + 2,
        0x04 => 4 + 16 + 2,
        0x03 => {
            let domain_len = usize::from(*packet.get(4)?);
            4 + 1 + domain_len + 2
        }
        _ => return None,
    };
    (packet.len() >= offset).then_some(offset)
}

async fn bind_direct(peer: SocketAddr) -> io::Result<UdpSocket> {
    let bind_addr = if peer.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let socket = UdpSocket::bind(bind_addr).await?;
    crate::session::tune_udp_socket(&socket);
    socket.connect(peer).await?;
    Ok(socket)
}

impl Socks5UdpSocket {
    async fn connect(peer: SocketAddr, config: &ProxyConfig) -> Result<Self, String> {
        let host = config.host.trim();
        let mut control = timeout(config.connect_timeout(), TcpStream::connect((host, config.port)))
            .await
            .map_err(|_| "SOCKS5 TCP connect timed out".to_owned())?
            .map_err(|e| format!("SOCKS5 TCP connect failed: {e}"))?;
        let _ = control.set_nodelay(true);

        let has_auth = !config.username.is_empty() || !config.password.is_empty();
        if has_auth {
            control
                .write_all(&[0x05, 0x02, 0x00, 0x02])
                .await
                .map_err(|e| format!("SOCKS5 greeting write failed: {e}"))?;
        } else {
            control
                .write_all(&[0x05, 0x01, 0x00])
                .await
                .map_err(|e| format!("SOCKS5 greeting write failed: {e}"))?;
        }

        let mut method_resp = [0u8; 2];
        timeout(config.connect_timeout(), control.read_exact(&mut method_resp))
            .await
            .map_err(|_| "SOCKS5 greeting timed out".to_owned())?
            .map_err(|e| format!("SOCKS5 greeting read failed: {e}"))?;
        if method_resp[0] != 0x05 {
            return Err(format!("Unexpected SOCKS5 version {}", method_resp[0]));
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
                    return Err("SOCKS5 credentials exceed 255 bytes".to_owned());
                }
                let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
                auth.push(0x01);
                auth.push(user.len() as u8);
                auth.extend_from_slice(user);
                auth.push(pass.len() as u8);
                auth.extend_from_slice(pass);
                control
                    .write_all(&auth)
                    .await
                    .map_err(|e| format!("SOCKS5 auth write failed: {e}"))?;
                let mut auth_resp = [0u8; 2];
                timeout(config.connect_timeout(), control.read_exact(&mut auth_resp))
                    .await
                    .map_err(|_| "SOCKS5 auth timed out".to_owned())?
                    .map_err(|e| format!("SOCKS5 auth read failed: {e}"))?;
                if auth_resp[1] != 0x00 {
                    return Err("SOCKS5 authentication failed".to_owned());
                }
            }
            0xFF => return Err("SOCKS5 proxy rejected authentication methods".to_owned()),
            other => return Err(format!("Unsupported SOCKS5 auth method 0x{other:02x}")),
        }

        // Send UDP ASSOCIATE (CMD = 0x03) with 0.0.0.0:0.
        control
            .write_all(&[0x05, 0x03, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await
            .map_err(|e| format!("SOCKS5 UDP ASSOCIATE write failed: {e}"))?;

        let mut head = [0u8; 4];
        timeout(config.connect_timeout(), control.read_exact(&mut head))
            .await
            .map_err(|_| "SOCKS5 UDP ASSOCIATE reply timed out".to_owned())?
            .map_err(|e| format!("SOCKS5 UDP ASSOCIATE reply failed: {e}"))?;
        if head[0] != 0x05 {
            return Err(format!("Unexpected SOCKS5 reply version {}", head[0]));
        }
        if head[1] != 0x00 {
            return Err(format!("SOCKS5 UDP ASSOCIATE refused (code 0x{:02x})", head[1]));
        }

        let control_peer_ip = control
            .peer_addr()
            .map(|a| a.ip())
            .map_err(|e| format!("SOCKS5 peer_addr failed: {e}"))?;

        let relay_addr = match head[3] {
            0x01 => {
                let mut buf = [0u8; 6];
                control
                    .read_exact(&mut buf)
                    .await
                    .map_err(|e| format!("SOCKS5 IPv4 relay read failed: {e}"))?;
                let ip = Ipv4Addr::new(buf[0], buf[1], buf[2], buf[3]);
                let port = u16::from_be_bytes([buf[4], buf[5]]);
                let ip = if ip.is_unspecified() {
                    control_peer_ip
                } else {
                    IpAddr::V4(ip)
                };
                SocketAddr::new(ip, port)
            }
            0x04 => {
                let mut buf = [0u8; 18];
                control
                    .read_exact(&mut buf)
                    .await
                    .map_err(|e| format!("SOCKS5 IPv6 relay read failed: {e}"))?;
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&buf[..16]);
                let ip = Ipv6Addr::from(octets);
                let port = u16::from_be_bytes([buf[16], buf[17]]);
                let ip = if ip.is_unspecified() {
                    control_peer_ip
                } else {
                    IpAddr::V6(ip)
                };
                SocketAddr::new(ip, port)
            }
            0x03 => {
                let mut len = [0u8; 1];
                control
                    .read_exact(&mut len)
                    .await
                    .map_err(|e| format!("SOCKS5 domain len read failed: {e}"))?;
                let domain_len = usize::from(len[0]);
                let mut buf = vec![0u8; domain_len + 2];
                control
                    .read_exact(&mut buf)
                    .await
                    .map_err(|e| format!("SOCKS5 domain relay read failed: {e}"))?;
                let domain = std::str::from_utf8(&buf[..domain_len])
                    .map_err(|_| "Invalid UTF-8 in SOCKS5 relay domain".to_owned())?;
                let port = u16::from_be_bytes([buf[domain_len], buf[domain_len + 1]]);
                tokio::net::lookup_host((domain, port))
                    .await
                    .map_err(|e| format!("SOCKS5 relay domain lookup failed: {e}"))?
                    .next()
                    .ok_or_else(|| "SOCKS5 relay domain resolved empty".to_owned())?
            }
            other => return Err(format!("Unsupported SOCKS5 address type 0x{other:02x}")),
        };

        if relay_addr.port() == 0 {
            return Err("SOCKS5 proxy returned relay port 0".to_owned());
        }

        let udp = bind_direct(relay_addr)
            .await
            .map_err(|e| format!("SOCKS5 UDP socket bind/connect failed: {e}"))?;
        let (header, header_len) = encode_udp_header(peer);
        let (closed_tx, control_closed) = watch::channel(false);

        let watcher = tokio::spawn(async move {
            let mut sink = [0u8; 16];
            loop {
                match control.read(&mut sink).await {
                    Ok(0) | Err(_) => {
                        let _ = closed_tx.send(true);
                        break;
                    }
                    Ok(_) => {}
                }
            }
        });

        debug!(%peer, %relay_addr, "SOCKS5 UDP ASSOCIATE established");
        Ok(Self {
            udp,
            header,
            header_len,
            control_closed,
            _watcher: AbortOnDrop(watcher),
        })
    }
}

impl VoiceUdpSocket {
    pub(crate) async fn connect(peer: SocketAddr) -> Result<Self, String> {
        let proxy_gen = dc_http::proxy::generation();
        let cfg = dc_http::proxy::get();
        if cfg.enabled {
            match cfg.scheme {
                ProxyScheme::Socks5 => match Socks5UdpSocket::connect(peer, &cfg).await {
                    Ok(socks) => {
                        return Ok(Self {
                            inner: Inner::Socks5(socks),
                            proxy_gen,
                        });
                    }
                    Err(err) => {
                        if cfg.fallback_to_direct {
                            warn!(%peer, "SOCKS5 UDP associate failed ({err}); falling back to direct UDP");
                        } else {
                            return Err(err);
                        }
                    }
                },
                ProxyScheme::Http => {
                    if cfg.fallback_to_direct {
                        warn!(%peer, "HTTP proxy does not support voice UDP; using direct UDP");
                    } else {
                        return Err("HTTP proxy does not support UDP for voice".to_owned());
                    }
                }
            }
        }
        let socket = bind_direct(peer)
            .await
            .map_err(|e| format!("Could not bind/connect voice UDP socket: {e}"))?;
        Ok(Self {
            inner: Inner::Direct(socket),
            proxy_gen,
        })
    }

    pub(crate) fn proxy_gen(&self) -> u64 {
        self.proxy_gen
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            Inner::Direct(sock) => sock.local_addr(),
            Inner::Socks5(socks) => socks.udp.local_addr(),
        }
    }

    #[cfg(windows)]
    pub(crate) fn as_raw_socket(&self) -> std::os::windows::io::RawSocket {
        use std::os::windows::io::AsRawSocket as _;
        match &self.inner {
            Inner::Direct(sock) => sock.as_raw_socket(),
            Inner::Socks5(socks) => socks.udp.as_raw_socket(),
        }
    }

    pub(crate) fn try_send(&self, data: &[u8]) -> io::Result<usize> {
        match &self.inner {
            Inner::Direct(sock) => sock.try_send(data),
            Inner::Socks5(socks) => {
                let total = socks.header_len + data.len();
                if total <= STACK_PACKET_CAP {
                    let mut buf = [0u8; STACK_PACKET_CAP];
                    buf[..socks.header_len].copy_from_slice(&socks.header[..socks.header_len]);
                    buf[socks.header_len..total].copy_from_slice(data);
                    socks.udp.try_send(&buf[..total]).map(|_| data.len())
                } else {
                    let mut buf = Vec::with_capacity(total);
                    buf.extend_from_slice(&socks.header[..socks.header_len]);
                    buf.extend_from_slice(data);
                    socks.udp.try_send(&buf).map(|_| data.len())
                }
            }
        }
    }

    pub(crate) async fn recv(&self, out: &mut [u8]) -> io::Result<usize> {
        match &self.inner {
            Inner::Direct(sock) => sock.recv(out).await,
            Inner::Socks5(socks) => {
                let mut raw = [0u8; STACK_PACKET_CAP];
                let n = socks.udp.recv(&mut raw).await?;
                let Some(offset) = parse_udp_header(&raw[..n]) else {
                    // Signal a transient skip so caller continues receiving without killing the call.
                    return Err(io::Error::from(io::ErrorKind::WouldBlock));
                };
                let payload = &raw[offset..n];
                let copy_len = payload.len().min(out.len());
                out[..copy_len].copy_from_slice(&payload[..copy_len]);
                Ok(copy_len)
            }
        }
    }

    /// Resolves when the underlying SOCKS5 TCP control channel closes (or pends forever for direct UDP).
    pub(crate) async fn control_closed(&self) {
        match &self.inner {
            Inner::Direct(_) => std::future::pending().await,
            Inner::Socks5(socks) => {
                let mut rx = socks.control_closed.clone();
                if *rx.borrow() {
                    return;
                }
                let _ = rx.wait_for(|closed| *closed).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn socks5_udp_header_encode_and_parse() {
        let v4: SocketAddr = "198.51.100.42:50000".parse().unwrap();
        let (hdr4, len4) = encode_udp_header(v4);
        assert_eq!(len4, 10);
        assert_eq!(&hdr4[..len4], &[0, 0, 0, 1, 198, 51, 100, 42, 0xC3, 0x50]);
        assert_eq!(parse_udp_header(&hdr4[..len4]), Some(10));

        let v6: SocketAddr = "[2001:db8::1]:50001".parse().unwrap();
        let (hdr6, len6) = encode_udp_header(v6);
        assert_eq!(len6, 22);
        assert_eq!(hdr6[3], 4);
        assert_eq!(parse_udp_header(&hdr6[..len6]), Some(22));

        // Domain ATYP=3
        let domain_pkt = [0, 0, 0, 3, 4, b't', b'e', b's', b't', 0x1F, 0x90, 0xAA];
        assert_eq!(parse_udp_header(&domain_pkt), Some(11));

        // Fragmented packet rejected
        let mut frag_pkt = hdr4[..len4].to_vec();
        frag_pkt[2] = 1;
        assert_eq!(parse_udp_header(&frag_pkt), None);

        // Truncated packet rejected
        assert_eq!(parse_udp_header(&hdr4[..6]), None);
    }

    #[test]
    fn socks5_udp_associate_relay_and_control_close_detection() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy_addr = tcp_listener.local_addr().unwrap();

            let relay_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let relay_addr = relay_udp.local_addr().unwrap();

            let remote_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let remote_addr = remote_peer.local_addr().unwrap();

            let (drop_ctrl_tx, mut drop_ctrl_rx) = tokio::sync::oneshot::channel::<()>();

            // Mock SOCKS5 server
            let server = tokio::spawn(async move {
                let (mut tcp, _) = tcp_listener.accept().await.unwrap();
                let mut greet = [0u8; 4];
                let _ = tcp.read(&mut greet).await.unwrap();
                tcp.write_all(&[0x05, 0x02]).await.unwrap();
                let mut auth = [0u8; 64];
                let _ = tcp.read(&mut auth).await.unwrap();
                tcp.write_all(&[0x01, 0x00]).await.unwrap();

                let mut req = [0u8; 10];
                tcp.read_exact(&mut req).await.unwrap();
                assert_eq!(req[1], 0x03); // UDP ASSOCIATE

                // Reply with 0.0.0.0 so client substitutes proxy IP.
                let port_bytes = relay_addr.port().to_be_bytes();
                tcp.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, port_bytes[0], port_bytes[1]])
                    .await
                    .unwrap();

                let _ = (&mut drop_ctrl_rx).await;
                drop(tcp);
            });

            // Relay task: strips SOCKS5 header, forwards to remote_peer, and wraps reply back.
            let relay_task = tokio::spawn(async move {
                let mut buf = [0u8; 256];
                let (n, client_udp_addr) = relay_udp.recv_from(&mut buf).await.unwrap();
                let off = parse_udp_header(&buf[..n]).unwrap();
                remote_peer.send_to(&buf[off..n], remote_addr).await.unwrap();

                let (rn, _) = remote_peer.recv_from(&mut buf).await.unwrap();
                let (hdr, hlen) = encode_udp_header(remote_addr);
                let mut reply = Vec::with_capacity(hlen + rn);
                reply.extend_from_slice(&hdr[..hlen]);
                reply.extend_from_slice(&buf[..rn]);
                relay_udp.send_to(&reply, client_udp_addr).await.unwrap();
            });

            let cfg = ProxyConfig {
                enabled: true,
                scheme: ProxyScheme::Socks5,
                host: proxy_addr.ip().to_string(),
                port: proxy_addr.port(),
                username: "u".into(),
                password: "p".into(),
                fallback_to_direct: false,
                ..ProxyConfig::default()
            };

            let sock = VoiceUdpSocket {
                inner: Inner::Socks5(Socks5UdpSocket::connect(remote_addr, &cfg).await.unwrap()),
                proxy_gen: 1,
            };

            sock.try_send(b"hello-voice").unwrap();
            let mut out = [0u8; 64];
            let n = sock.recv(&mut out).await.unwrap();
            assert_eq!(&out[..n], b"hello-voice");
            relay_task.await.unwrap();

            // Closing the control TCP socket triggers control_closed().
            let _ = drop_ctrl_tx.send(());
            timeout(std::time::Duration::from_secs(2), sock.control_closed())
                .await
                .expect("control_closed should resolve when TCP control closes");
            server.await.unwrap();
        });
    }
}
