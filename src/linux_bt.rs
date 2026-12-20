// SPDX-License-Identifier: AGPL-3.0-or-later
//! Linux transport: BlueZ (system D-Bus) to find the paired earbuds and follow
//! their connection state, a raw SDP query (L2CAP PSM 1) for the control
//! service's RFCOMM channel, and a plain RFCOMM socket for the session.
//!
//! No root needed: BlueZ allows RFCOMM / L2CAP client sockets for any user.

use dbus::arg::{PropMap, prop_cast};
use dbus::blocking::Connection as Bus;
use dbus::blocking::stdintf::org_freedesktop_dbus::{ObjectManager, Properties, PropertiesPropertiesChanged};
use dbus::{Message, Path};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

const BLUEZ: &str = "org.bluez";
const DEVICE1: &str = "org.bluez.Device1";
const DBUS_TIMEOUT: Duration = Duration::from_secs(5);
const SOCKET_TIMEOUT: Duration = Duration::from_secs(8);

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_L2CAP: libc::c_int = 0;
const BTPROTO_RFCOMM: libc::c_int = 3;
const SDP_PSM: u16 = 1;

#[repr(C)]
struct SockaddrL2 {
    l2_family: libc::sa_family_t,
    l2_psm: u16,
    l2_bdaddr: [u8; 6],
    l2_cid: u16,
    l2_bdaddr_type: u8,
}

#[repr(C)]
struct SockaddrRc {
    rc_family: libc::sa_family_t,
    rc_bdaddr: [u8; 6],
    rc_channel: u8,
}

/// RFCOMM channel of the control service, found by SDP once per process
/// (0 = not known yet).
static CHANNEL: AtomicU8 = AtomicU8::new(0);

#[derive(Debug)]
pub enum ConnectError {
    NotPaired(String),
    /// Paired, but not connected to this computer (we do not page the earbuds).
    NotConnected,
    Bus(dbus::Error),
    /// SDP query failed (device unreachable or refused).
    ServiceLookup(io::Error),
    ServiceNotFound,
    /// RFCOMM connect / socket error.
    Io(io::Error),
}

impl ConnectError {
    pub fn is_not_paired(&self) -> bool {
        matches!(self, Self::NotPaired(_))
    }

    /// The earbuds are up but refused the control channel; with the earbuds
    /// connected this means another client (the phone app) holds it.
    pub fn may_be_busy(&self) -> bool {
        matches!(self, Self::Io(_) | Self::ServiceLookup(_))
    }
}

impl From<dbus::Error> for ConnectError {
    fn from(e: dbus::Error) -> Self {
        Self::Bus(e)
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotPaired(n) => write!(f, "no paired device whose name contains {n:?}"),
            Self::NotConnected => write!(f, "earbuds are not connected to this computer"),
            Self::Bus(e) => write!(f, "BlueZ D-Bus error: {}", e.message().unwrap_or("?")),
            Self::ServiceLookup(e) => write!(f, "SDP query failed: {e}"),
            Self::ServiceNotFound => write!(f, "device does not expose the control service"),
            Self::Io(e) => write!(f, "RFCOMM: {e}"),
        }
    }
}

/// A paired Bluetooth device as seen by BlueZ.
#[derive(Debug, Clone)]
pub struct PairedDevice {
    pub name: String,
    /// "AA:BB:CC:DD:EE:FF"
    pub address: String,
    pub connected: bool,
    pub path: Path<'static>,
}

pub fn paired_devices() -> Result<Vec<PairedDevice>, ConnectError> {
    let bus = Bus::new_system()?;
    paired_on(&bus)
}

fn paired_on(bus: &Bus) -> Result<Vec<PairedDevice>, ConnectError> {
    let objs: HashMap<Path<'static>, HashMap<String, PropMap>> = bus.with_proxy(BLUEZ, "/", DBUS_TIMEOUT).get_managed_objects()?;
    let mut out: Vec<PairedDevice> = objs
        .into_iter()
        .filter_map(|(path, ifaces)| {
            let p = ifaces.get(DEVICE1)?;
            if !*prop_cast::<bool>(p, "Paired")? {
                return None;
            }
            let address = prop_cast::<String>(p, "Address")?.clone();
            let name = prop_cast::<String>(p, "Alias").or_else(|| prop_cast::<String>(p, "Name")).cloned().unwrap_or_default();
            let connected = prop_cast::<bool>(p, "Connected").copied().unwrap_or(false);
            Some(PairedDevice { name, address, connected, path })
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// BlueZ stores names as given by the device; match case-insensitively and
/// also on BlueZ "Name" vs a user "Alias".
fn find_on(bus: &Bus, name_part: &str) -> Result<PairedDevice, ConnectError> {
    let want = name_part.to_lowercase();
    let list = paired_on(bus)?;
    // Prefer a connected one if several match (e.g. paired on two adapters).
    let mut matches: Vec<PairedDevice> = list.into_iter().filter(|d| d.name.to_lowercase().contains(&want)).collect();
    matches.sort_by_key(|d| !d.connected);
    matches.into_iter().next().ok_or_else(|| ConnectError::NotPaired(name_part.to_owned()))
}

/// Parses "AA:BB:CC:DD:EE:FF" into the little-endian `bdaddr_t` byte order.
pub fn parse_bdaddr(s: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut parts = s.split(':');
    for i in (0..6).rev() {
        out[i] = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// The earbuds as a BlueZ device object, for connection state and changes.
pub struct Device {
    bus: Bus,
    pub info: PairedDevice,
}

impl Device {
    pub fn find(name_part: &str) -> Result<Self, ConnectError> {
        let bus = Bus::new_system()?;
        let info = find_on(&bus, name_part)?;
        Ok(Self { bus, info })
    }

    pub fn is_connected(&self) -> bool {
        self.bus.with_proxy(BLUEZ, &self.info.path, DBUS_TIMEOUT).get::<bool>(DEVICE1, "Connected").unwrap_or(false)
    }

    /// Calls `f(connected)` on every change of the device's "Connected"
    /// property, from a small thread blocked on its own bus connection.
    pub fn watch(&self, f: impl Fn(bool) + Send + 'static) {
        let path = self.info.path.clone();
        let _ = std::thread::Builder::new().name("redmibuds-bluez".into()).stack_size(128 * 1024).spawn(move || {
            let Ok(bus) = Bus::new_system() else { return };
            let proxy = bus.with_proxy(BLUEZ, &path, DBUS_TIMEOUT);
            let res = proxy.match_signal(move |s: PropertiesPropertiesChanged, _: &Bus, _: &Message| {
                if s.interface_name == DEVICE1 {
                    if let Some(c) = prop_cast::<bool>(&s.changed_properties, "Connected") {
                        f(*c);
                    }
                }
                true
            });
            if res.is_err() {
                return;
            }
            while bus.process(Duration::from_secs(3600)).is_ok() {}
        });
    }
}

fn bt_socket(kind: libc::c_int, proto: libc::c_int) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(AF_BLUETOOTH, kind | libc::SOCK_CLOEXEC, proto) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let tv = libc::timeval { tv_sec: SOCKET_TIMEOUT.as_secs() as _, tv_usec: 0 };
    for opt in [libc::SO_SNDTIMEO, libc::SO_RCVTIMEO] {
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                opt,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
    }
    Ok(fd)
}

fn connect_raw<T>(fd: &OwnedFd, addr: &T) -> io::Result<()> {
    let r = unsafe { libc::connect(fd.as_raw_fd(), addr as *const T as *const libc::sockaddr, std::mem::size_of::<T>() as libc::socklen_t) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn read_fd(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn write_all_fd(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let n = unsafe { libc::send(fd, data.as_ptr() as *const libc::c_void, data.len(), libc::MSG_NOSIGNAL) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        data = &data[n as usize..];
    }
    Ok(())
}

/// SDP ServiceSearchAttributeRequest for `uuid` (UUID128), attribute 0x0004
/// (ProtocolDescriptorList), with an optional continuation state.
pub fn sdp_request(tid: u16, uuid: u128, cont: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(32 + cont.len());
    p.extend_from_slice(&[0x35, 0x11, 0x1C]);
    p.extend_from_slice(&uuid.to_be_bytes());
    p.extend_from_slice(&0x0400u16.to_be_bytes()); // MaximumAttributeByteCount
    p.extend_from_slice(&[0x35, 0x03, 0x09, 0x00, 0x04]);
    p.push(cont.len() as u8);
    p.extend_from_slice(cont);
    let mut pdu = vec![0x06];
    pdu.extend_from_slice(&tid.to_be_bytes());
    pdu.extend_from_slice(&(p.len() as u16).to_be_bytes());
    pdu.extend_from_slice(&p);
    pdu
}

/// Parses a ServiceSearchAttributeResponse: returns (attribute list bytes, continuation state).
pub fn sdp_parse_response(r: &[u8]) -> Option<(&[u8], &[u8])> {
    if r.len() < 7 || r[0] != 0x07 {
        return None;
    }
    let count = u16::from_be_bytes([r[5], r[6]]) as usize;
    let lists = r.get(7..7 + count)?;
    let clen = *r.get(7 + count)? as usize;
    let cont = r.get(8 + count..8 + count + clen)?;
    Some((lists, cont))
}

/// Queries the device's SDP server for the RFCOMM channel of `uuid`.
pub fn sdp_channel(bdaddr: [u8; 6], uuid: u128) -> io::Result<Option<u8>> {
    let fd = bt_socket(libc::SOCK_SEQPACKET, BTPROTO_L2CAP)?;
    let sa = SockaddrL2 { l2_family: AF_BLUETOOTH as _, l2_psm: SDP_PSM.to_le(), l2_bdaddr: bdaddr, l2_cid: 0, l2_bdaddr_type: 0 };
    connect_raw(&fd, &sa)?;
    let mut lists = Vec::new();
    let mut cont: Vec<u8> = Vec::new();
    let mut buf = [0u8; 1024];
    for tid in 1..=8u16 {
        write_all_fd(fd.as_raw_fd(), &sdp_request(tid, uuid, &cont))?;
        let n = read_fd(fd.as_raw_fd(), &mut buf)?;
        let Some((l, c)) = sdp_parse_response(&buf[..n]) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad SDP response {}", crate::hex(&buf[..n.min(16)]))));
        };
        lists.extend_from_slice(l);
        if c.is_empty() {
            break;
        }
        cont = c.to_vec();
    }
    Ok(crate::parse_rfcomm_channel(&lists))
}

pub struct Connection {
    pub device_name: String,
    fd: OwnedFd,
}

impl Connection {
    /// Connects to the control service of the paired, connected device whose
    /// name contains `name_part`.
    pub fn connect(name_part: &str) -> Result<Self, ConnectError> {
        let bus = Bus::new_system()?;
        let dev = find_on(&bus, name_part)?;
        drop(bus);
        if !dev.connected {
            return Err(ConnectError::NotConnected);
        }
        let addr = parse_bdaddr(&dev.address).ok_or(ConnectError::NotPaired(dev.address.clone()))?;
        let mut channel = CHANNEL.load(Ordering::Relaxed);
        if channel == 0 {
            channel = sdp_channel(addr, crate::SERVICE_UUID).map_err(ConnectError::ServiceLookup)?.ok_or(ConnectError::ServiceNotFound)?;
            CHANNEL.store(channel, Ordering::Relaxed);
        }
        match Self::connect_channel(addr, channel) {
            Ok(fd) => Ok(Self { device_name: dev.name, fd }),
            Err(e) => {
                // The channel may have moved (firmware update): look it up again next time.
                CHANNEL.store(0, Ordering::Relaxed);
                Err(ConnectError::Io(e))
            }
        }
    }

    fn connect_channel(addr: [u8; 6], channel: u8) -> io::Result<OwnedFd> {
        let fd = bt_socket(libc::SOCK_STREAM, BTPROTO_RFCOMM)?;
        let sa = SockaddrRc { rc_family: AF_BLUETOOTH as _, rc_bdaddr: addr, rc_channel: channel };
        connect_raw(&fd, &sa)?;
        // Reads block until data arrives or the socket is shut down.
        let tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
        Ok(fd)
    }

    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        write_all_fd(self.fd.as_raw_fd(), data)
    }

    /// Blocks until some bytes arrive (or the socket is closed). Returns 0 on EOF.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        read_fd(self.fd.as_raw_fd(), buf)
    }

    /// A handle that can close the socket from another thread (unblocks `read`).
    pub fn closer(&self) -> Closer {
        Closer(self.fd.try_clone().ok())
    }
}

pub struct Closer(Option<OwnedFd>);

impl Closer {
    pub fn close(&self) {
        if let Some(fd) = &self.0 {
            unsafe {
                libc::shutdown(fd.as_raw_fd(), libc::SHUT_RDWR);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bdaddr_is_little_endian() {
        assert_eq!(parse_bdaddr("AA:BB:CC:DD:EE:0F"), Some([0x0F, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA]));
        assert_eq!(parse_bdaddr("AA:BB:CC:DD:EE"), None);
        assert_eq!(parse_bdaddr("AA:BB:CC:DD:EE:FF:00"), None);
    }

    #[test]
    fn sdp_request_layout() {
        let r = sdp_request(1, crate::SERVICE_UUID, &[]);
        assert_eq!(&r[..5], &[0x06, 0x00, 0x01, 0x00, 27]);
        assert_eq!(r.len(), 5 + 27);
        assert_eq!(&r[5..8], &[0x35, 0x11, 0x1C]);
        assert_eq!(&r[8..12], &[0x00, 0x00, 0xFD, 0x2D]);
        assert_eq!(&r[r.len() - 6..], &[0x35, 0x03, 0x09, 0x00, 0x04, 0x00]);
    }

    #[test]
    fn sdp_response_to_channel() {
        // AttributeLists: DES { DES { attr 0x0004: DES { DES{L2CAP}, DES{RFCOMM, 24} } } }
        let lists = [
            0x35, 0x14, 0x35, 0x12, 0x09, 0x00, 0x04, 0x35, 0x0C, 0x35, 0x03, 0x19, 0x01, 0x00, 0x35, 0x05, 0x19, 0x00, 0x03, 0x08,
            0x18,
        ];
        let mut r = vec![0x07, 0x00, 0x01, 0x00, (lists.len() + 3) as u8, 0x00, lists.len() as u8];
        r.extend_from_slice(&lists);
        r.push(0);
        let (l, c) = sdp_parse_response(&r).unwrap();
        assert!(c.is_empty());
        assert_eq!(crate::parse_rfcomm_channel(l), Some(24));
    }
}
