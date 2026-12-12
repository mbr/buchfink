//! Bounded physical lines, strict CSV quoting and lossless character conversion.

use std::io::{BufRead, BufReader, Read};

use super::{Error, field::Codec};

/// Even doubling every quote in all 28 information pairs fits comfortably.
const MAX_LINE: u64 = 32 * 1024;

/// Windows-1252 differs from Latin-1 only in this range. Undefined bytes
/// map to control characters and are rejected along with ASCII controls.
const EXTENDED: [char; 32] = [
    '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{2c6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}', '\u{8f}',
    '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}', '\u{178}',
];

/// Converts a single printable character without substitution or best fit.
fn windows_byte(c: char) -> Option<u8> {
    match c {
        ' '..='~' | '\u{a0}'..='\u{ff}' => Some(c as u8),
        _ if c.is_control() => None,
        _ => EXTENDED
            .iter()
            .position(|&x| x == c)
            .map(|i| 0x80 + i as u8),
    }
}

/// Input encoding, fixed once for the whole file.
#[derive(Clone, Copy)]
pub(super) enum Encoding {
    /// Default for unmarked files.
    Windows,
    /// BOM-marked files and the unmarked UTF-8 booking example.
    Utf8,
}

impl Encoding {
    /// Decodes a field, after unescaping doubled quotes.
    fn decode(self, bytes: Vec<u8>) -> Result<String, &'static str> {
        let text = match self {
            Self::Utf8 => String::from_utf8(bytes).map_err(|_| "invalid UTF-8")?,
            Self::Windows => bytes
                .into_iter()
                .map(|b| match b {
                    0x80..=0x9f => EXTENDED[usize::from(b - 0x80)],
                    _ => char::from(b),
                })
                .collect(),
        };
        if text.chars().any(char::is_control) {
            return Err("control character or undefined byte");
        }
        Ok(text)
    }
}

/// Reads at most one bounded record, distinguishing EOF from a short line.
pub(super) fn read_line<R: Read>(
    source: &mut BufReader<R>,
    line: usize,
    bytes: &mut Vec<u8>,
) -> Result<bool, Error> {
    bytes.clear();
    let n = source
        .take(MAX_LINE + 1)
        .read_until(b'\n', bytes)
        .map_err(|source| Error::Io { line, source })?;
    if n == 0 {
        return Ok(false);
    }
    if n as u64 > MAX_LINE {
        return Err(Error::invalid(line, 1, "line too long"));
    }
    if !bytes.ends_with(b"\r\n") {
        return Err(Error::invalid(line, 1, "expected CRLF"));
    }
    bytes.truncate(n - 2);
    Ok(true)
}

/// Decoded content and the lexical distinction between text and numbers.
#[derive(Default)]
struct Cell {
    /// Value without CSV escaping.
    value: String,
    /// Whether the wire representation uses quotes.
    quoted: bool,
}

/// A single record indexed by one-based DATEV field number.
pub(super) struct Row {
    /// Physical line number.
    pub line: usize,
    /// Fields in wire order, including empty trailing fields.
    cells: Vec<Cell>,
}

impl Row {
    /// Reserves the exact layout for a record under construction.
    pub fn new(line: usize, count: usize) -> Self {
        Self {
            line,
            cells: (0..count).map(|_| Cell::default()).collect(),
        }
    }

    /// Splits one physical line without accepting malformed CSV or extra fields.
    pub fn parse(
        line: usize,
        bytes: &[u8],
        encoding: Encoding,
        count: usize,
    ) -> Result<Self, Error> {
        let mut row = Self::new(line, count);
        let mut input = bytes.iter().copied().peekable();
        for (i, cell) in row.cells.iter_mut().enumerate() {
            let invalid = |reason| Error::invalid(line, i + 1, reason);
            let mut field = Vec::new();
            cell.quoted = input.next_if_eq(&b'"').is_some();
            if cell.quoted {
                loop {
                    let b = input
                        .next()
                        .ok_or_else(|| invalid("unterminated quoted field"))?;
                    if b == b'"' && input.next_if_eq(&b'"').is_none() {
                        break;
                    }
                    field.push(b);
                }
            } else {
                while let Some(b) = input.next_if(|&b| b != b';') {
                    if b == b'"' {
                        return Err(invalid("quote in bare field"));
                    }
                    field.push(b);
                }
            }
            cell.value = encoding.decode(field).map_err(invalid)?;
            match input.next() {
                Some(b';') if i + 1 == count => {
                    return Err(Error::invalid(line, count + 1, "extra field"));
                }
                None if i + 1 < count => return Err(Error::invalid(line, i + 2, "missing field")),
                Some(b';') | None => (),
                Some(_) => return Err(invalid("unexpected character after closing quote")),
            }
        }
        Ok(row)
    }

    /// Reports a malformed field without including its contents.
    pub fn error(&self, column: usize, reason: &'static str) -> Error {
        Error::invalid(self.line, column, reason)
    }

    /// Reads an expected column heading or checks a reserved field.
    pub fn value(&self, column: usize) -> &str {
        &self.cells[column - 1].value
    }

    /// Checks the wire type and decodes a typed field.
    pub fn get<C: Codec>(&self, column: usize, codec: C) -> Result<C::Value, Error> {
        let cell = &self.cells[column - 1];
        if !cell.value.is_empty() && cell.quoted != codec.quoted() {
            return Err(self.error(column, "incorrect field quoting"));
        }
        codec
            .parse(&cell.value)
            .map_err(|reason| self.error(column, reason))
    }

    /// Validates and stages a typed field before any bytes reach the sink.
    pub fn put<C: Codec>(
        &mut self,
        column: usize,
        codec: C,
        value: &C::Value,
    ) -> Result<(), Error> {
        let value = codec
            .format(value)
            .map_err(|reason| self.error(column, reason))?;
        self.cells[column - 1] = Cell {
            value,
            quoted: codec.quoted(),
        };
        Ok(())
    }

    /// Constructs the unquoted heading line from trusted schema constants.
    pub fn headings(names: &[&str]) -> Self {
        Self {
            line: 2,
            cells: names
                .iter()
                .map(|name| Cell {
                    value: name.to_string(),
                    quoted: false,
                })
                .collect(),
        }
    }

    /// Encodes the complete row, including its terminator, into scratch space.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        out.clear();
        for (i, cell) in self.cells.iter().enumerate() {
            if i != 0 {
                out.push(b';');
            }
            if cell.quoted {
                out.push(b'"');
            }
            for c in cell.value.chars() {
                let b = windows_byte(c)
                    .ok_or_else(|| self.error(i + 1, "not printable Windows-1252"))?;
                if b == b'"' {
                    out.push(b'"');
                }
                out.push(b);
            }
            if cell.quoted {
                out.push(b'"');
            }
        }
        out.extend_from_slice(b"\r\n");
        Ok(())
    }
}
