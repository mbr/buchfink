//! Synthetic V08 interoperability, framing and validation cases.

use std::io::{self, Read, Write};

use buchfink::{
    camt::{
        Account, AccountId, Amount, BalanceCode, BankCode, CopyIndicator, CreditDebit, DateChoice,
        Entry, Error, Header, Pagination, PartyChoice, ProprietaryCode, Reader, Record, Report,
        Status, Writer,
    },
    code::{Country, Currency},
};
use jiff::civil::date;
use rust_decimal::Decimal;

/// Hand-authored V08 document checked against the ISO schema with `xmllint`.
const DOCUMENT: &str = include_str!("camt.xml");

/// Collects owned records for semantic comparisons across wire encodings.
fn read(source: impl Read) -> Result<(Header, Vec<Record>), Error> {
    let mut reader = Reader::new(source)?;
    let header = reader.header().clone();
    Ok((header, reader.records().collect::<Result<_, _>>()?))
}

/// Re-encodes a complete message through the public writer.
fn write(header: &Header, records: &[Record]) -> Result<Vec<u8>, Error> {
    let mut writer = Writer::new(Vec::new(), header)?;
    for record in records {
        writer.write_record(record)?;
    }
    writer.finish()
}

/// Limits each read to one byte, even inside entity references and UTF-8.
struct Fragmented<'a>(&'a [u8]);

impl Read for Fragmented<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = buf.len().min(1);
        self.0.read(&mut buf[..count])
    }
}

/// A prefixed document can mix account reports and retain bank extensions.
#[test]
fn reports_batches_and_supplementary_data_round_trip() -> Result<(), Error> {
    let (header, records) = read(Fragmented(DOCUMENT.as_bytes()))?;
    assert!(header.message_id == "MSG&01");
    assert!(
        header
            .created
            .offset
            .is_some_and(|offset| offset.seconds() == 0)
    );
    let [
        Record::Report(report),
        Record::Entry(entry),
        Record::Entry(pending),
        Record::EndReport(Some(info)),
        Record::Report(empty),
        Record::EndReport(None),
        Record::Supplementary(extra),
    ] = records.as_slice()
    else {
        panic!("unexpected record order");
    };
    assert!(report.id == "01" && empty.id == "02" && info == "First report");
    assert_eq!(
        header.pagination,
        Some(Pagination {
            number: 1,
            last: true
        })
    );
    assert_eq!(report.electronic_sequence, Some(1));
    assert!(
        report
            .period
            .as_ref()
            .is_some_and(|p| p.from.offset.is_none())
    );
    assert!(matches!(report.account.id, AccountId::Iban(_)));
    assert_eq!(report.account.currency, Some(Currency::EUR));
    assert!(report.balances[0].date == DateChoice::Date(date(2025, 3, 1)));
    assert!(report.balances[0].kind.code == BalanceCode::Code("ITBD".into()));
    let servicer = report.account.servicer.as_ref().expect("servicer");
    assert!(servicer.institution.bic.as_deref() == Some("TESTDEFFXXX"));
    assert!(entry.status == Status::Booked && entry.direction == CreditDebit::Debit);
    assert!(entry.amount.value == Decimal::new(1230, 2) && entry.amount.value.scale() == 2);
    assert!(entry.reversal == Some(false));
    let Some(DateChoice::DateTime(time)) = entry.booking_date else {
        panic!("expected booking timestamp");
    };
    assert!(time.local.date() == date(2025, 3, 1));
    assert!(time.offset.is_some_and(|offset| offset.seconds() == -10800));
    assert!(entry.value_date == Some(DateChoice::Date(date(2025, 3, 2))));
    assert!(
        entry
            .bank_code
            .domain()
            .is_some_and(|d| d.family.sub_family == "ESCT")
    );
    assert!(entry.bank_code.proprietary().is_some());
    assert!(pending.booking_date.is_none() && pending.status == Status::Pending);
    assert!(pending.amount.value == Decimal::new(1, 5));
    let details = &entry.details[0];
    let batch = details.batch.as_ref().expect("batch");
    assert_eq!(batch.count, Some(2));
    assert!(batch.total.as_ref() == Some(&entry.amount));
    assert!(details.transactions.len() == 2);
    let tx = &details.transactions[0];
    let instructed = tx
        .amount_details
        .as_ref()
        .and_then(|d| d.instructed.as_ref())
        .expect("instructed amount");
    assert!(
        instructed.amount.currency == Currency::USD
            && instructed.amount.value == Decimal::new(1_100_001, 5)
    );
    let refs = tx.references.as_ref().expect("references");
    assert!(refs.end_to_end_id.as_deref() == Some("0004"));
    assert!(refs.proprietary.len() == 1);
    let parties = tx.parties.as_ref().expect("related parties");
    assert!(
        matches!(&parties.debtor, Some(PartyChoice::Party(p)) if p.name.as_deref() == Some("Example & Co"))
    );
    assert!(
        matches!(&parties.creditor_account, Some(account) if matches!(&account.id, AccountId::Other(id) if id.id == "0008"))
    );
    let remittance = tx.remittance.as_ref().expect("remittance");
    assert!(remittance.unstructured == [" Caf\u{e9} & <tea> ", "Line two"]);
    let reference = remittance.structured[0]
        .creditor_reference
        .as_ref()
        .expect("creditor reference");
    assert!(reference.reference.as_deref() == Some("0009"));
    let payload = extra.envelope.children().next().expect("extension");
    assert!(payload.attribute("b:key") == Some("\"&<"));
    assert!(payload.children().next().and_then(|v| v.text()) == Some("retained"));

    let bytes = write(&header, &records)?;
    let xml = std::str::from_utf8(&bytes).expect("UTF-8");
    assert!(xml.contains(r#"<Amt Ccy="USD">11.00001</Amt>"#));
    assert!(xml.contains("<DtTm>2025-03-01T23:59:00-03:00</DtTm>"));
    assert!(xml.contains("<BICFI>TESTDEFFXXX</BICFI>"));
    assert!(xml.contains("<Strd><CdtrRefInf><Ref>0009</Ref></CdtrRefInf></Strd>"));
    assert!(read(Fragmented(&bytes))? == (header, records));
    Ok(())
}

/// Independent wire expectation for a message created without an input file.
#[test]
fn constructs_minimal_message_in_schema_order() -> Result<(), Error> {
    let header = Header::new(
        "M".into(),
        "2024-02-29T10:00:00".parse().expect("timestamp"),
    );
    let account = Account::new(AccountId::Iban("DE00000000000000000000".into()));
    let report = Report::new("R".into(), account);
    let entry = Entry::new(
        Amount {
            currency: Currency::EUR,
            value: Decimal::new(50, 2),
        },
        CreditDebit::Credit,
        Status::Pending,
        BankCode::Proprietary(ProprietaryCode {
            code: "X".into(),
            issuer: None,
        }),
    );
    let records = [
        Record::Report(Box::new(report)),
        Record::Entry(Box::new(entry)),
        Record::EndReport(None),
    ];
    let bytes = write(&header, &records)?;
    let expected = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.052.001.08">"#,
        "<BkToCstmrAcctRpt><GrpHdr><MsgId>M</MsgId><CreDtTm>2024-02-29T10:00:00</CreDtTm></GrpHdr>",
        "<Rpt><Id>R</Id><Acct><Id><IBAN>DE00000000000000000000</IBAN></Id></Acct>",
        r#"<Ntry><Amt Ccy="EUR">0.50</Amt><CdtDbtInd>CRDT</CdtDbtInd>"#,
        "<Sts><Cd>PDNG</Cd></Sts><BkTxCd><Prtry><Cd>X</Cd></Prtry></BkTxCd>",
        "</Ntry></Rpt></BkToCstmrAcctRpt></Document>"
    );
    assert!(bytes == expected.as_bytes());
    Ok(())
}

/// Numeric fields are canonicalized, unlike IDs, and both directions enforce
/// the field-specific widths. Page metadata is independent of report status.
#[test]
fn typed_report_metadata() -> Result<(), Error> {
    let (mut header, mut records) = read(DOCUMENT.as_bytes())?;
    for (indicator, code) in [
        (CopyIndicator::Copy, "COPY"),
        (CopyIndicator::Duplicate, "DUPL"),
        (CopyIndicator::CopyDuplicate, "CODU"),
    ] {
        let Record::Report(report) = &mut records[0] else {
            panic!("expected report")
        };
        report.copy_duplicate = Some(indicator);
        report.legal_sequence = Some(999_999_999_999_999_999);
        report.pagination = Some(Pagination {
            number: 99_999,
            last: false,
        });
        report.account.owner.as_mut().expect("owner").country =
            Some(Country::new("DE").expect("country"));
        let bytes = write(&header, &records)?;
        let xml = str::from_utf8(&bytes).expect("UTF-8");
        assert!(xml.contains(&format!("<CpyDplctInd>{code}</CpyDplctInd>")));
        assert!(xml.contains("<NbOfTxs>2</NbOfTxs>"));
        assert!(xml.contains("<Id>01</Id>"));
        let (actual, rows) = read(bytes.as_slice())?;
        assert!(actual == header && rows == records);
        reject(&xml.replace(code, "BAD"));
        reject(&xml.replace("<CtryOfRes>DE", "<CtryOfRes>DEU"));
    }
    header.pagination = Some(Pagination {
        number: 100_000,
        last: false,
    });
    assert!(Writer::new(Vec::new(), &header).is_err());
    reject(&DOCUMENT.replace("<PgNb>1", "<PgNb>+1"));
    reject(&DOCUMENT.replace("<ElctrncSeqNb>0001", "<ElctrncSeqNb>1000000000000000000"));
    Ok(())
}

/// Edits must change the wire data, including choice tags and escaped text.
#[test]
fn typed_edits_replace_wire_values() -> Result<(), Error> {
    let (mut header, mut records) = read(DOCUMENT.as_bytes())?;
    header.message_id = "<edited> & \"quoted\"".into();
    for status in [
        Status::Information,
        Status::Other("FUTR".into()),
        Status::Proprietary("P&Q".into()),
    ] {
        let Record::Entry(entry) = &mut records[1] else {
            panic!("expected entry")
        };
        entry.status = status;
        entry.amount.value = Decimal::new(999_999_999_999_999_999, 5);
        entry.additional_info = Some("A\r\nB]]>C".into());
        let bytes = write(&header, &records)?;
        let xml = std::str::from_utf8(&bytes).expect("UTF-8");
        assert!(xml.contains("<MsgId>&lt;edited&gt; &amp; &quot;quoted&quot;</MsgId>"));
        assert!(xml.contains(r#"<Amt Ccy="EUR">9999999999999.99999</Amt>"#));
        assert!(!xml.contains("<Cd>BOOK</Cd>"));
        let (actual_header, actual_records) = read(&bytes[..])?;
        assert!(header == actual_header && records == actual_records);
    }
    Ok(())
}

/// Checks that malformed content cannot surface in the public diagnostic.
fn reject(xml: &str) {
    match read(xml.as_bytes()) {
        Err(error @ Error::Invalid { .. }) => {
            assert!(!error.to_string().contains("SENSITIVE"));
            assert!(!format!("{error:?}").contains("SENSITIVE"));
        }
        _ => panic!("expected malformed input error"),
    }
}

/// All semantic errors terminate the iterator, even if records remain.
#[test]
fn rejects_ambiguous_or_malformed_entry_fields() -> Result<(), Error> {
    for (index, (original, invalid)) in [
        ("12.30", "-12.30"),
        ("12.30", "1e3"),
        ("12.30", "1_2"),
        ("12.30", "."),
        ("12.30", "9999999999999999999"),
        ("12.30", "1.000001"),
        ("12.30", "1.000000"),
        ("11.00001", "11.000001"),
        ("12.30", "SENSITIVE"),
        ("12.30", "1<Hidden/>2"),
        ("<Amt Ccy=\"EUR\">12.30", "<Amt>12.30"),
        ("<Amt Ccy=\"EUR\">12.30", "<Amt Ccy=\"eur\">12.30"),
        ("<Amt Ccy=\"EUR\">12.30", "<Amt c:Ccy=\"EUR\">12.30"),
        (
            "<Amt Ccy=\"EUR\">12.30",
            "<Amt xmlns=\"urn:foreign\" Ccy=\"EUR\">12.30",
        ),
        ("<Cd>BOOK</Cd>", "BOOK"),
        ("<Cd>BOOK</Cd>", "<Cd>BOOK</Cd><Prtry>X</Prtry>"),
        ("<Cd>BOOK</Cd>", "<Cd>BOOK</Cd><Cd>BOOK</Cd>"),
        ("DBIT", "SIDE"),
        ("<RvslInd>0</RvslInd>", "<RvslInd>yes</RvslInd>"),
        ("2025-03-02", "2025-02-29"),
        ("2025-03-02", "2025-03-02T00:00:00"),
        ("23:59:00-03:00", "23:59:00+14:01"),
        ("23:59:00-03:00", "23:59:00.1234567891Z"),
        ("</BookgDt>", "<Dt>2025-03-01</Dt></BookgDt>"),
        ("<Sts><Cd>BOOK</Cd></Sts>", ""),
        ("<NtryRef>001</NtryRef>", "<Surprise/>"),
        ("<BkTxCd>", "<BkTxCd/><BkTxCd>"),
        ("</BkTxCd>", "<Prtry><Cd>X</Cd></Prtry></BkTxCd>"),
        ("<NbOfTxs>02", "<NbOfTxs>-2"),
        ("<EndToEndId>", "<EndToEndId>A</EndToEndId><EndToEndId>"),
    ]
    .into_iter()
    .enumerate()
    {
        let xml = DOCUMENT.replacen(original, invalid, 1);
        let mut reader = Reader::new(xml.as_bytes())?;
        assert!(matches!(
            reader.records().next(),
            Some(Ok(Record::Report(_)))
        ));
        assert!(
            matches!(
                reader.records().next(),
                Some(Err(Error::Invalid { record: 2, .. }))
            ),
            "case {index}"
        );
        assert!(reader.records().next().is_none());
    }
    Ok(())
}

/// Entity declarations, external references and framing errors are fatal.
#[test]
fn rejects_active_xml_wrong_namespaces_and_trailing_data() {
    for prefix in [
        "<!DOCTYPE c:Document>",
        "<!DOCTYPE c:Document SYSTEM 'file:///SENSITIVE'>",
        "<!DOCTYPE c:Document [<!ENTITY x SYSTEM 'file:///SENSITIVE'>]>",
        "<!DOCTYPE c:Document [<!ENTITY x 'SENSITIVE'>]>",
        "<?xml-stylesheet href='file:///SENSITIVE'?>",
    ] {
        reject(&DOCUMENT.replace("<c:Document", &format!("{prefix}<c:Document")));
    }
    for (original, invalid) in [
        ("camt.052.001.08", "camt.052.001.02"),
        ("<GrpHdr>", "<GrpHdr xmlns=''>"),
        ("<Rpt>", "<b:Rpt>"),
        ("<MsgId>", "<MsgId>SENSITIVE</MsgId><MsgId>"),
        ("MSG&amp;01", "&SENSITIVE;"),
        ("<MsgId>", "<MsgId><SENSITIVE/>"),
        ("<Ntry>", "<Ntry xmlns='urn:wrong'>"),
        ("</c:Document>", ""),
        ("</c:Document>", "</c:Document><SENSITIVE/>"),
        ("</c:Document>", "</c:Document>SENSITIVE"),
        ("</c:BkToCstmrAcctRpt>", "<Rpt/></c:BkToCstmrAcctRpt>"),
        (
            "<b:Value>",
            "<b:Value xmlns:b='http://www.w3.org/2001/XInclude'>",
        ),
    ] {
        reject(&DOCUMENT.replace(original, invalid));
    }
    let (start, _) = DOCUMENT.split_once("<Rpt>").expect("first report");
    reject(&format!("{start}</c:BkToCstmrAcctRpt></c:Document>"));
    reject(&format!("{DOCUMENT}{DOCUMENT}"));
}

/// Invalid input to the writer cannot advance the grammar or leak bytes.
#[test]
fn validates_before_writing_and_requires_complete_reports() -> Result<(), Error> {
    let (header, records) = read(DOCUMENT.as_bytes())?;
    assert!(write(&header, &[]).is_err());
    assert!(write(&header, &records[..2]).is_err());
    assert!(write(&header, &records[1..]).is_err());
    let mut writer = Writer::new(Vec::new(), &header)?;
    writer.write_record(&records[0])?;
    assert!(writer.write_record(&records[0]).is_err());
    let Record::Entry(original) = &records[1] else {
        panic!("expected entry")
    };
    let mut bad = original.clone();
    for amount in [Decimal::new(-1, 0), Decimal::new(1, 6), Decimal::MAX] {
        bad.amount.value = amount;
        assert!(matches!(
            writer.write_record(&Record::Entry(bad.clone())),
            Err(Error::Invalid { record: 2, .. })
        ));
    }
    bad.amount = original.amount.clone();
    bad.additional_info = Some("SENSITIVE\0".into());
    assert!(writer.write_record(&Record::Entry(bad)).is_err());
    for record in &records[1..] {
        writer.write_record(record)?;
    }
    assert!(writer.write_record(&records[0]).is_err());
    assert!(writer.finish()? == write(&header, &records)?);
    Ok(())
}

/// Transport failure carrying an identifiable original cause.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("synthetic transport"))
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

/// A subsequent I/O failure does not hide an already complete entry.
#[test]
fn streams_before_report_end_and_preserves_io_failures() -> Result<(), Error> {
    let (prefix, _) = DOCUMENT.split_once("</c:Ntry>").expect("first posting");
    let input = format!("{prefix}</c:Ntry>");
    let mut reader = Reader::new(input.as_bytes().chain(Broken))?;
    let mut writer = Writer::new(Broken, reader.header())?;
    let mut records = reader.records();
    for _ in 0..2 {
        writer.write_record(&records.next().expect("complete record")?)?;
    }
    assert!(
        matches!(records.next(), Some(Err(Error::Io { record: 3, source })) if source.get_ref().is_some_and(|e| e.to_string() == "synthetic transport"))
    );
    assert!(records.next().is_none());
    writer.write_record(&Record::EndReport(None))?;
    assert!(
        matches!(writer.finish(), Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::BrokenPipe)
    );
    Ok(())
}
