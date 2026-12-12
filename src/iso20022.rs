//! Shared ISO 20022 values and additional fields retained during editing.

use std::io::{Read, Write};

use jiff::{civil::DateTime, tz::Offset};
use rust_decimal::Decimal;
use xml::{
    common::{is_whitespace_str, is_xml10_char},
    escape::escape_str_attribute,
};

use self::input::{Input, Token};
use crate::output::Output;

pub(crate) mod fields;
pub(crate) mod input;
pub(crate) mod time;
pub(crate) mod totals;

/// A time as reported by the bank. An absent offset does not mean UTC.
/// Use [`Self::local`] for the original calendar date and wall-clock time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timestamp {
    /// Wall-clock time as reported, without a UTC date shift.
    pub local: DateTime,
    /// UTC offset, if supplied. `Some(Offset::UTC)` means the time is in UTC.
    pub offset: Option<Offset>,
}

/// Parses unsigned XML decimals exactly, without exponents or separators.
pub(crate) fn decimal(text: &str) -> Result<Decimal, &'static str> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err("invalid decimal amount");
    }
    Decimal::from_str_exact(text).map_err(|_| "invalid decimal amount")
}

/// A read-only field from an ISO 20022 document. Leave it in place when editing
/// other fields to carry it through to the output.
///
/// Use [`Self::children`] to inspect a nested field. For example, to find
/// an address line in [`Party::address`](crate::camt::Party::address):
///
/// ```
/// use buchfink::camt::Party;
///
/// fn first_address_line(party: &Party) -> Option<&str> {
///     party.address.as_ref()?.children()
///         .find(|child| child.name() == "AdrLine")?
///         .text()
/// }
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Element(Box<Data>);

/// Contents behind a small handle for sparse optional fields.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Data {
    /// Local ISO name or qualified extension name.
    name: String,
    /// Unescaped values, including namespace bindings on extension payloads.
    attributes: Vec<(String, String)>,
    /// Ordered XML content.
    content: Vec<Node>,
}

/// Mixed content is possible in supplementary data.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Node {
    /// Decoded character data.
    Text(String),
    /// Nested markup.
    Child(Element),
}

impl Element {
    /// Returns the local name for an ISO field. Names in a bank extension
    /// may include a namespace prefix.
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// Looks up a decoded attribute by name.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.0
            .attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Iterates over immediate child elements in source order.
    pub fn children(&self) -> impl Iterator<Item = &Self> {
        self.0.content.iter().filter_map(|node| match node {
            Node::Child(child) => Some(child),
            Node::Text(_) => None,
        })
    }

    /// Returns untrimmed text, `Some("")` for an empty element, or `None` if
    /// there are children. This does not concatenate descendant text.
    pub fn text(&self) -> Option<&str> {
        match self.0.content.as_slice() {
            [Node::Text(text)] => Some(text),
            [] => Some(""),
            _ => None,
        }
    }

    /// Looks up a singleton, rejecting ambiguous repetitions.
    pub(crate) fn optional(&self, name: &str) -> Result<Option<&Self>, &'static str> {
        let mut fields = self.children().filter(|field| field.name() == name);
        let first = fields.next();
        if fields.next().is_some() {
            return Err("duplicate field");
        }
        Ok(first)
    }

    /// Requires exactly one field of the specified name.
    pub(crate) fn required(&self, name: &str) -> Result<&Self, &'static str> {
        self.optional(name)?.ok_or("missing field")
    }

    /// Reads a nonblank scalar with no attributes or nested fields.
    pub(crate) fn scalar(&self) -> Result<&str, &'static str> {
        self.check_attributes(0)?;
        self.text()
            .filter(|s| !s.trim().is_empty())
            .ok_or("expected nonempty text")
    }

    /// Creates a schema field without attributes or content.
    pub(super) fn new(name: &str) -> Self {
        Self(Box::new(Data {
            name: name.into(),
            attributes: Vec::new(),
            content: Vec::new(),
        }))
    }

    /// Creates a simple field, rejecting characters forbidden in XML 1.0.
    pub(super) fn simple(name: &str, text: String) -> Result<Self, &'static str> {
        if !text.chars().all(is_xml10_char) {
            return Err("invalid XML character");
        }
        let mut field = Self::new(name);
        field.0.content.push(Node::Text(text));
        Ok(field)
    }

    /// Attaches a validated currency code.
    pub(super) fn set_currency(&mut self, currency: &str) {
        self.0.attributes.push(("Ccy".into(), currency.into()));
    }

    /// Appends a nested field.
    pub(super) fn push(&mut self, child: Self) {
        self.0.content.push(Node::Child(child));
    }

    /// Checks the attribute set before projecting a modeled field.
    pub(super) fn check_attributes(&self, count: usize) -> Result<(), &'static str> {
        if self.0.attributes.len() != count {
            return Err("unexpected or missing attribute");
        }
        Ok(())
    }

    /// Rejects mixed content in a modeled sequence or choice.
    pub(super) fn check_container(&self) -> Result<(), &'static str> {
        self.check_attributes(0)?;
        if self
            .0
            .content
            .iter()
            .any(|node| matches!(node, Node::Text(text) if !is_whitespace_str(text)))
        {
            return Err("unexpected text in container");
        }
        Ok(())
    }

    /// Serializes an escaped subtree into a record buffer.
    pub(super) fn render(&self, out: &mut String) {
        out.push('<');
        out.push_str(self.name());
        for (name, value) in &self.0.attributes {
            out.push(' ');
            out.push_str(name);
            out.push_str("=\"");
            out.push_str(&escape_str_attribute(value).replace('\t', "&#x9;"));
            out.push('"');
        }
        out.push('>');
        self.render_contents(out);
        out.push_str("</");
        out.push_str(self.name());
        out.push('>');
    }

    /// Writes the body without closing an open report.
    pub(super) fn render_contents(&self, out: &mut String) {
        for node in &self.0.content {
            match node {
                Node::Text(text) => out.push_str(&escape_str_attribute(text)),
                Node::Child(child) => child.render(out),
            }
        }
    }
}

/// Failure shared by the internal XML reader and writer.
#[derive(Debug)]
pub(crate) enum Error {
    /// Malformed or unsupported XML.
    Invalid {
        /// Current record number.
        record: usize,
        /// Explanation independent of the input.
        reason: &'static str,
    },
    /// Transport failure.
    Io {
        /// Current record number.
        record: usize,
        /// Original error.
        source: std::io::Error,
    },
}

/// Generates a distinct, located error type for each message family.
macro_rules! format_error {
    ($format:literal) => {
        /// A read or write failure. Record numbers start at one; zero is the header.
        #[derive(Debug, thiserror::Error)]
        pub enum Error {
            /// Malformed or unsupported data, including document framing.
            #[error("invalid {} record {record}: {reason}", $format)]
            Invalid {
                /// Current or next expected record.
                record: usize,
                /// Explanation independent of the financial data.
                reason: &'static str,
            },
            /// Input or output failed.
            #[error("{} I/O failure at record {record}", $format)]
            Io {
                /// Current or next expected record.
                record: usize,
                /// Original transport failure.
                #[source]
                source: std::io::Error,
            },
        }

        impl From<$crate::iso20022::Error> for Error {
            fn from(error: $crate::iso20022::Error) -> Self {
                match error {
                    $crate::iso20022::Error::Invalid { record, reason } => {
                        Self::Invalid { record, reason }
                    }
                    $crate::iso20022::Error::Io { record, source } => Self::Io { record, source },
                }
            }
        }
    };
}
pub(crate) use format_error;

/// Reads the fields of a single payment message within its XML envelope.
pub(crate) struct MessageReader<R: Read>(Input<R>);

impl<R: Read> MessageReader<R> {
    /// Selects one supported namespace at the root and checks the message type.
    pub(crate) fn new(
        reader: R,
        namespaces: &'static [&'static str],
        message: &'static str,
    ) -> Result<Self, Error> {
        let limit = if message == "CstmrDrctDbtInitn" {
            250_000
        } else {
            500_000
        };
        let mut input = Input::new(reader, namespaces, Some(limit));
        input.open("Document")?;
        input.open(message)?;
        Ok(Self(input))
    }

    /// Returns the namespace selected at the document root.
    pub(crate) fn namespace(&self) -> &'static str {
        self.0.namespace()
    }

    /// Reads one group, or verifies both closing tags and the end of input.
    pub(crate) fn next_field(&mut self, record: usize) -> Result<Option<Element>, Error> {
        self.0.record = record;
        match self.0.tag()? {
            Token::Open(field) => self.0.tree(field).map(Some),
            Token::Close
                if matches!(self.0.tag()?, Token::Close) && matches!(self.0.tag()?, Token::Eof) =>
            {
                Ok(None)
            }
            _ => Err(self.0.invalid("expected end of document")),
        }
    }
}

/// Buffered payment message with an open document envelope.
pub(crate) struct MessageWriter<W: Write> {
    /// Output retired on the first I/O error.
    output: Output<W>,
    /// Schema name of the message inside `Document`.
    message: &'static str,
}

impl<W: Write> MessageWriter<W> {
    /// Opens a document only after all header fields have been validated.
    pub(crate) fn new(
        sink: W,
        namespace: &'static str,
        message: &'static str,
        header: &[Element],
    ) -> Result<Self, Error> {
        let mut output = Output::new(sink);
        let mut buf = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><Document xmlns="{namespace}"><{message}>"#
        );
        for field in header {
            field.render(&mut buf);
        }
        output
            .write_all(buf.as_bytes())
            .map_err(|source| Error::Io { record: 0, source })?;
        Ok(Self { output, message })
    }

    /// Encodes one complete validated group before appending it to the message.
    pub(crate) fn write(&mut self, record: usize, field: &Element) -> Result<(), Error> {
        let mut buf = String::new();
        field.render(&mut buf);
        self.output
            .write_all(buf.as_bytes())
            .map_err(|source| Error::Io { record, source })
    }

    /// Closes the message and flushes the underlying sink.
    pub(crate) fn finish(mut self, record: usize) -> Result<W, Error> {
        let io = |source| Error::Io { record, source };
        self.output
            .write_all(format!("</{}></Document>", self.message).as_bytes())
            .map_err(io)?;
        self.output.finish().map_err(io)
    }
}
