//! Strict downlink traffic labels. Field definitions: iridium-toolkit FORMAT.md
//! (LCW, ISY, IIP). The IIP frame check uses the GSM 04.64 FCS.
use crate::{demod::Burst, packet};

/// Return the uncorrected LCW type only. This does not validate the payload.
pub fn header(b: &Burst) -> Option<u8> {
    packet::strict_lcw(b).map(|(ft, _)| ft)
}

/// Reflected 24-bit register for polynomial 0x1BBA1B5, before final inversion.
fn crc24(bytes: &[u8]) -> u32 {
    let mut state = 0xff_ffff;
    for &byte in bytes {
        state ^= u32::from(byte);
        for _ in 0..8 {
            let feedback = if state & 1 == 0 { 0 } else { 0xad_85dd };
            state = (state >> 1) ^ feedback;
        }
    }
    state
}

pub fn valid_iip(bytes: &[u8; 39]) -> bool {
    // The four header bytes must sum to 0xff with end-around carry.
    // Processing the entire frame, including its FCS, gives a fixed residue.
    let sum: u16 = bytes[..4].iter().copied().map(u16::from).sum();
    sum != 0 && sum.is_multiple_of(255) && crc24(bytes) == 0x0c_91b6
}

pub fn classify(b: &Burst) -> Option<&'static str> {
    let (ft, payload) = packet::strict_lcw(b)?;
    match ft {
        // The downlink sync symbol 10 is represented as 01 in RAW order.
        7 if payload.as_chunks::<2>().0.iter().all(|pair| pair == b"01") => Some("ISY"),
        1 if valid_iip(&packet::payload_octets(payload)) => Some("IIP"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Logical bit fields only. These two LCWs exercise both possible values
    // of the missing bit in the middle word.
    const IIP: &str = "0100001000100011000000000010001000110000100001";
    const ISY: &str = "0101000000010011000100000000001000100011100001";

    fn slot(lcw: &str, body: &str) -> Burst {
        Burst {
            time: 0.0,
            hz: 1_624_000_000,
            confidence: 100,
            bits: format!("001100000011000011110011{lcw}{body}"),
        }
    }

    #[test]
    fn no_correction_in_any_lcw_column() {
        let b = slot(ISY, &"01".repeat(156));
        assert_eq!(header(&b), Some(7));
        assert_eq!(classify(&b), Some("ISY"));
        for i in 24..70 {
            let mut damaged = b.clone();
            let replacement = if b.bits.as_bytes()[i] == b'0' {
                "1"
            } else {
                "0"
            };
            damaged.bits.replace_range(i..i + 1, replacement);
            assert_eq!(header(&damaged), None, "LCW bit {}", i - 24);
        }
    }

    #[test]
    fn header_alone_does_not_confirm_sync() {
        let mut b = slot(ISY, &"10".repeat(156));
        assert_eq!(header(&b), Some(7));
        assert_eq!(classify(&b), None);
        b.bits.pop();
        assert_eq!(header(&b), None);
        assert_eq!(classify(&b), None);
    }

    #[test]
    fn iip_checks_wire_order_header_and_frame_residue() {
        assert_eq!(crc24(b"123456789"), 0xb1_7934);
        // Header 01 02 03 f9, 32 zero octets and FCS 75 9f 7d.
        let body = format!(
            "01000000100000001100000001101111{}010111011111011001111101",
            "0".repeat(256)
        );
        let mut b = slot(IIP, &body);
        assert_eq!(header(&b), Some(1));
        assert_eq!(classify(&b), Some("IIP"));
        b.bits.replace_range(381..382, "0");
        assert_eq!(header(&b), Some(1));
        assert_eq!(classify(&b), None);
    }

    #[test]
    fn good_fcs_cannot_hide_a_bad_header_sum() {
        let mut bytes = [0; 39];
        bytes[36..].copy_from_slice(&[0xcb, 0xc3, 0xd5]);
        assert_eq!(crc24(&bytes), 0x0c_91b6);
        assert!(!valid_iip(&bytes));
    }
}
