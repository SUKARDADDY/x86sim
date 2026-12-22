//! Multicast DNS on the host's network for the mDNSResponder stand-in (services::mdns), both ways, as Apple's simulator
//! has the Mac's own daemon do it. One socket on port 5353 (shared with avahi and the like), opened on the first `.local`
//! question or the first registration announced, not before.
//! - Asking: a phone finds the Bonjour services of the host and its LAN: an Expo / React Native Metro (`_expo._tcp`,
//!   which the Expo dev client lists), printers, AirPlay. This asks the network the same way (RFC 6762 queries) and
//!   keeps every record it hears, also the unsolicited announcements, by its TTL; a goodbye (TTL 0) removes one.
//! - Announcing (`X86SIM_MDNS_ANNOUNCE`, [`announcing`]): a service an app registers is published (RFC 6762 / 6763) with
//!   its PTR, SRV and TXT, and the phone's host name `<host>-<phone>.local.` with the addresses of the interface
//!   multicast goes out on. A phone shares the host's network namespace (Darling makes none), so the app's port is the
//!   host's and peers reach it there. Each name is probed first and renamed on a conflict (`Name (2)`, `host-2`), as
//!   mDNSResponder does; queries for what this phone holds are answered (known answers suppressed, each record at most
//!   once a second); goodbyes go out when a service is removed, its app ends or the responder stops.
//!
//! The multicast loop brings this socket's own packets back: they are dropped by their hash, so a phone neither finds
//! its own services twice nor takes them for a conflict. Other phones on the host are peers like any on the LAN.
use super::dns::{self, Mdns, Record, Rr};
use std::collections::{HashMap, VecDeque};
use std::hash::Hasher;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::fd::FromRawFd;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{debug, info};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const PORT: u16 = 5353;
const T_A: u16 = 1;
const T_PTR: u16 = 12;
const T_TXT: u16 = 16;
const T_AAAA: u16 = 28;
const T_SRV: u16 = 33;
const T_ANY: u16 = 255;
/// RFC 6762 section 10: records with a host name in them (A, AAAA, SRV) 120 s, the others 75 minutes
const TTL_HOST: u32 = 120;
const TTL_OTHER: u32 = 4500;
const PROBE_GAP: Duration = Duration::from_millis(250);

/// Called with each record added (true) or said goodbye to (false) for the (owner, type) watched; false: stop watching
pub type Watch = Box<dyn Fn(&Record, bool) -> bool + Send>;
/// Whether the asker is still there
pub type Alive = Arc<dyn Fn() -> bool + Send + Sync>;
/// Told the name a published service holds once it is probed, and again after each rename; None: a conflict it may not
/// be renamed out of (kDNSServiceFlagsNoAutoRename), and it is withdrawn
pub type Named = Arc<dyn Fn(Option<&str>) + Send + Sync>;

pub struct Net {
    sock: UdpSocket,
    /// (record with its owner lowercased, expiry)
    cache: Mutex<Vec<(Record, Instant)>>,
    heard: Condvar,
    watches: Mutex<Vec<(String, u16, Watch, Alive)>>,
    held: Mutex<Held>,
    /// hashes of the packets sent lately (the multicast loop brings them back)
    sent: Mutex<VecDeque<(u64, Instant)>>,
}

/// A service an app registered, to publish
pub struct Service {
    /// the instance name (one label, unescaped)
    pub name: String,
    /// "_x._tcp."
    pub rtype: String,
    pub port: u16,
    pub txt: Vec<u8>,
    /// renamed on a conflict, else withdrawn (Named None)
    pub rename: bool,
}

enum Kind {
    Host,
    Svc(Service, Named),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    /// conflict: another host answered for the name; lost: another host probing it at once won the tie-break
    Probing { conflict: bool, lost: bool },
    Live,
}

const PROBING: State = State::Probing { conflict: false, lost: false };

/// A name this phone holds on the network: its host name (A / AAAA) or a service instance (SRV, TXT; and the shared
/// PTRs that point at it)
struct Entry {
    id: u64,
    label: String,
    kind: Kind,
    state: State,
}

#[derive(Default)]
struct Held {
    next: u64,
    entries: Vec<Entry>,
    /// the host name's addresses (type, rdata), read when it is claimed
    addrs: Vec<(u16, Vec<u8>)>,
    /// when a record (by its hash) was last multicast in an answer
    last: HashMap<u64, Instant>,
}

static NET: OnceLock<Option<&'static Net>> = OnceLock::new();

/// The host network's mDNS (None when port 5353 can't be shared or the group joined: then device-local only)
pub fn net() -> Option<&'static Net> {
    *NET.get_or_init(|| match open() {
        Ok(sock) => {
            let n: &'static Net = Box::leak(Box::new(Net {
                sock,
                cache: Mutex::new(vec![]),
                heard: Condvar::new(),
                watches: Mutex::new(vec![]),
                held: Mutex::new(Held::default()),
                sent: Mutex::new(VecDeque::new()),
            }));
            std::thread::spawn(move || n.listen());
            Some(n)
        }
        Err(e) => {
            debug!("multicast DNS unavailable: {e}");
            None
        }
    })
}

/// The network, if it was opened
pub fn opened() -> Option<&'static Net> {
    NET.get().copied().flatten()
}

/// The network to announce registrations on: X86SIM_MDNS_ANNOUNCE=1, or auto (the default) unless the host is WSL 2
/// without mirrored networking, whose LAN neither hears its multicast nor reaches its ports; 0 (or no network): none
pub fn announcing() -> Option<&'static Net> {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let set = crate::config::get("X86SIM_MDNS_ANNOUNCE").unwrap_or_default();
        let on = match set.as_str() {
            "0" => false,
            "1" => true,
            _ => !wsl_unreachable(),
        };
        info!("announcing registrations on the network: {} (X86SIM_MDNS_ANNOUNCE={set})", if on { "yes" } else { "no" });
        on
    });
    on.then(net).flatten()
}

/// WSL 2 in its NAT networking (or another mode but mirrored): the LAN can't reach it
fn wsl_unreachable() -> bool {
    if !std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|r| r.contains("WSL2")) {
        return false;
    }
    let mode = crate::devlife::output_within(std::process::Command::new("wslinfo").arg("--networking-mode"), Duration::from_secs(5));
    // (no wslinfo: a WSL from before mirrored networking)
    mode.is_none_or(|o| String::from_utf8_lossy(&o.stdout).trim() != "mirrored")
}

/// A UDP socket on *:5353 (SO_REUSEADDR / SO_REUSEPORT, as avahi and mDNSResponder share it), in 224.0.0.251
fn open() -> std::io::Result<UdpSocket> {
    // SAFETY: plain socket calls on a descriptor this function owns
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let sock = UdpSocket::from_raw_fd(fd);
        let one: libc::c_int = 1;
        for opt in [libc::SO_REUSEADDR, libc::SO_REUSEPORT] {
            libc::setsockopt(fd, libc::SOL_SOCKET, opt, &one as *const _ as *const libc::c_void, 4);
        }
        let addr = libc::sockaddr_in { sin_family: libc::AF_INET as u16, sin_port: PORT.to_be(), sin_addr: libc::in_addr { s_addr: 0 }, sin_zero: [0; 8] };
        if libc::bind(fd, &addr as *const _ as *const libc::sockaddr, std::mem::size_of::<libc::sockaddr_in>() as u32) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        sock.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
        sock.set_multicast_ttl_v4(255)?;
        Ok(sock)
    }
}

/// The addresses the phone's services are reached at: the IPv4 address multicast goes out from, and the IPv6 ones
/// (link-local and global; not tentative, deprecated or temporary) of the default route's interface
fn host_addrs() -> Vec<(u16, Vec<u8>)> {
    let mut out = vec![];
    match UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect(SocketAddrV4::new(GROUP, PORT)).and_then(|_| s.local_addr())) {
        Ok(SocketAddr::V4(a)) => out.push((T_A, a.ip().octets().to_vec())),
        Ok(_) => {}
        Err(e) => debug!("no IPv4 address for multicast: {e}"),
    }
    let ifx = super::mdns::default_ifindex();
    // /proc/net/if_inet6: address (hex), interface index, prefix length, scope, flags, name
    for l in std::fs::read_to_string("/proc/net/if_inet6").unwrap_or_default().lines() {
        let p: Vec<&str> = l.split_whitespace().collect();
        let hex = |i: usize| u32::from_str_radix(p.get(i).copied().unwrap_or("x"), 16).ok();
        let ok = hex(1) == Some(ifx) && matches!(hex(3), Some(0x00 | 0x20)) && hex(4).is_some_and(|f| f & 0x69 == 0);
        let addr: Option<Vec<u8>> = p.first().unwrap_or(&"").as_bytes().chunks(2).map(|b| u8::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok()).collect();
        if let Some(a) = addr.filter(|a| ok && a.len() == 16) {
            out.push((T_AAAA, a));
        }
    }
    out
}

fn key(name: &str) -> String {
    let n = name.to_ascii_lowercase();
    if n.ends_with('.') {
        n
    } else {
        n + "."
    }
}

/// `label` (at most 63 bytes, cut at a character) before `rest`, in wire form
fn label_wire(label: &str, rest: &str) -> Vec<u8> {
    let mut end = label.len().min(63);
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    [&[end as u8][..], &label.as_bytes()[..end], &dns::name_to_wire(rest).unwrap_or(vec![0])].concat()
}

/// Wire names compare without case (a length byte is never a letter)
fn same(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn hash(parts: &[&[u8]]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    for p in parts {
        h.write(&p.to_ascii_lowercase());
    }
    h.finish()
}

/// The name after a conflict: "Name" -> "Name (2)" -> "Name (3)" for a service, "host" -> "host-2" for a host
fn renamed(label: &str, host: bool) -> String {
    let (open, close) = if host { ("-", "") } else { (" (", ")") };
    let stem = label.strip_suffix(close).and_then(|l| l.rsplit_once(open)).filter(|(_, n)| n.parse::<u32>().is_ok_and(|n| n >= 2));
    match stem {
        Some((base, n)) => format!("{base}{open}{}{close}", n.parse::<u32>().unwrap() + 1),
        None => format!("{label}{open}2{close}"),
    }
}

impl Held {
    fn get(&mut self, id: u64) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    fn host(&self) -> Option<&Entry> {
        self.entries.iter().find(|e| matches!(e.kind, Kind::Host))
    }

    fn owner(&self, e: &Entry) -> Vec<u8> {
        match &e.kind {
            Kind::Host => label_wire(&e.label, "local."),
            Kind::Svc(s, _) => label_wire(&e.label, &(s.rtype.clone() + "local.")),
        }
    }

    /// An entry's records: the unique ones (cache-flush) of its name first, then the shared PTRs of a service
    fn records(&self, e: &Entry) -> Vec<Rr> {
        let own = self.owner(e);
        let rr = |owner: Vec<u8>, rtype, flush, ttl, rdata| Rr { owner, rtype, flush, ttl, rdata };
        match &e.kind {
            Kind::Host => self.addrs.iter().map(|(t, a)| rr(own.clone(), *t, true, TTL_HOST, a.clone())).collect(),
            Kind::Svc(s, _) => {
                let Some(host) = self.host().map(|h| self.owner(h)) else { return vec![] };
                let ty = dns::name_to_wire(&(s.rtype.clone() + "local.")).unwrap_or(vec![0]);
                let mut r = vec![
                    rr(own.clone(), T_SRV, true, TTL_HOST, [&[0, 0, 0, 0][..], &s.port.to_be_bytes(), &host].concat()),
                    rr(own.clone(), T_TXT, true, TTL_OTHER, if s.txt.is_empty() { vec![0] } else { s.txt.clone() }),
                ];
                // port 0: a placeholder (dns_sd.h), its name held but not browsable
                if s.port != 0 {
                    r.push(rr(ty.clone(), T_PTR, false, TTL_OTHER, own));
                    r.push(rr(dns::name_to_wire("_services._dns-sd._udp.local.").unwrap_or(vec![0]), T_PTR, false, TTL_OTHER, ty));
                }
                r
            }
        }
    }

    fn live(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.state == State::Live)
    }

    /// Drops a service: the goodbyes it needs (TTL 0; not a PTR another live service still has; the host name's with
    /// the last service)
    fn take(&mut self, id: u64) -> Vec<Rr> {
        let Some(i) = self.entries.iter().position(|e| e.id == id) else { return vec![] };
        let mut bye = if self.entries[i].state == State::Live { self.records(&self.entries[i]) } else { vec![] };
        self.entries.remove(i);
        let kept: Vec<Rr> = self.live().flat_map(|e| self.records(e)).collect();
        bye.retain(|r| !kept.contains(r));
        if !self.entries.iter().any(|e| matches!(e.kind, Kind::Svc(..))) {
            if let Some(i) = self.entries.iter().position(|e| matches!(e.kind, Kind::Host)) {
                let host = self.entries.remove(i);
                if host.state == State::Live {
                    bye.extend(self.addrs.iter().map(|(t, a)| Rr { owner: self.owner(&host), rtype: *t, flush: true, ttl: 0, rdata: a.clone() }));
                }
            }
        }
        bye.iter_mut().for_each(|r| r.ttl = 0);
        bye
    }

    /// A record another host sent in a response: for a name this phone holds, with other data, it is a conflict (RFC
    /// 6762 9; while probing, any record of the name). Returns the live names to probe again.
    fn conflict(&mut self, r: &Record) -> Vec<u64> {
        let Some(owner) = dns::name_to_wire(&r.owner).filter(|_| r.ttl > 0) else { return vec![] };
        let hits: Vec<(u64, bool)> = self
            .entries
            .iter()
            .filter(|e| same(&self.owner(e), &owner))
            .map(|e| (e.id, self.records(e).iter().any(|x| x.flush && x.rtype == r.rtype && x.rdata == r.rdata)))
            .collect();
        let mut again = vec![];
        for (id, ours) in hits {
            let Some(e) = self.get(id) else { continue };
            let types = match e.kind {
                Kind::Host => [T_A, T_AAAA],
                Kind::Svc(..) => [T_SRV, T_TXT],
            };
            match e.state {
                State::Probing { lost, .. } => e.state = State::Probing { conflict: true, lost },
                State::Live if !ours && types.contains(&r.rtype) => {
                    debug!("conflict for live {:?} ({} {})", e.label, r.owner, r.rtype);
                    e.state = PROBING;
                    again.push(id);
                }
                State::Live => {}
            }
        }
        again
    }

    /// Another host's probe (its proposed records in `authority`) for a name this phone is probing: RFC 6762 8.2's
    /// tie-break, the lexicographically later records win; the loser probes again a second later
    fn tie_break(&mut self, authority: &[Record]) {
        let probing: Vec<(u64, Vec<u8>, Vec<(u16, Vec<u8>)>)> = self
            .entries
            .iter()
            .filter(|e| e.state != State::Live)
            .map(|e| (e.id, self.owner(e), self.records(e).into_iter().filter(|r| r.flush).map(|r| (r.rtype, r.rdata)).collect()))
            .collect();
        for (id, owner, mut ours) in probing {
            let mut theirs: Vec<(u16, Vec<u8>)> = authority.iter().filter(|r| dns::name_to_wire(&r.owner).is_some_and(|o| same(&o, &owner))).map(|r| (r.rtype, r.rdata.clone())).collect();
            ours.sort();
            theirs.sort();
            if !theirs.is_empty() && ours < theirs {
                if let Some(e) = self.get(id) {
                    debug!("lost the probe tie-break for {:?}", e.label);
                    e.state = State::Probing { conflict: false, lost: true };
                }
            }
        }
    }
}

impl Net {
    fn listen(&'static self) {
        let mut buf = vec![0u8; 9000];
        loop {
            let Ok((n, _)) = self.sock.recv_from(&mut buf) else { continue };
            if self.mine(&buf[..n]) {
                continue;
            }
            let Some(m) = dns::mdns_parse(&buf[..n]) else { continue };
            if m.response {
                self.check(m.answers.iter().chain(&m.additional));
                for mut r in m.answers.into_iter().chain(m.authority).chain(m.additional) {
                    r.owner = key(&r.owner);
                    self.heard_record(r);
                }
            } else {
                self.answer(&m);
            }
        }
    }

    /// Whether a packet is one this socket sent lately
    fn mine(&self, pkt: &[u8]) -> bool {
        let h = hash(&[pkt]);
        let mut s = self.sent.lock().unwrap();
        s.retain(|(_, t)| t.elapsed() < Duration::from_secs(5));
        s.iter().any(|(x, _)| *x == h)
    }

    fn send(&self, pkt: &[u8]) {
        self.sent.lock().unwrap().push_back((hash(&[pkt]), Instant::now()));
        if let Err(e) = self.sock.send_to(pkt, SocketAddrV4::new(GROUP, PORT)) {
            debug!("mdns send: {e}");
        }
    }

    fn heard_record(&self, r: Record) {
        let now = Instant::now();
        let added = {
            let mut c = self.cache.lock().unwrap();
            c.retain(|(_, until)| *until > now);
            let at = c.iter().position(|(x, _)| x.owner == r.owner && x.rtype == r.rtype && x.rdata == r.rdata);
            match (at, r.ttl) {
                (Some(i), 0) => {
                    c.remove(i);
                    Some(false)
                }
                (None, 0) => None,
                (Some(i), ttl) => {
                    c[i] = (r.clone(), now + Duration::from_secs(ttl.into()));
                    None
                }
                (None, ttl) => {
                    c.push((r.clone(), now + Duration::from_secs(ttl.into())));
                    Some(true)
                }
            }
        };
        self.heard.notify_all();
        if let Some(add) = added {
            debug!("mdns {} {} {} ttl {}", if add { "add" } else { "goodbye" }, r.owner, r.rtype, r.ttl);
            self.watches.lock().unwrap().retain(|(o, t, w, alive)| alive() && (*o != r.owner || *t != r.rtype || w(&r, add)));
        }
    }

    /// Records cached for (name, type)
    pub fn cached(&self, name: &str, rtype: u16) -> Vec<Record> {
        let (k, now) = (key(name), Instant::now());
        let c = self.cache.lock().unwrap();
        c.iter().filter(|(r, until)| r.owner == k && r.rtype == rtype && *until > now).map(|(r, until)| Record { ttl: (*until - now).as_secs() as u32, ..r.clone() }).collect()
    }

    /// Asks the network for (name, type)s
    pub fn ask(&self, questions: &[(&str, u16)]) {
        if let Some(q) = dns::mdns_query(questions) {
            self.send(&q);
        }
    }

    /// The records of (name, type): the cache's, else asked for and waited on until one comes or `wait` passes
    pub fn lookup(&self, name: &str, rtype: u16, wait: Duration) -> Vec<Record> {
        let end = Instant::now() + wait;
        let mut next_ask = Instant::now();
        let mut asked = Duration::from_millis(250);
        loop {
            let got = self.cached(name, rtype);
            let now = Instant::now();
            if !got.is_empty() || now >= end {
                return got;
            }
            if now >= next_ask {
                self.ask(&[(name, rtype)]);
                next_ask = now + asked;
                asked *= 2;
            }
            let g = self.cache.lock().unwrap();
            let _ = self.heard.wait_timeout(g, next_ask.min(end) - now);
        }
    }

    /// Calls `w` with the records of (name, type) cached now, then with each one heard or said goodbye to after,
    /// asking the network at once and again after 1, 3, 9, ... s (at most every hour), as mDNSResponder's continuous
    /// queries do, until `w` (or `alive`) answers false
    pub fn watch(&'static self, name: &str, rtype: u16, w: Watch, alive: Alive) {
        for r in self.cached(name, rtype) {
            if !w(&r, true) {
                return;
            }
        }
        self.watches.lock().unwrap().push((key(name), rtype, w, alive.clone()));
        let name = key(name);
        std::thread::spawn(move || {
            let mut pause = Duration::from_secs(1);
            while alive() {
                self.ask(&[(&name, rtype)]);
                let until = Instant::now() + pause;
                while alive() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(250));
                }
                pause = (pause * 3).min(Duration::from_secs(3600));
            }
            self.watches.lock().unwrap().retain(|(.., alive)| alive());
        });
    }

    // ---- announcing ----

    /// Publishes `svc` under the phone's host name (`host`, the label before ".local.": claimed with the first service,
    /// given up with the last); `named` hears the name it holds. Returns its handle for update_txt / withdraw.
    pub fn publish(&'static self, host: &str, svc: Service, named: Named) -> u64 {
        let mut h = self.held.lock().unwrap();
        let mut claim = vec![];
        if h.host().is_none() {
            h.next += 1;
            let id = h.next;
            h.addrs = host_addrs();
            h.entries.push(Entry { id, label: host.into(), kind: Kind::Host, state: PROBING });
            claim.push(id);
        }
        h.next += 1;
        let id = h.next;
        h.entries.push(Entry { id, label: svc.name.clone(), kind: Kind::Svc(svc, named), state: PROBING });
        claim.push(id);
        drop(h);
        for c in claim {
            self.claim(c);
        }
        id
    }

    /// A published service's TXT changed (DNSServiceUpdateRecord): announced again
    pub fn update_txt(&'static self, id: u64, txt: Vec<u8>) {
        let mut h = self.held.lock().unwrap();
        let Some(Entry { kind: Kind::Svc(s, _), state, .. }) = h.get(id) else { return };
        s.txt = txt;
        if *state == State::Live {
            drop(h);
            self.announce(id);
        }
    }

    /// Takes a service off the network (goodbyes, TTL 0), and the host name with the last one
    pub fn withdraw(&self, id: u64) {
        let bye = self.held.lock().unwrap().take(id);
        if !bye.is_empty() {
            debug!("goodbye for {} records", bye.len());
            self.send(&dns::mdns_message(true, &[], [&bye, &[], &[]]));
        }
    }

    /// Takes every service off the network (the responder is stopping)
    pub fn withdraw_all(&self) {
        let ids: Vec<u64> = self.held.lock().unwrap().entries.iter().filter(|e| matches!(e.kind, Kind::Svc(..))).map(|e| e.id).collect();
        for id in ids {
            self.withdraw(id);
        }
    }

    /// Probes an entry's name (RFC 6762 8.1: three queries 250 ms apart after a random 0-250 ms, its records in the
    /// authority section), renames it on a conflict, then announces it. A service waits for the host name.
    fn claim(&'static self, id: u64) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(dns::rand16() as u64 % 250));
            let (mut conflicts, mut probe) = (0, true);
            loop {
                let rounds = if std::mem::replace(&mut probe, true) { 0..3 } else { 0..0 };
                for i in rounds {
                    let pkt = {
                        let h = self.held.lock().unwrap();
                        let Some(e) = h.entries.iter().find(|e| e.id == id) else { return };
                        let unique: Vec<Rr> = h.records(e).into_iter().filter(|r| r.flush).map(|r| Rr { flush: false, ..r }).collect();
                        dns::mdns_message(false, &[(h.owner(e), T_ANY, i == 0)], [&[], &unique, &[]])
                    };
                    self.send(&pkt);
                    std::thread::sleep(PROBE_GAP);
                }
                let mut h = self.held.lock().unwrap();
                // another registration on this phone with the name (its packets are not read back): a conflict too
                let dup = h.entries.iter().find(|e| e.id == id).is_some_and(|e| {
                    let own = h.owner(e);
                    h.entries.iter().any(|o| o.id != id && matches!(o.kind, Kind::Svc(..)) && (o.state == State::Live || o.id < id) && same(&h.owner(o), &own))
                });
                let Some(e) = h.get(id) else { return };
                if let (true, State::Probing { lost, .. }) = (dup, e.state) {
                    e.state = State::Probing { conflict: true, lost };
                }
                match e.state {
                    State::Probing { lost: true, .. } => {
                        e.state = PROBING;
                        drop(h);
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                    State::Probing { conflict: true, .. } => {
                        conflicts += 1;
                        e.state = PROBING;
                        let (old, host) = (e.label.clone(), matches!(e.kind, Kind::Host));
                        if let Kind::Svc(Service { rename: false, .. }, named) = &e.kind {
                            let named = named.clone();
                            h.entries.retain(|e| e.id != id);
                            drop(h);
                            info!("name conflict for {old:?}: not renamed (NoAutoRename)");
                            named(None);
                            return;
                        }
                        e.label = renamed(&old, host);
                        info!("name conflict for {old:?}: now {:?}", e.label);
                        drop(h);
                        // (RFC 6762 8.1: after 15 conflicts in 10 s, wait 5 s between attempts)
                        if conflicts >= 15 {
                            std::thread::sleep(Duration::from_secs(5));
                        }
                        continue;
                    }
                    _ => {}
                }
                let svc = matches!(e.kind, Kind::Svc(..));
                if svc && h.host().is_none_or(|x| x.state != State::Live) {
                    // the host name first (its own claim); a conflict heard meanwhile still counts
                    drop(h);
                    std::thread::sleep(Duration::from_millis(50));
                    probe = false;
                    continue;
                }
                let Some(e) = h.get(id) else { return };
                e.state = State::Live;
                let label = e.label.clone();
                let named = if let Kind::Svc(_, n) = &e.kind { Some(n.clone()) } else { None };
                // the services announced before a host rename point at its new name
                let again: Vec<u64> = if named.is_none() { h.live().filter(|x| matches!(x.kind, Kind::Svc(..))).map(|x| x.id).collect() } else { vec![] };
                drop(h);
                debug!("claimed {label:?}");
                if let Some(n) = named {
                    n(Some(&label));
                }
                self.announce(id);
                for x in again {
                    self.announce(x);
                }
                return;
            }
        });
    }

    /// Announces an entry's records (RFC 6762 8.3: unsolicited responses, 1 s and 2 s apart); a service's come with
    /// the host's addresses
    fn announce(&'static self, id: u64) {
        std::thread::spawn(move || {
            for wait in [0, 1, 2] {
                std::thread::sleep(Duration::from_secs(wait));
                let pkt = {
                    let h = self.held.lock().unwrap();
                    let Some(e) = h.live().find(|e| e.id == id) else { return };
                    let mut recs = h.records(e);
                    if matches!(e.kind, Kind::Svc(..)) {
                        recs.extend(h.host().map(|x| h.records(x)).unwrap_or_default());
                    }
                    dns::mdns_message(true, &[], [&recs, &[], &[]])
                };
                self.send(&pkt);
            }
        });
    }

    /// A response from another host: one of its records for a name this phone holds, with other data, is a conflict
    /// (RFC 6762 9; while probing, any record of the name): a live name is probed again
    fn check<'a>(&'static self, recs: impl Iterator<Item = &'a Record>) {
        let again: Vec<u64> = {
            let mut h = self.held.lock().unwrap();
            recs.flat_map(|r| h.conflict(r)).collect()
        };
        for id in again {
            self.claim(id);
        }
    }

    /// A query: a probe decides a tie-break; questions for what this phone holds are answered by multicast, with the
    /// records a resolver needs next as additional ones
    fn answer(&self, m: &Mdns) {
        let mut h = self.held.lock().unwrap();
        h.tie_break(&m.authority);
        let held: Vec<Rr> = h.live().flat_map(|e| h.records(e)).collect();
        let known = |r: &Rr| m.answers.iter().any(|k| k.rtype == r.rtype && k.rdata == r.rdata && k.ttl >= r.ttl / 2 && dns::name_to_wire(&k.owner).is_some_and(|o| same(&o, &r.owner)));
        let mut ans: Vec<Rr> = vec![];
        for (name, qt, _) in &m.questions {
            for r in held.iter().filter(|r| same(&r.owner, name) && (*qt == r.rtype || *qt == T_ANY)) {
                if !ans.contains(r) && !known(r) {
                    ans.push(r.clone());
                }
            }
        }
        // at most once a second (a quarter second to defend a name against a probe)
        let gap = if m.authority.is_empty() { Duration::from_secs(1) } else { Duration::from_millis(250) };
        ans.retain(|r| h.last.get(&hash(&[&r.owner, &r.rtype.to_be_bytes(), &r.rdata])).is_none_or(|t| t.elapsed() >= gap));
        if ans.is_empty() {
            return;
        }
        let host: Vec<Rr> = h.host().filter(|x| x.state == State::Live).map(|x| h.records(x)).unwrap_or_default();
        let mut add: Vec<Rr> = vec![];
        for a in &ans {
            let inst = h.live().find(|e| a.rtype == T_PTR && matches!(e.kind, Kind::Svc(..)) && same(&h.owner(e), &a.rdata));
            let mut extra: Vec<Rr> = inst.map(|e| h.records(e).into_iter().filter(|r| r.flush).collect()).unwrap_or_default();
            if inst.is_some() || a.rtype == T_SRV {
                extra.extend(host.iter().cloned());
            }
            for r in extra {
                if !ans.contains(&r) && !add.contains(&r) {
                    add.push(r);
                }
            }
        }
        let now = Instant::now();
        h.last.retain(|_, t| t.elapsed() < Duration::from_secs(10));
        for r in &ans {
            h.last.insert(hash(&[&r.owner, &r.rtype.to_be_bytes(), &r.rdata]), now);
        }
        drop(h);
        self.send(&dns::mdns_message(true, &[], [&ans, &[], &add]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames() {
        // mDNSResponder's: a service gets " (2)", " (3)", ...; a host name "-2", "-3"
        assert_eq!(renamed("Game", false), "Game (2)");
        assert_eq!(renamed("Game (2)", false), "Game (3)");
        assert_eq!(renamed("Game (x)", false), "Game (x) (2)");
        assert_eq!(renamed("cachy-iPhone", true), "cachy-iPhone-2");
        assert_eq!(renamed("cachy-iPhone-2", true), "cachy-iPhone-3");
        assert_eq!(renamed("cachy-18", true), "cachy-19");
    }

    fn w(n: &str) -> Vec<u8> {
        dns::name_to_wire(n).unwrap()
    }

    /// A phone "box-iPhone" (live) with live services "My Game" (id 2) and "Other" (id 3) of type _game._tcp
    fn held() -> Held {
        let mut h = Held { addrs: vec![(T_A, vec![192, 168, 1, 9])], ..Default::default() };
        h.entries.push(Entry { id: 1, label: "box-iPhone".into(), kind: Kind::Host, state: State::Live });
        for (id, name) in [(2, "My Game"), (3, "Other")] {
            let svc = Service { name: name.into(), rtype: "_game._tcp.".into(), port: 8080, txt: vec![], rename: true };
            h.entries.push(Entry { id, label: name.into(), kind: Kind::Svc(svc, Arc::new(|_| {})), state: State::Live });
        }
        h
    }

    fn rec(owner: &str, rtype: u16, rdata: &[u8]) -> Record {
        Record { owner: owner.into(), rtype, rdata: rdata.to_vec(), ttl: 120 }
    }

    #[test]
    fn goodbyes() {
        let mut h = held();
        // the first service: its SRV, TXT and instance PTR; the type's PTR stays (Other has it too)
        let bye = h.take(2);
        assert_eq!(bye.iter().map(|r| (r.rtype, r.ttl)).collect::<Vec<_>>(), vec![(T_SRV, 0), (T_TXT, 0), (T_PTR, 0)]);
        assert_eq!(bye[2].rdata, w("My\\032Game._game._tcp.local."));
        // the last one: all its records, and the host name's address
        let bye = h.take(3);
        assert_eq!(bye.iter().map(|r| r.rtype).collect::<Vec<_>>(), vec![T_SRV, T_TXT, T_PTR, T_PTR, T_A]);
        assert!(bye.iter().all(|r| r.ttl == 0) && h.entries.is_empty());
        assert!(h.take(3).is_empty());
    }

    #[test]
    fn conflicts() {
        let mut h = held();
        let srv = h.records(&h.entries[1])[0].rdata.clone();
        // its own data again (the phone's earlier run) and another type are no conflict for a live name
        assert!(h.conflict(&rec("my game._game._tcp.local.", T_SRV, &srv)).is_empty());
        assert!(h.conflict(&rec("My\\032Game._game._tcp.local.", 47, &[0])).is_empty());
        // another host's SRV for it is: probed again
        assert_eq!(h.conflict(&rec("My\\032Game._game._tcp.local.", T_SRV, &[0, 0, 0, 0, 0, 80, 0])), vec![2]);
        assert_eq!(h.entries[1].state, PROBING);
        // while probing, any record of the name; a goodbye never
        assert!(h.conflict(&Record { ttl: 0, ..rec("My\\032Game._game._tcp.local.", 47, &[0]) }).is_empty());
        assert_eq!(h.entries[1].state, PROBING);
        h.conflict(&rec("My\\032Game._game._tcp.local.", 47, &[0]));
        assert_eq!(h.entries[1].state, State::Probing { conflict: true, lost: false });
        // the host name's address from someone else
        assert_eq!(h.conflict(&rec("BOX-iphone.local.", T_A, &[10, 0, 0, 1])), vec![1]);
    }

    #[test]
    fn probe_tie_break() {
        let mut h = held();
        h.entries[1].state = PROBING;
        let srv = h.records(&h.entries[1])[0].rdata.clone();
        // the same service on another host: the same TXT, its SRV on another port; compared sorted by type, so the SRVs
        // decide: an earlier one (port 8080 = 0x1f90 here) loses to ours, a later one wins
        let other = |port: u8| [rec("My\\032Game._game._tcp.local.", T_SRV, &[&srv[..5], &[port], &srv[6..]].concat()), rec("My\\032Game._game._tcp.local.", T_TXT, &[0])];
        h.tie_break(&other(0x8f));
        assert_eq!(h.entries[1].state, PROBING);
        h.tie_break(&other(0x91));
        assert_eq!(h.entries[1].state, State::Probing { conflict: false, lost: true });
    }

    #[test]
    fn records() {
        let h = held();
        let r = h.records(&h.entries[1]);
        // SRV to the phone's host name on the app's port, an empty TXT as one zero byte, the PTRs shared
        assert_eq!((r[0].rtype, r[0].flush, r[0].ttl), (T_SRV, true, TTL_HOST));
        assert_eq!(r[0].owner, w("My\\032Game._game._tcp.local."));
        assert_eq!(r[0].rdata, [&[0, 0, 0, 0, 0x1f, 0x90][..], &w("box-iPhone.local.")].concat());
        assert_eq!((r[1].rtype, &r[1].rdata, r[1].ttl), (T_TXT, &vec![0], TTL_OTHER));
        assert_eq!((r[2].owner.clone(), r[2].flush, r[2].rdata.clone()), (w("_game._tcp.local."), false, r[0].owner.clone()));
        assert_eq!((r[3].owner.clone(), r[3].rdata.clone()), (w("_services._dns-sd._udp.local."), w("_game._tcp.local.")));
        assert_eq!(h.records(&h.entries[0]), vec![Rr { owner: w("box-iPhone.local."), rtype: T_A, flush: true, ttl: TTL_HOST, rdata: vec![192, 168, 1, 9] }]);
        // names compare without case
        assert!(same(&w("MY\\032GAME._Game._tcp.local."), &r[0].owner));
        // a placeholder (port 0) has no PTRs: browsers don't see it
        let mut h = h;
        if let Kind::Svc(s, _) = &mut h.entries[1].kind {
            s.port = 0;
        }
        assert_eq!(h.records(&h.entries[1]).iter().map(|r| r.rtype).collect::<Vec<_>>(), vec![T_SRV, T_TXT]);
    }
}
