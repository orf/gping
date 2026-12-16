use crate::target::{IPVersion, Target};
use crate::PingCreationError;
use crate::{extract_regex, PingOptions, PingResult, Pinger};
use lazy_regex::*;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::mpsc;
use std::time::Duration;
use std::{mem, ptr, thread};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho,
    ICMPV6_ECHO_REPLY_LH, ICMP_ECHO_REPLY, IP_OPTION_INFORMATION, IP_SUCCESS,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET6, SOCKADDR_IN6};

const TIMEOUT_MS: u32 = 2000;

/// Sends one ICMP echo request, returning the round trip time in milliseconds on success.
fn send_echo(handle: HANDLE, ip: IpAddr) -> Option<u32> {
    // Room for the echo reply, an ICMP error message and an IO_STATUS_BLOCK.
    let mut reply = [0u64; 16];
    let reply_size = mem::size_of_val(&reply) as u32;
    let options = IP_OPTION_INFORMATION {
        Ttl: 255,
        ..Default::default()
    };
    let request = [0u8; 0];
    unsafe {
        match ip {
            IpAddr::V4(ip) => {
                let ret = IcmpSendEcho(
                    handle,
                    u32::from_ne_bytes(ip.octets()),
                    request.as_ptr().cast(),
                    0,
                    &options,
                    reply.as_mut_ptr().cast(),
                    reply_size,
                    TIMEOUT_MS,
                );
                let reply = &*reply.as_ptr().cast::<ICMP_ECHO_REPLY>();
                (ret != 0 && reply.Status == IP_SUCCESS).then_some(reply.RoundTripTime)
            }
            IpAddr::V6(ip) => {
                let source = SOCKADDR_IN6::default();
                let mut destination = SOCKADDR_IN6 {
                    sin6_family: AF_INET6,
                    ..Default::default()
                };
                destination.sin6_addr.u.Byte = ip.octets();
                let ret = Icmp6SendEcho2(
                    handle,
                    ptr::null_mut(),
                    None,
                    ptr::null(),
                    &source,
                    &destination,
                    request.as_ptr().cast(),
                    0,
                    &options,
                    reply.as_mut_ptr().cast(),
                    reply_size,
                    TIMEOUT_MS,
                );
                let reply = &*reply.as_ptr().cast::<ICMPV6_ECHO_REPLY_LH>();
                (ret != 0 && reply.Status == IP_SUCCESS).then_some(reply.RoundTripTime)
            }
        }
    }
}

pub static RE: Lazy<Regex> = lazy_regex!(r"(?ix-u)time=(?P<ms>\d+)(?:\.(?P<ns>\d+))?");

pub struct WindowsPinger {
    options: PingOptions,
}

impl Pinger for WindowsPinger {
    fn from_options(options: PingOptions) -> Result<Self, PingCreationError> {
        Ok(Self { options })
    }

    fn parse_fn(&self) -> fn(String) -> Option<PingResult> {
        |line| {
            if line.contains("timed out") || line.contains("failure") {
                return Some(PingResult::Timeout(line));
            }
            extract_regex(&RE, line)
        }
    }

    fn ping_args(&self) -> (&str, Vec<String>) {
        unimplemented!("ping_args for WindowsPinger is not implemented")
    }

    fn start(&self) -> Result<mpsc::Receiver<PingResult>, PingCreationError> {
        let interval = self.options.interval;
        let parsed_ip = match &self.options.target {
            Target::IP(ip) => ip.clone(),
            Target::Hostname { domain, version } => {
                let ips = (domain.as_str(), 0).to_socket_addrs()?;
                let selected_ips: Vec<_> = if *version == IPVersion::Any {
                    ips.collect()
                } else {
                    ips.into_iter()
                        .filter(|addr| {
                            if *version == IPVersion::V6 {
                                matches!(addr.ip(), IpAddr::V6(_))
                            } else {
                                matches!(addr.ip(), IpAddr::V4(_))
                            }
                        })
                        .collect()
                };
                if selected_ips.is_empty() {
                    return Err(PingCreationError::HostnameError {
                        hostname: domain.clone(),
                        err: std::io::Error::other("no IPs found"),
                    });
                }
                selected_ips[0].ip()
            }
        };

        let (tx, rx) = mpsc::channel();

        thread::spawn(move || {
            let handle = unsafe {
                match parsed_ip {
                    IpAddr::V4(_) => IcmpCreateFile(),
                    IpAddr::V6(_) => Icmp6CreateFile(),
                }
            };
            assert!(
                handle != INVALID_HANDLE_VALUE,
                "Failed to create an ICMP handle"
            );
            loop {
                match send_echo(handle, parsed_ip) {
                    Some(rtt) => {
                        if tx
                            .send(PingResult::Pong(
                                Duration::from_millis(rtt as u64),
                                "".to_string(),
                            ))
                            .is_err()
                        {
                            break;
                        }
                    }
                    None => {
                        // Fuck it. All errors are timeouts. Why not.
                        if tx.send(PingResult::Timeout("".to_string())).is_err() {
                            break;
                        }
                    }
                }
                thread::sleep(interval);
            }
            unsafe { IcmpCloseHandle(handle) };
        });

        Ok(rx)
    }
}
