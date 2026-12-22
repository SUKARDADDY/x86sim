//! mDNSResponder stand-in (`x86sim ctl mdnsresponder SOCKET`, the boot): every process's libsystem_dnssd talks to
//! /var/run/mDNSResponder, linked to SOCKET, as the simulator talks to the Mac's daemon. Protocol: Apple's
//! mDNSShared/dnssd_ipc.h, VERSION 1: a 28-byte big-endian header (version, datalen, ipc_flags, op, client_context[8]
//! echoed raw, reg_index) and data. A request's 4-byte error code goes back on its connection, or on the socketpair end
//! a subordinate request (shared connection, record operations) sent with SCM_RIGHTS (its data then starts with an
//! empty control path). Replies: header with the reply op, then flags, interface, error and the operation's fields.
//! Answered: GetAddrInfo and QueryRecord (real DNS, services::dns; /etc/hosts as a fallback), GetProperty, GetPID, and
//! Bonjour on the device itself: registered services are found by Browse, Resolve and QueryRecord SRV/TXT, the
//! registering host's "<hostname>.local." is loopback; and, as the Mac's daemon answers Apple's simulator, the host's
//! network by multicast DNS (services::mdnsnet): its services in Browse / Resolve, its `.local` names in QueryRecord
//! and GetAddrInfo. A registration is also announced there (X86SIM_MDNS_ANNOUNCE; not a local-only one), probed and
//! renamed on a conflict, its reply carrying the name it got; a TXT update (DNSServiceUpdateRecord) is announced again.
//! Other record operations, Reconfirm, SetDomain, NAT port mapping (unsupported) and EnumerateDomains ("local.") are
//! accepted. Every request is logged at debug (X86SIM_LOG=x86sim_core::services::mdns=debug).
use super::dns::{self, Lookup, Record};
use super::mdnsnet;
use std::collections::HashSet;
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tracing::debug;

const VERSION: u32 = 1;
const IPC_FLAGS_NOREPLY: u32 = 1;
const IPC_FLAGS_NOERRSD: u32 = 4;
const CONNECTION: u32 = 1;
const REG_RECORD: u32 = 2;
const REMOVE_RECORD: u32 = 3;
const ENUMERATION: u32 = 4;
const REG_SERVICE: u32 = 5;
const BROWSE: u32 = 6;
const RESOLVE: u32 = 7;
const QUERY: u32 = 8;
const RECONFIRM: u32 = 9;
const ADD_RECORD: u32 = 10;
const UPDATE_RECORD: u32 = 11;
const SETDOMAIN: u32 = 12;
const GETPROPERTY: u32 = 13;
const PORT_MAPPING: u32 = 14;
const ADDRINFO: u32 = 15;
const GETPID: u32 = 17;
const RELEASE: u32 = 18;
const CONNECTION_DELEGATE: u32 = 19;
const CANCEL: u32 = 63;
/// enumeration_reply_op (64) .. addrinfo_reply_op (72)
fn reply_op(op: u32) -> u32 {
    match op {
        ENUMERATION..=QUERY => op + 60,
        REG_RECORD => 69,
        GETPROPERTY..=ADDRINFO => op + 57,
        _ => 0,
    }
}
const F_ADD: u32 = 0x2;
const F_DEFAULT: u32 = 0x4;
const F_NO_AUTO_RENAME: u32 = 0x8;
/// kDNSServiceInterfaceIndexLocalOnly: a registration for this device only
const IF_LOCAL_ONLY: u32 = u32::MAX;
/// an update_record_request's reg_index for a service's own TXT record
const TXT_RECORD_INDEX: u32 = u32::MAX;
const ERR_NAMECONFLICT: i32 = -65548;
const F_RETURN_INTERMEDIATES: u32 = 0x1000;
const F_TIMEOUT: u32 = 0x10000;
const ERR_NONE: i32 = 0;
const ERR_NOSUCHNAME: i32 = -65538;
const ERR_BADPARAM: i32 = -65540;
const ERR_NOSUCHRECORD: i32 = -65554;
const ERR_NATPM_UNSUPPORTED: i32 = -65564;
const T_A: u16 = 1;
const T_AAAA: u16 = 28;
const T_CNAME: u16 = 5;
const T_TXT: u16 = 16;
const T_SRV: u16 = 33;
const T_PTR: u16 = 12;
/// how long a `.local` question waits for the network's answer (mDNSResponder's first queries span ~3 s)
const NET_WAIT: Duration = Duration::from_secs(3);
/// mDNSResponder's probing before a registration is answered
const REG_PROBE: Duration = Duration::from_millis(750);

/// The Linux interface of the IPv4 default route (answers carry the interface they came in on, as the real daemon's
/// do). Darling's interface list (NET_RT_IFLIST, getifaddrs) is Linux's, so the index means the same.
pub fn default_ifindex() -> u32 {
    let t = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    let dev = t.lines().skip(1).map(|l| l.split_whitespace().collect::<Vec<_>>()).find(|p| p.len() > 3 && p[1] == "00000000" && u32::from_str_radix(p[3], 16).is_ok_and(|f| f & 2 != 0));
    let idx = dev.and_then(|p| std::fs::read_to_string(format!("/sys/class/net/{}/ifindex", p[0])).ok());
    idx.and_then(|i| i.trim().parse().ok()).unwrap_or(0)
}

#[derive(Debug)]
struct Short;

/// Big-endian field reader over a request's data (dnssd_ipc.c's get_* functions)
struct Reader<'a> {
    d: &'a [u8],
    p: usize,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Short> {
        let b = self.d.get(self.p..self.p + N).ok_or(Short)?;
        self.p += N;
        Ok(b.try_into().unwrap())
    }
    fn u32(&mut self) -> Result<u32, Short> {
        self.take().map(u32::from_be_bytes)
    }
    fn u16(&mut self) -> Result<u16, Short> {
        self.take().map(u16::from_be_bytes)
    }
    fn raw(&mut self, n: usize) -> Vec<u8> {
        let a = self.p.min(self.d.len());
        let v = self.d[a..(self.p + n).min(self.d.len())].to_vec();
        self.p += n;
        v
    }
    fn string(&mut self) -> Result<String, Short> {
        let rest = self.d.get(self.p..).ok_or(Short)?;
        let e = rest.iter().position(|&b| b == 0).ok_or(Short)?;
        let v = String::from_utf8_lossy(&rest[..e]).into_owned();
        self.p += e + 1;
        Ok(v)
    }
}

fn s(v: &str) -> Vec<u8> {
    let mut b = v.as_bytes().to_vec();
    b.push(0);
    b
}

/// "_x._tcp" / "_x._tcp." -> "_x._tcp." (lower case: DNS names compare case-insensitively; subtypes ignored)
pub fn norm_type(regtype: &str) -> String {
    dotted(&regtype.split(',').next().unwrap_or("").to_lowercase())
}

pub fn norm_domain(domain: &str) -> String {
    dotted(&if domain.is_empty() { "local.".to_string() } else { domain.to_lowercase() })
}

fn dotted(name: &str) -> String {
    if name.ends_with('.') {
        name.to_string()
    } else {
        name.to_string() + "."
    }
}

/// DNSServiceConstructFullName's escaping of a service instance name
pub fn escape_label(name: &str) -> String {
    name.chars().flat_map(|c| if c == '.' || c == '\\' { vec!['\\', c] } else { vec![c] }).collect()
}

fn wire_name(name: &str) -> Vec<u8> {
    name.trim_end_matches('.').split('.').flat_map(|l| std::iter::once(l.len() as u8).chain(l.bytes())).chain([0]).collect()
}

fn short_host() -> String {
    let h = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    h.trim().split('.').next().unwrap_or("").to_string()
}

fn local_host() -> String {
    short_host() + ".local."
}

/// The phone's host name on the network (before ".local."): the host's, then the phone's name ("cachy-iPhone-18-Pro"),
/// letters, digits and hyphens, at most 63 bytes
pub fn host_label(phone: &str) -> String {
    let p: String = phone.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let p = p.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
    let mut l = [short_host(), p].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
    l.truncate(63);
    l.trim_end_matches('-').to_string()
}

type Ctx = [u8; 8];
type Key = (u64, Ctx);

#[derive(Clone, Debug)]
struct Reg {
    name: String,
    rtype: String,
    domain: String,
    host: String,
    port: Vec<u8>,
    txt: Vec<u8>,
    ifindex: u32,
    live: bool,
    /// the type and domain as the client gave them, for its replies
    asked: (String, String),
    /// its handle on the network (services::mdnsnet), when announced there
    published: Option<u64>,
}

impl Reg {
    fn reply_body(&self) -> Vec<u8> {
        [s(&self.name), s(&self.asked.0), s(&self.asked.1)].concat()
    }
}

/// A client connection (the write side; its reader runs on its own thread)
pub struct Conn {
    id: u64,
    sock: Mutex<UnixStream>,
    cancelled: Mutex<HashSet<Ctx>>,
    closed: AtomicBool,
}

impl Conn {
    /// Whether operation ctx is still wanted (not cancelled, the connection open)
    fn alive(self: &Arc<Self>, ctx: Ctx) -> mdnsnet::Alive {
        let c = self.clone();
        Arc::new(move || !c.closed.load(Ordering::SeqCst) && !c.cancelled.lock().unwrap().contains(&ctx))
    }

    fn send(&self, data: &[u8]) -> bool {
        self.sock.lock().unwrap().write_all(data).is_ok()
    }

    /// header (version, length, ipc flags, op, context, reg index), then flags, interface, error and `body`
    fn reply(&self, op: u32, ctx: &Ctx, flags: u32, ifindex: u32, err: i32, body: &[u8]) {
        if self.closed.load(Ordering::SeqCst) || self.cancelled.lock().unwrap().contains(ctx) {
            return;
        }
        let head = [VERSION, 12 + body.len() as u32, 0, op].map(u32::to_be_bytes).concat();
        self.send(&[&head, &ctx[..], &[0; 4], &flags.to_be_bytes(), &ifindex.to_be_bytes(), &err.to_be_bytes(), body].concat());
    }
}

#[derive(Default)]
struct Registry {
    regs: Vec<(Key, Reg)>,
    browses: Vec<(Key, (String, String), Arc<Conn>)>,
}

/// The daemon: Bonjour on this device (registrations and browses of every client connection)
pub struct Server {
    ifindex: u32,
    reg: Mutex<Registry>,
    next: AtomicU64,
    /// the phone's host name on the network (host_label)
    net_host: String,
}

fn browse_body(r: &Reg) -> Vec<u8> {
    [s(&r.name), s(&r.rtype), s(&r.domain)].concat()
}

impl Server {
    /// An answer's interface: the one asked about, else the default route's
    fn iface(&self, ifindex: u32) -> u32 {
        if ifindex != 0 {
            ifindex
        } else {
            self.ifindex
        }
    }

    fn notify(&self, rg: &Registry, reg: &Reg, add: bool) {
        for (k, (t, d), conn) in &rg.browses {
            if *t == reg.rtype && *d == reg.domain {
                conn.reply(reply_op(BROWSE), &k.1, if add { F_ADD } else { 0 }, self.iface(reg.ifindex), ERR_NONE, &browse_body(reg));
            }
        }
    }

    /// A registration: announced on the host's network (mdnsnet::announcing) when it is for every interface, in
    /// `local.` and on this host; else on the device only, after the time probing would take. Either way, once its
    /// name is settled, browsers hear of it and the client gets the reply (`reply`).
    fn register(self: &Arc<Self>, conn: &Arc<Conn>, ctx: Ctx, flags: u32, reg: Reg, reply: bool) {
        let key = (conn.id, ctx);
        let own_host = reg.host.eq_ignore_ascii_case(&local_host());
        let net = mdnsnet::announcing().filter(|_| reg.ifindex != IF_LOCAL_ONLY && reg.domain == "local." && own_host);
        let svc = net.map(|_| mdnsnet::Service {
            name: reg.name.clone(),
            rtype: reg.rtype.clone(),
            port: u16::from_be_bytes([reg.port.first().copied().unwrap_or(0), reg.port.get(1).copied().unwrap_or(0)]),
            txt: reg.txt.clone(),
            rename: flags & F_NO_AUTO_RENAME == 0,
        });
        let old = {
            let mut rg = self.reg.lock().unwrap();
            match rg.regs.iter_mut().find(|r| r.0 == key) {
                Some(r) => std::mem::replace(&mut r.1, reg).published,
                None => {
                    rg.regs.push((key, reg));
                    None
                }
            }
        };
        if let (Some(id), Some(n)) = (old, mdnsnet::opened()) {
            n.withdraw(id);
        }
        let (me, c) = (self.clone(), conn.clone());
        let named = move |name: Option<&str>| me.named(&c, ctx, name, reply);
        let net = net.zip(svc);
        match net {
            Some((n, svc)) => {
                let id = n.publish(&self.net_host, svc, Arc::new(named));
                let mut rg = self.reg.lock().unwrap();
                match rg.regs.iter_mut().find(|r| r.0 == key) {
                    Some(r) => r.1.published = Some(id),
                    // (cancelled meanwhile)
                    None => n.withdraw(id),
                }
            }
            None => {
                let name = self.reg.lock().unwrap().regs.iter().find(|r| r.0 == key).map(|r| r.1.name.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(REG_PROBE);
                    named(name.as_deref());
                });
            }
        }
    }

    /// A registration's name is settled (probed, or renamed after a conflict on the network): browsers hear of it and
    /// the client gets its reply with the name. None: a conflict it may not be renamed out of (kDNSServiceFlagsNoAutoRename):
    /// it goes, with kDNSServiceErr_NameConflict.
    fn named(&self, conn: &Conn, ctx: Ctx, name: Option<&str>, reply: bool) {
        let mut rg = self.reg.lock().unwrap();
        let Some(i) = rg.regs.iter().position(|r| r.0 == (conn.id, ctx)) else { return };
        let old = rg.regs[i].1.clone();
        let Some(name) = name else {
            rg.regs.remove(i);
            if old.live {
                self.notify(&rg, &old, false);
            }
            drop(rg);
            conn.reply(reply_op(REG_SERVICE), &ctx, 0, old.ifindex, ERR_NAMECONFLICT, &old.reply_body());
            return;
        };
        if old.live && old.name == name {
            return;
        }
        if old.live {
            self.notify(&rg, &old, false);
        }
        let reg = &mut rg.regs[i].1;
        (reg.name, reg.live) = (name.to_string(), true);
        let reg = reg.clone();
        self.notify(&rg, &reg, true);
        drop(rg);
        if reply {
            // after probing, as mDNSResponder: an immediate reply to a register + cancel crashed libsystem_dnssd (NULL
            // callback); reply() drops it once the client cancelled or closed
            conn.reply(reply_op(REG_SERVICE), &ctx, F_ADD, reg.ifindex, ERR_NONE, &reg.reply_body());
        }
    }

    /// DNSServiceUpdateRecord of a registration's own TXT record
    fn update_txt(&self, conn: &Conn, ctx: Ctx, txt: Vec<u8>) {
        let txt = if txt.is_empty() { vec![0] } else { txt };
        let mut rg = self.reg.lock().unwrap();
        let Some((_, reg)) = rg.regs.iter_mut().find(|r| r.0 == (conn.id, ctx)) else { return };
        reg.txt = txt.clone();
        let id = reg.published;
        drop(rg);
        if let (Some(id), Some(n)) = (id, mdnsnet::opened()) {
            n.update_txt(id, txt);
        }
    }

    fn browse(&self, conn: &Arc<Conn>, ctx: Ctx, regtype: String, domain: String) {
        let mut rg = self.reg.lock().unwrap();
        let key = (conn.id, ctx);
        match rg.browses.iter_mut().find(|b| b.0 == key) {
            Some(b) => b.1 = (regtype.clone(), domain.clone()),
            None => rg.browses.push((key, (regtype.clone(), domain.clone()), conn.clone())),
        }
        for (_, reg) in &rg.regs {
            if reg.live && reg.rtype == regtype && reg.domain == domain {
                conn.reply(reply_op(BROWSE), &ctx, F_ADD, self.iface(reg.ifindex), ERR_NONE, &browse_body(reg));
            }
        }
    }

    /// a cancelled operation (ctx) or a closed connection (ctx None): its registrations go (goodbyes on the network),
    /// browsers hear it
    fn forget(&self, conn: &Conn, ctx: Option<Ctx>) {
        let mut rg = self.reg.lock().unwrap();
        let hit = |k: &Key| k.0 == conn.id && ctx.is_none_or(|c| k.1 == c);
        let gone = rg.regs.extract_if(.., |r| hit(&r.0)).map(|r| r.1).collect::<Vec<_>>();
        for reg in gone.iter().filter(|r| r.live) {
            self.notify(&rg, reg, false);
        }
        rg.browses.retain(|b| !hit(&b.0));
        drop(rg);
        if let Some(n) = mdnsnet::opened() {
            gone.iter().filter_map(|r| r.published).for_each(|id| n.withdraw(id));
        }
    }

    fn find(&self, name: &str, regtype: &str, domain: &str) -> Option<Reg> {
        self.reg.lock().unwrap().regs.iter().map(|r| &r.1).find(|r| r.name == name && r.rtype == regtype && r.domain == domain).cloned()
    }

    fn local_hosts(&self) -> HashSet<String> {
        self.reg.lock().unwrap().regs.iter().map(|r| r.1.host.to_lowercase()).collect()
    }

    /// rdata list for SRV / TXT of a registered service's full name, A / AAAA of a registering host; None if the name
    /// is not ours
    fn local_records(&self, name: &str, rrtype: u16) -> Option<Vec<Vec<u8>>> {
        let n = dotted(name).to_lowercase();
        let rg = self.reg.lock().unwrap();
        for (_, reg) in &rg.regs {
            let full = (escape_label(&reg.name) + "." + &reg.rtype + &reg.domain).to_lowercase();
            if n == full {
                return Some(match rrtype {
                    T_TXT => vec![reg.txt.clone()],
                    T_SRV => vec![[vec![0, 0, 0, 0], reg.port.clone(), wire_name(&reg.host)].concat()],
                    _ => Vec::new(),
                });
            }
            if n == reg.host.to_lowercase() {
                return Some(match rrtype {
                    T_A => vec![Ipv4Addr::LOCALHOST.octets().to_vec()],
                    T_AAAA => vec![Ipv6Addr::LOCALHOST.octets().to_vec()],
                    _ => Vec::new(),
                });
            }
        }
        None
    }
}

// ---- lookups (worker threads) ----

/// The host's resolver settings, read at the first lookup that needs them
fn conf() -> Option<&'static dns::Conf> {
    static C: OnceLock<Option<dns::Conf>> = OnceLock::new();
    C.get_or_init(|| std::fs::read_to_string("/etc/resolv.conf").ok().and_then(|t| dns::read_conf(&t))).as_ref()
}

/// [(owner, type, rdata, ttl)] for name/rrtype from the host's resolver, the CNAME chain first; [] if the name has no
/// such record; None if the name doesn't exist
fn lookup(name: &str, rrtype: u16) -> Option<Vec<Record>> {
    // (no resolver configuration: no records, so /etc/hosts still answers)
    let Some(c) = conf() else { return Some(Vec::new()) };
    match dns::resolve(c, name, rrtype) {
        Lookup::Records(r) => Some(r),
        Lookup::NxDomain => None,
    }
}

/// getaddrinfo's addresses of `host`: /etc/hosts, localhost and the like (nsswitch)
fn system_addrs(host: &str, v6: bool) -> Vec<Vec<u8>> {
    use std::net::{IpAddr, ToSocketAddrs};
    let addrs = (host, 0).to_socket_addrs().into_iter().flatten();
    addrs
        .filter_map(|a| match a.ip() {
            IpAddr::V4(ip) if !v6 => Some(ip.octets().to_vec()),
            IpAddr::V6(ip) if v6 => Some(ip.octets().to_vec()),
            _ => None,
        })
        .collect()
}

/// A multicast DNS name (in `local.`, or a link-local reverse lookup)
fn is_local(name: &str) -> bool {
    let n = dotted(name).to_ascii_lowercase();
    n.ends_with(".local.") || n.ends_with(".254.169.in-addr.arpa.")
}

fn rr(name: &str, t: u16, class: u16, rdata: &[u8], ttl: u32) -> Vec<u8> {
    [&s(name), &t.to_be_bytes()[..], &class.to_be_bytes(), &(rdata.len() as u16).to_be_bytes(), rdata, &ttl.to_be_bytes()].concat()
}

fn do_addrinfo(srv: &Server, conn: &Conn, ctx: Ctx, flags: u32, ifindex: u32, proto: u32, host: String) {
    let want: Vec<u16> = [(1, T_A), (2, T_AAAA)].into_iter().filter(|(b, _)| proto & b != 0 || proto == 0).map(|(_, t)| t).collect();
    let iface = srv.iface(ifindex);
    let hostdot = dotted(&host);
    if srv.local_hosts().contains(&hostdot.to_lowercase()) {
        // a registered service's target: this device
        for &t in &want {
            let rdata = if t == T_A { Ipv4Addr::LOCALHOST.octets().to_vec() } else { Ipv6Addr::LOCALHOST.octets().to_vec() };
            conn.reply(reply_op(ADDRINFO), &ctx, F_ADD, iface, ERR_NONE, &rr(&hostdot, t, 1, &rdata, 120));
        }
        debug!("  -> {host} local service host: loopback");
        return;
    }
    if let Some(n) = mdnsnet::net().filter(|_| is_local(&hostdot)) {
        let mut any = false;
        for &t in &want {
            for x in n.lookup(&hostdot, t, NET_WAIT) {
                conn.reply(reply_op(ADDRINFO), &ctx, F_ADD, iface, ERR_NONE, &rr(&hostdot, t, 1, &x.rdata, x.ttl));
                any = true;
            }
        }
        debug!("  -> {host} multicast DNS: {}", if any { "answered" } else { "no answer" });
        if any {
            return;
        }
    }
    for &t in &want {
        let recs = lookup(&host, t);
        let mut got: Vec<(Vec<u8>, u32)> = recs.iter().flatten().filter(|x| x.rtype == t).map(|x| (x.rdata.clone(), x.ttl)).collect();
        if (recs.is_some() && got.is_empty() && t == T_A) || recs.is_none() {
            // not in DNS: /etc/hosts, localhost and the like (nsswitch), as the Mac's daemon also reads /etc/hosts
            got.extend(system_addrs(&host, t == T_AAAA).into_iter().map(|a| (a, 60)));
        }
        if !got.is_empty() {
            for (rdata, ttl) in &got {
                conn.reply(reply_op(ADDRINFO), &ctx, F_ADD, iface, ERR_NONE, &rr(&hostdot, t, 1, rdata, *ttl));
            }
            debug!("  -> {host} {t} {} answers", got.len());
        } else if flags & F_RETURN_INTERMEDIATES != 0 || flags & F_TIMEOUT != 0 {
            let err = if recs.is_none() { ERR_NOSUCHNAME } else { ERR_NOSUCHRECORD };
            conn.reply(reply_op(ADDRINFO), &ctx, 0, iface, err, &rr(&hostdot, t, 1, &[], 0));
            debug!("  -> {host} {t} negative {err}");
        }
    }
}

fn do_query(srv: &Server, conn: &Conn, ctx: Ctx, flags: u32, ifindex: u32, (name, rrtype, rrclass): (String, u16, u16)) {
    let iface = srv.iface(ifindex);
    if let Some(local) = srv.local_records(&name, rrtype) {
        for rdata in &local {
            conn.reply(reply_op(QUERY), &ctx, F_ADD, iface, ERR_NONE, &rr(&dotted(&name), rrtype, rrclass, rdata, 120));
        }
        debug!("  -> {name} {rrtype} {} local answers", local.len());
        if !local.is_empty() || flags & (F_RETURN_INTERMEDIATES | F_TIMEOUT) == 0 {
            return;
        }
    } else if let Some(n) = mdnsnet::net().filter(|_| is_local(&name)) {
        let got = n.lookup(&dotted(&name), rrtype, NET_WAIT);
        for x in &got {
            conn.reply(reply_op(QUERY), &ctx, F_ADD, iface, ERR_NONE, &rr(&x.owner, rrtype, rrclass, &x.rdata, x.ttl));
        }
        debug!("  -> {name} {rrtype} {} multicast DNS answers", got.len());
        if !got.is_empty() || flags & (F_RETURN_INTERMEDIATES | F_TIMEOUT) == 0 {
            return;
        }
    }
    let recs = lookup(&name, rrtype);
    let got: Vec<&Record> = recs.iter().flatten().filter(|x| x.rtype == rrtype || (flags & F_RETURN_INTERMEDIATES != 0 && x.rtype == T_CNAME)).collect();
    if !got.is_empty() {
        for x in &got {
            conn.reply(reply_op(QUERY), &ctx, F_ADD, iface, ERR_NONE, &rr(&x.owner, x.rtype, rrclass, &x.rdata, x.ttl));
        }
        debug!("  -> {name} {rrtype} {} answers", got.len());
    } else if flags & (F_RETURN_INTERMEDIATES | F_TIMEOUT) != 0 {
        let err = if recs.is_none() { ERR_NOSUCHNAME } else { ERR_NOSUCHRECORD };
        conn.reply(reply_op(QUERY), &ctx, 0, iface, err, &rr(&dotted(&name), rrtype, rrclass, &[], 0));
        debug!("  -> {name} {rrtype} negative {err}");
    }
}

// ---- a connection's requests ----

/// recvmsg until n bytes came (the SCM_RIGHTS descriptors along with them into fds); None at the end of the stream
fn recv_exact(sock: &UnixStream, n: usize, fds: &mut Vec<OwnedFd>) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; n];
    let mut got = 0;
    while got < n {
        let mut iov = libc::iovec { iov_base: buf[got..].as_mut_ptr() as *mut libc::c_void, iov_len: n - got };
        // SAFETY: CMSG_SPACE is a pure size computation
        let space = unsafe { libc::CMSG_SPACE((16 * 4) as u32) } as usize;
        let mut cbuf = vec![0u64; space.div_ceil(8)];
        // SAFETY: a zeroed msghdr is valid; it points at iov and cbuf, which outlive the call
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;
        let r = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        // SAFETY: walking the control messages recvmsg filled in
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                    let data = libc::CMSG_DATA(c) as *const i32;
                    let len = (*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                    for i in 0..len / 4 {
                        fds.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(data.add(i))));
                    }
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
        }
        if r == 0 {
            return None;
        }
        got += r as usize;
    }
    Some(buf)
}

struct Request {
    op: u32,
    ipc_flags: u32,
    ctx: Ctx,
    /// the record a record operation is about (TXT_RECORD_INDEX: a service's own TXT)
    reg_index: u32,
    data: Vec<u8>,
    fds: Vec<OwnedFd>,
}

struct Session {
    srv: Arc<Server>,
    conn: Arc<Conn>,
    /// a DNSServiceCreateConnection connection (subordinate requests follow)
    shared: bool,
}

impl Session {
    fn handle(&mut self, req: Request) -> Result<(), ()> {
        let mut r = Reader { d: &req.data, p: 0 };
        // A separate error-return socket (SCM_RIGHTS) means the data starts with its (empty) control path
        let sub_ops = [REG_RECORD, ADD_RECORD, UPDATE_RECORD, REMOVE_RECORD];
        let op = req.op;
        let separate = !req.fds.is_empty() || sub_ops.contains(&op) || (self.shared && op != CANCEL && op != CONNECTION);
        if separate && op != CANCEL && !req.data.is_empty() {
            r.string().map_err(|_| debug!("bad request op {op} (no control path)"))?;
        }
        let mut fds = req.fds.into_iter();
        // (the others are closed as they drop)
        let errsock: Option<UnixStream> = fds.next().map(UnixStream::from);
        let conn = self.conn.clone();
        let answer_error = |err: i32| {
            if req.ipc_flags & IPC_FLAGS_NOERRSD != 0 {
                return;
            }
            match &errsock {
                Some(e) => drop((&*e).write_all(&err.to_be_bytes())),
                None => drop(conn.send(&err.to_be_bytes())),
            }
        };
        if let Err(Short) = self.dispatch((op, req.ipc_flags, req.ctx, req.reg_index), &mut r, &answer_error) {
            debug!("bad request op {op} (too short)");
            answer_error(ERR_BADPARAM);
        }
        Ok(())
    }

    fn dispatch(&mut self, (op, ipc_flags, ctx, reg_index): (u32, u32, Ctx, u32), r: &mut Reader, answer_error: &dyn Fn(i32)) -> Result<(), Short> {
        let (srv, conn) = (self.srv.clone(), self.conn.clone());
        match op {
            CONNECTION | CONNECTION_DELEGATE => {
                self.shared = true;
                debug!("connection{}", if op == CONNECTION_DELEGATE { " delegate" } else { "" });
                answer_error(ERR_NONE);
            }
            CANCEL => {
                debug!("cancel {}", crate::hex(&ctx));
                conn.cancelled.lock().unwrap().insert(ctx);
                srv.forget(&conn, Some(ctx));
            }
            ADDRINFO => {
                let (flags, ifindex, proto) = (r.u32()?, r.u32()?, r.u32()?);
                let host = r.string()?;
                debug!("getaddrinfo {host} flags={flags:#x} proto={proto} if={ifindex}");
                answer_error(ERR_NONE);
                std::thread::spawn(move || do_addrinfo(&srv, &conn, ctx, flags, ifindex, proto, host));
            }
            QUERY => {
                let (flags, ifindex) = (r.u32()?, r.u32()?);
                let name = r.string()?;
                let (rrtype, rrclass) = (r.u16()?, r.u16()?);
                debug!("query {name} {rrtype} {rrclass} flags={flags:#x}");
                answer_error(ERR_NONE);
                std::thread::spawn(move || do_query(&srv, &conn, ctx, flags, ifindex, (name, rrtype, rrclass)));
            }
            GETPROPERTY => {
                let prop = r.string()?;
                debug!("getproperty {prop}");
                answer_error(ERR_NONE);
                if prop == "DaemonVersion" {
                    conn.send(&[4u32.to_be_bytes(), (2881u32 * 10000 + 1200 + 11).to_be_bytes()].concat());
                } else {
                    conn.send(&0u32.to_be_bytes());
                }
            }
            GETPID => {
                answer_error(ERR_NONE);
                conn.send(&0i32.to_ne_bytes());
            }
            REG_SERVICE => {
                let (flags, ifindex) = (r.u32()?, r.u32()?);
                let (name, regtype, domain, host) = (r.string()?, r.string()?, r.string()?, r.string()?);
                // network byte order, as the client stub copies it
                let port = r.raw(2);
                let txt = if r.p + 2 <= r.d.len() {
                    let n = r.u16()? as usize;
                    r.raw(n)
                } else {
                    Vec::new()
                };
                let port_n = if port.len() == 2 { u16::from_be_bytes([port[0], port[1]]) } else { 0 };
                debug!("register {name:?} {regtype} {domain} {host} {port_n} {}", txt.len());
                answer_error(ERR_NONE);
                let name = if name.is_empty() { short_host() } else { name };
                let reg = Reg {
                    name,
                    rtype: norm_type(&regtype),
                    domain: norm_domain(&domain),
                    host: if host.is_empty() { local_host() } else { dotted(&host) },
                    port,
                    txt: if txt.is_empty() { vec![0] } else { txt },
                    ifindex,
                    live: false,
                    asked: (dotted(&regtype), if domain.is_empty() { "local.".into() } else { domain }),
                    published: None,
                };
                srv.register(&conn, ctx, flags, reg, ipc_flags & IPC_FLAGS_NOREPLY == 0);
            }
            REG_RECORD => {
                debug!("register record");
                answer_error(ERR_NONE);
                if ipc_flags & IPC_FLAGS_NOREPLY == 0 {
                    // the reply's context is the record's (create_hdr put its uid there)
                    conn.reply(reply_op(REG_RECORD), &ctx, 0, 0, ERR_NONE, &[]);
                }
            }
            UPDATE_RECORD => {
                let (_flags, len) = (r.u32()?, r.u16()? as usize);
                let rdata = r.raw(len);
                debug!("update record {reg_index:#x} {len}");
                answer_error(ERR_NONE);
                if reg_index == TXT_RECORD_INDEX {
                    srv.update_txt(&conn, ctx, rdata);
                }
            }
            ADD_RECORD | REMOVE_RECORD | RECONFIRM | SETDOMAIN | RELEASE => {
                debug!("record/domain op {op}");
                answer_error(ERR_NONE);
            }
            BROWSE => {
                let (_flags, _ifindex) = (r.u32()?, r.u32()?);
                let (regtype, domain) = (r.string()?, r.string()?);
                // services registered through this daemon (no multicast DNS here)
                debug!("browse {regtype} {domain}");
                answer_error(ERR_NONE);
                let (regtype, domain) = (norm_type(&regtype), norm_domain(&domain));
                srv.browse(&conn, ctx, regtype.clone(), domain.clone());
                if let Some(n) = mdnsnet::net().filter(|_| domain == "local.") {
                    let (c, ifindex) = (conn.clone(), srv.ifindex);
                    let ptr = regtype.clone() + &domain;
                    let tell = move |r: &Record, add: bool| {
                        // the PTR's target: <instance>.<type><domain>
                        let Some(label) = dns::wire_labels(&r.rdata).and_then(|l| l.into_iter().next()) else { return true };
                        let body = [s(&String::from_utf8_lossy(&label)), s(&regtype), s(&domain)].concat();
                        c.reply(reply_op(BROWSE), &ctx, if add { F_ADD } else { 0 }, ifindex, ERR_NONE, &body);
                        true
                    };
                    n.watch(&ptr, T_PTR, Box::new(tell), conn.alive(ctx));
                }
            }
            RESOLVE => {
                let (_flags, ifindex) = (r.u32()?, r.u32()?);
                let (name, regtype, domain) = (r.string()?, r.string()?, r.string()?);
                let reg = srv.find(&name, &norm_type(&regtype), &norm_domain(&domain));
                debug!("resolve {name:?} {regtype} {domain} -> {}", if reg.is_some() { "found" } else { "unknown" });
                answer_error(ERR_NONE);
                if let Some(reg) = reg {
                    let full = escape_label(&reg.name) + "." + &reg.rtype + &reg.domain;
                    let body = [s(&full), s(&reg.host), reg.port.clone(), (reg.txt.len() as u16).to_be_bytes().to_vec(), reg.txt.clone()].concat();
                    conn.reply(reply_op(RESOLVE), &ctx, 0, if ifindex != 0 { ifindex } else { reg.ifindex }, ERR_NONE, &body);
                } else if let Some(n) = mdnsnet::net().filter(|_| norm_domain(&domain) == "local.") {
                    // a service on the host's network: its SRV (target, port) and TXT
                    let full = escape_label(&name) + "." + &norm_type(&regtype) + "local.";
                    let iface = srv.iface(ifindex);
                    std::thread::spawn(move || {
                        let Some(srv_rr) = n.lookup(&full, T_SRV, Duration::from_secs(5)).into_iter().find(|x| x.rdata.len() > 6) else { return };
                        let Some(target) = dns::wire_labels(&srv_rr.rdata[6..]) else { return };
                        let txt = n.lookup(&full, T_TXT, Duration::from_secs(1)).into_iter().next().map_or(vec![0], |x| x.rdata);
                        debug!("  -> {full} multicast DNS: {} port {}", dns::name_text(&target), u16::from_be_bytes([srv_rr.rdata[4], srv_rr.rdata[5]]));
                        let body = [s(&full), s(&dns::name_text(&target)), srv_rr.rdata[4..6].to_vec(), (txt.len() as u16).to_be_bytes().to_vec(), txt].concat();
                        conn.reply(reply_op(RESOLVE), &ctx, 0, iface, ERR_NONE, &body);
                    });
                }
            }
            ENUMERATION => {
                let (_flags, _ifindex) = (r.u32()?, r.u32()?);
                answer_error(ERR_NONE);
                conn.reply(reply_op(ENUMERATION), &ctx, F_ADD | F_DEFAULT, 0, ERR_NONE, &s("local."));
            }
            PORT_MAPPING => {
                answer_error(ERR_NONE);
                conn.reply(reply_op(PORT_MAPPING), &ctx, 0, 0, ERR_NATPM_UNSUPPORTED, &[0u8; 13]);
            }
            _ => {
                debug!("unsupported op {op}");
                answer_error(ERR_NONE);
            }
        }
        Ok(())
    }

    fn run(&mut self, sock: UnixStream) {
        loop {
            let mut fds = Vec::new();
            let Some(hdr) = recv_exact(&sock, 28, &mut fds) else { break };
            let be = |i: usize| u32::from_be_bytes([hdr[i], hdr[i + 1], hdr[i + 2], hdr[i + 3]]);
            let (version, datalen, ipc_flags, op, reg_index) = (be(0), be(4), be(8), be(12), be(24));
            let mut ctx = [0u8; 8];
            ctx.copy_from_slice(&hdr[16..24]);
            if version != VERSION || datalen > 70000 {
                debug!("bad header {version} {datalen}");
                break;
            }
            let Some(data) = (if datalen > 0 { recv_exact(&sock, datalen as usize, &mut fds) } else { Some(vec![]) }) else { break };
            if self.handle(Request { op, ipc_flags, ctx, reg_index, data, fds }).is_err() {
                break;
            }
        }
        self.conn.closed.store(true, Ordering::SeqCst);
        self.srv.forget(&self.conn, None);
        let _ = sock.shutdown(std::net::Shutdown::Both);
    }
}

/// SIGTERM (the phone's stop), SIGINT and SIGHUP: goodbyes for what the phone announced, then exit. Before any
/// thread starts, so that every thread leaves these signals to this one.
fn goodbye_on_signals() {
    // SAFETY: a sigset this function owns; sigwait in a thread of its own
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        std::thread::spawn(move || {
            let mut sig = 0;
            libc::sigwait(&set, &mut sig);
            debug!("signal {sig}: goodbye");
            if let Some(n) = mdnsnet::opened() {
                n.withdraw_all();
            }
            std::process::exit(0);
        });
    }
}

/// `x86sim ctl mdnsresponder PATH [--phone NAME]`: serves until stopped; NAME is the phone's, for its host name on the
/// network (host_label)
pub fn run(path: &Path, phone: &str) -> std::io::Result<()> {
    goodbye_on_signals();
    let ifindex = default_ifindex();
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    let srv = Arc::new(Server { ifindex, reg: Mutex::new(Registry::default()), next: AtomicU64::new(1), net_host: host_label(phone) });
    debug!("listening on {} default interface {ifindex}", path.display());
    for c in l.incoming() {
        let Ok(c) = c else { continue };
        let Ok(w) = c.try_clone() else { continue };
        let conn = Arc::new(Conn { id: srv.next.fetch_add(1, Ordering::SeqCst), sock: Mutex::new(w), cancelled: Mutex::new(HashSet::new()), closed: AtomicBool::new(false) });
        let mut sess = Session { srv: srv.clone(), conn, shared: false };
        std::thread::spawn(move || sess.run(c));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(norm_type("_Http._tcp,_printer"), "_http._tcp.");
        assert_eq!(norm_type("_x._udp."), "_x._udp.");
        assert_eq!(norm_domain(""), "local.");
        assert_eq!(norm_domain("Local"), "local.");
        assert_eq!(escape_label("My.Svc\\x"), "My\\.Svc\\\\x");
        assert_eq!(wire_name("host.local."), b"\x04host\x05local\x00".to_vec());
        // the phone's network host name: a DNS label of the host's and the phone's names
        let h = short_host();
        assert_eq!(host_label("iPhone 18 Pro (2)"), format!("{h}-iPhone-18-Pro-2"));
        assert_eq!(host_label(""), h);
        assert!(host_label(&"x".repeat(80)).len() == 63);
    }

    #[test]
    fn reader() {
        let d = b"\0\0\0\x05ab\0\x01";
        let mut r = Reader { d, p: 0 };
        assert_eq!(r.u32().unwrap(), 5);
        assert_eq!(r.string().unwrap(), "ab");
        assert!(r.u16().is_err());
        assert!(r.string().is_err());
    }
}
