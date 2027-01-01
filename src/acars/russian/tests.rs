fn explain(text: &str) -> String {
    super::explain(text, true)
}
fn check(text: &str, fields: &[&str]) {
    let ru = explain(text);
    for f in fields {
        assert!(ru.contains(f), "Missing {f} in {ru}");
    }
}
#[test]
fn atis_with_two_runways_and_line_wraps() {
    let msg="/TESTZZZ.A01/ZZZZ ARR ATIS R\\\r\n0945Z EXP ILS APCH\r\nRWY SFC RWY 17L SFC COND 5/5/5 ISSUED AT 0937Z. 100/100/100 NR/NR/NR WET/WET/WET RWY 17R SFC\nCOND 4/3/3 ISSUED AT 0906Z. 25/50/75 04/05/06 SLUSH/SLUSH/ICE RWY17L";
    check(
        msg,
        &[
            "для прилёта",
            "ZZZZ",
            "выпуск R",
            "09:45 UTC",
            "ILS",
            "ВПП 17L (левая)",
            "ВПП 17R (правая)",
            "09:37 UTC",
            "09:06 UTC",
            "хорошее на всех трёх",
            "76–100 %",
            "не указана",
            "мокро",
            "среднее",
            "слякоть",
            "лёд",
            "4 мм",
        ],
    );
    let ru = explain(msg);
    assert!(!ru.contains("Посадка ·"));
    assert!(!ru.contains("Видимость"));
}
#[test]
fn metar_and_special_weather() {
    check(
        "METAR TEST 171252Z 26014G25KT 9999 -RA BKN014CB M01/M03 Q1007 NOSIG=",
        &[
            "фактическая погода",
            "12:52 UTC",
            "260°",
            "14 уз",
            "25 уз",
            "10 км",
            "дождь",
            "слабая",
            "1400 футов",
            "кучево-дождевые",
            "-1 °C",
            "-3 °C",
            "1007 гПа",
            "изменений",
        ],
    );
    check(
        "SPECI TEST 010015Z VRB05MPS 1 1/2SM BR OVC003 01/00 A2992",
        &[
            "специальная",
            "переменного направления",
            "5 м/с",
            "1 1/2 стат. миль",
            "дымка",
            "300 футов",
            "29,92",
        ],
    );
    check(
        "TEST 020030Z 00000KT CAVOK 15/09 Q1018",
        &["Штиль", "от 10 км", "1018 гПа"],
    );
}
#[test]
fn taf_and_flight_times() {
    check("TAF AMD TEST 161200Z 1612/1718 31008KT P6SM SCT030 TEMPO 1618/1620 2000 TSRA FM170500 00000KT CAVOK",&["прогноз","16-го в 12:00","более 6","Временные","2000 м","гроза с дождём","05:00","Штиль"]);
    check(
        "TEST DEP ATIS B 0310Z TKOF RWY 20C QNH 1008 ETD 0422Z ETA 0650Z",
        &[
            "для вылета",
            "Взлёт",
            "центральная",
            "1008 гПа",
            "04:22 UTC",
            "06:50 UTC",
        ],
    );
}
#[test]
fn arinc_envelopes_do_not_claim_to_decode_binary() {
    check(
        "- #MD/A6 \r\nTESTZZZ.ADS..TEST10019ABCD",
        &["ADS-C", "TESTZZZ", "не разобраны"],
    );
    check("/ABCD.AT1..TEST11234", &["CPDLC", "не разобраны"]);
}
#[test]
fn unknown_invalid_and_partial_fields_do_not_invent_values() {
    for s in [
        "HELLO 0112",
        "ETA 2960Z",
        "Q1018",
        "LDG RWY 99R",
        "TEST.ADS..TEST1NO",
        "ETA ��Z",
        "RWY 17L SFC COND 3/2/",
    ] {
        check(s, &["не распознаны"]);
    }
    let ru = explain("TEST ARR ATIS T 2500Z 00099KT Q1234");
    assert!(!ru.contains("UTC") && !ru.contains("Ветер") && !ru.contains("гПа"));
}

#[test]
fn ads_requests_require_inner_crc_direction_and_valid_groups() {
    let envelope = |payload: &[u8]| {
        let header = "ADS..TEST2";
        let initial = crate::checksum::ccitt(header.as_bytes(), 0xffff);
        let crc = !crate::checksum::ccitt(payload, initial);
        let hex = payload
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>();
        format!("- #MD/A6 \nTESTZZZ.{header}{hex}{crc:04X}")
    };
    let text = envelope(&[7, 22, 11, 0x83, 12, 1, 16, 2, 21, 3, 7]);
    check(
        &text,
        &[
            "периодические отчёты",
            "№ 22",
            "32 с",
            "Идентификатор рейса",
            "Метеоданные",
            "2-м отчёте",
            "прогноз на 7 мин",
        ],
    );
    assert!(!super::explain(&text, false).contains("периодические"));
    check(
        &text.replace("ADS..TEST2", "ADS..TEST3"),
        &["CRC не подтверждена"],
    );
    check(&envelope(&[7, 3, 11, 0x7f]), &["64 с"]);
    check(&envelope(&[8, 24, 20]), &["по событиям", "путевой точки"]);
    check(&envelope(&[2, 22]), &["отмену контракта"]);
    for bad in [
        &[7u8, 1, 21, 3][..],
        &[7, 1, 11, 65, 11, 66],
        &[7, 1, 50, 3],
        &[7, 3, 11, 0],
    ] {
        check(&envelope(bad), &["не разобраны"]);
    }
}
