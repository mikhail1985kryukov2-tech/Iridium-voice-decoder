//! Short Burst Data downlink framing only. Each segment has already
//! passed the IDA CRC. Never return or store the payload or addressing.
pub(super) fn segment(p: &[u8]) -> Option<(usize, bool)> {
    let (offsets, total): (&[usize], Option<u8>) = match p {
        [0x76, 8, 0x20, _, _, n @ 1..=255, ..] => (&[7, 9], Some(*n)),
        [0x76, 8, 0x26, _, _, n @ 1..=255, ..] => (&[9], Some(*n)),
        [0x76, 9..=10, ..] => (&[2], None),
        _ => return None,
    };
    for &offset in offsets {
        let Some([0x10, len @ 1..=255, index, body @ ..]) = p.get(offset..) else {
            continue;
        };
        if body.len() == usize::from(*len)
            && matches!((p[1], *index), (8, 1) | (9, 2) | (10, 3..=255))
        {
            return Some((body.len(), total == Some(1)));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_complete_nonempty_downlink_segments() {
        assert_eq!(
            segment(&[0x76, 8, 0x20, 0, 0, 1, 0, 0x10, 1, 1, 0]),
            Some((1, true))
        );
        assert_eq!(segment(&[0x76, 9, 0x10, 1, 2, 0]), Some((1, false)));
        for p in [
            &[0x76, 9, 0x10, 2, 2, 0][..],
            &[0x76, 9, 0x10, 0, 2],
            &[0x76, 12, 0x10, 1, 2, 0],
            &[0x76, 8, 0x20],
            &[],
        ] {
            assert_eq!(segment(p), None);
        }
    }
}
