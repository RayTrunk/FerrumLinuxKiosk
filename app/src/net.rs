//! Network interfaces for the status screen.
use std::net::IpAddr;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub wireless: bool,
    /// `None` when not connected.
    pub address: Option<String>,
}

/// Picks one address per interface: IPv4 first, else a global IPv6 address.
pub fn best_address(all: &[IpAddr]) -> Option<String> {
    let rank = |ip: &IpAddr| match ip {
        IpAddr::V4(v4) if v4.is_link_local() || v4.is_loopback() => None,
        IpAddr::V4(_) => Some(0),
        IpAddr::V6(v6) => match v6.segments()[0] {
            0x2000..=0x3fff => Some(1),
            0xfc00..=0xfdff => Some(2),
            _ => None,
        },
    };
    all.iter()
        .filter_map(|ip| Some((rank(ip)?, ip)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, ip)| ip.to_string())
}

/// Connected interfaces, or one "not connected" entry for a kind that has none.
pub fn summarize(found: Vec<Link>) -> Vec<Link> {
    [false, true]
        .into_iter()
        .flat_map(|wireless| {
            let kind = || found.iter().filter(move |l| l.wireless == wireless);
            let connected: Vec<_> = kind().filter(|l| l.address.is_some()).cloned().collect();
            if connected.is_empty() {
                kind().take(1).cloned().collect()
            } else {
                connected
            }
        })
        .collect()
}

pub fn links() -> Vec<Link> {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    let mut names: Vec<_> = std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    names.sort();
    let found = names
        .iter()
        .filter(|p| p.join("device").exists())
        .map(|p| Link {
            wireless: p.join("wireless").exists(),
            address: best_address(&addresses_of(&all, p)),
        })
        .collect();
    summarize(found)
}

fn addresses_of(all: &[if_addrs::Interface], path: &Path) -> Vec<IpAddr> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    all.iter().filter(|i| i.name == name).map(|i| i.ip()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }
    fn link(wireless: bool, a: Option<&str>) -> Link {
        Link {
            wireless,
            address: a.map(Into::into),
        }
    }

    #[test]
    fn prefers_ipv4_then_global_ipv6() {
        assert_eq!(
            best_address(&ips(&["fe80::1", "2001:db8::5", "192.168.1.50"])).unwrap(),
            "192.168.1.50"
        );
        assert_eq!(best_address(&ips(&["fe80::1", "fd00::9", "2001:db8::5"])).unwrap(), "2001:db8::5");
        assert_eq!(best_address(&ips(&["fe80::1", "169.254.3.4"])), None);
        assert_eq!(best_address(&[]), None);
    }

    #[test]
    fn lists_connected_ports_and_one_line_per_unconnected_kind() {
        let two_ports = vec![link(false, Some("10.0.0.2")), link(false, None), link(true, None)];
        assert_eq!(summarize(two_ports), vec![link(false, Some("10.0.0.2")), link(true, None)]);
        assert_eq!(summarize(vec![link(false, None), link(false, None)]), vec![link(false, None)]);
        assert_eq!(
            summarize(vec![link(true, Some("10.0.0.3")), link(false, None)]),
            vec![link(false, None), link(true, Some("10.0.0.3"))]
        );
    }
}
