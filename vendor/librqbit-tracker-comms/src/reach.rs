//! Ours (not rqbit's): where a tracker may be.
//!
//! A torrent names its trackers, and whoever made the torrent chose them. Asking a tracker
//! is a request sent from this machine, so a tracker "at" 127.0.0.1 or 192.168.1.1 is a
//! stranger's way to what only this machine can reach: the router's pages, a service that
//! listens for its own machine alone. Unless trackers on the local network are asked for,
//! none is asked there, and that is decided by the address the request would go to, at the
//! moment it goes: a name is a promise somebody else keeps, and may point elsewhere each
//! time it is looked up.
//!
//! Through a proxy the proxy looks names up, and what they point to cannot be seen from
//! here; addresses written out, and names that are local by their look, are still refused.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// What a refused tracker is told it is.
pub(crate) const LOCAL: &str = "on this machine or the local network";

/// Whether the address is this machine's or one of the networks around it, which nobody
/// on the internet can be at.
pub fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_broadcast()
                || ip.is_multicast()
                // "This network" (0.0.0.0/8), which a machine takes for itself.
                || a == 0
                // The range providers put their customers in (100.64.0.0/10).
                || (a == 100 && b & 0xc0 == 64)
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            // An IPv4 address carried inside an IPv6 one is still that address.
            let carried = |high: u16, low: u16| {
                is_local(IpAddr::V4(Ipv4Addr::new(
                    (high >> 8) as u8,
                    high as u8,
                    (low >> 8) as u8,
                    low as u8,
                )))
            };
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                // Site-local addresses: long retired, still routed inside networks.
                || s[0] & 0xffc0 == 0xfec0
                // "::a.b.c.d", the NAT64 prefix, and 6to4.
                || (s[..6] == [0; 6] && carried(s[6], s[7]))
                || (s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] && carried(s[6], s[7]))
                || (s[0] == 0x2002 && carried(s[1], s[2]))
        }
    }
}

/// Whether a host, as an address has it written (`Url::host_str`), is local by its look
/// alone: an address written out, or a name of the kinds that are only ever local. A name
/// that is not may still point to a local address; that shows when it is looked up.
pub fn is_local_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    match host.parse::<IpAddr>() {
        Ok(ip) => is_local(ip),
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            name.is_empty()
                || name == "localhost"
                || [".localhost", ".local", ".lan", ".internal", ".home.arpa"]
                    .iter()
                    .any(|end| name.ends_with(end))
        }
    }
}

/// Whether the address names a local host outright (or none at all).
pub(crate) fn names_local_host(url: &url::Url) -> bool {
    url.host_str().is_none_or(is_local_host)
}

/// The addresses a name points to, without the local ones: an error when those were all.
pub(crate) fn elsewhere(
    name: &str,
    found: impl Iterator<Item = SocketAddr>,
) -> anyhow::Result<Vec<SocketAddr>> {
    let found: Vec<SocketAddr> = found.collect();
    let kept: Vec<SocketAddr> = found
        .iter()
        .copied()
        .filter(|a| !is_local(a.ip()))
        .collect();
    if kept.is_empty() && !found.is_empty() {
        anyhow::bail!("{name} is {LOCAL}");
    }
    Ok(kept)
}

/// Looks names up as the system does, and keeps the local addresses to itself, so that a
/// connection has nowhere local to go.
struct Elsewhere;

impl Resolve for Elsewhere {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let name = name.as_str();
            let found = tokio::net::lookup_host((name, 0)).await?;
            let kept = elsewhere(name, found)?;
            Ok(Box::new(kept.into_iter()) as Addrs)
        })
    }
}

/// An HTTP client that asks nothing of this machine or the local network: not by a name
/// that points there, and not when the one it did ask sends it there (a tracker on the
/// internet may answer "ask 192.168.1.1 instead").
pub fn internet_only(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    builder
        .dns_resolver(std::sync::Arc::new(Elsewhere))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("sent on too many times")
            } else if names_local_host(attempt.url()) {
                let to = attempt.url().host_str().unwrap_or_default().to_owned();
                attempt.error(format!("sent on to {to}, which is {LOCAL}"))
            } else {
                attempt.follow()
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(ip: &str) -> bool {
        is_local(ip.parse().unwrap())
    }

    #[test]
    fn addresses_nobody_on_the_internet_is_at() {
        for ip in [
            "127.0.0.1",
            "127.8.9.10",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "0.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "224.0.0.251",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "fec0::1",
            "ff02::1",
            // An IPv4 address inside an IPv6 one.
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:c0a8:0101::1",
        ] {
            assert!(local(ip), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "192.169.1.1",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:0808:0808::1",
        ] {
            assert!(!local(ip), "{ip}");
        }
    }

    #[test]
    fn hosts_that_are_local_by_their_look() {
        for host in [
            "127.0.0.1",
            "[::1]",
            "[::ffff:10.0.0.1]",
            "192.168.0.1",
            "localhost",
            "LOCALHOST.",
            "router.lan",
            "printer.local",
            "a.b.localhost",
            "nas.home.arpa",
            "",
        ] {
            assert!(is_local_host(host), "{host}");
        }
        for host in ["tracker.example.org", "8.8.8.8", "[2606:4700::1]", "localhost.example.org"] {
            assert!(!is_local_host(host), "{host}");
        }
    }

    #[test]
    fn a_name_that_points_home() {
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        // All of what it points to is local: refused.
        assert!(elsewhere("x", [at("127.0.0.1:80"), at("[::1]:80")].into_iter()).is_err());
        // Some of it is: the rest is where it is asked.
        assert_eq!(
            elsewhere("x", [at("192.168.1.1:80"), at("8.8.8.8:80")].into_iter()).unwrap(),
            vec![at("8.8.8.8:80")]
        );
        // Nothing found is not this refusal.
        assert!(elsewhere("x", std::iter::empty()).unwrap().is_empty());
    }

    /// A tracker on the internet (a name pointed, for the test alone, at a listener here)
    /// that answers every request by sending the client on to `to`. What was asked of it,
    /// request line by request line.
    async fn sends_on(to: &'static str) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = asked.clone();
        tokio::spawn(async move {
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = conn.read(&mut buf).await.unwrap();
                let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_owned();
                heard.lock().unwrap().push(line);
                let to = to.replace("PORT", &port.to_string());
                let answer = format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                conn.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        (port, asked)
    }

    #[tokio::test]
    async fn sent_on_to_an_address_at_home() {
        for to in ["http://127.0.0.1:PORT/inside", "http://[::ffff:127.0.0.1]:PORT/inside", "http://localhost:PORT/inside", "http://2130706433:PORT/inside"] {
            let (port, asked) = sends_on(to).await;
            let client = internet_only(reqwest::Client::builder())
                .resolve("tracker.example", ([127, 0, 0, 1], port).into())
                .build()
                .unwrap();
            let err = client.get(format!("http://tracker.example:{port}/announce")).send().await.unwrap_err();
            assert!(err.is_redirect(), "{to}: {err:?}");
            assert!(format!("{err:?}").contains(LOCAL), "{to}: {err:?}");
            // The tracker was asked; where it sent us was not.
            assert_eq!(*asked.lock().unwrap(), ["GET /announce HTTP/1.1"], "{to}");
        }
    }

    #[tokio::test]
    async fn sent_on_elsewhere_is_followed() {
        // (To itself, by its name: one more request arrives, and then the next refusal
        // would be for going round in circles, which is the client's own to make.)
        let (port, asked) = sends_on("http://tracker.example:PORT/moved").await;
        let client = internet_only(reqwest::Client::builder())
            .resolve("tracker.example", ([127, 0, 0, 1], port).into())
            .build()
            .unwrap();
        let _ = client.get(format!("http://tracker.example:{port}/announce")).send().await;
        let asked = asked.lock().unwrap();
        assert_eq!(asked[..2], ["GET /announce HTTP/1.1", "GET /moved HTTP/1.1"]);
        // And no further than ten times.
        assert!(asked.len() <= 11, "{}", asked.len());
    }

    #[tokio::test]
    async fn localhost_is_not_looked_up_to_itself() {
        let name: Name = "localhost".parse().unwrap();
        let err = match Elsewhere.resolve(name).await {
            Ok(found) => panic!("found {:?}", found.collect::<Vec<_>>()),
            Err(e) => e,
        };
        assert!(err.to_string().contains(LOCAL), "{err}");
    }
}
