use super::*;
fn block(id: u8, text: &str, more: bool) -> Block {
    Block {
        block_id: id,
        address: "..TEST1".into(),
        mode: '2',
        label: "A9".into(),
        ack: b'5',
        parity_errors: 0,
        ping: false,
        text_bytes: text.len(),
        text: text.into(),
        continued: more,
    }
}

#[test]
fn three_parts_preserve_spaces_line_breaks_and_mid_word_splits() {
    let mut a = Assembler::default();
    let x = block(b'M', "ABC\r", true);
    let y = block(b'N', "\nEXP I", true);
    let z = block(b'O', "LS APCH ", false);
    assert_eq!(a.accept(10., 1, &x).state, State::Pending);
    assert_eq!(a.accept(12., 2, &x).state, State::Duplicate);
    assert_eq!(a.accept(14., 3, &y).text, "ABC\r\nEXP I");
    assert_eq!(a.accept(15., 4, &x).state, State::Duplicate);
    let end = a.accept(25., 5, &z);
    assert_eq!(
        (end.state, end.id, end.ids.as_str()),
        (State::Joined, 1, "MNO")
    );
    assert_eq!(end.text, "ABC\r\nEXP ILS APCH ");
    assert_eq!(a.pending(), 0);
    for b in [&x, &y, &z] {
        assert_eq!(a.accept(30., 6, b).state, State::Duplicate);
    }
    assert_eq!(a.accept(56., 7, &x).state, State::Pending);
}

#[test]
fn separate_aircraft_labels_and_modes() {
    let mut a = Assembler::default();
    let make = |i, seq, data: &str, more| {
        let mut b = block(seq, data, more);
        match i {
            1 => b.address = "..TEST2".into(),
            2 => b.mode = 'A',
            3 => b.label = "B6".into(),
            _ => {}
        }
        b
    };
    for i in 0..4 {
        a.accept(0., i, &make(i, b'Z', &format!("first{i}"), true));
    }
    assert_eq!(a.pending(), 4);
    for i in (0..4).rev() {
        let r = a.accept(100., i + 4, &make(i, b'A', " end", false));
        assert_eq!(r.id, i);
        assert_eq!(r.text, format!("first{i} end"));
        assert_eq!(r.state, State::Joined);
    }
}

#[test]
fn gaps_conflicts_and_unrelated_bulletins_never_join() {
    for (first, second, state) in [
        ("start", block(b'E', "hole", true), State::Gap),
        ("start", block(b'C', "different", true), State::Conflict),
        (
            "/TESTZZZ.T01/AAAA",
            block(b'D', "/TESTZZZ.T02/BBBB", true),
            State::Conflict,
        ),
    ] {
        let mut a = Assembler::default();
        a.accept(1., 1, &block(b'C', first, true));
        assert_eq!(a.accept(2., 2, &second).state, state);
        assert_eq!(a.retired(), vec![1]);
        assert_eq!(a.pending(), 0);
        assert_eq!(
            a.accept(3., 3, &block(b'F', "more", true)).state,
            State::Gap
        );
        assert_eq!(
            a.accept(4., 4, &block(b'G', "end", false)).state,
            State::Gap
        );
        a.accept(5., 5, &block(b'H', "new", true));
        assert_eq!(a.accept(6., 6, &block(b'I', " end", false)).text, "new end");
    }
}

#[test]
fn downlink_uses_msn_flight_and_sequence_not_digit() {
    let mut a = Assembler::default();
    let b = |s, more| block(b'7', s, more);
    assert_eq!(a.accept(1., 1, &b("M01AAB1234one", true)).text, "one");
    a.accept(2., 2, &b("M01AAB4321two", true));
    a.accept(3., 3, &b("M02AAB1234three", true));
    assert_eq!(a.accept(4., 4, &b("M02BAB1234!", false)).text, "three!");
    assert_eq!(a.accept(5., 5, &b("M01BAB4321?", false)).text, "two?");
    assert_eq!(a.accept(6., 6, &b("M03BAB1234?", false)).state, State::Gap);
    assert_eq!(
        a.accept(700., 7, &block(b'1', "M01BAB1234.", false)).text,
        "one."
    );
    a.accept(701., 8, &b("M01AAB1234new", true));
    assert_eq!(
        a.accept(1962., 9, &b("M01BAB1234.", false)).state,
        State::Gap
    );
    assert_eq!(a.retired(), vec![8]);
}

#[test]
fn h1_headers_are_checked_before_stripping_repeats() {
    for (id1, x, id2, y, expected) in [
        (b'M', "- #MD/A6 TE", b'N', "- #MD/A6 ST", "- #MD/A6 TEST"),
        (
            b'1',
            "001AXX1234#MDB/A6 TE",
            b'2',
            "001BXX1234#MDB/A6 ST",
            "#MDB/A6 TEST",
        ),
        (b'M', "- #MD/A6 TE", b'N', "- #AA/A6 ST", ""),
    ] {
        let mut a = Assembler::default();
        let mut start = block(id1, x, true);
        let mut end = block(id2, y, false);
        start.label = "H1".into();
        end.label = "H1".into();
        a.accept(1., 1, &start);
        let r = a.accept(2., 2, &end);
        if expected.is_empty() {
            assert_eq!(r.state, State::Conflict);
        } else {
            assert_eq!(r.text, expected);
            assert_eq!(r.state, State::Joined);
        }
    }
}

#[test]
fn timeout_clock_reset_and_limits_retire_chains() {
    for now in [9., 291., f64::INFINITY] {
        let mut a = Assembler::default();
        a.accept(10., 1, &block(b'A', "a", true));
        a.expire(now);
        assert_eq!(a.pending(), 0);
        assert_eq!(a.retired(), vec![1]);
        assert_eq!(
            a.accept(300., 2, &block(b'B', "b", false)).state,
            State::Single
        );
    }
    let mut a = Assembler::default();
    for i in 0..=LIMIT {
        let mut b = block(b'A', "a", true);
        b.address = format!("AA{i:05}");
        a.accept(i as f64, i as u64, &b);
    }
    assert_eq!(a.pending(), LIMIT);
    assert_eq!(a.retired(), vec![0]);
    a.expire(f64::INFINITY);
    assert_eq!(a.retired().len(), LIMIT);
}

#[test]
fn missing_identifiers_and_malformed_text_stay_unlinked() {
    let mut a = Assembler::default();
    let mut noaddr = block(b'A', "valid", true);
    noaddr.address = ".......".into();
    for b in [
        noaddr,
        block(b'A', "�", true),
        block(b'A', "", true),
        block(b'0', "short", true),
        block(b'!', "text", true),
        block(b'A', &"x".repeat(221), true),
    ] {
        assert_eq!(a.accept(1., 1, &b).state, State::Unlinked);
    }
    assert_eq!(a.pending(), 0);
}
