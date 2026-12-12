//! Buffered output shared by the format writers.

use std::io::{self, BufWriter, Write};

/// Stops on the first write error. Retrying a partially written financial
/// record could duplicate it, even when the retry happens in `BufWriter::drop`.
#[must_use = "call finish to flush the output and check for errors"]
pub(crate) struct Output<W: Write>(Option<BufWriter<W>>);

impl<W: Write> Output<W> {
    /// Buffers writes to an arbitrary byte sink.
    pub(crate) fn new(sink: W) -> Self {
        Self(Some(BufWriter::new(sink)))
    }

    /// Returns the active buffer unless an earlier write already failed.
    fn buffer(&mut self) -> io::Result<&mut BufWriter<W>> {
        self.0
            .as_mut()
            .ok_or_else(|| io::Error::other("an earlier write failed"))
    }

    /// Writes prevalidated bytes, retiring the buffer on any I/O failure.
    pub(crate) fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Err(error) = self.buffer()?.write_all(bytes) {
            self.discard();
            return Err(error);
        }
        Ok(())
    }

    /// Flushes the buffer and the underlying sink, then returns the sink.
    pub(crate) fn finish(mut self) -> io::Result<W> {
        self.buffer()?.flush()?;
        let (sink, _) = self.0.take().expect("flushed buffer").into_parts();
        Ok(sink)
    }

    /// Detaches the sink without letting the buffer retry unwritten bytes.
    fn discard(&mut self) {
        if let Some(buffer) = self.0.take() {
            let _ = buffer.into_parts();
        }
    }
}

impl<W: Write> Drop for Output<W> {
    fn drop(&mut self) {
        self.discard();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use super::Output;

    /// A sink that accepts a prefix, fails once, then accepts retries.
    #[derive(Default)]
    struct InterruptedRecord {
        /// Number of attempts, including partial writes.
        writes: usize,
    }

    impl Write for InterruptedRecord {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            match self.writes {
                1 => Ok(bytes.len().min(1)),
                2 => Err(io::ErrorKind::BrokenPipe.into()),
                _ => Ok(bytes.len()),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A failed record cannot be retried by a later write, finish or drop.
    #[test]
    fn partial_record_is_not_replayed() {
        let mut sink = InterruptedRecord::default();
        let mut output = Output::new(&mut sink);
        output.write_all(b"record").expect("buffered");
        let error = output.write_all(&[0; 65536]).expect_err("failed drain");
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(output.write_all(b"next").is_err());
        assert!(output.finish().is_err());
        assert_eq!(sink.writes, 2);
    }

    /// Even a late failure while finishing must not trigger a second drain.
    #[test]
    fn finish_reports_the_original_error() {
        let mut sink = InterruptedRecord::default();
        let mut output = Output::new(&mut sink);
        output.write_all(b"record").expect("buffered");
        assert!(matches!(output.finish(), Err(e) if e.kind() == io::ErrorKind::BrokenPipe));
        assert_eq!(sink.writes, 2);
    }
}
