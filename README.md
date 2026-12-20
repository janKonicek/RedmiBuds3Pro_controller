# redmibuds

A small, low-resource Windows tray app, a GNOME Quick Settings tile for Linux (and a Rust library) for **Xiaomi Redmi Buds 3 Pro**:
battery of the left/right earbud and the case, noise control (Off / ANC / Transparency),
wear detection and tap gestures.

> Unofficial project, not affiliated with or endorsed by Xiaomi. "Xiaomi" and "Redmi" are
> trademarks of Xiaomi. The app uses no Xiaomi logos (the tray icon is a generated symbol).

![light](docs/popup-light.png) ![dark](docs/popup-dark.png)

- Tray icon coloured by the lowest earbud battery; tooltip with L / R / case and ANC mode.
- Left click: Material 3 style popup (Direct2D/DirectWrite), follows the Windows light/dark
  theme and accent colour. Right click: Refresh now / Start with Windows / Exit.
- Idle: ~3 MB working set, ~0 % CPU (event-driven, no polling). The popup window and its
  rendering resources exist only while it is open. Release exe ≈ 350 KB.

## Linux (GNOME)

A tile in GNOME Quick Settings (GNOME 46 – 50, e.g. Ubuntu 24.04 and newer): battery of both
earbuds and the case in the subtitle, the tile button turns noise control off / back on, and its
menu has Off / Noise cancelling / Transparency and wear detection.

Two parts:

- `redmibudsd` – Rust helper that talks to the earbuds (BlueZ, RFCOMM) and publishes their state on
  the session bus as `io.github.janKonicek.RedmiBuds` (see the doc comment in `src/bin/redmibudsd.rs`).
  Started by D-Bus activation when the extension loads; ~3.5 MB RSS, no polling.
- `linux/gnome-extension/redmibuds@jankonicek.github.io` – the Quick Settings tile (GJS), which only
  shows the helper's state.

```sh
sudo apt install build-essential pkg-config libdbus-1-dev   # once
curl https://sh.rustup.rs -sSf | sh                         # once, if Rust is missing
./linux/install.sh            # build + install for the current user
./linux/install.sh --remove   # uninstall
```

GNOME picks up a newly installed extension after logging out and back in. The earbuds must be paired
and connected in GNOME's Bluetooth settings; the tile is hidden while they are not connected.
Helper log: `journalctl --user -b | grep -i redmibuds`, or run `REDMIBUDS_DEBUG=1 ~/.local/bin/redmibudsd`
by hand (after `gdbus call --session -d io.github.janKonicek.RedmiBuds -o /io/github/janKonicek/RedmiBuds -m io.github.janKonicek.RedmiBuds.Quit`)
to also see every frame.

## Build (Windows)

Requirements: [rustup](https://rustup.rs/) (e.g. `winget install Rustlang.Rustup`). No Visual Studio needed
with the GNU toolchain, which ships its own linker:

```powershell
rustup default stable-x86_64-pc-windows-gnu
```

```powershell
cargo test --lib
cargo build --release --bin redmibuds-tray
```

The `windows` crate is pinned to **0.58**: newer versions (and crates depending on them, e.g. Slint)
use `raw-dylib`, which on the GNU toolchain needs MinGW `dlltool` + `as`, which Rust does not ship.

## Run

```powershell
.\target\release\redmibuds-tray.exe
```

The earbuds must be paired with Windows. Other binaries:

- `probe` – one-shot connect, prints battery / ANC / gestures and raw frames in hex
- `anc_check` – hardware check: ANC on → transparency → off, with readback
- `apply_check` – setting changes through the same on-demand path as the tray app

The screenshots in `docs/` are rendered offscreen with sample data (no screen capture):

```powershell
cargo run --release --features render-docs --bin redmibuds-tray -- --render-docs docs
```

## Behaviour and caveats

- **One controller at a time.** The earbuds' control channel (RFCOMM `0000fd2d-…`) accepts only one
  client. The tray app therefore connects **on demand** (popup opened, setting changed, every 5 min
  while the earbuds are connected) and releases it ~1.5 s later. `HOLD_CONNECTION` in
  `src/bin/tray/app.rs` switches to a permanent connection.
- **MyBuds / Xiaomi Earbuds app.** While the phone app is open it holds the control channel; the
  popup shows "Busy (phone app?)". The phone's Bluetooth itself and audio playing from the phone
  do not block it.
- **ANC needs both earbuds in.** With only one earbud worn the earbuds reject ANC on
  (response status `0x09`) and switch ANC off themselves; the popup shows
  "Not applied – ANC needs both earbuds in". Transparency and Off work with one earbud.
- Unconfirmed changes (e.g. connection refused) are retried after 2, 4, 8 and 15 s.

## Log

`%LOCALAPPDATA%\redmibuds\redmibuds.log` – all frames (hex), connection errors, rejected commands.
Capped at 256 KB, rotated to `redmibuds.log.1`.

## Layout

- `src/frame.rs` – framing `FE DC BA | type | op | len | [status] | seq | payload | EF` + reassembly
- `src/auth.rs` – challenge/response cipher (Bluetooth SAFER+ variant)
- `src/protocol.rs` – session: auth, device/run info, battery, ANC, gestures, setters, acks, rejections
- `src/windows_bt.rs` – WinRT RFCOMM transport + diagnostics
- `src/linux_bt.rs` – BlueZ transport: device lookup over D-Bus, SDP query, RFCOMM socket
- `src/bin/redmibudsd.rs` – Linux D-Bus helper; `linux/` – GNOME extension and installer
- `src/client.rs` – background client (on-demand / hold), confirmation, retries
- `src/bin/tray/` – tray app (`app.rs`) and popup (`popup.rs`)

## Credits and license

The protocol (framing, authentication, battery/ANC/gesture decoding) is ported from
[Gadgetbridge](https://codeberg.org/Freeyourgadget/Gadgetbridge) (Redmi Buds support),
licensed AGPL-3.0-or-later. This project is therefore licensed under the
**GNU Affero General Public License v3.0 or later** – see [LICENSE](LICENSE).
