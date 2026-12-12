//! Synthetic hledger journals exercising the public streaming API.

use std::{
    error::Error as _,
    io::{self, Read, Write},
    process::{Command, Stdio},
};

use buchfink::hledger::{
    Error, Posting, Reader, Record, SecondaryDate, Status, Transaction, Writer, amount::Amount,
};
use jiff::civil::date;
use rust_decimal::Decimal;

/// Adjacent transactions, distinct comment scopes, and several amount styles.
const JOURNAL: &str = "# sample

; before
2024/2/29=3/1 * (00042) Example Market | team lunch  ; project: demo
  ; receipt
    ! assets:Example Bank  EUR -1.234,56  ; cleared
    expenses:food  +1 200,50 EUR
    expenses:fees  ; remainder
  ; second line

2024.3.2=2024-03-03 ! Refund
\tassets:cash\t\t$1,234.56
    income:other  -$1234.5600
2024-03-03
    ; header only
    * assets:fund  3 \"Fund 1\"
    equity  \"Fund 1\"-3
    ; last";

/// Collects a whole journal, including any late errors.
fn read(bytes: &[u8]) -> Result<Vec<Record>, Error> {
    Reader::new(bytes).records().collect()
}

/// Serialises owned records through the public sink interface.
fn write(records: &[Record]) -> Vec<u8> {
    let mut writer = Writer::new(Vec::new());
    for record in records {
        writer.write_record(record).expect("valid record");
    }
    writer.finish().expect("flush")
}

/// Selects transactions without relying on the layout of a printed journal.
fn transactions(records: &[Record]) -> Vec<&Transaction> {
    records
        .iter()
        .filter_map(|record| match record {
            Record::Transaction(tx) => Some(tx),
            _ => None,
        })
        .collect()
}

/// Decodes fields, preserves omissions and comments, and resumes iteration.
#[test]
fn journal_round_trip() {
    let input = JOURNAL.replace('\n', "\r\n");
    let mut reader = Reader::new(input.as_bytes());
    let mut records = vec![reader.records().next().expect("record").expect("comment")];
    records.extend(
        reader
            .records()
            .collect::<Result<Vec<_>, _>>()
            .expect("valid input"),
    );
    assert!(
        records[..3]
            == [
                Record::Comment("# sample".into()),
                Record::Blank,
                Record::Comment("; before".into())
            ]
    );
    let txs = transactions(&records);
    assert_eq!(txs.len(), 3);
    let first = txs[0];
    assert!(first.date == date(2024, 2, 29));
    assert!(first.secondary_date == Some(SecondaryDate::MonthDay { month: 3, day: 1 }));
    assert!(first.status == Status::Cleared && first.code.as_deref() == Some("00042"));
    assert!(first.payee() == "Example Market" && first.note() == "team lunch");
    assert!(first.comments.inline.as_deref() == Some("project: demo"));
    assert!(first.comments.continuation == ["receipt"]);
    let [bank, food, fees] = first.postings.as_slice() else {
        panic!("expected split")
    };
    assert!(bank.status == Status::Pending && bank.account == "assets:Example Bank");
    assert!(bank.comments.inline.as_deref() == Some("cleared"));
    assert!(food.status == Status::Unmarked && fees.amount.is_none());
    assert!(fees.comments.inline.as_deref() == Some("remainder"));
    assert!(fees.comments.continuation == ["second line"]);
    assert!(txs[1].secondary_date == Some(SecondaryDate::Full(date(2024, 3, 3))));
    assert!(txs[1].payee() == "Refund" && txs[1].note() == "Refund");
    assert!(txs[2].comments.inline.is_none() && txs[2].comments.continuation == ["header only"]);
    assert!(txs[2].postings[1].comments.continuation == ["last"]);
    let bytes = write(&records);
    assert!(read(&bytes).expect("reparse") == records);
    assert!(bytes.ends_with(b"\n") && !bytes.contains(&b'\r'));
}

/// Constructs transactions without first parsing journal data.
#[test]
fn standalone_output() {
    let amount = Amount::with_commodity(Decimal::new(-250, 2), "Index 2").expect("symbol");
    let tx = Transaction::new(
        date(2025, 1, 2),
        "| adjustment",
        vec![
            Posting::new("assets:broker"),
            Posting::with_amount("equity", amount),
        ],
    );
    assert!(tx.payee().is_empty() && tx.note() == "adjustment");
    let bytes = write(&[Record::Transaction(tx)]);
    assert!(
        bytes == b"2025-01-02 | adjustment\n    assets:broker\n    equity  -2.50 \"Index 2\"\n"
    );
    assert!(write(&[]).is_empty());
    assert!(read(b"").expect("empty journal").is_empty());
}

/// Checks exact scale and commodity identity separately from literal fidelity.
#[test]
fn native_amount_notation() {
    for (literal, mantissa, scale, commodity) in [
        ("-$1,200.20", -120020, 2, Some("$")),
        ("\u{20ac}- 1.234,50", -123450, 2, Some("\u{20ac}")),
        ("+ CHF 1 234.00", 123400, 2, Some("CHF")),
        ("1,000", 1000, 3, None),
        ("0,00", 0, 2, None),
        ("1.000.000", 1000000, 0, None),
        (".125GBP", 125, 3, Some("GBP")),
        ("-1. EUR", -1, 0, Some("EUR")),
        ("\"Fund 1\"-5", -5, 0, Some("Fund 1")),
        ("1 \"A-B\"", 1, 0, Some("A-B")),
        ("0.0000000000000000000000000001", 1, 28, None),
    ] {
        let amount: Amount = literal.parse().expect("valid amount");
        assert!(amount.quantity().mantissa() == mantissa && amount.quantity().scale() == scale);
        assert!(amount.commodity() == commodity && amount.to_string() == literal);
    }
    let padded = format!("{}1.25", "0".repeat(65536));
    assert!(padded.parse::<Amount>().expect("padding").quantity() == Decimal::new(125, 2));
    assert!(
        Amount::from(Decimal::MAX)
            .as_str()
            .parse::<Amount>()
            .is_ok()
    );
}

/// Balances across scales without losing a tiny residual next to a large sum.
#[test]
fn exact_per_commodity_balance() {
    let source = format!(
        "2025-01-01\n  a  {}\n  b  0.0000000000000000000000000001\n  c  -{}\n",
        Decimal::MAX,
        Decimal::MAX
    );
    assert!(read(source.as_bytes()).is_err());
    let balanced = format!(
        "{source}  d  -0.0000000000000000000000000001\n  e  0.9 USD\n  f  0.10 USD\n  g  -1 \"USD\"\n"
    );
    assert!(read(balanced.as_bytes()).is_ok());
    assert!(read(b"2025-01-01\n  a  1 EUR\n  b  -1 USD").is_err());
}

/// Unsupported amounts never degrade into bare values or missing amounts.
#[test]
fn rejects_unsupported_amount_syntax_and_precision() {
    for literal in [
        "79228162514264337593543950336",
        "0.00000000000000000000000000001",
        "7922816251426433759354395033.56",
        "1,20.00",
        "1.2.3",
        "1 20",
        ",5",
        "EUR,5",
        ".",
        "--1",
        "-$-1",
        "$1 USD",
        "1E-2",
        "1e3",
        "1.0x2",
        "USD",
        "\"missing 1",
        "\"\"1",
        "1 \"A;B\"",
        "1 \"A\nB\"",
        "1 @ $2",
        "1 @@ $2",
        "1 = 10",
        "= 10",
        "1 USD + 2 USD",
        "(1 + 2)",
        "1 {2}",
        "1 [2024/01/01]",
        "1 USD, 2 GBP",
        "1 # text",
    ] {
        assert!(literal.parse::<Amount>().is_err());
        let source = format!("2025-01-02\n  a  {literal}\n  b\n");
        assert!(matches!(
            read(source.as_bytes()),
            Err(Error::Invalid { line: 2, .. })
        ));
    }
}

/// Rejects whole unsupported records, invalid structure, and date overrides.
#[test]
fn rejects_unsupported_journal_entries() {
    for header in [
        "include other.journal",
        "!include other.journal",
        "comment\nend comment",
        "Y 2020",
        "D $1.00",
        "commodity EUR",
        "account assets",
        "decimal-mark ,",
        "alias a=b",
        "P 2024-01-01 A 1 EUR",
        "~ monthly",
        "= expenses",
        "  orphan  10",
        "  ; orphan",
        "2023-02-29",
        "1/12",
        "2025-1/02",
        "2025-02-01=2/29",
        "2025-01-01 (open",
    ] {
        let source = format!("{header}\n  a  1\n  b\n");
        assert!(matches!(
            read(source.as_bytes()),
            Err(Error::Invalid { line: 1, .. })
        ));
    }
    for source in [
        "2025-01-01\n  a  1",
        "2025-01-01\n  a\n  b",
        "2025-01-01\n  a  1\n  b  -2",
    ] {
        assert!(matches!(
            read(source.as_bytes()),
            Err(Error::Invalid { .. })
        ));
    }
    for line in [
        "(a)  1",
        "[a]  1",
        "a::b  1",
        "a:  1",
        "a ; text",
        "!  ",
        "a\t1",
        "# comment",
        "a  1 ; date:2025-03-04",
        "a  1 ; :date:2025-03-04",
        "a  1\n   ; date2:1/1",
        "a  1 ; x[1/2=1/3]",
    ] {
        let source = format!("2025-01-02\n  {line}\n  b  -1\n");
        assert!(matches!(
            read(source.as_bytes()),
            Err(Error::Invalid { line: 2 | 3, .. })
        ));
    }
    assert!(read(b"; \xff\n").is_err());
    assert!(read(b"# text\rhidden\n").is_err());
}

/// Errors contain no source text and terminate even a fresh iterator.
#[test]
fn located_fatal_error() {
    let mut reader = Reader::new(&b"2024/1/1\n  a  1\n  b\ninclude private-marker\n# later\n"[..]);
    assert!(matches!(
        reader.records().next(),
        Some(Ok(Record::Transaction(_)))
    ));
    let Some(Err(error)) = reader.records().next() else {
        panic!("expected error")
    };
    assert!(matches!(error, Error::Invalid { line: 4, .. }));
    assert!(!format!("{error} {error:?}").contains("private-marker"));
    assert!(reader.records().next().is_none());
}

/// A bad field at the end cannot send even a prefix to the buffered sink.
#[test]
fn writer_rejects_reinterpretation_and_injection() {
    let valid = Transaction::new(
        date(2025, 1, 2),
        "example",
        vec![
            Posting::with_amount("a", Decimal::ONE.into()),
            Posting::new("b"),
        ],
    );
    let mut writer = Writer::new(Vec::new());
    writer.write_record(&Record::Blank).expect("first record");
    for description in [
        "* other",
        "(code)",
        "a;comment",
        "a\ninclude other",
        " leading",
    ] {
        let mut tx = valid.clone();
        tx.description = description.into();
        assert!(matches!(
            writer.write_record(&Record::Transaction(tx)),
            Err(Error::Invalid { line: 2, .. })
        ));
    }
    for account in ["b  9", "! b", "b\n  x", "[b]", "b;note"] {
        let mut tx = valid.clone();
        tx.postings[1].account = account.into();
        assert!(matches!(
            writer.write_record(&Record::Transaction(tx)),
            Err(Error::Invalid { line: 4, .. })
        ));
    }
    let mut tx = valid;
    tx.comments.inline = Some("x".repeat(65536));
    tx.postings[1]
        .comments
        .continuation
        .push("bad\rcomment".into());
    assert!(matches!(
        writer.write_record(&Record::Transaction(tx)),
        Err(Error::Invalid { line: 5, .. })
    ));
    assert!(
        writer
            .write_record(&Record::Comment("# text\ninclude other".into()))
            .is_err()
    );
    assert!(writer.finish().expect("sink") == b"\n");
}

/// A broken stream for checking I/O sources.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::ConnectionReset.into())
    }
}

impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::TimedOut.into())
    }
}

/// Read, write and flush errors all retain the originating stream error.
#[test]
fn stream_failures() {
    let mut reader = Reader::new((&b"# ok\n"[..]).chain(Broken));
    assert!(matches!(reader.records().next(), Some(Ok(_))));
    let Some(Err(err)) = reader.records().next() else {
        panic!("failed read")
    };
    assert!(matches!(err, Error::Io { line: 2, .. }) && err.source().is_some());
    assert!(reader.records().next().is_none());
    let mut writer = Writer::new(Broken);
    let err = writer
        .write_record(&Record::Comment("#".repeat(65536)))
        .expect_err("failed write");
    assert!(matches!(err, Error::Io { source, .. } if source.kind() == io::ErrorKind::BrokenPipe));
    assert!(writer.finish().is_err());
    assert!(
        matches!(Writer::new(Broken).finish(), Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::TimedOut)
    );
}

/// Checks the writer through hledger's parser, balancer and journal printer.
/// Run with `nix shell nixpkgs#hledger -c cargo test -- --ignored`.
#[test]
#[ignore = "requires the hledger executable"]
fn hledger_interoperability() {
    let bytes = write(&read(JOURNAL.as_bytes()).expect("sample"));
    let mut child = Command::new("hledger")
        .args(["--no-conf", "-f", "-", "print", "--explicit"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start hledger");
    child
        .stdin
        .take()
        .expect("pipe")
        .write_all(&bytes)
        .expect("send journal");
    let output = child.wait_with_output().expect("read hledger output");
    assert!(output.status.success());
    let printed = read(&output.stdout).expect("parse hledger output");
    let txs = transactions(&printed);
    assert_eq!(txs.len(), 3);
    assert!(txs[0].code.as_deref() == Some("00042") && txs[0].status == Status::Cleared);
    assert!(txs[0].secondary_date == Some(SecondaryDate::Full(date(2024, 3, 1))));
    let fees = txs[0].postings[2].amount.as_ref().expect("inferred");
    assert!(fees.commodity() == Some("EUR") && fees.quantity() == Decimal::new(3406, 2));
    assert!(
        txs[2].postings[0]
            .amount
            .as_ref()
            .and_then(Amount::commodity)
            == Some("Fund 1")
    );
}
