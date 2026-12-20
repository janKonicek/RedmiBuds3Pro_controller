// SPDX-License-Identifier: AGPL-3.0-or-later
//! Redmi Buds control protocol (Bluetooth Classic RFCOMM, service UUID
//! `0000fd2d-0000-1000-8000-00805f9b34fb`).
//!
//! Ported from Gadgetbridge (AGPL-3.0-or-later),
//! `service/devices/redmibuds5pro/*`, which implements the same Xiaomi
//! earbuds protocol family.
//!
//! The protocol layer is transport-agnostic and allocation-light so that it can
//! be reused by a low-resource tray app. The transports live in
//! `windows_bt` (WinRT) and `linux_bt` (BlueZ); [`bt`] is the one for this OS.

pub mod auth;
pub mod frame;
pub mod protocol;

#[cfg(windows)]
pub mod windows_bt;
#[cfg(windows)]
pub use windows_bt as bt;

#[cfg(target_os = "linux")]
pub mod linux_bt;
#[cfg(target_os = "linux")]
pub use linux_bt as bt;

#[cfg(any(windows, target_os = "linux"))]
pub mod client;

/// RFCOMM service UUID of the earbuds' control channel.
pub const SERVICE_UUID: u128 = 0x0000fd2d_0000_1000_8000_00805f9b34fb;

/// Formats bytes as space-separated upper-case hex.
pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{b:02X}"));
    }
    s
}

/// Extracts the RFCOMM channel from SDP attribute 0x0004 (ProtocolDescriptorList):
/// look for UUID16 0x0003 (RFCOMM, `19 00 03`) followed by a UINT8 (`08 nn`).
pub fn parse_rfcomm_channel(attr: &[u8]) -> Option<u8> {
    attr.windows(5).find(|w| w[..4] == [0x19, 0x00, 0x03, 0x08]).map(|w| w[4])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfcomm_channel_from_protocol_descriptor_list() {
        // DES { DES { UUID16 L2CAP }, DES { UUID16 RFCOMM, UINT8 5 } }
        let attr = [0x35, 0x0C, 0x35, 0x03, 0x19, 0x01, 0x00, 0x35, 0x05, 0x19, 0x00, 0x03, 0x08, 0x05];
        assert_eq!(parse_rfcomm_channel(&attr), Some(5));
        assert_eq!(parse_rfcomm_channel(&[0x35, 0x03, 0x19, 0x01, 0x00]), None);
    }
}
