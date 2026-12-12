# buchfink

Buchfink is a Rust library for reading and writing bank statements and accounting files.

| Module    | What you can read and write                                                                                                |
| --------- | -------------------------------------------------------------------------------------------------------------------------- |
| `datev`   | [DATEV](https://developer.datev.de/de/file-format/details/datev-format/getting-started) booking batches and account labels |
| `camt`    | [ISO 20022](https://www.iso20022.org/standardsrepository/type/camt.052.001.08) account reports (`camt.052.001.08`)         |
| `hledger` | [hledger](https://hledger.org/journal.html) journal transactions, postings and comments                                    |

Each format has its own record types and errors, leaving account mapping and conversion to the caller.

## Streaming I/O

Pass a file, a byte slice or any other `Read` to `Reader::new`. For DATEV and CAMT, `header()` gives you the file metadata. Iterate over `records()` to get owned records. The reader stops at the first error. To check the entire file, read to the end.

Writers accept any `Write`, including `Vec<u8>`. Call `write_record(&record)` for each record, then `finish()` to flush and recover the destination. Dropping the writer can lose buffered data. If an I/O error occurs, discard the partial output.
