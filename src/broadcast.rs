//! Receive-only IBC system information. Field definitions:
//! https://github.com/muccc/iridium-toolkit/blob/master/FORMAT.md#ibc-broadcast
use crate::demod::Burst;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broadcast {
    pub satellite: u8,
    pub beam: u8,
    pub frame_counter: Option<u32>,
}

// Each 32-bit lane is a BCH(31,21) word followed by even parity.
const fn syndrome(word: u32) -> u32 {
    let mut r = word >> 1;
    while r >= 1024 {
        r ^= 1207 << (21 - r.leading_zeros());
    }
    r | ((word.count_ones() & 1) << 10)
}

pub(crate) fn checked(word: u32, budget: &mut u32) -> Option<u32> {
    // Limit correction to two bits per lane and four in the entire burst.
    static FLIPS: [u32; 2048] = {
        let mut table = [u32::MAX; 2048];
        table[0] = 0;
        let mut i = 0;
        while i < 32 {
            let bit = 1u32 << i;
            table[syndrome(bit) as usize] = bit;
            let mut j = 0;
            while j < i {
                let mask = bit | (1 << j);
                table[syndrome(mask) as usize] = mask;
                j += 1;
            }
            i += 1;
        }
        table
    };
    let mask = FLIPS[syndrome(word) as usize];
    *budget = budget.checked_sub(mask.count_ones())?;
    let fixed = word ^ mask;
    (syndrome(fixed) == 0).then_some(fixed)
}

fn system_info(cell: u64, info: u64) -> Option<Broadcast> {
    let satellite = (cell >> 35) as u8;
    let beam = ((cell >> 29) & 63) as u8;
    let subband = (cell >> 5) & 31;
    if !(1..=48).contains(&beam) || !(1..=30).contains(&subband) || cell & 3 != 0 {
        return None;
    }
    // Only subtype 1 carries LBFC. Subtype 2 has a different time field.
    let frame_counter = match info >> 36 {
        0 => None,
        1 if (info >> 32) & 15 == 0 => Some(info as u32),
        2 if (info >> 32) & 15 == 0 => None,
        _ => return None,
    };
    Some(Broadcast {
        satellite,
        beam,
        frame_counter,
    })
}

pub fn decode(b: &Burst) -> Option<Broadcast> {
    read(b, 4)
}

/// Both system pairs passed, but the rest may be incomplete. Never use
/// this as evidence that the full broadcast frame was decoded.
pub fn header_only(b: &Burst) -> bool {
    read(b, 2).is_some()
}

fn read(b: &Burst, pair_count: usize) -> Option<Broadcast> {
    // The exact six-bit codeword for bc_type 0 follows the downlink UW.
    const PREFIX: &[u8] = b"001100000011000011110011000000";
    let raw = b.bits.as_bytes();
    if raw.len() != 382
        || !raw.starts_with(PREFIX)
        || !raw.iter().all(|v| matches!(v, b'0' | b'1'))
        || !(1_615_800_000..=1_626_200_000).contains(&b.hz)
        || !b.time.is_finite()
        || b.time < 0.
    {
        return None;
    }
    // An IBC slot ends 131 symbols after the UW. Ignore the remaining
    // 48 symbols of the fixed-size demodulator buffer.
    let pairs = raw[PREFIX.len()..PREFIX.len() + 256].as_chunks::<64>().0;
    let mut public = [0u64; 2];
    let mut budget = 4;
    for (i, pair) in pairs.iter().take(pair_count).enumerate() {
        let mut lanes = [0u32; 2];
        for &[a, b, c, d] in pair.as_chunks::<4>().0.iter().rev() {
            lanes[0] = (lanes[0] << 2) | u32::from((c - b'0') * 2 + (d - b'0'));
            lanes[1] = (lanes[1] << 2) | u32::from((a - b'0') * 2 + (b - b'0'));
        }
        let left = checked(lanes[0], &mut budget)?;
        let right = checked(lanes[1], &mut budget)?;
        // Validate all eight codewords. Only the first two pairs are
        // system information. Never extract subscriber assignments.
        if let Some(value) = public.get_mut(i) {
            *value = (u64::from(left >> 11) << 21) | u64::from(right >> 11);
        }
    }
    system_info(public[0], public[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lbfc_is_reported() {
        // Already decoded fields from the published example, no RF input.
        let cell = (28 << 35) | (24 << 29) | (19 << 5);
        let at = system_info(cell, (1 << 36) | 42).unwrap();
        assert_eq!(
            (at.satellite, at.beam, at.frame_counter),
            (28, 24, Some(42))
        );
        assert_eq!(system_info(cell, 2 << 36).unwrap().frame_counter, None);
        assert!(system_info(cell, 3 << 36).is_none());
    }

    #[test]
    fn invalid_system_fields_are_ignored() {
        assert!(system_info(0, 0).is_none());
        assert!(system_info((49 << 29) | (19 << 5), 0).is_none());
        assert!(system_info((24 << 29) | (31 << 5), 0).is_none());
    }
}
