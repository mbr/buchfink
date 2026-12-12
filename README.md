# buchfink

Buchfink is a Rust library for reading and writing bank statements and accounting files.

| Module    | Supported formats                                                                                                                                                                                |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `datev`   | [DATEV-Format](https://developer.datev.de/de/file-format/details/datev-format/getting-started) header 700: Buchungsstapel 13 and Kontenbeschriftungen 3. Reads `DTVF` and `EXTF`, writes `EXTF`. |
| `camt`    | [ISO 20022 `camt.052.001.08`](https://www.iso20022.org/standardsrepository/type/camt.052.001.08) account reports, streamed one entry at a time.                                                  |
| `hledger` | [hledger journals](https://hledger.org/journal.html): ordinary transactions, postings and comments. No directives, virtual postings, costs or assertions.                                        |

See the module docs for examples and validation rules. Cross-format conversion and CLI commands are not implemented yet.

## Streaming I/O

Each format has its own record types and errors, leaving account mapping and conversion to the caller.

- `Reader::new(source)` accepts any `Read`, including a byte slice. Use `header()` where applicable and iterate over `records()` for fallible, owned records. Read to the end to validate the entire input.
- `Writer::new(sink, ...)` accepts any `Write`, including `Vec<u8>`. Call `write_record(&record)` for each record, then `finish()` to validate the end of the document, flush and recover the sink. Discard partial output on error.
