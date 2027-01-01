//! Anonymous, approximate terminal observations. ECEF components have a 4 km
//! step. The on-air layouts are described in docs/protocols.md.
use serde::{Deserialize, Serialize};

const A: f64 = 6378.137;
const F: f64 = 1. / 298.257_223_563;
const E2: f64 = F * (2. - F);
const STEP: f64 = 4.;
// Assuming at most one step per axis, the 3-D displacement is <= sqrt(3)*4.
// With h >= -30 km the surface projection increases this by at most
// 6335/(6335-30-7). Round outwards. No assumption about source accuracy.
pub const RADIUS_KM: f64 = 7.;

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Kind {
    #[serde(rename = "0605")]
    Rr,
    #[serde(rename = "7605")]
    Sbd,
    #[serde(rename = "0600")]
    Uplink,
}
impl Kind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Rr => "0605",
            Self::Sbd => "7605",
            Self::Uplink => "0600",
        }
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Raw {
    pub msg_type: Kind,
    pub x: i16,
    pub y: i16,
    pub z: i16,
}

#[derive(Debug, Copy, Clone)]
pub struct Position {
    pub raw: Raw,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Copy, Clone)]
pub struct Observation {
    pub ordinal: u64,
    pub ms: u64,
    pub hz: u64,
    pub pos: Position,
    pub source: &'static str,
}

impl Raw {
    // The local demodulator only supplies downlink slots. Never infer 0600
    // uplink coordinates from a downlink with a matching prefix.
    pub fn downlink(packet: &[u8]) -> Option<Self> {
        let (msg_type, field, low) = match packet {
            [6, 5, ..] if packet.get(36) == Some(&0x1b) => (Kind::Rr, packet.get(37..42)?, 4),
            [0x76, 5, 0, 0x40..=0x4f, ..] => (Kind::Sbd, packet.get(3..8)?, 0),
            _ => return None,
        };
        let mut bytes = [0; 8];
        bytes[3..].copy_from_slice(field);
        let bits = u64::from_be_bytes(bytes) >> low;
        let axis = |shift: u32| (((bits >> shift) as i16) << 4) >> 4;
        Some(Self {
            msg_type,
            x: axis(24),
            y: axis(12),
            z: axis(0),
        })
    }

    pub fn position(self) -> Option<Position> {
        let v = [self.x, self.y, self.z];
        if v.iter().any(|i| !(-2048..=2047).contains(i)) || v == [0; 3] {
            return None;
        }
        let (lat, lon, h) = geodetic(v.map(|n| f64::from(n) * STEP));
        // Plausibility gate for a near-surface terminal. This is not a
        // measured altitude, and must not be used to classify a terminal.
        (-30.0..=50.0).contains(&h).then_some(Position {
            raw: self,
            lat,
            lon,
        })
    }
}

// Input in km, output in degrees and km. Project the height onto the
// ellipsoid normal instead of dividing by cos(lat) near a pole.
fn geodetic([x, y, z]: [f64; 3]) -> (f64, f64, f64) {
    let p = x.hypot(y);
    if p == 0. {
        return (90_f64.copysign(z), 0., z.abs() - A * (1. - F));
    }
    let mut phi = z.atan2(p * (1. - E2));
    for _ in 0..10 {
        let s = phi.sin();
        let n = A / (1. - E2 * s * s).sqrt();
        let next = (z + E2 * n * s).atan2(p);
        let delta = (next - phi).abs();
        phi = next;
        if delta < 1e-14 {
            break;
        }
    }
    let (s, c) = phi.sin_cos();
    let h = p * c + z * s - A * (1. - E2 * s * s).sqrt();
    (phi.to_degrees(), y.atan2(x).to_degrees(), h)
}

pub fn km_per_degree(latitude: f64) -> f64 {
    let (sin, cos) = latitude.to_radians().sin_cos();
    A * cos * 1_f64.to_radians() / (1. - E2 * sin * sin).sqrt()
}

impl Position {
    // Project a local tangent circle back to WGS-84. At 7 km the radial
    // difference from a direct geodesic is below 4 mm. Keep longitude
    // continuous between vertices, including around a pole.
    pub fn perimeter(self) -> impl Iterator<Item = (f64, f64)> {
        let (s, c) = self.lat.to_radians().sin_cos();
        let (sy, cx) = self.lon.to_radians().sin_cos();
        let n = A / (1. - E2 * s * s).sqrt();
        let mut last = self.lon;
        (0..=96).map(move |i| {
            let (east, north) = (std::f64::consts::TAU * f64::from(i) / 96.).sin_cos();
            let radial = n * c - RADIUS_KM * north * s;
            let (lat, lon, _) = geodetic([
                radial * cx - RADIUS_KM * east * sy,
                radial * sy + RADIUS_KM * east * cx,
                n * (1. - E2) * s + RADIUS_KM * north * c,
            ]);
            last += (lon - last + 180.).rem_euclid(360.) - 180.;
            (lat, last)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn raw(x: i16, y: i16, z: i16) -> Raw {
        Raw {
            msg_type: Kind::Rr,
            x,
            y,
            z,
        }
    }
    #[test]
    fn both_nibble_alignments_and_signed_axes() {
        let mut p = [0; 42];
        p[..2].copy_from_slice(&[6, 5]);
        p[36..].copy_from_slice(&[0x1b, 0x32, 0x0c, 0xe0, 0x46, 0x0f]);
        assert_eq!(Raw::downlink(&p), Some(raw(800, -800, 1120)));
        for i in 0..42 {
            assert!(Raw::downlink(&p[..i]).is_none());
        }
        p[36] = 0;
        assert!(Raw::downlink(&p).is_none());
        let mut s = [0x76, 5, 0, 0x4c, 0xe0, 0x32, 0x0b, 0xa0];
        let mut expected = raw(-800, 800, -1120);
        expected.msg_type = Kind::Sbd;
        assert_eq!(Raw::downlink(&s), Some(expected));
        for i in 0..8 {
            assert!(Raw::downlink(&s[..i]).is_none());
        }
        s[2] = 1;
        assert!(Raw::downlink(&s).is_none());
        s[2] = 0;
        s[3] = 0x5c;
        assert!(Raw::downlink(&s).is_none());
        assert!(Raw::downlink(&[6, 0, 0x40, 0, 0, 0, 0, 0]).is_none());
    }
    #[test]
    fn wgs84_reference_and_height() {
        // PROJ EPSG:4978 -> EPSG:4979, input in metres.
        for (x, y, z, lat, lon, h) in [
            (800, -800, 1120, 44.903030480021684, -45., 0.393864845),
            (-800, 800, -1120, -44.903030480021684, 135., 0.393864845),
            (1000, 1000, 730, 27.459589926099056, 45., -7.585022303),
        ] {
            let p = raw(x, y, z).position().unwrap();
            assert!((p.lat - lat).abs() < 1e-9 && (p.lon - lon).abs() < 1e-9);
            assert!((geodetic([x, y, z].map(|i| f64::from(i) * STEP)).2 - h).abs() < 1e-8);
        }
    }
    #[test]
    fn reject_invalid_or_implausible_vectors() {
        for p in [
            raw(0, 0, 0),
            raw(1, 2, 3),
            raw(2048, 0, 0),
            raw(-2048, 2047, -2048),
            raw(1770, 0, 0),
        ] {
            assert!(p.position().is_none());
        }
    }
    #[test]
    fn poles_equator_date_line_and_radius() {
        for (v, lat, lon) in [
            (raw(0, 0, 1589), 90., 0.),
            (raw(0, 0, -1589), -90., 0.),
            (raw(-1595, 0, 0), 0., 180.),
            (raw(0, -1595, 0), 0., -90.),
        ] {
            let p = v.position().unwrap();
            assert_eq!((p.lat, p.lon), (lat, lon));
            let ring: Vec<_> = p.perimeter().collect();
            assert_eq!(ring.len(), 97);
            assert!(ring.windows(2).all(|w| (w[0].1 - w[1].1).abs() < 5.));
            if lat == 0. {
                assert!(((ring[24].1 - lon).to_radians() * A - RADIUS_KM).abs() < 0.000004);
                assert!((ring[0].0.to_radians() * A * (1. - E2) - RADIUS_KM).abs() < 0.000004);
            }
        }
        assert!(STEP * 3_f64.sqrt() * 6335. / (6335. - 30. - 7.) < RADIUS_KM);
    }
}
