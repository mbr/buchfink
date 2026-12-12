//! Pull parser for namespace-checked, bounded ISO 20022 fields.

use std::io::{self, BufReader, Read};

use xml::{
    EventReader, ParserConfig,
    common::{XmlVersion, is_whitespace_str},
    reader::XmlEvent,
};

use super::{Element, Error, Node};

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
pub(crate) struct Input<R: Read> {
    /// Namespace candidates until the document root selects one.
    namespaces: &'static [&'static str],
    /// Exact namespace of every modeled element.
    namespace: Option<&'static str>,
    /// Remaining structural budget for a payment file, if bounded.
    budget: Option<usize>,
    /// Parser and owned read buffer.
    xml: EventReader<BufReader<Source<R>>>,
    /// Record currently being read.
    pub(crate) record: usize,
}

/// A structural event outside a retained subtree.
pub(crate) enum Token {
    /// Start tag with resolved namespace and decoded attributes.
    Open(Element),
    /// End tag checked by the XML parser against the open element.
    Close,
    /// End of a well-formed document.
    Eof,
}

impl<R: Read> Input<R> {
    /// Configures a single XML 1.0 document without entity expansion.
    pub(crate) fn new(
        reader: R,
        namespaces: &'static [&'static str],
        budget: Option<usize>,
    ) -> Self {
        let payment = budget.is_some();
        let config = ParserConfig::new()
            .ignore_comments(!payment)
            .coalesce_characters(!payment)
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
            namespaces,
            namespace: None,
            budget,
            xml: config.create_reader(BufReader::new(source)),
            record: 0,
        }
    }

    /// Returns the selected namespace after opening the root element.
    pub(super) fn namespace(&self) -> &'static str {
        self.namespace.expect("document root already checked")
    }

    /// Attaches the current record location without exposing input text.
    pub(crate) fn invalid(&self, reason: &'static str) -> Error {
        Error::Invalid {
            record: self.record,
            reason,
        }
    }

    /// Filters document metadata and rejects active XML constructs.
    fn event(&mut self) -> Result<XmlEvent, Error> {
        loop {
            if let Some(budget) = self.budget.as_mut() {
                if *budget == 0 {
                    return Err(self.invalid("payment document exceeds XML event limit"));
                }
                *budget -= 1;
            }
            match self.xml.next() {
                Ok(XmlEvent::StartDocument {
                    version: XmlVersion::Version10,
                    encoding,
                    ..
                }) if self.budget.is_none() || encoding.eq_ignore_ascii_case("UTF-8") => continue,
                Ok(XmlEvent::Comment(_)) => continue,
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
    fn start(&mut self, event: XmlEvent, extension: bool) -> Result<Element, Error> {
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
        let root = self.namespace.is_none();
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
            if self.namespace.is_none() {
                self.namespace = self
                    .namespaces
                    .iter()
                    .copied()
                    .find(|ns| Some(*ns) == name.namespace.as_deref());
            }
            if self.namespace.is_none() || self.namespace != name.namespace.as_deref() {
                return Err(self.invalid("unexpected ISO 20022 namespace"));
            }
            Element::new(&name.local_name)
        };
        for attr in attributes {
            // Some payment files identify a local schema file. Never load
            // or reproduce this hint; only the namespace selects the layout.
            if root
                && self.budget.is_some()
                && attr.name.namespace.as_deref()
                    == Some("http://www.w3.org/2001/XMLSchema-instance")
                && attr.name.local_name == "schemaLocation"
            {
                continue;
            }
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
    pub(crate) fn tag(&mut self) -> Result<Token, Error> {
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
    pub(crate) fn open(&mut self, name: &str) -> Result<Element, Error> {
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
    pub(crate) fn tree(&mut self, root: Element) -> Result<Element, Error> {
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
        let extension = extension || (self.budget.is_none() && root.name() == "Envlp");
        loop {
            match self.event()? {
                event @ XmlEvent::StartElement { .. } => {
                    let field = self.start(event, extension)?;
                    root.push(self.subtree(field, depth + 1, extension)?);
                }
                XmlEvent::EndElement { .. } => return Ok(root),
                XmlEvent::Characters(text) => match root.0.content.last_mut() {
                    Some(Node::Text(previous))
                        if self.budget.is_some()
                            && !(is_whitespace_str(previous) && is_whitespace_str(&text)) =>
                    {
                        return Err(self.invalid("split payment field"));
                    }
                    Some(Node::Text(previous)) => previous.push_str(&text),
                    _ => root.0.content.push(Node::Text(text)),
                },
                _ => return Err(self.invalid("unexpected XML content")),
            }
        }
    }
}
