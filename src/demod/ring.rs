//! Ring Alert system header only. The paging section is outside the
//! symbol window and is never returned. Field references: iridium-toolkit
//! FORMAT.md (IRA) and bitsparser.py (IridiumRAMessage).
use super::{decisions, matched, median, simplex_lock, BAUD, C, PREAMBLE, RAW_UW, SPS, TAU};
use crate::broadcast::checked;
use rustfft::Fft;

const HEADER_BITS: usize = 96;
const SYMBOLS: usize = PREAMBLE.len() + HEADER_BITS / 2;

pub(super) fn decode(
    x: &[C],
    pulse: &[f32],
    sync_fft: &dyn Fft<f32>,
    scratch: &mut [C],
) -> Option<(usize, f32, String, u8)> {
    let lock = simplex_lock(x, pulse, sync_fft, scratch, &PREAMBLE, SYMBOLS)?;
    if lock.coherence < 0.78 * 0.78 || lock.uw_coherence < 0.72 * 0.72 {
        return None;
    }
    let mut symbols = [C::default(); SYMBOLS];
    for (j, z) in symbols.iter_mut().enumerate() {
        *z = matched(&lock.mixed, pulse, lock.start + j * SPS)
            * C::from_polar(1., -lock.residual * j as f32);
    }
    let mut energy = symbols.map(|z| z.norm_sqr());
    let cap = median(&mut energy[..PREAMBLE.len()]);
    if median(&mut energy[PREAMBLE.len()..]) < 0.18 * cap {
        return None;
    }
    let (correction, bits, confidence) = decisions(&symbols, cap)?;
    if confidence < 80 || !valid_header(bits.as_bytes()) {
        return None;
    }
    let offset = lock.offset + (lock.residual + correction) * BAUD / TAU;
    Some((lock.start, offset, bits, confidence))
}

pub(super) fn valid_header(raw: &[u8]) -> bool {
    let Some(header) = raw.strip_prefix(RAW_UW.as_bytes()) else {
        return false;
    };
    if header.len() != HEADER_BITS || !header.iter().all(|b| matches!(b, b'0' | b'1')) {
        return false;
    }
    // In RAW order each six-bit group carries a dibit of lane 2, then
    // lane 1, then lane 0. The earliest group carries the two lowest bits.
    let mut lanes = [0u32; 3];
    for (i, &v) in header.iter().enumerate() {
        let shift = 2 * (i / 6) + 1 - i % 2;
        lanes[2 - (i / 2) % 3] |= u32::from(v - b'0') << shift;
    }
    // Require all three BCH(31,21) words and parity. Allow at most two
    // corrected bits across the entire header, including parity bits.
    let mut budget = 2;
    let mut fields = 0u64;
    for word in lanes {
        let Some(clean) = checked(word, &mut budget) else {
            return false;
        };
        fields = (fields << 21) | u64::from(clean >> 11);
    }
    plausible(fields)
}

fn plausible(fields: u64) -> bool {
    let beam = (fields >> 50) & 63;
    let interval = (fields >> 7) & 127;
    let subband = fields & 31;
    if !(1..=48).contains(&beam) || interval != 48 || !(1..=30).contains(&subband) {
        return false;
    }
    // Alternating headers refer to a beam footprint or a satellite.
    // Only check the geocentric radius. ECEF axes use signed 4 km units.
    let mut radius_sq = 0i32;
    for shift in [38, 26, 14] {
        let word = ((fields >> shift) & 0xfff_u64) as i32;
        let km = ((word ^ 0x800) - 0x800) * 4;
        radius_sq += km * km;
    }
    (6320 * 6320..=6410 * 6410).contains(&radius_sq)
        || (7070 * 7070..=7240 * 7240).contains(&radius_sq)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_system_fields_and_radius() {
        // Decoded fields only, using the public example in FORMAT.md.
        let fields = (16u64 << 56) | (37 << 50) | (48 << 7) | 7;
        let orbit = fields | (1396 << 38) | (711 << 26) | (862 << 14);
        assert!(plausible(orbit));
        assert!(plausible(fields | (1594 << 38)));
        assert!(plausible(fields | ((4096 - 1594) << 14)));
        assert!(!plausible(fields));
        assert!(!plausible(orbit & !31));
        assert!(!plausible(orbit ^ (1 << 7)));
        assert!(!plausible(orbit & !(63 << 50)));
    }

    #[test]
    fn requires_exact_system_header_length() {
        assert_eq!(RAW_UW.len() + HEADER_BITS, 120);
        assert_eq!(2 * (SYMBOLS - 16), 120);
        assert!(!valid_header(RAW_UW.as_bytes()));
        assert!(!valid_header(&[b'0'; 120]));
    }
}
