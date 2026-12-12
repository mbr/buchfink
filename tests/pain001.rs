//! Synthetic customer credit transfers in both supported layouts.

use buchfink::{
    code::Currency,
    pain001::{AccountId, Code, Error, Execution, Reader, Record, Version, Writer},
};
use jiff::civil::date;
use rust_decimal::Decimal;

/// One group with retained party, bank and remittance details.
const XML: &str = r#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:pain.001.001.09">
<CstmrCdtTrfInitn>
  <GrpHdr>
    <MsgId>M1</MsgId><CreDtTm>2026-03-01T10:00:00+01:00</CreDtTm>
    <NbOfTxs>1</NbOfTxs><CtrlSum>10.20</CtrlSum>
    <InitgPty><Nm>A &amp; B</Nm><PstlAdr><Ctry>DE</Ctry></PstlAdr></InitgPty>
  </GrpHdr>
  <PmtInf>
    <PmtInfId>P1</PmtInfId><PmtMtd>TRF</PmtMtd><BtchBookg>0</BtchBookg>
    <PmtTpInf><SvcLvl><Cd>SEPA</Cd></SvcLvl><LclInstrm><Cd>INST</Cd></LclInstrm></PmtTpInf>
    <ReqdExctnDt><Dt>2026-03-02</Dt></ReqdExctnDt>
    <Dbtr><Nm>Sender</Nm></Dbtr>
    <DbtrAcct><Id><IBAN>DE123</IBAN></Id><Ccy>EUR</Ccy></DbtrAcct>
    <DbtrAgt><FinInstnId><BICFI>TESTDEFF</BICFI></FinInstnId></DbtrAgt>
    <ChrgBr>SLEV</ChrgBr>
    <CdtTrfTxInf>
      <PmtId><InstrId>I1</InstrId><EndToEndId>E1</EndToEndId></PmtId>
      <Amt><InstdAmt Ccy="EUR">10.20</InstdAmt></Amt>
      <CdtrAgt><FinInstnId><Othr><Id>NOTPROVIDED</Id></Othr></FinInstnId></CdtrAgt>
      <Cdtr><Nm>Recipient</Nm></Cdtr>
      <CdtrAcct><Id><IBAN>DE456</IBAN></Id></CdtrAcct>
      <Purp><Cd>SALA</Cd></Purp>
      <RmtInf><Ustrd>Invoice 1</Ustrd><Strd><AddtlRmtInf>Note</AddtlRmtInf></Strd></RmtInf>
    </CdtTrfTxInf>
  </PmtInf>
</CstmrCdtTrfInitn></Document>"#;

/// Reads the first payment group of a valid fixture.
fn first(reader: &mut Reader<&[u8]>) -> Record {
    reader
        .records()
        .next()
        .expect("payment group")
        .expect("valid group")
}

/// Checks editable references, exact amounts and retained data across layouts.
#[test]
fn edits_and_streams_multiple_groups() -> Result<(), Error> {
    let mut reader = Reader::new(XML.as_bytes())?;
    assert_eq!(reader.version(), Version::V09);
    let mut header = reader.header().clone();
    assert_eq!(header.initiating_party.name.as_deref(), Some("A & B"));
    let mut group = first(&mut reader);
    assert!(reader.records().next().is_none());
    assert_eq!(group.execution, Execution::Date(date(2026, 3, 2)));
    assert_eq!(group.batch_booking, Some(false));
    assert_eq!(group.debtor_agent.bic.as_deref(), Some("TESTDEFF"));
    let tx = &mut group.transactions[0];
    assert_eq!(
        tx.creditor_account.as_ref().and_then(|a| a.iban()),
        Some("DE456")
    );
    assert_eq!(tx.instruction_id.as_deref(), Some("I1"));
    assert_eq!(tx.amount.currency, Currency::EUR);
    assert_eq!(tx.amount.value.to_string(), "10.20");
    assert_eq!(tx.purpose, Some(Code::Standard("SALA".into())));
    let remittance = tx.remittance.as_mut().expect("remittance");
    assert_eq!(
        remittance.structured[0]
            .children()
            .next()
            .and_then(|c| c.text()),
        Some("Note")
    );
    remittance.unstructured.push("<Reference> & details".into());
    let mut second = group.clone();
    second.payment_id = "P2".into();
    second.transactions[0].end_to_end_id = "E2".into();
    second.transactions[0].amount.value = Decimal::new(1, 2);
    header.transaction_count = 2;
    header.control_sum = Some(Decimal::new(1021, 2));
    for version in [Version::V03, Version::V09] {
        let mut writer = Writer::new(Vec::new(), version, &header)?;
        writer.write_record(&group)?;
        writer.write_record(&second)?;
        let bytes = writer.finish()?;
        let text = std::str::from_utf8(&bytes).expect("UTF-8");
        assert!(text.contains(match version {
            Version::V03 => "<ReqdExctnDt>2026-03-02</ReqdExctnDt>",
            Version::V09 => "<ReqdExctnDt><Dt>2026-03-02</Dt></ReqdExctnDt>",
        }));
        assert_eq!(
            text.contains("<BIC>TESTDEFF</BIC>"),
            version == Version::V03
        );
        assert!(text.contains("<InstdAmt Ccy=\"EUR\">0.01</InstdAmt>"));
        assert!(text.contains("<PstlAdr><Ctry>DE</Ctry></PstlAdr>"));
        let mut reread = Reader::new(bytes.as_slice())?;
        assert_eq!(reread.version(), version);
        assert_eq!(reread.header(), &header);
        assert_eq!(first(&mut reread), group);
        assert_eq!(first(&mut reread), second);
        assert!(reread.records().next().is_none());
    }
    Ok(())
}

/// Alternative account identifiers, times and multiple service levels retain
/// their meaning, including when a downgrade cannot represent them.
#[test]
fn preserves_version_specific_choices() -> Result<(), Error> {
    let source = XML
        .replace(
            "<Dt>2026-03-02</Dt>",
            "<DtTm>2026-03-02T18:00:00-03:00</DtTm>",
        )
        .replace("</SvcLvl>", "</SvcLvl><SvcLvl><Prtry>XPAY</Prtry></SvcLvl>")
        .replace(
            "<IBAN>DE456</IBAN>",
            "<Othr><Id>DE456</Id><Issr>Issuer</Issr></Othr>",
        )
        .replace(
            "</EndToEndId>",
            "</EndToEndId><UETR>11111111-2222-4333-8444-555555555555</UETR>",
        );
    let mut reader = Reader::new(source.as_bytes())?;
    let group = first(&mut reader);
    assert!(matches!(group.execution, Execution::DateTime(_)));
    let account = group.transactions[0]
        .creditor_account
        .as_ref()
        .expect("creditor account");
    assert_eq!(account.iban(), None);
    assert!(matches!(&account.id, AccountId::Other(id) if id.id == "DE456"));
    let mut old = Writer::new(Vec::new(), Version::V03, reader.header())?;
    assert!(old.write_record(&group).is_err());
    let mut writer = Writer::new(Vec::new(), Version::V09, reader.header())?;
    writer.write_record(&group)?;
    let bytes = writer.finish()?;
    let mut reread = Reader::new(bytes.as_slice())?;
    assert_eq!(first(&mut reread), group);
    Ok(())
}

/// Rejects missing or competing fields, hidden markup and inexact amounts.
#[test]
fn rejects_ambiguous_or_unsupported_groups() {
    for (from, to) in [
        ("<PmtMtd>TRF</PmtMtd>", ""),
        ("<PmtInfId>", "<PmtInfId>x</PmtInfId><PmtInfId>"),
        ("<Dt>", "<DtTm>2026-03-02T00:00:00Z</DtTm><Dt>"),
        ("<Dt>2026-03-02</Dt>", "2026-03-02"),
        ("BICFI", "BIC"),
        ("<EndToEndId>", "<EndToEndId extra='x'>"),
        ("E1</EndToEndId>", "E<!-- split -->1</EndToEndId>"),
        ("<IBAN>DE456", "<Othr><Id>A</Id></Othr><IBAN>DE456"),
        ("<CdtrAcct>", "<CdtrAcct xmlns='other'>"),
        ("</Strd>", "<CdtTrfTxInf/></Strd>"),
        ("</InstdAmt>", "</InstdAmt><EqvtAmt/>"),
        ("Ccy=\"EUR\"", "Ccy=\"EUR\" extra=\"USD\""),
        ("10.20</InstdAmt>", "10.21</InstdAmt>"),
        ("10.20</InstdAmt>", "1e1</InstdAmt>"),
        ("10.20</InstdAmt>", "-1</InstdAmt>"),
        ("10.20</InstdAmt>", "0.000001</InstdAmt>"),
    ] {
        let changed = XML.replace(from, to);
        let mut reader = Reader::new(changed.as_bytes()).expect("intact header");
        assert!(
            matches!(
                reader.records().next(),
                Some(Err(Error::Invalid { record: 1, .. }))
            ),
            "{from} -> {to}"
        );
        assert!(reader.records().next().is_none());
    }
}

/// Namespace selection does not consult schema hints or comments.
#[test]
fn ignores_inert_schema_hints_and_indentation_comments() -> Result<(), Error> {
    let source = XML.replace("<Document ", r#"<Document xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="urn:other unavailable.xsd" "#)
        .replace("<PmtMtd>", "\n<!-- payment type -->\n<PmtMtd>");
    let mut reader = Reader::new(source.as_bytes())?;
    assert_eq!(reader.version(), Version::V09);
    assert_eq!(reader.records().collect::<Result<Vec<_>, _>>()?.len(), 1);
    Ok(())
}

/// Enforces the envelope and checks even the bytes after the last group.
#[test]
fn validates_header_and_trailer() -> Result<(), Error> {
    for xml in [
        XML.replace("pain.001.001.09", "pain.001.001.08"),
        XML.replace("M1</MsgId>", "M1</MsgId><MsgId>M2</MsgId>"),
        XML.replace("<NbOfTxs>1</NbOfTxs>", ""),
        format!("<!DOCTYPE Document>{XML}"),
        format!("<?xml version='1.0' encoding='ISO-8859-1'?>{XML}"),
    ] {
        assert!(matches!(
            Reader::new(xml.as_bytes()),
            Err(Error::Invalid { record: 0, .. })
        ));
    }
    let (header, _) = XML.split_once("<PmtInf>").expect("group");
    let empty = format!("{header}</CstmrCdtTrfInitn></Document>");
    let mut reader = Reader::new(empty.as_bytes())?;
    assert!(matches!(
        reader.records().next(),
        Some(Err(Error::Invalid { record: 1, .. }))
    ));
    let writer = Writer::new(Vec::new(), Version::V09, reader.header())?;
    assert!(matches!(
        writer.finish(),
        Err(Error::Invalid { record: 1, .. })
    ));
    let trailing = format!("{XML}<Document/>");
    let mut reader = Reader::new(trailing.as_bytes())?;
    first(&mut reader);
    assert!(matches!(
        reader.records().next(),
        Some(Err(Error::Invalid { record: 2, .. }))
    ));
    assert!(reader.records().next().is_none());
    Ok(())
}

/// A failed validation writes no part of a group and permits correction.
#[test]
fn rejects_lossy_edits_before_writing() -> Result<(), Error> {
    let mut reader = Reader::new(XML.as_bytes())?;
    let mut group = first(&mut reader);
    let mut writer = Writer::new(Vec::new(), Version::V03, reader.header())?;
    let execution = group.execution;
    group.execution = Execution::DateTime(reader.header().created);
    assert!(matches!(
        writer.write_record(&group),
        Err(Error::Invalid { record: 1, .. })
    ));
    group.execution = execution;
    let tx = group.transactions.pop().expect("transaction");
    assert!(writer.write_record(&group).is_err());
    group.transactions.push(tx);
    group.transactions[0].amount.value = Decimal::new(-1, 2);
    assert!(writer.write_record(&group).is_err());
    group.transactions[0].amount.value = Decimal::new(1020, 2);
    writer.write_record(&group)?;
    let bytes = writer.finish()?;
    let mut reader = Reader::new(bytes.as_slice())?;
    assert_eq!(first(&mut reader), group);
    assert!(reader.records().next().is_none());
    Ok(())
}
