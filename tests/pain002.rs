//! Synthetic customer payment status reports across the supported profiles.

use buchfink::{
    code::Currency,
    pain002::{
        AccountId, Amount, Error, PaymentAmount, Reader, ReasonCode, Record, Version, Writer,
    },
};
use rust_decimal::Decimal;

/// The three profiles share these fields, including a rejected transaction.
fn report(version: Version, groups: &str) -> String {
    format!(
        r#"<Document xmlns="{}"><CstmrPmtStsRpt>
        <GrpHdr><MsgId>Report</MsgId><CreDtTm>2025-03-03T10:20:30+01:00</CreDtTm></GrpHdr>
        <OrgnlGrpInfAndSts><OrgnlMsgId>M1</OrgnlMsgId><OrgnlMsgNmId>pain.001.001.03</OrgnlMsgNmId>
          <OrgnlNbOfTxs>1</OrgnlNbOfTxs><OrgnlCtrlSum>10.23</OrgnlCtrlSum>
        </OrgnlGrpInfAndSts>{groups}</CstmrPmtStsRpt></Document>"#,
        version.namespace()
    )
}

/// A complete payment group in the intersection of the three schemas.
const GROUP: &str = r#"<OrgnlPmtInfAndSts><OrgnlPmtInfId>P1</OrgnlPmtInfId>
    <TxInfAndSts><OrgnlInstrId>I1</OrgnlInstrId><OrgnlEndToEndId>E1</OrgnlEndToEndId>
      <TxSts>RJCT</TxSts><StsRsnInf><Rsn><Cd>AC01</Cd></Rsn></StsRsnInf>
      <OrgnlTxRef><Amt><InstdAmt Ccy="EUR">10.23</InstdAmt></Amt>
        <RmtInf><Ustrd>A &amp; B</Ustrd></RmtInf>
        <CdtrAcct><Id><IBAN>DE12345678901234567890</IBAN></Id></CdtrAcct>
      </OrgnlTxRef>
    </TxInfAndSts></OrgnlPmtInfAndSts>"#;

/// Reads the next valid payment group without requiring financial data to be printable.
fn next(reader: &mut Reader<&[u8]>) -> Record {
    reader
        .records()
        .next()
        .expect("group")
        .expect("valid group")
}

/// Edits typed values without losing original references or unmodeled fields.
#[test]
fn round_trip_all_profiles() -> Result<(), Error> {
    for version in [Version::V03, Version::GermanV03, Version::V10] {
        let xml = report(version, GROUP);
        let mut reader = Reader::new(xml.as_bytes())?;
        assert_eq!(reader.version(), version);
        assert_eq!(
            reader.header().original.summary.control_sum,
            Some(Decimal::new(1023, 2))
        );
        let mut group = next(&mut reader);
        assert!(reader.records().next().is_none());
        let tx = &mut group.transactions[0];
        assert!(matches!(&tx.reasons[0].code, Some(ReasonCode::Code(s)) if s == "AC01"));
        let original = tx.original.as_ref().expect("reference");
        assert!(
            original.amount
                == Some(PaymentAmount::Instructed(Amount {
                    value: Decimal::new(1023, 2),
                    currency: Currency::EUR,
                }))
        );
        assert!(
            matches!(&original.creditor_account.as_ref().expect("account").id,
            AccountId::Iban(iban) if iban == "DE12345678901234567890")
        );
        tx.reasons[0].code = Some(ReasonCode::Code("AC04".into()));
        let mut writer = Writer::new(Vec::new(), version, reader.header())?;
        writer.write_record(&group)?;
        let bytes = writer.finish()?;
        assert!(
            std::str::from_utf8(&bytes)
                .expect("UTF-8")
                .contains("<Ustrd>A &amp; B</Ustrd>")
        );
        let mut reread = Reader::new(bytes.as_slice())?;
        assert!(reader.header() == reread.header());
        assert!(next(&mut reread) == group);
        assert!(reread.records().next().is_none());
    }
    Ok(())
}

/// Aggregate outcomes, detailed counts and explanations remain independent.
#[test]
fn summaries_and_payment_groups_keep_their_scope() -> Result<(), Error> {
    let groups = GROUP.replace("<TxInfAndSts>", r#"<PmtInfSts>PART</PmtInfSts>
        <StsRsnInf><Rsn><Prtry>Bank</Prtry></Rsn><AddtlInf> One </AddtlInf><AddtlInf>Two</AddtlInf></StsRsnInf>
        <NbOfTxsPerSts><DtldNbOfTxs>1</DtldNbOfTxs><DtldSts>RJCT</DtldSts><DtldCtrlSum>10.23</DtldCtrlSum></NbOfTxsPerSts>
        <TxInfAndSts>"#) + "<OrgnlPmtInfAndSts><OrgnlPmtInfId>P2</OrgnlPmtInfId></OrgnlPmtInfAndSts>";
    let xml = report(Version::V10, &groups);
    let mut reader = Reader::new(xml.as_bytes())?;
    let group = next(&mut reader);
    assert!(reader.header().original.summary.status.is_none());
    assert_eq!(group.summary.status.as_deref(), Some("PART"));
    assert_eq!(
        group.summary.reasons[0].additional_information,
        [" One ", "Two"]
    );
    assert_eq!(group.summary.by_status[0].count, 1);
    assert_eq!(
        group.summary.by_status[0].control_sum,
        Some(Decimal::new(1023, 2))
    );
    let second = next(&mut reader);
    assert_eq!(second.payment_id.as_deref(), Some("P2"));
    assert!(second.transactions.is_empty());
    assert!(reader.records().next().is_none());
    let mut writer = Writer::new(Vec::new(), Version::V10, reader.header())?;
    writer.write_record(&group)?;
    writer.write_record(&second)?;
    let bytes = writer.finish()?;
    let mut reread = Reader::new(bytes.as_slice())?;
    assert!(next(&mut reread) == group);
    assert!(next(&mut reread) == second);
    assert!(reread.records().next().is_none());
    Ok(())
}

/// Only complete headers may be written, even without payment details.
#[test]
fn group_only_reports_and_abbreviations() -> Result<(), Error> {
    let xml = report(Version::V03, "");
    let mut reader = Reader::new(xml.as_bytes())?;
    assert!(reader.records().next().is_none());
    let bytes = Writer::new(Vec::new(), reader.version(), reader.header())?.finish()?;
    let mut reread = Reader::new(bytes.as_slice())?;
    assert!(reread.header() == reader.header());
    assert!(reread.records().next().is_none());
    let mut header = reader.header().clone();
    header.original.message_name = None;
    let mut sink = Vec::new();
    assert!(matches!(
        Writer::new(&mut sink, Version::V03, &header),
        Err(Error::Invalid { record: 0, .. })
    ));
    assert!(sink.is_empty());
    Ok(())
}

/// Refuses misplaced evidence, ambiguous choices and inexact or blank fields.
#[test]
fn record_error_is_located_redacted_and_terminal() -> Result<(), Error> {
    for (from, to) in [
        ("</TxSts>", "</TxSts><TxSts>ACCP</TxSts>"),
        ("<TxSts>", "<TxSts xmlns='other'>"),
        ("RJCT", "R<!--split-->JCT"),
        ("RJCT", "   "),
        ("RJCT", "SensitiveBankValue"),
        ("</RmtInf>", "<TxSts>ACCP</TxSts></RmtInf>"),
        ("</IBAN>", "</IBAN><Othr><Id>other</Id></Othr>"),
        ("</Cd>", "</Cd><Prtry>other</Prtry>"),
        ("10.23", "1234567890123456789"),
        ("10.23", "1.000001"),
        ("10.23", "1e2"),
        ("</OrgnlTxRef>", "<SplmtryData/></OrgnlTxRef>"),
    ] {
        let groups = format!("{GROUP}{}{GROUP}", GROUP.replace(from, to));
        let xml = report(Version::V10, &groups);
        let mut reader = Reader::new(xml.as_bytes())?;
        next(&mut reader);
        let Some(Err(error @ Error::Invalid { record: 2, .. })) = reader.records().next() else {
            panic!("expected a failure for {to}");
        };
        assert!(!format!("{error:?} {error}").contains("SensitiveBankValue"));
        assert!(reader.records().next().is_none());
    }
    let malformed = report(Version::V10, GROUP) + "<extra/>";
    let mut reader = Reader::new(malformed.as_bytes())?;
    next(&mut reader);
    assert!(matches!(
        reader.records().next(),
        Some(Err(Error::Invalid { record: 2, .. }))
    ));
    assert!(reader.records().next().is_none());
    Ok(())
}

/// An invalid group is rejected before the writer submits any of its bytes.
#[test]
fn writer_can_retry_after_validation_error() -> Result<(), Error> {
    let xml = report(Version::V03, GROUP);
    let mut reader = Reader::new(xml.as_bytes())?;
    let mut writer = Writer::new(Vec::new(), Version::V03, reader.header())?;
    let mut group = next(&mut reader);
    group.transactions[0].uetr = Some("00000000-0000-4000-8000-000000000000".into());
    assert!(matches!(
        writer.write_record(&group),
        Err(Error::Invalid { record: 1, .. })
    ));
    group.transactions[0].uetr = None;
    writer.write_record(&group)?;
    let bytes = writer.finish()?;
    let mut reread = Reader::new(bytes.as_slice())?;
    assert!(next(&mut reread) == group);
    assert!(reread.records().next().is_none());
    Ok(())
}
