// SPDX-License-Identifier: AGPL-3.0-or-later
//! Linux helper for the GNOME Shell extension: runs the on-demand client and
//! publishes the earbuds' state on the session bus.
//!
//! Bus name / object / interface: `io.github.janKonicek.RedmiBuds`,
//! `/io/github/janKonicek/RedmiBuds`. Started by D-Bus activation on the
//! extension's first call. Methods:
//!
//! - `GetState() -> a{sv}`
//! - `SetAnc(s mode)`: "off" | "anc" | "transparency"
//! - `SetWearDetection(b)`
//! - `Refresh()`: re-read now (the extension calls it when its menu opens)
//! - `Quit()`
//!
//! Signal `StateChanged(a{sv})` with the full state after every change. Keys:
//! `link` (s: connecting | connected | idle | busy | disconnected | not-paired),
//! `battery-left|right|case` (i, -1 = unknown), `charging-left|right|case` (b),
//! `anc` (s, "" = unknown), `wear-detection` (b, only when known),
//! `apply` (s: "" | applying | done | retrying | retrying-busy | failed | failed-busy | rejected-anc | rejected),
//! `updated` (x, unix time of the last successful read, 0 = never).
//!
//! Single-threaded D-Bus loop: the client thread pokes it through a socket pair.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("redmibudsd: Linux only");
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(e) = linux::run() {
        eprintln!("redmibudsd: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use dbus::arg::{PropMap, RefArg, Variant};
    use dbus::blocking::Connection;
    use dbus::channel::{BusType, Channel, MatchingReceiver, Sender as _};
    use dbus::message::{MatchRule, MessageType};
    use dbus::{Message, MethodErr};
    use redmibuds::client::{Apply, Client, Command, Link, Mode, Update};
    use redmibuds::protocol::{AncMode, Batteries, Battery, Event};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const NAME: &str = "io.github.janKonicek.RedmiBuds";
    const PATH: &str = "/io/github/janKonicek/RedmiBuds";
    const IFACE: &str = NAME;
    const DEVICE_NAME: &str = "Redmi Buds 3 Pro";
    const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);
    const LINGER: Duration = Duration::from_millis(1500);

    #[derive(Default)]
    struct State {
        link: Option<Link>,
        bat: Batteries,
        anc: Option<AncMode>,
        wear: Option<bool>,
        apply: Option<Apply>,
        updated: u64,
        /// A change not yet sent as a signal.
        dirty: bool,
    }

    impl State {
        /// Applies an update; true if something the extension shows changed.
        fn apply(&mut self, u: Update) -> bool {
            match u {
                Update::Link(l) => {
                    if matches!(l, Link::Idle | Link::Connected) {
                        self.updated = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    }
                    self.link = Some(l);
                }
                Update::Event(Event::Battery(b)) => self.bat = b,
                Update::Event(Event::Anc(m)) => self.anc = Some(m),
                Update::Event(Event::WearDetection(w)) => self.wear = Some(w),
                Update::Apply(a) => self.apply = Some(a),
                _ => return false,
            }
            true
        }

        fn to_dict(&self) -> PropMap {
            let mut m = PropMap::new();
            let mut put = |k: &str, v: Box<dyn RefArg>| {
                m.insert(k.to_owned(), Variant(v));
            };
            let link = match self.link {
                None | Some(Link::Connecting) => "connecting",
                Some(Link::Connected) => "connected",
                Some(Link::Idle) => "idle",
                Some(Link::Busy) => "busy",
                Some(Link::Disconnected) => "disconnected",
                Some(Link::NotPaired) => "not-paired",
            };
            put("link", Box::new(link.to_owned()));
            for (k, b) in [("left", self.bat.left), ("right", self.bat.right), ("case", self.bat.case)] {
                put(&format!("battery-{k}"), Box::new(b.map_or(-1, |b: Battery| b.level as i32)));
                put(&format!("charging-{k}"), Box::new(b.is_some_and(|b| b.charging)));
            }
            let anc = match self.anc {
                Some(AncMode::Off) => "off",
                Some(AncMode::NoiseCancelling) => "anc",
                Some(AncMode::Transparency) => "transparency",
                _ => "",
            };
            put("anc", Box::new(anc.to_owned()));
            if let Some(w) = self.wear {
                put("wear-detection", Box::new(w));
            }
            let apply = match self.apply {
                None => "",
                Some(Apply::Applying) => "applying",
                Some(Apply::Done) => "done",
                Some(Apply::Retrying { busy: false, .. }) => "retrying",
                Some(Apply::Retrying { busy: true, .. }) => "retrying-busy",
                Some(Apply::Failed { busy: false }) => "failed",
                Some(Apply::Failed { busy: true }) => "failed-busy",
                Some(Apply::Rejected { status: 0x09 }) => "rejected-anc",
                Some(Apply::Rejected { .. }) => "rejected",
            };
            put("apply", Box::new(apply.to_owned()));
            put("updated", Box::new(self.updated as i64));
            m
        }
    }

    fn log_update(u: &Update) {
        match u {
            Update::Raw(sent, b) => {
                if std::env::var_os("REDMIBUDS_DEBUG").is_some() {
                    eprintln!("{} {}", if *sent { "TX" } else { "RX" }, redmibuds::hex(b));
                }
            }
            Update::Event(Event::Frame(_) | Event::Unhandled(_)) => {}
            other => eprintln!("{other:?}"),
        }
    }

    fn handle(msg: &Message, state: &Mutex<State>, client: &Client) -> Result<Message, MethodErr> {
        let reply = msg.method_return();
        match msg.member().as_deref().unwrap_or("") {
            "GetState" => return Ok(reply.append1(state.lock().unwrap().to_dict())),
            "SetAnc" => {
                let mode: &str = msg.read1().map_err(|_| MethodErr::invalid_arg("mode"))?;
                let mode = match mode {
                    "off" => AncMode::Off,
                    "anc" => AncMode::NoiseCancelling,
                    "transparency" => AncMode::Transparency,
                    _ => return Err(MethodErr::invalid_arg(mode)),
                };
                // Show the choice right away; the earbuds confirm or the client reverts it.
                state.lock().unwrap().anc = Some(mode);
                client.send(Command::SetAnc(mode));
            }
            "SetWearDetection" => {
                let on: bool = msg.read1().map_err(|_| MethodErr::invalid_arg("enabled"))?;
                state.lock().unwrap().wear = Some(on);
                client.send(Command::SetWearDetection(on));
            }
            "Refresh" => client.send(Command::Refresh),
            "Quit" => {} // exits after the reply is sent
            m => return Err(MethodErr::no_method(m)),
        }
        Ok(reply)
    }

    fn signal(conn: &Connection, state: &Mutex<State>) {
        let dict = {
            let mut st = state.lock().unwrap();
            st.dirty = false;
            st.to_dict()
        };
        if let Ok(sig) = Message::new_signal(PATH, IFACE, "StateChanged") {
            let _ = conn.send(sig.append1(dict));
        }
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let mut ch = Channel::get_private(BusType::Session)?;
        ch.set_watch_enabled(true);
        let conn = Connection::from(ch);
        if conn.request_name(NAME, false, false, true)? != dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply::PrimaryOwner {
            eprintln!("redmibudsd: already running");
            return Ok(());
        }

        let state = Arc::new(Mutex::new(State::default()));
        // The client thread marks the state dirty and pokes the D-Bus loop.
        let (mut wake_rx, wake_tx) = UnixStream::pair()?;
        wake_tx.set_nonblocking(true)?;
        wake_rx.set_nonblocking(true)?;
        let st = state.clone();
        let client = Client::spawn(DEVICE_NAME.into(), Mode::OnDemand { refresh_every: REFRESH_EVERY, linger: LINGER }, move |u| {
            log_update(&u);
            let mut s = st.lock().unwrap();
            if s.apply(u) && !s.dirty {
                s.dirty = true;
                let _ = (&wake_tx).write(&[1]);
            }
        });

        let st = state.clone();
        conn.start_receive(
            MatchRule::new_method_call(),
            Box::new(move |msg, c| {
                if msg.msg_type() != MessageType::MethodCall || msg.path().as_deref() != Some(PATH) {
                    return true;
                }
                if msg.interface().as_deref().is_some_and(|i| i != IFACE) {
                    let _ = c.send(MethodErr::no_interface(msg.interface().as_deref().unwrap_or("")).to_message(&msg));
                    return true;
                }
                let reply = handle(&msg, &st, &client).unwrap_or_else(|e| e.to_message(&msg));
                let _ = c.send(reply);
                if msg.member().as_deref() == Some("Quit") {
                    c.channel().flush();
                    std::process::exit(0);
                }
                // Setters change the state immediately.
                if matches!(msg.member().as_deref(), Some("SetAnc" | "SetWearDetection")) {
                    signal(c, &st);
                }
                true
            }),
        );

        let bus_fd = conn.channel().watch().fd;
        loop {
            let mut fds = [
                libc::pollfd { fd: bus_fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake_rx.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
            if r < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e.into());
            }
            if fds[1].revents != 0 {
                let mut buf = [0u8; 64];
                while matches!(wake_rx.read(&mut buf), Ok(n) if n > 0) {}
                signal(&conn, &state);
            }
            if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                return Err("session bus closed".into());
            }
            // Read, dispatch everything queued and flush replies.
            while conn.process(Duration::ZERO)? {}
            conn.channel().flush();
        }
    }
}
