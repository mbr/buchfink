//! Synthetic direct debit documents for the public streaming interface.

use buchfink::{
    code::Currency,
    pain008::{Code, Error, Header, PartyId, Reader, Record, Sequence, Version, Writer},
};
use rust_decimal::Decimal;

/// A pair of independently identified instructions with unequal amounts.
fn group(id: &str, bic: &str) -> String {
    let transaction = |reference, amount| {
        format!(
            r#"
        <DrctDbtTxInf>
          <PmtId><EndToEndId>{id}-{reference}</EndToEndId></PmtId>
          <InstdAmt Ccy="EUR">{amount}</InstdAmt>
          <DrctDbtTx><MndtRltdInf>
            <MndtId>{reference}</MndtId><DtOfSgntr>2024-02-29</DtOfSgntr>
            <AmdmntInd>true</AmdmntInd>
            <AmdmntInfDtls><OrgnlMndtId>Previous</OrgnlMndtId></AmdmntInfDtls>
          </MndtRltdInf></DrctDbtTx>
          <DbtrAgt><FinInstnId><{bic}>TESTDEFF</{bic}></FinInstnId></DbtrAgt>
          <Dbtr><Nm>Example &amp; Company</Nm></Dbtr>
          <DbtrAcct><Id><IBAN>DE00123456780000000001</IBAN></Id></DbtrAcct>
          <Purp><Cd>RENT</Cd></Purp><RmtInf><Ustrd>Invoice {reference}</Ustrd></RmtInf>
        </DrctDbtTxInf>"#
        )
    };
    let a = transaction("A", "0.01");
    let b = transaction("B", "23.19");
    format!(
        r#"
      <PmtInf>
        <PmtInfId>{id}</PmtInfId><PmtMtd>DD</PmtMtd><BtchBookg>true</BtchBookg>
        <NbOfTxs>2</NbOfTxs><CtrlSum>23.20</CtrlSum>
        <PmtTpInf>
          <SvcLvl><Cd>SEPA</Cd></SvcLvl><LclInstrm><Cd>CORE</Cd></LclInstrm>
          <SeqTp>RCUR</SeqTp>
        </PmtTpInf>
        <ReqdColltnDt>2026-03-19</ReqdColltnDt>
        <Cdtr><Nm>Example</Nm><PstlAdr><Ctry>DE</Ctry><AdrLine>A &amp; B</AdrLine></PstlAdr></Cdtr>
        <CdtrAcct><Id><IBAN>DE00123456780000000002</IBAN></Id></CdtrAcct>
        <CdtrAgt><FinInstnId><{bic}>TESTDEFF</{bic}></FinInstnId></CdtrAgt>
        <ChrgBr>SLEV</ChrgBr>
        <CdtrSchmeId><Id><PrvtId><Othr><Id>DE00ZZZ00000000001</Id>
          <SchmeNm><Prtry>SEPA</Prtry></SchmeNm></Othr></PrvtId></Id></CdtrSchmeId>
        {a}{b}
      </PmtInf>"#
    )
}

/// Exercises multiple groups and a header with a non-UTC offset.
fn document(version: Version) -> String {
    let bic = match version {
        Version::V00108 | Version::V00204 => "BICFI",
        _ => "BIC",
    };
    format!(
        r#"<Document xmlns="{}"><CstmrDrctDbtInitn>
      <GrpHdr>
        <MsgId>Test</MsgId><CreDtTm>2026-02-01T10:20:30+01:00</CreDtTm>
        <NbOfTxs>4</NbOfTxs><CtrlSum>46.40</CtrlSum>
        <InitgPty><Nm>Example</Nm></InitgPty>
      </GrpHdr>
      {}{}
    </CstmrDrctDbtInitn></Document>"#,
        version.namespace(),
        group("First", bic),
        group("Second", bic)
    )
}

/// Consumes the entire document, including the end-of-input check.
fn read(xml: &[u8]) -> Result<(Header, Vec<Record>), Error> {
    let mut reader = Reader::new(xml)?;
    let groups = reader.records().collect::<Result<_, _>>()?;
    assert!(reader.records().next().is_none());
    Ok((reader.header().clone(), groups))
}

/// Encodes groups through the same streaming interface as an application.
fn write(version: Version, header: &Header, groups: &[Record]) -> Vec<u8> {
    let mut writer = Writer::new(Vec::new(), version, header).expect("valid header");
    for group in groups {
        writer.write_record(group).expect("valid group");
    }
    writer.finish().expect("complete message")
}

/// Edits typed values, preserving unknown address content and exact amounts.
#[test]
fn round_trip_collection_profiles() {
    for version in [
        Version::V00102,
        Version::V00108,
        Version::V00202,
        Version::V00302,
    ] {
        let xml = document(version);
        let (header, mut groups) = read(xml.as_bytes()).expect("payment groups");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].payment_id.as_deref(), Some("Second"));
        let group = &mut groups[0];
        assert_eq!(
            group.payment_type.as_ref().and_then(|ty| ty.sequence),
            Some(Sequence::Recurring)
        );
        let Some(PartyId::Private(scheme)) = group
            .creditor_scheme
            .as_ref()
            .and_then(|p| p.identification.as_ref())
        else {
            panic!("expected creditor identifier");
        };
        assert_eq!(
            scheme.other[0].scheme,
            Some(Code::Proprietary("SEPA".into()))
        );
        let tx = &mut group.transactions[0];
        assert_eq!(tx.amount.currency, Currency::EUR);
        assert_eq!(tx.amount.value, Decimal::new(1, 2));
        let mandate = tx
            .debit
            .as_mut()
            .and_then(|d| d.mandate.as_mut())
            .expect("mandate");
        assert_eq!(
            mandate
                .amendment
                .as_ref()
                .and_then(|a| a.mandate_id.as_deref()),
            Some("Previous")
        );
        mandate.id = Some("Revised".into());
        tx.debtor.as_mut().expect("debtor").name = Some("New <A> & B".into());
        let output = write(version, &header, &groups);
        let text = str::from_utf8(&output).expect("UTF-8");
        assert!(text.contains("<AdrLine>A &amp; B</AdrLine>"));
        assert!(text.contains("New &lt;A&gt; &amp; B"));
        assert!(text.contains(if version == Version::V00108 {
            "<BICFI>"
        } else {
            "<BIC>"
        }));
        assert_eq!(
            Reader::new(output.as_slice()).expect("header").version(),
            version
        );
        assert_eq!(read(&output).expect("reread"), (header, groups));
    }
}

/// Modern instructions are not restricted to the SEPA euro-cent profile.
#[test]
fn modern_fields_and_exact_sums_survive_an_edit() {
    let version = Version::V00108;
    let (mut header, mut groups) = read(document(version).as_bytes()).expect("payment groups");
    let group = &mut groups[0];
    let tx = &mut group.transactions[0];
    tx.payment_id.as_mut().expect("payment ID").uetr =
        Some("01234567-89ab-4cde-8012-3456789abcde".into());
    tx.amount.value = Decimal::new(1001, 5);
    tx.amount.currency = Currency::USD;
    group.control_sum = Some(Decimal::new(2_320_001, 5));
    header.control_sum = Some(Decimal::new(4_640_001, 5));
    let output = write(version, &header, &groups);
    assert_eq!(
        read(&output).expect("reread"),
        (header.clone(), groups.clone())
    );
    let mut legacy = Writer::new(Vec::new(), Version::V00102, &header).expect("header");
    assert!(matches!(
        legacy.write_record(&groups[0]),
        Err(Error::Invalid { record: 1, .. })
    ));
}

/// Card information is not a consumer mandate and must not be discarded.
#[test]
fn card_clearing_keeps_supplementary_data_without_inventing_a_mandate() {
    let version = Version::V00204;
    let xml = format!(
        r#"<Document xmlns="{}"><CstmrDrctDbtInitn>
      <GrpHdr><NbOfTxs>1</NbOfTxs></GrpHdr>
      <PmtInf><PmtMtd>DD</PmtMtd>
        <PmtTpInf><LclInstrm><Cd>CARD</Cd></LclInstrm><SeqTp>RPRE</SeqTp></PmtTpInf>
        <ReqdColltnDt>2026-02-02</ReqdColltnDt>
        <CdtrAcct><Id><IBAN>DE00123456780000000002</IBAN></Id></CdtrAcct>
        <CdtrAgt><FinInstnId><BICFI>TESTDEFF</BICFI></FinInstnId></CdtrAgt>
        <DrctDbtTxInf><InstdAmt Ccy="EUR">1.20</InstdAmt>
          <SplmtryData><Envlp><Payment><Ref>Test</Ref></Payment></Envlp></SplmtryData>
        </DrctDbtTxInf>
      </PmtInf></CstmrDrctDbtInitn></Document>"#,
        version.namespace()
    );
    let (header, groups) = read(xml.as_bytes()).expect("card");
    let tx = &groups[0].transactions[0];
    assert!(tx.debit.is_none());
    assert_eq!(tx.supplementary_data.len(), 1);
    let output = write(version, &header, &groups);
    assert_eq!(read(&output).expect("reread"), (header, groups));
}

/// The iterator must surface errors in later groups and the XML tail once.
#[test]
fn late_failure_is_located_and_terminal() {
    let xml = document(Version::V00108);
    for (old, new, position) in [
        ("Second-A", "Second-A</EndToEndId><EndToEndId>duplicate", 2),
        ("46.40", "46.41", 2),
        ("4</NbOfTxs>", "5</NbOfTxs>", 3),
        ("</Document>", "</Document><extra/>", 3),
        ("</Document>", "", 3),
    ] {
        let input = xml.replacen(old, new, 1);
        let mut reader = Reader::new(input.as_bytes()).expect("valid header");
        for _ in 1..position {
            reader.records().next().expect("next").expect("valid group");
        }
        assert!(
            matches!(reader.records().next(), Some(Err(Error::Invalid {record, ..})) if record == position)
        );
        assert!(reader.records().next().is_none());
    }
}

/// Ensures amounts, dates and choice fields cannot be misinterpreted.
#[test]
fn rejects_ambiguous_or_unsupported_content() {
    let xml = document(Version::V00102);
    for (old, new) in [
        ("pain.008.001.02", "pain.008.001.02.xsd"),
        ("<GrpHdr>", "<GrpHdr/><GrpHdr>"),
        ("<PmtMtd>DD", "<PmtMtd>TRF"),
        ("<PmtMtd>", "<Unknown/><PmtMtd>"),
        ("23.20", "23.21"),
        ("2</NbOfTxs>", "1</NbOfTxs>"),
        ("0.01", "1E-2"),
        ("0.01", "0.010000000000000000000000000001"),
        ("Ccy=", "other=\"1\" Ccy="),
        ("2024-02-29", "2025-02-29"),
        ("2026-03-19", "2026-03-19T00:00:00"),
        ("<Cd>CORE", "<Prtry>CORE</Prtry><Cd>CORE"),
        ("<Nm>Example", "<Nm xmlns='wrong'>Example"),
        ("</IBAN>", "</IBAN><Othr><Id>Other</Id></Othr>"),
        ("</BIC>", "</BIC><BICFI>TESTDEFF</BICFI>"),
        ("<MndtId>A", "<MndtId>A<!--split-->B"),
        ("<DrctDbtTxInf>", "<DrctDbtTxInf>mixed"),
    ] {
        assert!(
            read(xml.replacen(old, new, 1).as_bytes()).is_err(),
            "accepted {new}"
        );
    }
}

/// A validation failure does not consume a record position or change totals.
#[test]
fn writer_stages_groups_and_checks_completion() {
    let version = Version::V00108;
    let (header, groups) = read(document(version).as_bytes()).expect("message");
    let mut writer = Writer::new(Vec::new(), version, &header).expect("header");
    let mut bad = groups[0].clone();
    bad.transactions[1].amount.value = Decimal::new(-1, 2);
    assert!(matches!(
        writer.write_record(&bad),
        Err(Error::Invalid { record: 1, .. })
    ));
    bad.transactions.clear();
    assert!(writer.write_record(&bad).is_err());
    writer.write_record(&groups[0]).expect("first");
    let mut bad = groups[1].clone();
    bad.control_sum = None;
    bad.transactions[1].amount.value = Decimal::new(23, 0);
    assert!(matches!(
        writer.write_record(&bad),
        Err(Error::Invalid { record: 2, .. })
    ));
    writer.write_record(&groups[1]).expect("second");
    let output = writer.finish().expect("complete");
    assert_eq!(read(&output).expect("reread"), (header.clone(), groups));
    assert!(
        Writer::new(Vec::new(), version, &header)
            .expect("header")
            .finish()
            .is_err()
    );
}
