use super::*;

// Transport bytes only. No waveform generator, modem or receiver.
const HZ: u64 = 1_622_000_000;
fn start(count: u8, b: u8) -> Vec<u8> {
    vec![0x76, 8, 0x26, 0, 1, count, 0, 0, 0, 0x10, 1, 1, b]
}
fn part(index: u8, b: u8) -> Vec<u8> {
    vec![0x76, if index == 2 { 9 } else { 10 }, 0x10, 1, index, b]
}

#[test]
fn no_payload_in_access_or_short_headers() {
    let mut r = Receiver::default();
    for p in [
        &[0x76, 8][..],
        &[0x76, 9],
        &[0x76, 10],
        &[0x76, 8, 0x20, 0, 0, 0, 0],
    ] {
        assert_eq!(r.receive(0., HZ, p).state, State::Header);
    }
    assert_eq!(
        r.receive(0., HZ, &[0x76, 5, 0, 0, 0, 0]).state,
        State::Access
    );
    assert_eq!((r.stats.sbd_access, r.stats.sbd_headers), (1, 4));
    assert_eq!((r.stats.sbd_segments, r.stats.sbd_complete), (0, 0));
}

#[test]
fn both_transfer_formats_and_extended_header() {
    let mut r = Receiver::default();
    for (i, p) in [
        vec![0x76, 8, 0x20, 0, 0, 1, 0, 0x10, 1, 1, 8],
        vec![0x76, 8, 0x20, 0, 0, 1, 0, 0, 0, 0x10, 1, 1, 8],
        start(1, 8),
    ]
    .iter()
    .enumerate()
    {
        let event = r.receive(i as f64, HZ, p);
        assert_eq!(event.body, Some(vec![8]));
        assert_eq!(event.state, State::Complete);
        assert_eq!(event.complete_bytes, 1);
    }
    assert_eq!(r.stats.sbd_single, 3);
}

#[test]
fn length_type_and_index_must_agree() {
    let mut r = Receiver::default();
    let mut extra = start(1, 3);
    extra.push(0);
    for p in [
        vec![],
        vec![0x76],
        vec![0x76, 8, 0x26],
        vec![0x76, 9, 16, 2, 2, 1],
        vec![0x76, 12, 16, 1, 2, 1],
        vec![0x76, 10, 16, 1, 2, 1],
        part(0, 1),
        start(0, 3),
        extra,
    ] {
        assert_eq!(r.receive(0., HZ, &p).state, State::Invalid);
    }
    assert_eq!(r.stats.sbd_segments, 0);
}

#[test]
fn two_layers_do_not_share_numbering_or_expiry() {
    let mut r = Receiver::default();
    assert_eq!(r.receive(0., HZ, &start(2, 11)).state, State::Pending);
    let e = r.receive(0.810, HZ - 200, &part(2, 12));
    assert_eq!(e.body, Some(vec![11, 12]));
    assert_eq!((r.stats.sbd_single, r.stats.sbd_multi), (0, 1));
    assert_eq!((r.stats.sbd_bytes, r.stats.sbd_delivered_bytes), (2, 2));
    assert_eq!(r.stats.sbd_pending, 0);
}

#[test]
fn no_completions_from_stale_or_missing_parts() {
    let mut r = Receiver::default();
    assert_eq!(r.receive(0., HZ, &part(2, 1)).state, State::Orphan);
    r.receive(1., HZ, &start(3, 3));
    r.receive(2., HZ, &part(3, 5));
    assert_eq!(r.receive(7.01, HZ, &part(2, 8)).state, State::Orphan);
    r.receive(7.8, HZ, &start(2, 1));
    r.expire(f64::INFINITY);
    r.expire(f64::INFINITY);
    assert_eq!(r.stats.sbd_orphans, 2);
    assert_eq!(r.stats.sbd_incomplete, 2);
    assert_eq!(r.stats.sbd_complete, 0);
    assert_eq!(r.stats.sbd_pending, 0);
}

#[test]
fn concurrent_carriers_out_of_order_and_retries() {
    let mut r = Receiver::default();
    let other = HZ + 41_667;
    r.receive(0., HZ, &start(3, 1));
    r.receive(0.01, other, &start(2, 11));
    assert_eq!(r.receive(0.1, HZ, &start(3, 1)).state, State::Duplicate);
    r.receive(0.2, HZ, &part(3, 3));
    assert_eq!(r.receive(0.3, HZ, &part(3, 3)).state, State::Duplicate);
    assert_eq!(r.receive(0.4, other, &part(2, 12)).body, Some(vec![11, 12]));
    assert_eq!(r.receive(0.5, HZ, &part(2, 2)).body, Some(vec![1, 2, 3]));
    assert_eq!(r.receive(0.6, HZ, &part(2, 2)).state, State::Duplicate);
    assert_eq!(r.stats.sbd_duplicates, 3);
    assert_eq!(r.stats.sbd_segments, 5);
    assert_eq!(r.stats.sbd_multi, 2);
}

#[test]
fn identical_retries_with_drift_count_once() {
    let mut r = Receiver::default();
    for (i, t) in [0., 0.63, 1.26, 1.89, 3.15].into_iter().enumerate() {
        r.receive(t, HZ - i as u64 * 180, &start(1, 26));
    }
    assert_eq!(r.stats.sbd_complete, 1);
    assert_eq!(r.stats.sbd_duplicates, 4);
    let mut other = start(1, 26);
    other[4] = 2;
    assert!(r.receive(3.2, HZ, &other).body.is_some());
    assert!(r.receive(6., HZ, &start(1, 26)).body.is_some());
}

#[test]
fn contradictory_part_poisoning_and_same_carrier_overlap() {
    let mut r = Receiver::default();
    r.receive(0., HZ, &start(3, 1));
    r.receive(0.1, HZ, &part(2, 2));
    assert_eq!(r.receive(0.2, HZ, &part(2, 7)).state, State::Conflict);
    assert!(r.receive(0.3, HZ, &part(3, 3)).body.is_none());
    r.receive(6., HZ, &start(3, 4));
    assert_eq!(r.receive(6.1, HZ, &start(2, 7)).state, State::Conflict);
    assert!(r.receive(6.2, HZ, &part(2, 9)).body.is_none());
    assert_eq!(r.stats.sbd_complete, 0);
    assert_eq!(r.stats.sbd_pending, 0);
}

#[test]
fn ambiguous_drift_and_resource_bounds() {
    let mut r = Receiver::default();
    r.receive(0., HZ, &start(2, 1));
    r.receive(0., HZ + 3000, &start(2, 2));
    assert_eq!(
        r.receive(0.9, HZ + 1500, &part(2, 4)).state,
        State::Conflict
    );
    for i in 0..64 {
        r.receive(7., HZ + 41_667 * i, &start(255, 1));
    }
    assert_eq!(r.chains.len(), LIMIT);
    assert!(r.blocked.len() <= LIMIT);
    r.expire(f64::INFINITY);
    assert_eq!(r.stats.sbd_pending, 0);
}
