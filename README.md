# buchfink

Buchfink is a Rust library for reading and writing payment files, bank statements and accounting records.

| Module    | What you can read and write                                                                                                |
| --------- | -------------------------------------------------------------------------------------------------------------------------- |
| `datev`   | [DATEV](https://developer.datev.de/de/file-format/details/datev-format/getting-started) booking batches and account labels |
| `camt`    | [ISO 20022](https://www.iso20022.org/standardsrepository/type/camt.052.001.08) account reports (`camt.052.001.08`)         |
| `pain001` | [ISO 20022](https://www.iso20022.org/standardsrepository/type/pain.001.001.09) credit transfers (`pain.001`)               |
| `pain002` | [ISO 20022](https://www.iso20022.org/standardsrepository/type/pain.002.001.10) payment status reports (`pain.002`)         |
| `pain008` | [ISO 20022](https://www.iso20022.org/standardsrepository/type/pain.008.001.08) direct debits (`pain.008`)                  |
| `hledger` | [hledger](https://hledger.org/journal.html) journal transactions, postings and comments                                    |

Each format has its own record types and errors, leaving account mapping and conversion to the caller.

## Streaming I/O

Pass a file, a byte slice or any other `Read` to `Reader::new`. For DATEV and ISO 20022 files, `header()` gives you the file metadata. Iterate over `records()` to get owned records. The reader stops at the first error. To check the entire file, read to the end.

Writers accept any `Write`, including `Vec<u8>`. Call `write_record(&record)` for each record, then `finish()` to flush and recover the destination. Dropping the writer can lose buffered data. If an I/O error occurs, discard the partial output.

In payment files, each record represents a payment group with its transactions. The XML namespace selects the version on input. Pass `reader.version()` to the writer to keep that version when editing. The codecs check the supported structures, not every schema constraint or bank rule.

## License

Buchfink is licensed under [MIT](https://github.com/mbr/buchfink/blob/master/LICENSE-MIT) or [Apache-2.0](https://github.com/mbr/buchfink/blob/master/LICENSE-APACHE), at your option.
