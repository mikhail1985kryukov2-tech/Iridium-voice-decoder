//! Non-reflected CRC-16 with polynomial 0x1021 and no final XOR.
//! The caller selects the initial register and checks the protocol residue.
pub fn ccitt(data: &[u8], mut value: u16) -> u16 {
    for &byte in data {
        value ^= u16::from(byte) << 8;
        for _ in 0..8 {
            value = (value << 1) ^ if value & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    value
}
