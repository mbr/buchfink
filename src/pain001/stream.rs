//! Message framing, group cardinality and error locations.

use std::io::{Read, Write};

use super::{Error, Header, Reader, Record, Version, Writer, fields::Value};
use crate::iso20022::{Element, MessageReader, MessageWriter, totals::Progress};

/// Name of the message inside the document envelope.
const MESSAGE: &str = "CstmrCdtTrfInitn";
/// Supported namespaces for both the envelope and all nested fields.
const NAMESPACES: &[&str] = &[Version::V03.namespace(), Version::V09.namespace()];

impl<R: Read> Reader<R> {
    /// Opens a document and reads its group header.
    pub fn new(reader: R) -> Result<Self, Error> {
        let mut input = MessageReader::new(reader, NAMESPACES, MESSAGE)?;
        let invalid = |reason| Error::Invalid { record: 0, reason };
        let version = input
            .namespace()
            .parse()
            .map_err(|()| invalid("unsupported version"))?;
        let field = input
            .next_field(0)?
            .filter(|x| x.name() == "GrpHdr")
            .ok_or_else(|| invalid("missing group header"))?;
        let header = Header::decode(&field, version).map_err(invalid)?;
        Ok(Self {
            input,
            progress: Some(Progress::new(header.transaction_count, header.control_sum)?),
            header,
            version,
        })
    }

    /// Returns the layout selected by the document namespace.
    pub fn version(&self) -> Version {
        self.version
    }

    /// Returns the common header without advancing the reader.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Reads the remaining groups. A failure ends iteration permanently.
    pub fn records(&mut self) -> impl Iterator<Item = Result<Record, Error>> {
        std::iter::from_fn(|| {
            let progress = self.progress.take()?;
            self.read_group(progress).transpose()
        })
    }

    /// Distinguishes a checked trailer from a missing first payment group.
    fn read_group(&mut self, progress: Progress) -> Result<Option<Record>, Error> {
        let Some(field) = self.input.next_field(progress.next)? else {
            progress.finish()?;
            return Ok(None);
        };
        if field.name() != "PmtInf" {
            return Err(progress.invalid("expected payment information").into());
        }
        let group =
            Record::decode(&field, self.version).map_err(|reason| progress.invalid(reason))?;
        self.progress = Some(progress.advance(
            group.transaction_count,
            group.control_sum,
            group.transactions.iter().map(|t| t.amount.value),
        )?);
        Ok(Some(group))
    }
}

impl Header {
    /// Builds the validated `GrpHdr` subtree for layout-specific inspection.
    pub fn to_element(&self, version: Version) -> Result<Element, &'static str> {
        self.encode("GrpHdr", version)
    }
}

impl Record {
    /// Builds the validated `PmtInf` subtree, including all retained fields.
    pub fn to_element(&self, version: Version) -> Result<Element, &'static str> {
        self.encode("PmtInf", version)
    }
}

impl<W: Write> Writer<W> {
    /// Validates the header and starts a document with the specified layout.
    pub fn new(sink: W, version: Version, header: &Header) -> Result<Self, Error> {
        let progress = Progress::new(header.transaction_count, header.control_sum)?;
        let field = header
            .to_element(version)
            .map_err(|reason| Error::Invalid { record: 0, reason })?;
        let output = MessageWriter::new(sink, version.namespace(), MESSAGE, &[field])?;
        Ok(Self {
            output,
            version,
            progress,
        })
    }

    /// Validates one complete group before writing any part of it.
    pub fn write_record(&mut self, group: &Record) -> Result<(), Error> {
        let record = self.progress.next;
        let field = group
            .to_element(self.version)
            .map_err(|reason| Error::Invalid { record, reason })?;
        let progress = self.progress.advance(
            group.transaction_count,
            group.control_sum,
            group.transactions.iter().map(|t| t.amount.value),
        )?;
        self.output.write(record, &field)?;
        self.progress = progress;
        Ok(())
    }

    /// Closes a nonempty document, flushes it and returns the sink.
    pub fn finish(self) -> Result<W, Error> {
        self.progress.finish()?;
        Ok(self.output.finish(self.progress.next)?)
    }
}
