use std::io;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use crate::target::{IPVersion, Target};
use crate::{PingCreationError, PingMode, PingOptions, PingResult, Pinger, RstBehaviour};

pub struct TcpPinger {
    options: PingOptions,
    rst: RstBehaviour,
    port: u16,
}

impl TcpPinger {
    /// Resolve the target once, up front, so that a bad hostname surfaces as an error
    /// from `start` rather than as an endless stream of failed pings.
    fn resolve(&self) -> Result<SocketAddr, PingCreationError> {
        match &self.options.target {
            Target::IP(ip) => Ok(SocketAddr::new(*ip, self.port)),
            Target::Hostname { domain, version } => {
                let addrs = (domain.as_str(), self.port)
                    .to_socket_addrs()
                    .map_err(|err| PingCreationError::HostnameError {
                        hostname: domain.clone(),
                        err,
                    })?;
                addrs
                    .into_iter()
                    .find(|addr| match version {
                        IPVersion::Any => true,
                        IPVersion::V4 => addr.is_ipv4(),
                        IPVersion::V6 => addr.is_ipv6(),
                    })
                    .ok_or_else(|| {
                        let msg = match version {
                            IPVersion::Any => "name resolved to no addresses",
                            IPVersion::V4 => "name resolved to no IPv4 addresses",
                            IPVersion::V6 => "name resolved to no IPv6 addresses",
                        };
                        PingCreationError::HostnameError {
                            hostname: domain.clone(),
                            err: io::Error::other(msg),
                        }
                    })
            }
        }
    }
}

impl Pinger for TcpPinger {
    fn from_options(options: PingOptions) -> Result<Self, PingCreationError> {
        match options.mode {
            PingMode::TCP { rst, port } => Ok(TcpPinger {
                rst,
                port: port.unwrap_or(80),
                options,
            }),
            PingMode::ICMP => Err(PingCreationError::InternalError(
                "ICMP ping options passed to TcpPinger".to_string(),
            )),
        }
    }

    fn parse_fn(&self) -> fn(String) -> Option<PingResult> {
        |_| None // TCP doesn't parse lines
    }

    fn ping_args(&self) -> (&str, Vec<String>) {
        ("tcp", vec![]) // unused
    }

    fn start(&self) -> Result<mpsc::Receiver<PingResult>, PingCreationError> {
        let (tx, rx) = mpsc::channel();
        let addr = self.resolve()?;
        let interval = self.options.interval;
        let rst = self.rst;

        thread::spawn(move || {
            loop {
                let start = Instant::now();
                let sent = match TcpStream::connect_timeout(&addr, interval) {
                    Ok(_) => tx.send(PingResult::Pong(start.elapsed(), addr.to_string())),
                    // A RST means the host is up, it just isn't listening on this port
                    Err(e)
                        if rst == RstBehaviour::Pong
                            && e.kind() == ErrorKind::ConnectionRefused =>
                    {
                        tx.send(PingResult::Pong(start.elapsed(), addr.to_string()))
                    }
                    Err(_) => tx.send(PingResult::Timeout(addr.to_string())),
                };

                // The receiver has hung up, so nothing will read any further pings.
                if sent.is_err() {
                    break;
                }

                thread::sleep(interval);
            }
        });

        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::time::Duration;

    fn make_tcp_pinger(options: PingOptions) -> TcpPinger {
        TcpPinger::from_options(options.with_mode(PingMode::TCP {
            rst: RstBehaviour::Pong,
            port: Some(443),
        }))
        .unwrap()
    }

    #[test]
    fn resolve_ipv4_literal() {
        let pinger = make_tcp_pinger(PingOptions::new("127.0.0.1", Duration::from_secs(1), None));
        assert_eq!(
            pinger.resolve().unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443)
        );
    }

    #[test]
    fn resolve_ipv6_literal() {
        let pinger = make_tcp_pinger(PingOptions::new("::1", Duration::from_secs(1), None));
        assert_eq!(
            pinger.resolve().unwrap(),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443)
        );
    }

    #[test]
    fn resolve_rejects_ipv4_literal_when_ipv6_requested() {
        let pinger = make_tcp_pinger(PingOptions::new_ipv6(
            "127.0.0.1",
            Duration::from_secs(1),
            None,
        ));
        assert!(matches!(
            pinger.resolve(),
            Err(PingCreationError::HostnameError { .. })
        ));
    }

    #[test]
    fn resolve_rejects_ipv6_literal_when_ipv4_requested() {
        let pinger = make_tcp_pinger(PingOptions::new_ipv4("::1", Duration::from_secs(1), None));
        assert!(matches!(
            pinger.resolve(),
            Err(PingCreationError::HostnameError { .. })
        ));
    }
}
