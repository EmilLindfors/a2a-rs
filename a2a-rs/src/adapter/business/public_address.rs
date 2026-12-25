//! Which addresses are on the public internet, and a resolver that knows no others.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Resolves a name to the public addresses it has.
///
/// The addresses it gives are the ones that are connected to. To look a name up
/// first and call it afterwards would be to look it up twice, and whoever runs the
/// name server can give a different answer the second time.
pub(super) struct PublicAddresses;

impl Resolve for PublicAddresses {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public: Vec<SocketAddr> = found.filter(|found| is_public(found.ip())).collect();
            if public.is_empty() {
                return Err(format!("{} has no public address", name.as_str()).into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// Whether the host of a URL may be public: what it says for an address, and
/// everything but this machine for a name.
pub(super) fn may_be_public(host: url::Host<&str>) -> bool {
    match host {
        url::Host::Ipv4(address) => is_public(address.into()),
        url::Host::Ipv6(address) => is_public(address.into()),
        url::Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            name != "localhost" && !name.ends_with(".localhost")
        }
    }
}

fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

/// From IANA's registry of special-purpose addresses.
fn is_public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    let special = address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_multicast()
        || address.is_documentation()
        || a == 0
        // Shared by the customers of a provider, behind its NAT.
        || (a == 100 && (64..128).contains(&b))
        // Protocol assignments, and the benchmarking of networks.
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))
        // Reserved, and the broadcast address.
        || a >= 240;
    !special
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    let segments = address.segments();
    // An IPv4 address as this machine writes it, or as a NAT64 gateway does.
    if let Some(address) = address.to_ipv4_mapped() {
        return is_public_v4(address);
    }
    if let [0x64, 0xff9b, 0, 0, 0, 0, high, low] = segments {
        let [[a, b], [c, d]] = [high, low].map(u16::to_be_bytes);
        return is_public_v4(Ipv4Addr::new(a, b, c, d));
    }
    // All that is routed at large is in 2000::/3. In there are the protocol
    // assignments with Teredo, 6to4, and two ranges for documentation.
    let special = matches!(
        segments,
        [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
    );
    (0x2000..0x4000).contains(&segments[0]) && !special
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_public_or_it_is_not() {
        for public in [
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
            "192.0.1.1",
            "198.17.0.1",
            "223.255.255.254",
            "2606:4700:4700::1111",
            "2001:200::1",
            "::ffff:1.1.1.1",
            "64:ff9b::1.1.1.1",
        ] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
        for not in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::10.0.0.1",
            "2001::1",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public(not.parse().unwrap()), "{not}");
        }
    }

    #[tokio::test]
    async fn a_name_has_its_public_addresses_only() {
        let look_up = async |name: &str| {
            let found = PublicAddresses.resolve(name.parse().unwrap()).await;
            found.map(|found| found.map(|found| found.ip()).collect::<Vec<_>>())
        };
        // An address is a name of itself, and is looked up without a name server.
        let public: IpAddr = "1.1.1.1".parse().unwrap();
        assert_eq!(look_up("1.1.1.1").await.unwrap(), [public]);
        let refused = look_up("localhost").await.unwrap_err();
        assert_eq!(refused.to_string(), "localhost has no public address");
    }
}
