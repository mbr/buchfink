//! Message framing, report boundaries and record-level I/O.

use std::io::{Read, Write};

use super::{
    Element, Entry, Error, Header, Input, NAMESPACE, Reader, Record, Report, State, Supplementary,
    Token, Writer,
    fields::{self, Value},
};
use crate::output::Output;

impl<R: Read> Reader<R> {
    /// Opens a single XML document and reads its header. A successful return
    /// does not mean the reports are complete. Read [`Self::records`] to the end.
    pub fn new(source: R) -> Result<Self, Error> {
        let mut input = Input::new(source, &[NAMESPACE], None);
        input.open("Document")?;
        input.open("BkToCstmrAcctRpt")?;
        let start = input.open("GrpHdr")?;
        let header = Header::decode(&input.tree(start)?).map_err(|reason| input.invalid(reason))?;
        Ok(Self {
            input,
            header,
            pending: None,
            state: Some(State::First),
        })
    }

    /// Returns the message metadata. Clone it before iterating if you need
    /// to keep it alongside the records.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Yields owned records from the current position. The first error ends
    /// iteration, including on subsequent calls. Reading past the final report
    /// checks for trailing data.
    pub fn records(&mut self) -> impl Iterator<Item = Result<Record, Error>> + '_ {
        std::iter::from_fn(|| {
            let state = self.state.take()?;
            self.input.record += 1;
            match self.next_record(state) {
                Ok(Some((next, record))) => {
                    self.state = Some(next);
                    Some(Ok(record))
                }
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            }
        })
    }

    /// Consumes report metadata up to but not including the first posting.
    fn report(&mut self, mut report: Element) -> Result<Report, Error> {
        loop {
            match self.input.tag()? {
                Token::Open(field) if !matches!(field.name(), "Ntry" | "AddtlRptInf") => {
                    report.push(self.input.tree(field)?);
                }
                token => {
                    self.pending = Some(token);
                    return Report::decode(&report)
                        .map_err(|reason| self.input.invalid(reason).into());
                }
            }
        }
    }

    /// Decodes one non-streaming block, preserving its record location.
    fn block<T: Value>(&mut self, start: Element) -> Result<T, Error> {
        T::decode(&self.input.tree(start)?).map_err(|reason| self.input.invalid(reason).into())
    }

    /// Checks the next tag against the document grammar before consuming it.
    fn next_record(&mut self, state: State) -> Result<Option<(State, Record)>, Error> {
        let token = match self.pending.take() {
            Some(token) => token,
            None => self.input.tag()?,
        };
        let next = match (state, token) {
            (State::First | State::Between, Token::Open(field)) if field.name() == "Rpt" => (
                State::Entries,
                Record::Report(Box::new(self.report(field)?)),
            ),
            (State::Entries, Token::Open(field)) if field.name() == "Ntry" => (
                State::Entries,
                Record::Entry(Box::new(self.block::<Entry>(field)?)),
            ),
            (State::Entries, Token::Open(field)) if field.name() == "AddtlRptInf" => {
                let info = self.block::<String>(field)?;
                if !matches!(self.input.tag()?, Token::Close) {
                    return Err(self.input.invalid("expected end of report").into());
                }
                (State::Between, Record::EndReport(Some(info)))
            }
            (State::Entries, Token::Close) => (State::Between, Record::EndReport(None)),
            (State::Between | State::Trailer, Token::Open(field))
                if field.name() == "SplmtryData" =>
            {
                (
                    State::Trailer,
                    Record::Supplementary(self.block::<Supplementary>(field)?),
                )
            }
            (State::Between | State::Trailer, Token::Close) => {
                if !matches!(self.input.tag()?, Token::Close)
                    || !matches!(self.input.tag()?, Token::Eof)
                {
                    return Err(self.input.invalid("expected end of document").into());
                }
                return Ok(None);
            }
            (State::First, _) => return Err(self.input.invalid("expected account report").into()),
            _ => {
                return Err(self
                    .input
                    .invalid("unexpected record or report boundary")
                    .into());
            }
        };
        Ok(Some(next))
    }
}

impl<W: Write> Writer<W> {
    /// Starts a UTF-8 document with the supplied header. The next record must
    /// be [`Record::Report`].
    pub fn new(sink: W, header: &Header) -> Result<Self, Error> {
        let mut xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><Document xmlns="{NAMESPACE}"><BkToCstmrAcctRpt>"#
        );
        header
            .encode("GrpHdr")
            .map_err(|reason| Error::Invalid { record: 0, reason })?
            .render(&mut xml);
        let mut output = Output::new(sink);
        output
            .write_all(xml.as_bytes())
            .map_err(|source| Error::Io { record: 0, source })?;
        Ok(Self {
            output,
            state: State::First,
            record: 1,
        })
    }

    /// Writes a record in the current report or starts the next one.
    ///
    /// Write a [`Record::Report`], its entries and a [`Record::EndReport`] for
    /// each account report. Write supplementary data after the last report.
    /// On [`Error::Invalid`], you can correct the record and try again. On
    /// [`Error::Io`], discard the incomplete output.
    pub fn write_record(&mut self, record: &Record) -> Result<(), Error> {
        let mut xml = String::new();
        let state = self
            .state
            .render(record, &mut xml)
            .map_err(|reason| Error::Invalid {
                record: self.record,
                reason,
            })?;
        self.output
            .write_all(xml.as_bytes())
            .map_err(|source| Error::Io {
                record: self.record,
                source,
            })?;
        self.state = state;
        self.record += 1;
        Ok(())
    }

    /// Closes the document, flushes it and returns the destination. Fails if
    /// you haven't written a report or the last report is still open.
    pub fn finish(mut self) -> Result<W, Error> {
        if !matches!(self.state, State::Between | State::Trailer) {
            return Err(Error::Invalid {
                record: self.record,
                reason: "missing or unfinished report",
            });
        }
        let io = |source| Error::Io {
            record: self.record,
            source,
        };
        self.output
            .write_all(b"</BkToCstmrAcctRpt></Document>")
            .map_err(io)?;
        self.output.finish().map_err(io)
    }
}

impl State {
    /// Stages a complete record without changing the sink or writer state.
    fn render(self, record: &Record, xml: &mut String) -> fields::Result<Self> {
        match (self, record) {
            (Self::First | Self::Between, Record::Report(report)) => {
                xml.push_str("<Rpt>");
                report.encode("Rpt")?.render_contents(xml);
                Ok(Self::Entries)
            }
            (Self::Entries, Record::Entry(entry)) => {
                entry.encode("Ntry")?.render(xml);
                Ok(Self::Entries)
            }
            (Self::Entries, Record::EndReport(info)) => {
                if let Some(info) = info {
                    info.encode("AddtlRptInf")?.render(xml);
                }
                xml.push_str("</Rpt>");
                Ok(Self::Between)
            }
            (Self::Between | Self::Trailer, Record::Supplementary(data)) => {
                data.encode("SplmtryData")?.render(xml);
                Ok(Self::Trailer)
            }
            _ => Err("unexpected record or report boundary"),
        }
    }
}
