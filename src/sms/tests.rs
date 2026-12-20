use super::*;

// Protocol data only. No radio waveform or sample generator is needed.
const HELLO: &[u8] = &[
    9, 1, 23, 1, 0, 0, 0, 18, 0, 0, 0x81, 0, 0, 0x62, 0x21, 0x91, 0, 0, 0, 0, 5, 0xe8, 0x32, 0x9b,
    0xfd, 0x06,
];

#[test]
fn strict_gsm_delivery() {
    let hashes = RandomState::new();
    assert_eq!(parse(HELLO, &hashes).unwrap().text, "hello");
    for i in 0..HELLO.len() {
        assert!(parse(&HELLO[..i], &hashes).is_none());
    }
    for (offset, value) in [(1, 4), (3, 0), (8, 1), (12, 4), (12, 32), (20, 6)] {
        let mut bad = HELLO.to_vec();
        bad[offset] = value;
        assert!(parse(&bad, &hashes).is_none());
    }
    assert_eq!(gsm7(&[0x9b, 0x32], 0, 2).unwrap(), "€");
    assert!(gsm7(&[27], 0, 1).is_none());
}

#[test]
fn iridium_text_pid() {
    let hashes = RandomState::new();
    let mut packet = HELLO.to_vec();
    packet[11] = 0x20;
    let part = parse(&packet, &hashes).unwrap();
    assert_eq!(part.text, "hello");
    assert_eq!(part.cp_pdu, packet);
    packet[12] = 4;
    assert!(parse(&packet, &hashes).is_none());
    packet[12] = 0;
    packet[11] = 0x40;
    assert!(parse(&packet, &hashes).is_none());
}

#[test]
fn trace_preserves_complete_address_fields_and_delivery() {
    let mut sms = Sms::default();
    // Same text fixture, with nonempty RP and alphanumeric TP addresses.
    let mut packet = HELLO.to_vec();
    packet.splice(10..11, [0xd0, 0x41, 0x21]);
    packet[9] = 3;
    packet[7] += 2;
    packet.splice(6..6, [0x91, 0x21, 0xf3]);
    packet[5] = 3;
    packet[2] += 5;
    let part = parse(&packet, &sms.hashes).unwrap();
    assert_eq!(sms.accept(1., part).as_deref(), Some("hello"));
    assert_eq!(sms.take_delivery().unwrap(), packet);
    assert!(sms.take_delivery().is_none());
    let repeated = parse(&packet, &sms.hashes).unwrap();
    assert!(sms.accept(2., repeated).is_none());
    assert!(sms.take_delivery().is_none());
}

#[test]
fn invalid_input_clears_previous_delivery_and_fragment() {
    let mut sms = Sms::default();
    let part = parse(HELLO, &sms.hashes).unwrap();
    sms.accept(0., part).unwrap();
    sms.link.fragment = Some((1, false, 5));
    let empty = Burst {
        time: 1.,
        hz: 1_620_000_000,
        confidence: 0,
        bits: String::new(),
    };
    assert!(sms.ingest(&empty).is_none());
    assert!(sms.take_delivery().is_none());
    assert!(sms.fragment().is_none());
}

#[test]
fn unicode_multipart_out_of_order() {
    let mut sms = Sms::default();
    let mut packet = [
        9, 1, 26, 1, 0, 0, 0, 21, 0x40, 0, 0x81, 0, 8, 0x62, 0x21, 0x91, 0, 0, 0, 0, 8, 5, 0, 3,
        42, 2, 2, 4, 0x30,
    ];
    let p = parse(&packet, &sms.hashes).unwrap();
    assert!(sms.accept(1., p).is_none());
    assert_eq!(sms.take_delivery().as_deref(), Some(packet.as_slice()));
    let p = parse(&packet, &sms.hashes).unwrap();
    assert!(sms.accept(2., p).is_none());
    assert!(sms.take_delivery().is_none());
    packet[26] = 1;
    packet[28] = 0x14;
    let p = parse(&packet, &sms.hashes).unwrap();
    assert_eq!(sms.accept(3., p).as_deref(), Some("Да"));
    assert_eq!(sms.take_delivery().as_deref(), Some(packet.as_slice()));
    assert_eq!(sms.parts, 2);
    packet[26] = 3;
    assert!(parse(&packet, &sms.hashes).is_none());
}

#[test]
fn identical_text_from_distinct_senders_is_not_a_repeat() {
    let mut sms = Sms::default();
    let mut packet = HELLO.to_vec();
    packet[2] += 1;
    packet[7] += 1;
    packet[9] = 2;
    packet.insert(11, 0x21);
    for (time, sender, expected) in [
        (0., 0x21, Some("hello")),
        (0.1, 0x21, None),
        (0.2, 0x43, Some("hello")),
    ] {
        packet[11] = sender;
        let part = parse(&packet, &sms.hashes).unwrap();
        assert_eq!(sms.accept(time, part).as_deref(), expected);
    }
    assert_eq!(sms.parts, 2);
}

#[test]
fn multipart_preserves_whitespace_and_all_three_pdus() {
    let mut sms = Sms::default();
    let mut packet = [
        9, 1, 26, 1, 0, 0, 0, 21, 0x40, 0, 0x81, 0, 8, 0x62, 0x21, 0x91, 0, 0, 0, 0, 8, 5, 0, 3,
        42, 3, 0, 0, 0,
    ];
    for (index, &c) in b"A\nB".iter().enumerate() {
        packet[26] = index as u8 + 1;
        packet[28] = c;
        let part = parse(&packet, &sms.hashes).unwrap();
        let result = sms.accept(index as f64, part);
        assert_eq!(result.as_deref(), (index == 2).then_some("A\nB"));
        assert_eq!(sms.take_delivery().as_deref(), Some(packet.as_slice()));
    }
    assert_eq!(sms.parts, 3);
}

#[test]
fn gsm7_concatenation_skips_fill_bit_and_handles_extensions() {
    let mut packet = vec![
        9, 1, 27, 1, 0, 0, 0, 22, 0x40, 0, 0x81, 0, 0, 0x62, 0x21, 0x91, 0, 0, 0, 0, 10, 5, 0, 3,
        7, 2, 1, 0x82, 0x9b, 0x32,
    ];
    let hashes = RandomState::new();
    assert_eq!(parse(&packet, &hashes).unwrap().text, "A€");
    packet[26] = 0;
    assert!(parse(&packet, &hashes).is_none());
}
