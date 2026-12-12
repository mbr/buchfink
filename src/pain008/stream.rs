//! Group-at-a-time I/O and consistency checks across payment groups.

use std::io::{Read, Write};

use super::{Error, Header, Reader, Record, Version, Writer, fields::Value};
use crate::iso20022::{MessageReader, MessageWriter, totals::Progress};

/// The message inside the document envelope.
const MESSAGE: &str = "CstmrDrctDbtInitn";

/// Exact namespace candidates for the shared XML reader.
const NAMESPACES: &[&str] = &[
    Version::V00102.namespace(),
    Version::V00108.namespace(),
    Version::V00202.namespace(),
    Version::V00302.namespace(),
    Version::V00204.namespace(),
];

impl<R: Read> Reader<R> {
    /// Reads the XML envelope and group header, leaving payment groups unread.
    pub fn new(reader: R) -> Result<Self, Error> {
        let mut input = MessageReader::new(reader, NAMESPACES, MESSAGE)?;
        let invalid = |reason| Error::Invalid { record: 0, reason };
        let version = input
            .namespace()
            .parse()
            .map_err(|_| invalid("unsupported version"))?;
        let field = input
            .next_field(0)?
            .filter(|f| f.name() == "GrpHdr")
            .ok_or_else(|| invalid("missing group header"))?;
        let header = Header::decode(&field, version).map_err(invalid)?;
        let progress = Some(Progress::new(header.transaction_count, header.control_sum)?);
        Ok(Self {
            input,
            version,
            header,
            progress,
        })
    }

    /// Returns the namespace selected at the document root.
    pub fn version(&self) -> Version {
        self.version
    }

    /// Returns the message-wide group header.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Reads remaining payment groups, stopping permanently after EOF or error.
    /// Consume to exhaustion to detect truncation or trailing XML.
    pub fn records(&mut self) -> impl Iterator<Item = Result<Record, Error>> + '_ {
        std::iter::from_fn(|| {
            let progress = self.progress.take()?;
            self.next_group(progress).transpose()
        })
    }

    /// Restores progress only after decoding a complete and consistent group.
    fn next_group(&mut self, progress: Progress) -> Result<Option<Record>, Error> {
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

impl<W: Write> Writer<W> {
    /// Validates the header before writing the open message envelope.
    pub fn new(sink: W, version: Version, header: &Header) -> Result<Self, Error> {
        let progress = Progress::new(header.transaction_count, header.control_sum)?;
        let field = header
            .encode("GrpHdr", version)
            .map_err(|reason| Error::Invalid { record: 0, reason })?;
        let output = MessageWriter::new(sink, version.namespace(), MESSAGE, &[field])?;
        Ok(Self {
            output,
            version,
            progress,
        })
    }

    /// Appends a complete payment group. Validation failures leave the writer
    /// unchanged so the caller can correct and retry the group.
    pub fn write_record(&mut self, record: &Record) -> Result<(), Error> {
        let field = record
            .encode("PmtInf", self.version)
            .map_err(|reason| self.progress.invalid(reason))?;
        let progress = self.progress.advance(
            record.transaction_count,
            record.control_sum,
            record.transactions.iter().map(|t| t.amount.value),
        )?;
        self.output.write(self.progress.next, &field)?;
        self.progress = progress;
        Ok(())
    }

    /// Checks completeness, closes and flushes the message and returns the sink.
    pub fn finish(self) -> Result<W, Error> {
        self.progress.finish()?;
        Ok(self.output.finish(self.progress.next)?)
    }
}
