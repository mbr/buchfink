//! Recover complete CAMT files without rewriting the bank's XML.
//!
//! Use [`documents`] to archive fragments or concatenated files. It checks the
//! envelope, not the contents of reports or statements. Use [`super::Reader`]
//! for typed `camt.052.001.08` entries.

use std::{fmt, str::FromStr};

use xml::{ParserConfig, reader::XmlEvent};

use super::Error;

/// A two-digit account report or statement version for lossless framing.
/// Parsing a namespace does not imply support for decoding its entries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Namespace {
    /// Bank-to-customer account report (`camt.052.001`).
    Report(u8),
    /// Bank-to-customer statement (`camt.053.001`).
    Statement(u8),
}

impl FromStr for Namespace {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (prefix, version) = value.rsplit_once('.').ok_or(())?;
        if version.len() != 2 || !version.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        let version = version.parse().map_err(|_| ())?;
        match prefix {
            "urn:iso:std:iso:20022:tech:xsd:camt.052.001" => Ok(Self::Report(version)),
            "urn:iso:std:iso:20022:tech:xsd:camt.053.001" => Ok(Self::Statement(version)),
            _ => Err(()),
        }
    }
}

impl fmt::Display for Namespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Report(n) => write!(f, "urn:iso:std:iso:20022:tech:xsd:camt.052.001.{n:02}"),
            Self::Statement(n) => write!(f, "urn:iso:std:iso:20022:tech:xsd:camt.053.001.{n:02}"),
        }
    }
}

/// Bounds the aggregate payload before parsing or duplicating any documents.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// Bounds iteration even when a response consists of empty fields.
const MAX_FIELDS: usize = 65_536;
/// Bounds per-document allocations across a response.
const MAX_DOCUMENTS: usize = 4096;
/// Reports a framing failure without including financial data.
const INVALID_XML: &str = "invalid CAMT XML";

/// Original XML and the account numbers available for a routing cross-check.
pub struct Document {
    /// Original bytes, including any declaration and whitespace.
    pub bytes: Vec<u8>,
    /// Every explicit report or statement account IBAN, in source order.
    /// This excludes counterparties and omits accounts identified otherwise.
    /// An empty list does not establish which account the file belongs to.
    pub ibans: Vec<String>,
}

/// Returns complete UTF-8 documents in order, preserving every input byte.
/// Pass fragments in their original order with the expected namespace.
/// An empty iterator gives no documents. Invalid input returns an error
/// instead of a partial result. Record numbers count documents, not entries.
///
/// This buffers up to 32 MiB, 65,536 fragments and 4,096 documents. DTDs
/// are forbidden. Between bare roots the first fragment boundary outside
/// markup separates files. Otherwise whitespace and comments stay with the
/// preceding root. A BOM or XML declaration starts a new document.
///
/// ```
/// use buchfink::camt::raw::{Namespace, documents};
/// # let data = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/camt.xml"));
/// let files = documents(data.chunks(512), Namespace::Report(8))?;
/// assert_eq!(files[0].bytes, data.as_slice());
/// # Ok::<(), buchfink::camt::Error>(())
/// ```
pub fn documents(
    fields: impl IntoIterator<Item = impl AsRef<[u8]>>,
    namespace: Namespace,
) -> Result<Vec<Document>, Error> {
    let invalid = |reason| Error::Invalid { record: 0, reason };
    let descriptor = namespace.to_string();
    if descriptor.parse() != Ok(namespace) {
        return Err(invalid("invalid CAMT version"));
    }
    let mut bytes = Vec::new();
    let mut field_ends = Vec::new();
    for (index, field) in fields.into_iter().enumerate() {
        let field = field.as_ref();
        if index >= MAX_FIELDS || field.len() > MAX_BYTES - bytes.len() {
            return Err(invalid("CAMT batch exceeds framing limit"));
        }
        bytes.extend_from_slice(field);
        field_ends.push(bytes.len());
    }
    if !field_ends.is_empty() && bytes.is_empty() {
        return Err(invalid(INVALID_XML));
    }
    let mut rest = std::str::from_utf8(&bytes).map_err(|_| invalid(INVALID_XML))?;
    let mut reports = Vec::new();
    while !rest.is_empty() {
        let record = reports.len() + 1;
        let invalid = |reason| Error::Invalid { record, reason };
        if record > MAX_DOCUMENTS {
            return Err(invalid("too many CAMT documents"));
        }
        let length = frame_len(rest, bytes.len() - rest.len(), &field_ends).map_err(invalid)?;
        let (report, tail) = rest.split_at(length);
        let ibans = validate(report, namespace, &descriptor).map_err(invalid)?;
        reports.push(Document {
            bytes: report.as_bytes().to_vec(),
            ibans,
        });
        rest = tail;
    }
    Ok(reports)
}

/// Recognizes XML whitespace rather than the larger Unicode whitespace class.
fn space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// Skips one delimited markup token without interpreting its contents.
fn after<'a>(body: &'a str, terminator: &str) -> Result<&'a str, &'static str> {
    body.split_once(terminator)
        .map(|(_, rest)| rest)
        .ok_or(INVALID_XML)
}

/// Finds a tag's closing delimiter and bounds attribute duplicate checks.
fn tag_len(tag: &str) -> Result<usize, &'static str> {
    let mut quote = None;
    let mut attributes = 0;
    for (index, byte) in tag.bytes().enumerate() {
        match (quote, byte) {
            (None, b'>') => return Ok(index + 1),
            (None, b'\'' | b'"') => quote = Some(byte),
            (Some(q), b) if q == b => quote = None,
            (None, b'=') => {
                attributes += 1;
                if attributes > 64 {
                    return Err("too many attributes on CAMT element");
                }
            }
            _ => {}
        }
    }
    Err(INVALID_XML)
}

/// Consumes one quoted declaration attribute, including its leading space.
fn pseudo_attribute<'a>(input: &mut &'a str, name: &str) -> Option<&'a str> {
    let body = input
        .strip_prefix(space)?
        .trim_start_matches(space)
        .strip_prefix(name)?;
    let body = body
        .trim_start_matches(space)
        .strip_prefix('=')?
        .trim_start_matches(space);
    let quote = body.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let (value, rest) = body[1..].split_once(quote)?;
    *input = rest;
    Some(value)
}

/// Checks declaration values that the UTF-8 XML parser leaves uninterpreted.
fn declaration(mut body: &str) -> Result<(), &'static str> {
    if pseudo_attribute(&mut body, "version") != Some("1.0")
        || pseudo_attribute(&mut body, "encoding").is_some_and(|s| !s.eq_ignore_ascii_case("UTF-8"))
        || pseudo_attribute(&mut body, "standalone").is_some_and(|s| !matches!(s, "yes" | "no"))
        || !body.trim_matches(space).is_empty()
    {
        return Err("unsupported CAMT XML declaration");
    }
    Ok(())
}

/// Finds one root and its epilogue in a single forward scan. The XML parser
/// checks well-formedness once, on exactly the resulting slice.
fn frame_len(input: &str, offset: usize, field_ends: &[usize]) -> Result<usize, &'static str> {
    let mut rest = input.strip_prefix('\u{feff}').unwrap_or(input);
    let initial_len = rest.len();
    let mut depth = 0;
    let mut complete = false;
    let mut boundary = None;
    loop {
        if depth == 0 {
            let start = offset + input.len() - rest.len();
            rest = rest.trim_start_matches(space);
            if complete && boundary.is_none() {
                let i = field_ends.partition_point(|end| *end < start);
                if let Some(&end) = field_ends.get(i)
                    && end <= offset + input.len() - rest.len()
                {
                    boundary = Some(end - offset);
                }
            }
        } else {
            rest = &rest[rest.find('<').ok_or(INVALID_XML)?..];
        }
        if let Some(body) = rest.strip_prefix("<!--") {
            rest = after(body, "-->")?;
        } else if let Some(body) = rest.strip_prefix("<?") {
            let (pi, tail) = body.split_once("?>").ok_or(INVALID_XML)?;
            let target = pi.split(space).next().ok_or(INVALID_XML)?;
            if target.eq_ignore_ascii_case("xml") {
                if complete {
                    break;
                }
                if target != "xml" || rest.len() != initial_len {
                    return Err(INVALID_XML);
                }
                declaration(&pi[target.len()..])?;
            }
            rest = tail;
        } else if complete {
            if rest.starts_with('<')
                && let Some(boundary) = boundary
            {
                return Ok(boundary);
            }
            break;
        } else if let Some(body) = rest.strip_prefix("<![CDATA[") {
            if depth == 0 {
                return Err(INVALID_XML);
            }
            rest = after(body, "]]>")?;
        } else {
            if !rest.starts_with('<') || rest.starts_with("<!") {
                return Err(INVALID_XML);
            }
            let (tag, tail) = rest.split_at(tag_len(rest)?);
            if tag.starts_with("</") {
                if depth == 0 {
                    return Err(INVALID_XML);
                }
                depth -= 1;
            } else if !tag.ends_with("/>") {
                depth += 1;
                if depth > 128 {
                    return Err("CAMT XML exceeds nesting limit");
                }
            }
            complete = depth == 0;
            rest = tail;
        }
    }
    Ok(input.len() - rest.len())
}

/// Checks well-formedness and the envelope without decoding entry contents.
fn validate(
    report: &str,
    namespace: Namespace,
    descriptor: &str,
) -> Result<Vec<String>, &'static str> {
    let (message, record) = match namespace {
        Namespace::Report(_) => ("BkToCstmrAcctRpt", "Rpt"),
        Namespace::Statement(_) => ("BkToCstmrStmt", "Stmt"),
    };
    let xml = ParserConfig::new()
        .allow_multiple_root_elements(false)
        .max_entity_expansion_depth(0)
        .max_entity_expansion_length(0)
        .max_attributes(64)
        .create_reader(report.as_bytes());
    let mut depth = 0;
    let mut envelope = false;
    let mut found = false;
    let path = ["Document", message, record, "Acct", "Id", "IBAN"];
    let mut matched = 0;
    let mut ibans = Vec::new();
    let mut iban = String::new();
    for (i, event) in xml.into_iter().enumerate() {
        if i >= 500_000 {
            return Err("CAMT document exceeds XML event limit");
        }
        match event.map_err(|_| INVALID_XML)? {
            XmlEvent::StartElement { name, .. } => {
                let matches =
                    |s: &str| name.namespace.as_deref() == Some(descriptor) && name.local_name == s;
                match depth {
                    0 if !matches("Document") => return Err(INVALID_XML),
                    1 if envelope || !matches(message) => return Err(INVALID_XML),
                    1 => envelope = true,
                    2 if matches(record) => found = true,
                    _ => (),
                }
                if matched == path.len() {
                    return Err("nested IBAN content");
                }
                if depth == matched && matches(path[matched]) {
                    matched += 1;
                }
                depth += 1;
            }
            XmlEvent::Characters(text) | XmlEvent::Whitespace(text) | XmlEvent::CData(text)
                if matched == path.len() =>
            {
                iban.push_str(&text)
            }
            XmlEvent::EndElement { .. } => {
                if matched == path.len() {
                    ibans.push(std::mem::take(&mut iban));
                }
                depth -= 1;
                matched = matched.min(depth);
            }
            XmlEvent::Doctype { .. } => return Err(INVALID_XML),
            _ => (),
        }
    }
    if !found {
        return Err("missing CAMT report or statement");
    }
    Ok(ibans)
}

#[cfg(test)]
mod tests {
    use super::{MAX_FIELDS, Namespace, documents};

    /// Selects the synthetic report version.
    const REPORT: Namespace = Namespace::Report(8);

    /// Schema used by the synthetic reports.
    const NS: &str = "urn:iso:std:iso:20022:tech:xsd:camt.052.001.08";

    /// Builds a prefixed envelope around synthetic XML content.
    fn report(body: &str) -> String {
        format!(
            "<c:Document xmlns:c='{NS}'><c:BkToCstmrAcctRpt>{body}</c:BkToCstmrAcctRpt></c:Document>"
        )
    }

    /// Exercises lexical boundaries independently of transport boundaries.
    #[test]
    fn preserves_concatenated_documents_across_arbitrary_byte_boundaries() {
        let first = format!(
            "{}<!-- epilogue -->\r\n",
            report("<c:Rpt attr='>'><![CDATA[</c:Document>]]>\u{20ac}</c:Rpt>")
        );
        let second = format!(
            "\u{feff}<?xml version='1.0'?>\n{}",
            report("<?test x?><c:Rpt/>")
        );
        let joined = format!("{first}{second}");
        let expected = vec![first.into_bytes(), second.into_bytes()];
        for size in [1, 7, joined.len()] {
            assert_eq!(
                documents(joined.as_bytes().chunks(size), REPORT)
                    .expect("valid reports")
                    .into_iter()
                    .map(|d| d.bytes)
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    /// Keeps ambiguous prologue bytes with the field containing the next root.
    #[test]
    fn preserves_separately_framed_reports() {
        let fields = [
            format!("{}\n", report("<c:Rpt/>")).into_bytes(),
            format!(" \n<!--second-->{}", report("<c:Rpt/>")).into_bytes(),
        ];
        assert_eq!(
            documents(&fields, REPORT)
                .expect("valid reports")
                .into_iter()
                .map(|d| d.bytes)
                .collect::<Vec<_>>(),
            fields
        );
    }

    /// Collects only the statement accounts, not counterparties or foreign namesakes.
    #[test]
    fn isolates_statement_accounts() {
        let ns = Namespace::Statement(8);
        let account = |id| format!("<Acct><Id><IBAN>{id}</IBAN></Id></Acct>");
        let xml = format!(
            "<Document xmlns='{ns}'><BkToCstmrStmt><Stmt>{}<Ntry>{}</Ntry></Stmt><Stmt>{}</Stmt></BkToCstmrStmt></Document>",
            account("A"),
            account("X"),
            account("B")
        );
        let files = documents([&xml], ns).expect("statement");
        assert_eq!(files[0].ibans, ["A", "B"]);
        assert!(documents([&xml], REPORT).is_err());
    }

    /// Rejects the entire batch if any document is unusable.
    #[test]
    fn rejects_invalid_tail_without_returning_the_valid_prefix() {
        for tail in [
            report("<c:Rpt><a></b></c:Rpt>"),
            report("<Rpt/>"),
            format!(
                "<?xml version='1.0' encoding='UTF-16'?>{}",
                report("<c:Rpt/>")
            ),
            report("<c:Rpt/>").replace(NS, "other"),
            report("<c:Rpt/>").replace("BkToCstmrAcctRpt", "BkToCstmrStmt"),
            format!("<!DOCTYPE Document>{}", report("<c:Rpt/>")),
            "<unfinished>".into(),
            "junk".into(),
        ] {
            assert!(
                documents([report("<c:Rpt/>").into_bytes(), tail.into_bytes()], REPORT).is_err()
            );
        }
    }

    /// Caps both structural and transport overhead.
    #[test]
    fn bounds_fragment_count_and_depth() {
        let fields = std::iter::once(report("<c:Rpt/>").into_bytes())
            .chain(std::iter::repeat_with(Vec::new).take(MAX_FIELDS));
        assert!(documents(fields, REPORT).is_err());
        let nested = format!("<c:Rpt>{}{}</c:Rpt>", "<n>".repeat(128), "</n>".repeat(128));
        assert!(documents([report(&nested).into_bytes()], REPORT).is_err());
    }
}
