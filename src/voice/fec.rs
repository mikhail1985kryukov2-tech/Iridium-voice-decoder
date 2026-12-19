//! Channel coding checks for a pair of 45 ms clear voice blocks.
//! Inputs use the OnAir speech plug-in's byte order (LSB first).

use std::sync::OnceLock;

const GOLAY: [u32; 12] = [
    0x63a, 0x31d, 0x7b4, 0x3da, 0x1ed, 0x6cc, 0x366, 0x1b3, 0x6e3, 0x54b, 0x49f, 0x475,
];
const HAMMING: [u32; 4] = [0x7f08, 0x78e4, 0x66d2, 0x55b1];

fn syndrome(word: u32) -> usize {
    let mut parity = word & 0x7ff;
    for (i, &g) in GOLAY.iter().enumerate() {
        if word & (1 << (22 - i)) != 0 {
            parity ^= g;
        }
    }
    parity as usize
}

fn correction(word: u32) -> u32 {
    // Golay(23,12): the zero mask and all 1/2/3-bit masks exhaust 2048 syndromes.
    static TABLE: OnceLock<[u32; 2048]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0; 2048];
        for i in 0..23 {
            let a = 1 << i;
            table[syndrome(a)] = a;
            for j in 0..i {
                let b = a | (1 << j);
                table[syndrome(b)] = b;
                for k in 0..j {
                    let c = b | (1 << k);
                    table[syndrome(c)] = c;
                }
            }
        }
        table
    })[syndrome(word)]
}

fn word(bits: &[u8]) -> u32 {
    bits.iter().fold(0, |acc, &bit| acc * 2 + bit as u32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Half {
    errors: u32,
    inner_errors: u32,
    kind: u32,
}

impl Half {
    fn audible(self) -> bool {
        self.inner_errors <= 6 && (self.kind < 60 || self.kind == 61)
    }
}

fn inspect_half(data: &[u8; 39], side: usize) -> Half {
    let mut bits = [0u8; 156];
    for (idx, bit) in bits.iter_mut().enumerate() {
        let (row, col) = (idx / 24, idx % 24);
        let pos = 2 * (6 * col + col.min(12) + row) + side;
        *bit = (data[pos / 8] >> (pos % 8)) & 1;
    }
    let first = word(&bits[..23]);
    let mask = correction(first);
    let fixed = first ^ mask;
    let parity = (fixed.count_ones() + bits[23] as u32) & 1;

    // Undo standard bit whitening from the corrected first payload word.
    let mut state = ((fixed >> 11) * 8) as u16;
    for bit in &mut bits[24..123] {
        state = state.wrapping_mul(173).wrapping_add(13849);
        *bit ^= (state >> 15) as u8;
    }
    let inner_errors: u32 = bits[24..93]
        .as_chunks::<23>()
        .0
        .iter()
        .map(|w| correction(word(w)).count_ones())
        .sum();
    let hamming_errors = bits[93..123]
        .as_chunks::<15>()
        .0
        .iter()
        .filter(|w| {
            let v = word(*w);
            HAMMING
                .iter()
                .any(|&h| !(v & h).count_ones().is_multiple_of(2))
        })
        .count() as u32;
    Half {
        errors: mask.count_ones() + parity + inner_errors + hamming_errors,
        inner_errors,
        kind: fixed >> 17,
    }
}

pub(super) fn inspect(data: &[u8; 39]) -> Option<(u32, [bool; 2])> {
    if data.iter().all(|&b| b == data[0]) {
        return None;
    }
    let a = inspect_half(data, 0);
    let b = inspect_half(data, 1);
    let total = a.errors + b.errors;
    // Matched to the quality gate used for the previous test recordings.
    if total > 16 || a.errors.min(b.errors) > 6 || (a.kind >= 62 && b.kind >= 62) {
        return None;
    }
    Some((total, [a.audible(), b.audible()]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_golay_syndromes_have_a_short_mask() {
        for n in 0..2048 {
            let m = correction(n);
            assert!(m.count_ones() <= 3);
            assert_eq!(syndrome(m), n as usize);
        }
    }

    #[test]
    fn rejects_fill_and_bad_frames() {
        assert!(inspect(&[0; 39]).is_none());
        assert!(inspect(&[255; 39]).is_none());
    }
}
