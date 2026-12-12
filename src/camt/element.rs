//! Inspect additional bank data that has no dedicated Rust type.

use std::io::{self, BufReader, Read};

use xml::{
    EventReader, ParserConfig,
    common::{XmlVersion, is_whitespace_str, is_xml10_char},
    escape::escape_str_attribute,
    reader::XmlEvent,
};

use super::{Error, NAMESPACE};

/// A read-only field from a CAMT document. Leave it in place when editing
/// other fields to carry it through to the output.
///
/// Use [`Self::children`] to inspect a nested field. For example, to find
/// an address line in [`Party::address`](super::Party::address):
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
    /// Local CAMT name or qualified extension name.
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
    /// Returns the local name for a CAMT field. Names in a bank extension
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

/// The XML parser clones I/O errors, losing their source. Keep the original.
struct Source<R> {
    /// Underlying transport.
    reader: R,
    /// First fatal I/O error.
    failure: Option<io::Error>,
}

impl<R: Read> Read for Source<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.reader.read(buf) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let kind = error.kind();
                    self.failure = Some(error);
                    return Err(kind.into());
                }
                ok => return ok,
            }
        }
    }
}

/// Pull parser with a record location for both XML and semantic errors.
pub(super) struct Input<R: Read> {
    /// Parser and owned read buffer.
    xml: EventReader<BufReader<Source<R>>>,
    /// Record currently being read.
    pub(super) record: usize,
}

/// A structural event outside a retained subtree.
pub(super) enum Token {
    /// Start tag with resolved namespace and decoded attributes.
    Open(Element),
    /// End tag checked by the XML parser against the open element.
    Close,
    /// End of a well-formed document.
    Eof,
}

impl<R: Read> Input<R> {
    /// Configures a single XML 1.0 document without entity expansion.
    pub(super) fn new(reader: R) -> Self {
        let config = ParserConfig::new()
            .allow_multiple_root_elements(false)
            .max_entity_expansion_depth(0)
            .max_entity_expansion_length(0)
            .max_attributes(64)
            .max_name_length(512)
            .max_attribute_length(65536)
            .max_data_length(8 * 1024 * 1024)
            .cdata_to_characters(true)
            .whitespace_to_characters(true);
        let source = Source {
            reader,
            failure: None,
        };
        Self {
            xml: config.create_reader(BufReader::new(source)),
            record: 0,
        }
    }

    /// Attaches the current record location without exposing input text.
    pub(super) fn invalid(&self, reason: &'static str) -> Error {
        Error::Invalid {
            record: self.record,
            reason,
        }
    }

    /// Filters document metadata and rejects active XML constructs.
    fn event(&mut self) -> Result<XmlEvent, Error> {
        loop {
            match self.xml.next() {
                Ok(XmlEvent::StartDocument {
                    version: XmlVersion::Version10,
                    ..
                }) => continue,
                Ok(XmlEvent::Doctype { .. }) => return Err(self.invalid("DTDs are forbidden")),
                Ok(XmlEvent::ProcessingInstruction { .. } | XmlEvent::StartDocument { .. }) => {
                    return Err(self.invalid("unsupported XML instruction or version"));
                }
                Ok(event) => return Ok(event),
                Err(_) => {
                    if let Some(source) = self.xml.source_mut().get_mut().failure.take() {
                        return Err(Error::Io {
                            record: self.record,
                            source,
                        });
                    }
                    return Err(self.invalid("malformed XML"));
                }
            }
        }
    }

    /// Resolves schema names and retains bindings within `Envlp` wildcards.
    fn start(&self, event: XmlEvent, extension: bool) -> Result<Element, Error> {
        let XmlEvent::StartElement {
            name,
            attributes,
            namespace,
        } = event
        else {
            return Err(self.invalid("expected element"));
        };
        if name.namespace.as_deref() == Some("http://www.w3.org/2001/XInclude") {
            return Err(self.invalid("XInclude is forbidden"));
        }
        let mut field = if extension {
            let mut field = Element::new(&name.borrow().to_repr());
            for (prefix, uri) in namespace.iter() {
                let key = match prefix {
                    "xml" | "xmlns" => continue,
                    "" => "xmlns".to_owned(),
                    _ => format!("xmlns:{prefix}"),
                };
                field.0.attributes.push((key, uri.into()));
            }
            field
        } else {
            if name.namespace.as_deref() != Some(NAMESPACE) {
                return Err(self.invalid("wrong camt.052 namespace"));
            }
            Element::new(&name.local_name)
        };
        for attr in attributes {
            if (!extension && attr.name.namespace.is_some())
                || matches!(
                    attr.name.local_name.as_str(),
                    "schemaLocation" | "noNamespaceSchemaLocation"
                )
            {
                return Err(self.invalid("unsupported qualified attribute or schema reference"));
            }
            field
                .0
                .attributes
                .push((attr.name.borrow().to_repr(), attr.value));
        }
        Ok(field)
    }

    /// Reads the next structural event, ignoring indentation only.
    pub(super) fn tag(&mut self) -> Result<Token, Error> {
        loop {
            match self.event()? {
                event @ XmlEvent::StartElement { .. } => {
                    return self.start(event, false).map(Token::Open);
                }
                XmlEvent::EndElement { .. } => return Ok(Token::Close),
                XmlEvent::EndDocument => return Ok(Token::Eof),
                XmlEvent::Characters(text) if is_whitespace_str(&text) => continue,
                _ => return Err(self.invalid("unexpected XML content")),
            }
        }
    }

    /// Checks an envelope start tag.
    pub(super) fn open(&mut self, name: &str) -> Result<Element, Error> {
        match self.tag()? {
            Token::Open(field) if field.name() == name => {
                field
                    .check_attributes(0)
                    .map_err(|reason| self.invalid(reason))?;
                Ok(field)
            }
            _ => Err(self.invalid("missing or unexpected envelope field")),
        }
    }

    /// Finishes a subtree without consuming the next start tag.
    pub(super) fn tree(&mut self, root: Element) -> Result<Element, Error> {
        self.subtree(root, 0, false)
    }

    /// Bounds recursion independently of document and report length.
    fn subtree(
        &mut self,
        mut root: Element,
        depth: usize,
        extension: bool,
    ) -> Result<Element, Error> {
        if depth >= 64 {
            return Err(self.invalid("excessive XML depth"));
        }
        let extension = extension || root.name() == "Envlp";
        loop {
            match self.event()? {
                event @ XmlEvent::StartElement { .. } => {
                    let field = self.start(event, extension)?;
                    root.push(self.subtree(field, depth + 1, extension)?);
                }
                XmlEvent::EndElement { .. } => return Ok(root),
                XmlEvent::Characters(text) => match root.0.content.last_mut() {
                    Some(Node::Text(previous)) => previous.push_str(&text),
                    _ => root.0.content.push(Node::Text(text)),
                },
                _ => return Err(self.invalid("unexpected XML content")),
            }
        }
    }
}
