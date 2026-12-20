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
    if super::itl::has_header(bits.as_bytes()) {
        // The first 48 symbols after the UW are the time/location pilot.
        // Match all 384 subsequent symbols before assigning an ITL label.
        const LONG: usize = SYMBOLS + 384;
        if lock.start + (LONG - 1) * SPS + pulse.len() / 2 >= lock.mixed.len() {
            return None;
        }
        let mut full = [C::default(); LONG];
        full[..SYMBOLS].copy_from_slice(&symbols);
        for (i, p) in full.iter_mut().enumerate().skip(SYMBOLS) {
            *p = matched(&lock.mixed, pulse, lock.start + i * SPS)
                * C::from_polar(1., -lock.residual * i as f32);
        }
        let (corr, raw, quality) = decisions(&full, cap)?;
        super::itl::decode(raw.as_bytes())?;
        return Some((
            lock.start,
            lock.offset + (lock.residual + corr) * BAUD / TAU,
            raw,
            quality,
        ));
    }
    if confidence < 80 || !valid_header(bits.as_bytes()) {
        return None;
    }
    let offset = lock.offset + (lock.residual + correction) * BAUD / TAU;
    Some((lock.start, offset, bits, confidence))
}

pub(super) fn valid_header(raw: &[u8]) -> bool {
    fields(raw).is_some()
}

fn fields(raw: &[u8]) -> Option<u64> {
    let header = raw.strip_prefix(RAW_UW.as_bytes())?;
    if header.len() != HEADER_BITS || !header.iter().all(|b| matches!(b, b'0' | b'1')) {
        return None;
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
        let clean = checked(word, &mut budget)?;
        fields = (fields << 21) | u64::from(clean >> 11);
    }
    plausible(fields).then_some(fields)
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Position {
    pub satellite: u8,
    pub beam: u8,
    pub orbit: bool,
    pub lat: f64,
    pub lon: f64,
    pub altitude_km: f64,
    pub subband: u8,
}

pub fn position(raw: &[u8]) -> Option<Position> {
    coordinates(fields(raw.get(..120)?)?)
}

fn coordinates(f: u64) -> Option<Position> {
    if !plausible(f) {
        return None;
    }
    let axis = |k: u32| (((f >> k & 4095) as i32 ^ 2048) - 2048) as f64 * 4.;
    let (x, y, z) = (axis(38), axis(26), axis(14));
    let rho = x.hypot(y);
    let orbit = rho.hypot(z) > 6800.;
    let mut lat = z.atan2(rho);
    // Convert approximate ECEF to geodetic WGS84, including the polar limit.
    let a = 6378.137;
    let e2 = 0.00669437999014;
    let n = |phi: f64| a / (1. - e2 * phi.sin().powi(2)).sqrt();
    for _ in 0..5 {
        lat = (z + e2 * n(lat) * lat.sin()).atan2(rho);
    }
    let altitude_km = rho * lat.cos() + z * lat.sin() - a * a / n(lat);
    Some(Position {
        satellite: (f >> 56) as u8,
        beam: ((f >> 50) & 63) as u8,
        orbit,
        lat: lat.to_degrees(),
        lon: y.atan2(x).to_degrees(),
        altitude_km,
        subband: (f & 31) as u8,
    })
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
        let p = coordinates(orbit).unwrap();
        assert!(p.orbit && (p.lon - 26.99).abs() < 0.1 && (p.lat - 29.).abs() < 0.4);
        assert_eq!((p.satellite, p.beam, p.subband), (16, 37, 7));
        let pole = coordinates(fields | ((4096 - 1594) << 14)).unwrap();
        assert!(!pole.orbit && (pole.lat + 90.).abs() < 1e-8);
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
