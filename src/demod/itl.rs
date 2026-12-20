//! Time & Location v2. See docs/protocols.md for the PRS dictionary source.
//! A frequency match alone is never sufficient. Only regular, fully matched
//! messages are returned. The non-PRS special messages are excluded.
use super::RAW_UW;
const PRS: &[u8; 6352] = include_bytes!("../../assets/itl-v2.bin");

pub fn has_header(raw: &[u8]) -> bool {
    raw.starts_with(RAW_UW.as_bytes())
        && raw.get(24..120).is_some_and(|s| {
            s.iter()
                .enumerate()
                .filter(|(i, b)| **b != if *i < 2 { b'1' } else { b'0' })
                .count()
                <= 3
        })
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct Frame {
    pub version: u8,
    pub plane: u8,
    pub slot: String,
    pub kind: String,
    pub words: [u8; 3],
    pub errors: u32,
}

fn nearest(table: &[u8], received: &[u8], max: u32) -> Option<(usize, u32)> {
    let mut best = None;
    for (i, word) in table.chunks_exact(received.len()).enumerate() {
        let d: u32 = word
            .iter()
            .zip(received)
            .map(|(x, y)| (x ^ y).count_ones())
            .sum();
        if d <= max {
            if best.is_some() {
                return None;
            }
            best = Some((i, d));
        }
    }
    best
}
fn label(v: u8) -> (String, String) {
    match v {
        0..=65 => (format!("S{:02}", v % 11 + 1), format!("M{:02}", v / 11 + 1)),
        77 => ("—".into(), "M08".into()),
        82..=84 => (format!("R{:02}", v - 81), "N01".into()),
        85..=95 => (format!("S{:02}", v - 84), "N02".into()),
        96..=107 => (
            format!("R{:02}", (v - 96) % 3 + 1),
            format!("N{:02}", (v - 96) / 3 + 3),
        ),
        111 => ("—".into(), "N08".into()),
        _ => ("—".into(), format!("#{v}")),
    }
}
pub fn decode(raw: &[u8]) -> Option<Frame> {
    if raw.len() != 888 || !has_header(raw) || !raw.iter().all(|c| matches!(c, b'0' | b'1')) {
        return None;
    }
    let (mut i, mut q) = ([0u8; 48], [0u8; 48]);
    let mut phase = 0;
    for (n, pair) in raw[120..].as_chunks::<2>().0.iter().enumerate() {
        // RAW has the reversed bit order within each dibit.
        phase = (phase
            + match pair {
                b"00" => 0,
                b"10" => 1,
                b"11" => 2,
                _ => 3,
            })
            % 4;
        let bit = 128 >> (n % 8);
        if matches!(phase, 1 | 2) {
            i[n / 8] |= bit
        }
        if phase >= 2 {
            q[n / 8] |= bit
        }
    }
    let (_, mut errors) = nearest(&PRS[..16], &i[..16], 6)?;
    let (plane, d) = nearest(&PRS[16..208], &i[16..], 12)?;
    errors += d;
    let plane = plane as u8 + 1;
    let mut w = [0; 4];
    let mut order = [0; 4];
    for (j, word) in q.as_chunks::<12>().0.iter().enumerate() {
        let (k, d) = nearest(&PRS[208..], word, 4)?;
        order[j] = k / 128;
        w[j] = (k % 128) as u8;
        errors += d;
    }
    if matches!(w[0], 108 | 109)
        || !matches!(
            (plane % 2, order),
            (0, [0, 1, 2, 3] | [1, 0, 3, 2]) | (1, [2, 3, 0, 1] | [3, 2, 1, 0])
        )
    {
        return None;
    }
    let (slot, kind) = label(w[0]);
    Some(Frame {
        version: 2,
        plane,
        slot,
        kind,
        words: [w[1], w[2], w[3]],
        errors,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_header_only() {
        let raw = format!("{RAW_UW}11{}", "0".repeat(862));
        assert!(has_header(raw.as_bytes()));
        assert!(decode(raw.as_bytes()).is_none());
        assert!(decode(&raw.as_bytes()[..382]).is_none());
    }
    #[test]
    fn v2_lookup_and_order() {
        let mut i = PRS[..16].to_vec();
        i.extend(&PRS[16 + 3 * 32..16 + 4 * 32]);
        let mut q = Vec::new();
        for j in [94, 128 + 5, 256 + 12, 384 + 19] {
            q.extend_from_slice(&PRS[208 + 12 * j..220 + 12 * j]);
        }
        let mut raw = format!("{RAW_UW}11{}", "0".repeat(94));
        let mut last = 0;
        for n in 0..384 {
            let bit = |a: &[u8]| ((a[n / 8] >> (7 - n % 8)) & 1) as usize;
            let phase = [0, 1, 3, 2][bit(&i) + 2 * bit(&q)];
            raw.push_str(super::super::PHASE_BITS[(phase + 4 - last) % 4]);
            last = phase;
        }
        let f = decode(raw.as_bytes()).unwrap();
        assert_eq!(
            (f.plane, f.slot.as_str(), f.kind.as_str(), f.words),
            (4, "S10", "N02", [5, 12, 19])
        );
        raw.replace_range(128..200, &"1".repeat(72));
        assert!(decode(raw.as_bytes()).is_none());
    }
}
