//! The host's network for a retail device, as iDroid's Android app publishes it (external/idroid docs/architecture.md
//! "Guest networking"), beside the device's root: `network-v4` (16-byte IPv4 records: address, mask, gateway, flags,
//! network order; flags bit 0 the default route, the interface's index in bits 8.., 4 | 32 transport and cost known,
//! 16 Ethernet) and `network-dns` (the resolvers, one a line), with `network-dns.lock` write-locked while the boot
//! publishes. ikernel's sockets are the host's; idroid-dns (the guest's) answers name lookups through ikernel's
//! resolver (its UDP queries to these servers) and gives configd en0's service, so iOS sees a network.
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The IPv4 address the host's default route leaves from (a UDP connect sends nothing)
fn source() -> Option<std::net::Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(a) if !a.is_unspecified() => Some(a),
        _ => None,
    }
}

/// (interface name, mask) of the interface that has `addr`
fn iface_of(addr: std::net::Ipv4Addr) -> Option<(String, std::net::Ipv4Addr)> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list freed below; the entries are read while it lives
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return None;
    }
    let mut found = None;
    let mut p = list;
    while !p.is_null() {
        // SAFETY: a node of the list getifaddrs made
        let i = unsafe { &*p };
        p = i.ifa_next;
        if i.ifa_addr.is_null() || i.ifa_netmask.is_null() || unsafe { (*i.ifa_addr).sa_family } as i32 != libc::AF_INET {
            continue;
        }
        // SAFETY: AF_INET addresses are sockaddr_in
        let (a, m) = unsafe { (&*(i.ifa_addr as *const libc::sockaddr_in), &*(i.ifa_netmask as *const libc::sockaddr_in)) };
        if u32::from_be(a.sin_addr.s_addr) == u32::from(addr) {
            let name = unsafe { std::ffi::CStr::from_ptr(i.ifa_name) }.to_string_lossy().into_owned();
            found = Some((name, std::net::Ipv4Addr::from(u32::from_be(m.sin_addr.s_addr))));
            break;
        }
    }
    // SAFETY: the list getifaddrs made
    unsafe { libc::freeifaddrs(list) };
    found
}

/// The default route's gateway on `iface` (/proc/net/route: hex, the host's byte order), 0.0.0.0 for a direct one
pub fn gateway(route_table: &str, iface: &str) -> Option<std::net::Ipv4Addr> {
    route_table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 7 && f[0] == iface && f[1] == "00000000" && f[7] == "00000000")
            .then(|| u32::from_str_radix(f[2], 16).ok())
            .flatten()
            .map(|g| std::net::Ipv4Addr::from(g.to_le_bytes()))
    })
}

/// The resolvers: resolv.conf's, or systemd-resolved's upstream ones where resolv.conf names only its stub
pub fn resolvers(resolv: &str, upstream: Option<&str>) -> Vec<String> {
    let parse = |t: &str| -> Vec<String> {
        t.lines()
            .filter_map(|l| l.trim().strip_prefix("nameserver"))
            .map(|s| s.trim().to_string())
            .filter(|s| s.parse::<std::net::IpAddr>().is_ok_and(|a| !a.is_loopback() && !a.is_unspecified()))
            .take(8)
            .collect()
    };
    let v = parse(resolv);
    if v.is_empty() {
        return upstream.map(parse).unwrap_or_default();
    }
    v
}

/// One network-v4 record
pub fn record(addr: std::net::Ipv4Addr, mask: std::net::Ipv4Addr, gw: std::net::Ipv4Addr, index: u32) -> [u8; 16] {
    let mut r = [0u8; 16];
    r[..4].copy_from_slice(&addr.octets());
    r[4..8].copy_from_slice(&mask.octets());
    r[8..12].copy_from_slice(&gw.octets());
    let flags: u32 = 1 | 4 | 32 | 16 | ((index & 0xff_ffff) << 8);
    r[12..].copy_from_slice(&flags.to_be_bytes());
    r
}

fn write_atomic(dir: &Path, name: &str, data: &[u8]) {
    let (tmp, dst) = (dir.join(format!("{name}.tmp")), dir.join(name));
    if std::fs::read(&dst).ok().as_deref() == Some(data) {
        return;
    }
    if std::fs::File::create(&tmp).and_then(|mut f| f.write_all(data)).is_ok() {
        let _ = std::fs::rename(&tmp, &dst);
    }
}

/// Publishes the host's network beside the device's root every 5 s while `alive` (holding network-dns.lock)
pub fn publish(dir: &Path, alive: &AtomicBool) {
    use std::os::fd::AsRawFd;
    let Ok(lock) = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join("network-dns.lock")) else { return };
    // SAFETY: a write lock on our own file, held as long as the descriptor
    let fl = libc::flock { l_type: libc::F_WRLCK as i16, l_whence: libc::SEEK_SET as i16, l_start: 0, l_len: 0, l_pid: 0 };
    if unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETLK, &fl) } != 0 {
        eprintln!("retail: network-dns.lock is held: not publishing the network");
        return;
    }
    while alive.load(Ordering::SeqCst) {
        let mut v4 = vec![];
        if let Some(a) = source() {
            if let Some((iface, mask)) = iface_of(a) {
                let gw = gateway(&std::fs::read_to_string("/proc/net/route").unwrap_or_default(), &iface).unwrap_or(std::net::Ipv4Addr::UNSPECIFIED);
                let name = std::ffi::CString::new(iface).unwrap_or_default();
                // SAFETY: a NUL-terminated name
                let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
                v4.extend_from_slice(&record(a, mask, gw, index));
            }
        }
        let dns = resolvers(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default(), std::fs::read_to_string("/run/systemd/resolve/resolv.conf").ok().as_deref());
        let dns: String = if v4.is_empty() { String::new() } else { dns.iter().map(|s| format!("{s}\n")).collect() };
        write_atomic(dir, "network-dns", dns.as_bytes());
        write_atomic(dir, "network-v4", &v4);
        std::thread::sleep(Duration::from_secs(5));
    }
    drop(lock);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_gateway_from_the_route_table() {
        let t = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                 eth0\t00000000\t01301AAC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
                 eth0\t00301AAC\t00000000\t0001\t0\t0\t0\t00F0FFFF\t0\t0\t0\n";
        assert_eq!(gateway(t, "eth0"), Some("172.26.48.1".parse().unwrap()));
        assert_eq!(gateway(t, "wlan0"), None);
    }

    #[test]
    fn resolvers_skip_the_stub() {
        assert_eq!(resolvers("nameserver 10.255.255.254\nsearch x\n", None), vec!["10.255.255.254"]);
        assert_eq!(resolvers("nameserver 127.0.0.53\n", Some("nameserver 1.1.1.1\nnameserver ::1\n")), vec!["1.1.1.1"]);
    }

    #[test]
    fn records_are_network_order() {
        let r = record("172.26.49.2".parse().unwrap(), "255.255.240.0".parse().unwrap(), "172.26.48.1".parse().unwrap(), 2);
        assert_eq!(&r[..12], &[172, 26, 49, 2, 255, 255, 240, 0, 172, 26, 48, 1]);
        assert_eq!(u32::from_be_bytes(r[12..].try_into().unwrap()), 1 | 4 | 32 | 16 | 2 << 8);
    }
}
