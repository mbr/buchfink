//! Synthetic DATEV files exercising the public streaming interface.

use std::io::{self, Read, Write};

use buchfink::{
    code::{Country, Currency},
    datev::{
        AccountLabel, Error, Language, Reader, Record, Writer,
        booking::{
            AdvanceType, Booking, COLUMNS, DiscountType, DocumentDate, DunningCharge, Information,
            NetAssetsPosition, PaymentMethod, Reversal, Side, Taxation,
        },
        header::{Batch, BookingType, Format, Header, Producer, ReportingPurpose},
    },
};
use jiff::civil::date;
use rust_decimal::Decimal;

/// Independent metadata fixture with a non-calendar fiscal year.
const BATCH: &str = "\"DTVF\";700;21;\"Buchungsstapel\";13;20240701010203004;;\"JA\";\"A B\";\"\";01001;00002;20230701;4;20230701;20240630;\"Test 2024\";\"AB\";2;0;1;\"EUR\";;\"\";;;\"04\";0001;;\"\";\"X\"";

/// Canonical master-data header and column names.
const LABELS: &[u8] = b"\"EXTF\";700;20;\"Kontenbeschriftungen\";3;20240102030405006;;\"RE\";\"\";\"\";1001;1;20240101;4;;;\"\";\"\";;;;\"\";;\"\";;;\"04\";;;\"\";\"\"\r\nKonto;Kontobeschriftung;SprachId;Kontenbeschriftung lang\r\n";

/// Sparse, minimal data row using bare empty fields.
fn sparse() -> [&'static str; 125] {
    let mut fields = [""; 125];
    fields[0] = "0,01";
    fields[1] = "\"H\"";
    fields[6] = "0012";
    fields[7] = "10001";
    fields[9] = "2902";
    fields
}

/// Builds an unmarked UTF-8 booking file like DATEV's public example.
fn file(metadata: &str, columns: &[&str], data: &[&str]) -> Vec<u8> {
    format!(
        "{metadata}\r\n{}\r\n{}\r\n",
        columns.join(";"),
        data.join(";")
    )
    .into_bytes()
}

/// A synthetic booking header with the chosen lock policy.
fn header(locked: bool) -> Header {
    let batch = Batch {
        start: date(2023, 7, 1),
        end: date(2024, 6, 30),
        description: "Test 2024".into(),
        initials: "AB".into(),
        booking_type: BookingType::YearEnd,
        purpose: ReportingPurpose::Independent,
        locked,
        currency: Currency::EUR,
    };
    let mut header = Header::new(
        Format::Bookings(batch),
        date(2024, 7, 1).at(1, 2, 3, 4_000_000),
        "01001",
        "00002",
        date(2023, 7, 1),
        4,
    );
    header.origin = "JA".into();
    header.exported_by = "A B".into();
    header.chart = "04".into();
    header.industry = "0001".into();
    header.application = "X".into();
    header
}

/// Constructs a valid debit entry without a lock instruction.
fn booking() -> Booking {
    Booking::new(
        Decimal::ONE,
        Side::Debit,
        12,
        10001,
        DocumentDate::new(29, 2).expect("leap day"),
    )
}

/// Asserts location without printing record data on failure.
fn invalid<T>(result: Result<T, Error>, line: usize, column: usize) {
    match result {
        Err(Error::Invalid {
            line: l, column: c, ..
        }) => assert_eq!((l, c), (line, column)),
        _ => panic!("expected DATEV validation error at {line}:{column}"),
    }
}

/// Produces a validated EXTF document.
fn write(header: &Header, records: &[Record]) -> Vec<u8> {
    let mut writer = Writer::new(Vec::new(), header).expect("valid header");
    for record in records {
        writer.write_record(record).expect("valid record");
    }
    writer.finish().expect("flush")
}

/// Checks all metadata positions, provenance, TTMM and common origin codes.
#[test]
fn locked_datev_exports_become_external_without_losing_metadata() {
    for origin in ["RE", "WK", "LO", "JA", "AN", "KS"] {
        let metadata = BATCH.replace("JA", origin);
        let bytes = file(&metadata, &COLUMNS, &sparse());
        let mut reader = Reader::new(bytes.as_slice()).expect("DTVF");
        let mut expected = header(true);
        expected.producer = Producer::Datev;
        expected.origin = origin.into();
        assert!(reader.header() == &expected);
        assert!(reader.locked() == Some(true));
        let records = reader
            .records()
            .collect::<Result<Vec<_>, _>>()
            .expect("bookings");
        let [Record::Booking(row)] = records.as_slice() else {
            panic!("one booking")
        };
        assert!(row.side == Side::Credit && row.amount == Decimal::new(1, 2));
        assert_eq!((row.account, row.counter_account), (12, 10001));
        assert!(row.document_date.to_string() == "2902");
        assert!(row.document_date.resolve(expected.fiscal_year_start) == Some(date(2024, 2, 29)));
        assert!(row.locked.is_none());
        let output = write(reader.header(), &records);
        assert!(output.starts_with(metadata.replace("DTVF", "EXTF").as_bytes()));
        assert!(output.windows(9).any(|s| s == b"Schl\xfcssel"));
        assert!(output.ends_with(b";\r\n"));
        let mut copy = Reader::new(output.as_slice()).expect("EXTF");
        expected.producer = Producer::External;
        assert!(copy.header() == &expected);
        assert!(
            copy.records()
                .collect::<Result<Vec<_>, _>>()
                .expect("records")
                == records
        );
    }
}

/// Checks byte-level text encoding, escaping, trailing fields and final CRLF.
#[test]
fn account_labels_are_windows_1252_and_round_trip_exactly() {
    let data = b"1;\"\xc4; \"\"A\"\" \x80\";\"de-DE\";\"\x93x\x94\x96\x9c\"\r\n2;\"\";\"en-GB\";\"\"\r\n3;\"\";\"en-EN\";\"\"\r\n4;\"\";\"\";\"\"\r\n";
    let bytes = [LABELS, data].concat();
    let mut reader = Reader::new(bytes.as_slice()).expect("account labels");
    assert!(reader.header().format == Format::AccountLabels);
    assert!(reader.locked().is_none());
    let records = reader
        .records()
        .collect::<Result<Vec<_>, _>>()
        .expect("labels");
    let Record::AccountLabel(label) = &records[0] else {
        panic!("account label")
    };
    assert!(label.account == 1 && label.label == "\u{c4}; \"A\" \u{20ac}");
    assert!(label.long_label == "\u{201c}x\u{201d}\u{2013}\u{153}");
    assert!(label.language == Some(Language::German));
    assert!(write(reader.header(), &records) == bytes);
}

/// Padding does not change account identity, but the wire width still applies.
#[test]
fn account_numbers_obey_the_configured_width() {
    let mut labels = Reader::new(LABELS.chain(&b"0012;;;\r\n"[..])).expect("metadata");
    let Some(Ok(Record::AccountLabel(label))) = labels.records().next() else {
        panic!("expected a label");
    };
    assert_eq!(label.account, booking().account);

    let mut h = header(false);
    h.account_length = 8;
    let mut writer = Writer::new(Vec::new(), &h).expect("metadata");
    for number in [0, 1_000_000_000, u32::MAX] {
        let mut row = booking();
        row.account = number;
        invalid(writer.write_record(&row.into()), 3, 7);
    }
    let mut row = booking();
    row.counter_account = 999_999_999;
    row.advance_revenue_account = Some(100_000_000);
    invalid(writer.write_record(&row.clone().into()), 3, 101);
    row.advance_revenue_account = Some(99_999_999);
    let record = Record::from(row);
    writer
        .write_record(&record)
        .expect("maximum account widths");
    let bytes = writer.finish().expect("flush");
    let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
    assert!(reader.records().next().expect("row").expect("accounts") == record);
}

/// Every position is populated, including both ends of each repeated range.
#[test]
fn dense_booking_preserves_all_125_fields_in_wire_order() {
    let mut fields = vec![
        "9999999999,99",
        "\"S\"",
        "\"USD\"",
        "0,950001",
        "100,00",
        "\"EUR\"",
        "0012",
        "10001",
        "\"0049\"",
        "0107",
        "\"R_1+2/3\"",
        "\"T\"",
        "0,01",
        "\"A;\"\"B\"\"\"",
        "1",
        "\"X\"",
        "001",
        "31",
        "0",
        "\"BEDI \"\"test\"\"\"",
    ];
    let pairs: Vec<_> = (1..=28)
        .flat_map(|i| [format!("\"A{i}\""), format!("\"I{i}\"")])
        .collect();
    fields.extend(pairs[..16].iter().map(String::as_str));
    fields.extend([
        "\"A 1\"",
        "\"B 2\"",
        "123456789012,0001",
        "\"DE12\"",
        "19,00",
        "\"K\"",
        "1",
        "120",
        "2",
        "10",
        "001",
    ]);
    fields.extend(pairs[16..].iter().map(String::as_str));
    fields.extend([
        "12",
        "1,20",
        "3",
        "\"AB\"",
        "2024",
        "29022024",
        "1",
        "\"A\"",
        "\"AG\"",
        "0012",
        "\"DE\"",
        "1",
        "12,00",
        "0123",
        "\"WK\"",
        "\"a-b\"",
        "01072023",
        "\"M\"",
        "1",
        "\"P\"",
        "0002",
        "\"X\"",
        "\"Y\"",
        "01092024",
        "\"Z\"",
        "0",
        "0",
        "31122023",
        "01012024",
        "01072024",
        "\"G\"",
        "7,00",
        "\"DE\"",
        "\"S\"",
        "5",
        "\"ATU12\"",
        "20,00",
        "0042",
    ]);
    assert_eq!(fields.len(), 125);
    let bytes = file(BATCH, &COLUMNS, &fields);
    let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
    let records = reader
        .records()
        .collect::<Result<Vec<_>, _>>()
        .expect("dense booking");
    let [Record::Booking(row)] = records.as_slice() else {
        panic!("one booking")
    };
    assert_eq!(row.currency, Some(Currency::USD));
    assert_eq!(row.base_currency, Some(Currency::EUR));
    assert_eq!(row.country, Some(Country::new("DE").expect("country")));
    assert!(row.exchange_rate == Some(Decimal::new(950001, 6)));
    assert!(row.cost_quantity == Some(Decimal::new(1234567890120001, 4)));
    assert!(row.assessment_year == Some(2024));
    assert!(row.reversal == Some(Reversal::General));
    assert!(row.document_link == "BEDI \"test\"");
    assert!(
        row.document_info[7]
            .as_ref()
            .is_some_and(|p| p.content == "I8")
    );
    assert!(
        row.additional_info[19]
            .as_ref()
            .is_some_and(|p| p.content == "I28")
    );
    assert!(row.service_date == Some(date(2023, 12, 31)));
    assert_eq!(row.advance_revenue_account, Some(123));
    assert_eq!(row.discount_account, Some(42));
    assert!(reader.locked() == Some(true) && row.locked == Some(false));
    let output = write(reader.header(), &records);
    fields[6] = "12";
    fields[124] = "42";
    assert!(output.ends_with(format!("\r\n{}\r\n", fields.join(";")).as_bytes()));
}

/// Reads one optional field and checks its canonical spelling and quoting.
fn booking_with_field(column: usize, input: &str, canonical: &str) -> Booking {
    let mut fields = sparse();
    fields[column - 1] = input;
    let bytes = file(BATCH, &COLUMNS, &fields);
    let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
    let record = reader.records().next().expect("row").expect("valid field");
    let output = write(reader.header(), std::slice::from_ref(&record));
    let data = output.split(|&b| b == b'\n').nth(2).expect("data row");
    assert!(data.split(|&b| b == b';').nth(column - 1) == Some(canonical.as_bytes()));
    let Record::Booking(row) = record else {
        panic!("expected booking")
    };
    *row
}

/// Each code has a distinct meaning, except for zero-padded payment aliases.
#[test]
fn booking_codes_have_canonical_wire_spellings() {
    let empty = booking_with_field(42, "", "\"\"");
    assert!(empty.dunning_code.is_none() && empty.taxation.is_none());
    assert!(empty.payment_method.is_none() && empty.assessment_year.is_none());
    assert!(empty.discount_type.is_none() && empty.advance_type.is_none());
    assert!(empty.net_assets_position.is_none());

    for (code, charge) in [("31", DunningCharge::Interest), ("40", DunningCharge::Fee)] {
        assert!(booking_with_field(18, code, code).dunning_code == Some(charge));
    }
    for (code, taxation) in [
        ("\"I\"", Taxation::CashBasis),
        ("\"K\"", Taxation::NoVatCalculation),
        ("\"P\"", Taxation::FlatRate),
        ("\"S\"", Taxation::AccrualBasis),
    ] {
        assert!(booking_with_field(42, code, code).taxation == Some(taxation));
    }
    for (code, alias, method) in [
        ("1", "01", PaymentMethod::DirectDebit),
        ("2", "02", PaymentMethod::Reminder),
        ("3", "03", PaymentMethod::Payment),
    ] {
        for input in [code, alias] {
            assert!(booking_with_field(90, input, code).payment_method == Some(method));
        }
    }
    for (code, discount) in [
        ("1", DiscountType::Goods),
        ("2", DiscountType::MaterialsAndSupplies),
    ] {
        assert!(booking_with_field(94, code, code).discount_type == Some(discount));
    }
    for (code, advance) in [
        ("\"AA\"", AdvanceType::AdvanceRequest),
        ("\"AG\"", AdvanceType::AdvanceReceipt),
        ("\"AV\"", AdvanceType::AdvanceLiability),
        ("\"SR\"", AdvanceType::FinalInvoice),
        ("\"SU\"", AdvanceType::FinalInvoiceTransfer),
        ("\"SG\"", AdvanceType::FinalInvoiceReceipt),
        ("\"SO\"", AdvanceType::Other),
    ] {
        assert!(booking_with_field(96, code, code).advance_type == Some(advance));
    }
    for (code, position) in [
        ("1", NetAssetsPosition::CapitalAdjustment),
        ("2", NetAssetsPosition::Withdrawal),
        ("3", NetAssetsPosition::Contribution),
        ("4", NetAssetsPosition::ReserveTransfer),
        ("5", NetAssetsPosition::Reclassification),
    ] {
        assert!(booking_with_field(122, code, code).net_assets_position == Some(position));
    }
}

/// Assessment years need not fall within the booking period.
#[test]
fn assessment_year_accepts_both_limits() {
    for (code, year) in [("2000", 2000), ("2099", 2099)] {
        assert!(booking_with_field(92, code, code).assessment_year == Some(year));
    }
}

/// The sample's short keys and integral forms have exact, canonical output.
#[test]
fn export_spellings_do_not_change_column_meanings() {
    let mut names = COLUMNS;
    names[0] = "Umsatz";
    names[48] = "Zusatzinformation - Inhalt 1";
    names[102] = "Leerfeld";
    let mut fields = sparse();
    fields[0] = "10";
    fields[8] = "\"9\"";
    fields[38] = "8";
    fields[40] = "7,00";
    fields[100] = "0";
    fields[102] = "\"preserve\"";
    let bytes = file(BATCH, &names, &fields);
    let mut reader = Reader::new(bytes.as_slice()).expect("headings");
    let records = reader
        .records()
        .collect::<Result<Vec<_>, _>>()
        .expect("row");
    let output = write(reader.header(), &records);
    let data = output.split(|&b| b == b'\n').nth(2).expect("data row");
    let columns: Vec<_> = data.split(|&b| b == b';').collect();
    assert!(columns[0] == b"10,00" && columns[8] == b"\"9\"");
    assert!(columns[38] == b"8,0000" && columns[40] == b"07,00");
    assert!(columns[100] == b"0" && columns[102] == b"\"preserve\"");
    let mut copy = Reader::new(output.as_slice()).expect("canonical headings");
    assert!(copy.records().collect::<Result<Vec<_>, _>>().expect("row") == records);
}

/// Later opt-outs cannot reverse a batch lock, including automatic locks.
#[test]
fn effective_lock_is_sticky_but_raw_flags_are_unchanged() {
    for trigger in [Some(true), None] {
        let mut header = header(false);
        let Format::Bookings(batch) = &mut header.format else {
            unreachable!()
        };
        batch.booking_type = BookingType::Financial;
        batch.purpose = ReportingPurpose::Ifrs;
        let mut writer = Writer::new(Vec::new(), &header).expect("metadata");
        for (flag, effective) in [(Some(false), false), (trigger, true), (Some(false), true)] {
            let mut row = booking();
            row.locked = flag;
            writer.write_record(&row.into()).expect("booking");
            assert!(writer.locked() == Some(effective));
        }
        let bytes = writer.finish().expect("flush");
        let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
        assert!(reader.header() == &header);
        for (flag, effective) in [(Some(false), false), (trigger, true), (Some(false), true)] {
            let record = reader.records().next().expect("row").expect("valid");
            assert!(matches!(record, Record::Booking(row) if row.locked == flag));
            assert!(reader.locked() == Some(effective));
        }
        assert!(reader.records().next().is_none());
    }
}

/// Neither the creation year nor a convenient leap year supplies a missing day.
#[test]
fn document_dates_use_the_fiscal_boundary_and_the_batch_window() {
    for s in ["", "101", "10100", "0001", "3111", "3002", "31.1", "0113"] {
        assert!(s.parse::<DocumentDate>().is_err());
    }
    let leap = "2902".parse::<DocumentDate>().expect("partial date");
    assert!(leap.resolve(date(2024, 3, 1)).is_none());
    assert!(leap.resolve(date(2024, 2, 29)) == Some(date(2024, 2, 29)));
    let mut h = header(false);
    let Format::Bookings(batch) = &mut h.format else {
        unreachable!()
    };
    batch.start = date(2023, 12, 31);
    batch.end = date(2024, 1, 1);
    let mut writer = Writer::new(Vec::new(), &h).expect("year boundary");
    invalid(writer.write_record(&booking().into()), 3, 10);
    for ttmm in ["3112", "0101"] {
        let mut b = booking();
        b.document_date = ttmm.parse().expect("TTMM");
        writer.write_record(&b.into()).expect("within period");
    }
    let bytes = writer.finish().expect("flush");
    let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
    assert_eq!(
        reader
            .records()
            .collect::<Result<Vec<_>, _>>()
            .expect("records")
            .len(),
        2
    );
}

/// A wrong version, nonempty reservation or conflicting metadata is fatal.
#[test]
fn header_is_checked_before_records_are_exposed() {
    for (column, bad) in [
        (1, "\"CSV\""),
        (2, "699"),
        (3, "16"),
        (4, "\"Kontenbeschriftungen\""),
        (5, "12"),
        (6, "20230229000000000"),
        (6, "20240101000060000"),
        (6, "2024010100000000"),
        (7, "1"),
        (8, "\"ABC\""),
        (11, "1000"),
        (12, "00000"),
        (13, "20230229"),
        (14, "9"),
        (15, "20230630"),
        (16, "20240701"),
        (17, "\"Invalid!\""),
        (18, "\"ab\""),
        (19, "0"),
        (20, "10"),
        (21, ""),
        (21, "2"),
        (22, "\"eur\""),
        (23, "1"),
        (24, "\"X\""),
        (25, "0"),
        (26, "0"),
        (27, "\"4\""),
        (28, "12345"),
        (29, "1"),
        (30, "\"X\""),
        (31, "\"12345678901234567\""),
    ] {
        let mut metadata: Vec<_> = BATCH.split(';').collect();
        metadata[column - 1] = bad;
        let bytes = file(&metadata.join(";"), &COLUMNS, &sparse());
        invalid(Reader::new(bytes.as_slice()), 1, column);
    }
    let mut h = header(false);
    h.created_at = date(2024, 1, 1).at(0, 0, 0, 1);
    invalid(Writer::new(Vec::new(), &h), 1, 6);
    let master = str::from_utf8(LABELS)
        .expect("ASCII")
        .replace(";4;;;", ";4;20240101;;");
    invalid(Reader::new(master.as_bytes()), 1, 15);
}

/// Reordering, omitting, renaming or appending columns cannot shift data.
#[test]
fn both_heading_and_data_width_are_exact() {
    let mut names = COLUMNS;
    names.swap(47, 49);
    let bytes = file(BATCH, &names, &sparse());
    invalid(Reader::new(bytes.as_slice()), 2, 48);
    let bytes = file(BATCH, &COLUMNS[..124], &sparse());
    invalid(Reader::new(bytes.as_slice()), 2, 125);
    let bytes = file(&format!("{BATCH};"), &COLUMNS, &sparse());
    invalid(Reader::new(bytes.as_slice()), 1, 32);
    for width in [124, 126] {
        let mut fields = sparse().to_vec();
        fields.resize(width, "");
        let bytes = file(BATCH, &COLUMNS, &fields);
        let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
        invalid(reader.records().next().expect("row"), 3, width.min(125) + 1);
    }
}

/// Exercises scalar constraints across the full booking schema.
#[test]
fn malformed_bookings_stop_the_stream_at_the_bad_field() {
    for (column, bad) in [
        (1, "0,00"),
        (1, "-1,00"),
        (1, "10.00"),
        (1, "1e1,20"),
        (1, "1,2"),
        (1, "0,010"),
        (1, "12345678901,00"),
        (1, "\"1,00\""),
        (2, "S"),
        (2, "\"D\""),
        (3, "\"EU\""),
        (4, "0,00"),
        (4, "1,1234567"),
        (5, "0,00"),
        (7, ""),
        (7, "0000"),
        (7, "+1"),
        (8, "000012"),
        (8, "123456"),
        (9, "\"12345\""),
        (10, "2901x"),
        (10, "3104"),
        (11, "\"R.2\""),
        (12, "\"A B\""),
        (13, "0,00"),
        (15, "2"),
        (18, "12"),
        (19, "-1"),
        (37, "\"A/1\""),
        (39, "1,00001"),
        (40, "\"1A\""),
        (41, "100,00"),
        (42, "\"A\""),
        (43, "0"),
        (44, "000"),
        (45, "12"),
        (46, "123"),
        (47, "1234"),
        (88, "123456789"),
        (89, "1,000"),
        (90, "4"),
        (90, "00"),
        (90, "001"),
        (90, "\"01\""),
        (91, "\"a-b\""),
        (92, "1999"),
        (92, "2100"),
        (92, "+2024"),
        (92, "02024"),
        (92, "20X4"),
        (93, "29022023"),
        (94, "3"),
        (94, "01"),
        (96, "\"XX\""),
        (97, "00000"),
        (98, "\"USA\""),
        (99, "0"),
        (100, "1.00"),
        (101, "12345"),
        (102, "\"kS\""),
        (104, "20240101"),
        (106, "9"),
        (108, "1"),
        (111, "32122024"),
        (113, "9"),
        (114, "2"),
        (115, "29022023"),
        (116, "01012000x"),
        (117, "30022024"),
        (118, "\"Y\""),
        (119, "1,111"),
        (120, "\"de\""),
        (122, "6"),
        (123, "\"D\""),
        (124, "100,00"),
        (125, "0000"),
    ] {
        let mut fields = sparse();
        fields[column - 1] = bad;
        let mut bytes = file(BATCH, &COLUMNS, &fields);
        bytes.extend_from_slice(format!("{}\r\n", sparse().join(";")).as_bytes());
        let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
        invalid(reader.records().next().expect("row"), 3, column);
        assert!(reader.records().next().is_none());
    }
}

/// A missing companion is not repaired by shifting following fields.
#[test]
fn pairs_and_import_dependencies_are_enforced() {
    for (column, missing) in [
        (21, 22),
        (36, 35),
        (48, 49),
        (87, 86),
        (3, 4),
        (5, 6),
        (6, 5),
    ] {
        let mut fields = sparse();
        fields[column - 1] = match column {
            3 => "\"USD\"",
            5 => "1,00",
            6 => "\"EUR\"",
            _ => "\"X\"",
        };
        let bytes = file(BATCH, &COLUMNS, &fields);
        let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
        invalid(reader.records().next().expect("row"), 3, missing);
    }
    let mut writer = Writer::new(Vec::new(), &header(true)).expect("metadata");
    for (column, value, missing) in [
        (17, "1", 105),
        (105, "\"M\"", 17),
        (115, "01012024", 116),
        (107, "\"X\"", 108),
        (9, "\"49\"", 45),
    ] {
        let mut fields = sparse();
        fields[column - 1] = value;
        let bytes = file(BATCH, &COLUMNS, &fields);
        let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
        let record = reader.records().next().expect("row").expect("export");
        invalid(writer.write_record(&record), 3, missing);
    }
    let mut row = booking();
    row.additional_info[19] = Some(Information {
        kind: "X".into(),
        content: String::new(),
    });
    invalid(writer.write_record(&row.clone().into()), 3, 87);
    row.additional_info[19].as_mut().expect("pair").content = "Y".repeat(210);
    let record = Record::from(row);
    writer.write_record(&record).expect("last pair");
    let bytes = writer.finish().expect("flush");
    let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
    assert!(
        reader
            .records()
            .collect::<Result<Vec<_>, _>>()
            .expect("row")
            == [record]
    );
}

/// Numeric and text failures cannot write prefixes, round, substitute or lock.
#[test]
fn invalid_records_leave_output_and_lock_unchanged() {
    let h = header(false);
    let mut writer = Writer::new(Vec::new(), &h).expect("metadata");
    for value in [
        Decimal::ZERO,
        Decimal::NEGATIVE_ONE,
        Decimal::MAX,
        Decimal::new(1000, 3),
    ] {
        let mut row = booking();
        row.amount = value;
        invalid(writer.write_record(&row.into()), 3, 1);
    }
    for year in [1999, 2100] {
        let mut row = booking();
        row.assessment_year = Some(year);
        invalid(writer.write_record(&row.into()), 3, 92);
    }
    let mut row = booking();
    row.tax_rate = Some(Decimal::new(123, 3));
    invalid(writer.write_record(&row.into()), 3, 119);
    for text in [
        "x".repeat(61),
        "\r".into(),
        "\n".into(),
        "\t".into(),
        "\u{80}".into(),
        "\u{2603}".into(),
    ] {
        let mut row = booking();
        row.text = text;
        invalid(writer.write_record(&row.into()), 3, 14);
    }
    let label = AccountLabel {
        account: 1,
        label: "X".into(),
        language: None,
        long_label: String::new(),
    };
    invalid(writer.write_record(&label.into()), 3, 1);
    assert!(writer.locked() == Some(false));
    let mut row = booking();
    row.text = "\u{20ac}".repeat(60);
    let valid = Record::from(row);
    writer.write_record(&valid).expect("maximum length");
    assert!(writer.finish().expect("flush") == write(&h, &[valid]));
}

/// Invalid CSV must not be silently normalized or combined across lines.
#[test]
fn bad_encoding_quoting_line_endings_and_account_labels_are_rejected() {
    for (line, column) in [
        (&b"1;\"unterminated;;\r\n"[..], 2),
        (b"1;\"x\"x;;\r\n", 2),
        (b"1;x\";;\r\n", 2),
        (b"1;\"\x81\";;\r\n", 2),
        (b"1;\"\x00\";;\r\n", 2),
        (b"1;\"\x7f\";;\r\n", 2),
        (b"1;\"x\ny\";;\r\n", 1),
        (b"1;;;\n", 1),
        (b"1;;;", 1),
        (b"\r\n", 2),
        (b"0;;;\r\n", 1),
        (b"123456;;;\r\n", 1),
        (b"1;X;;\r\n", 2),
        (b"1;;\"fr-FR\";\r\n", 3),
    ] {
        let bytes = [LABELS, line].concat();
        let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
        invalid(reader.records().next().expect("row"), 3, column);
    }
    for (column, row) in [
        (2, format!("1;\"{}\";;\r\n", "x".repeat(41))),
        (4, format!("1;;;\"{}\"\r\n", "x".repeat(301))),
        (1, "x".repeat(32769)),
    ] {
        let bytes = [LABELS, row.as_bytes()].concat();
        let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
        invalid(reader.records().next().expect("row"), 3, column);
    }
    invalid(Reader::new(&b""[..]), 1, 1);
    invalid(Reader::new(&b"bad\r\n"[..]), 2, 1);
}

/// BOM input is decoded as UTF-8 for the whole file, not guessed per field.
#[test]
fn utf8_input_is_checked_and_transcoded_without_replacement() {
    let bytes = [
        &b"\xef\xbb\xbf"[..],
        LABELS,
        "1;\"\u{20ac}\";;\r\n".as_bytes(),
        b"2;\"\xff\";;\r\n",
    ]
    .concat();
    let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
    let record = reader.records().next().expect("row").expect("UTF-8");
    assert!(write(reader.header(), &[record]).ends_with(b"1;\"\x80\";\"\";\"\"\r\n"));
    invalid(reader.records().next().expect("row"), 4, 2);
}

/// Even a record larger than the I/O buffer is staged in its entirety.
#[test]
fn maximum_information_pairs_are_lossless_and_atomic() {
    let mut row = booking();
    let pair = Information {
        kind: "\"".repeat(20),
        content: "\"".repeat(210),
    };
    row.document_info.fill(Some(pair.clone()));
    row.additional_info.fill(Some(pair));
    row.settlement_reference = "\u{2603}".into();
    let mut writer = Writer::new(Vec::new(), &header(true)).expect("metadata");
    invalid(writer.write_record(&row.clone().into()), 3, 121);
    row.settlement_reference.clear();
    let record = Record::from(row);
    writer.write_record(&record).expect("large row");
    let bytes = writer.finish().expect("flush");
    let mut reader = Reader::new(bytes.as_slice()).expect("metadata");
    assert!(
        reader
            .records()
            .collect::<Result<Vec<_>, _>>()
            .expect("row")
            == [record]
    );
}

/// Failing transport used for source and final flush errors.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

impl Write for Broken {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

/// Reader errors fuse and both directions retain the original I/O cause.
#[test]
fn io_errors_retain_their_sources() {
    let mut reader = Reader::new(LABELS.chain(Broken)).expect("metadata");
    let result = reader.records().next().expect("I/O error");
    assert!(
        matches!(result, Err(Error::Io{line:3,source}) if source.kind()==io::ErrorKind::BrokenPipe)
    );
    assert!(reader.records().next().is_none());
    let mut writer = Writer::new(Broken, reader.header()).expect("metadata");
    let label = AccountLabel {
        account: 1,
        label: String::new(),
        language: None,
        long_label: String::new(),
    };
    writer.write_record(&label.into()).expect("buffered");
    assert!(
        matches!(writer.finish(),Err(Error::Io{line:3,source}) if source.kind()==io::ErrorKind::BrokenPipe)
    );
}
