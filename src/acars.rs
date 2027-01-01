//! ACARS over Iridium SBD. Require a whole block, valid BCS and framing.
//! A parity warning is diagnostic only and never releases text.
use serde::Serialize;
pub mod assembly;
pub mod russian;

#[derive(Debug, Serialize)]
pub struct Block {
    pub label: String,
    pub mode: char,
    pub ack: u8,
    pub block_id: u8,
    pub ping: bool,
    pub continued: bool,
    pub parity_errors: usize,
    pub text_bytes: usize,
    // The address and text have the same retention policy as the SBD body.
    // Only the opt-in display and export paths may include them.
    #[serde(skip)]
    pub address: String,
    #[serde(skip)]
    pub text: String,
}

pub fn reflected(data: &[u8], mut crc: u16) -> u16 {
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0x8408 } else { 0 };
        }
    }
    crc
}

pub fn decode(bytes: &[u8]) -> Option<Block> {
    let mut body = bytes.strip_prefix(&[1])?.strip_suffix(&[127])?;
    if body.first() == Some(&3) {
        body = body.get(8..)?;
    }
    if body.len() < 15 || reflected(body, 0) != 0 {
        return None;
    }
    let chars = &body[..body.len() - 2];
    let parity_errors = chars
        .iter()
        .filter(|c| c.count_ones().is_multiple_of(2))
        .count();
    let data: Vec<_> = chars.iter().map(|b| b & 127).collect();
    let (&tail, rest) = data.split_last()?;
    if !matches!(tail, 3 | 23) || !rest[0].is_ascii_graphic() {
        return None;
    }
    let ping = &rest[9..11] == b"_\x7f";
    let label = if ping {
        "_d".to_owned()
    } else {
        if !rest[9..11].iter().all(u8::is_ascii_graphic) {
            return None;
        }
        String::from_utf8(rest[9..11].to_vec()).ok()?
    };
    let msg = match &rest[12..] {
        [] => &[][..],
        [2, msg @ ..] if !ping => msg,
        _ => return None,
    };
    if ping && tail != 3 {
        return None;
    }
    let address = if parity_errors == 0 && rest[1..8].iter().all(|c| matches!(c, 32..=126)) {
        String::from_utf8(rest[1..8].to_vec()).ok()?
    } else {
        String::new()
    };
    let text = if parity_errors == 0 {
        msg.iter()
            .map(|&c| match c {
                32..=126 | 9 | 10 | 13 => char::from(c),
                _ => '�',
            })
            .collect()
    } else {
        String::new()
    };
    Some(Block {
        address,
        label,
        mode: char::from(rest[0]),
        ack: rest[8],
        block_id: rest[11],
        ping,
        continued: tail == 23,
        parity_errors,
        text_bytes: msg.len(),
        text,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checksum_and_boundaries() {
        assert_eq!(reflected(b"123456789", 0), 0x2189);
        for n in 0..64 {
            assert!(decode(&vec![1; n]).is_none());
        }
    }
    #[test]
    fn block_structure() {
        // Offline parser fixture only. No modulation or RF.
        let mut v = vec![1];
        v.extend(
            b"2.......!H10\x02OK\x03"
                .iter()
                .map(|&c| c | if c.count_ones() % 2 == 0 { 128 } else { 0 }),
        );
        v.extend(reflected(&v[1..], 0).to_le_bytes());
        v.push(127);
        let b = decode(&v).unwrap();
        assert_eq!((b.parity_errors, b.text.as_str()), (0, "OK"));
        v[8] ^= 0x40;
        assert!(decode(&v).is_none());
    }
}
