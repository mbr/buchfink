# buchfink

A Rust library and CLI for converting bank statements into accounting formats. Buchfink works offline on files you already have.

## Codec conventions

Each format has its own record types and errors. A bank statement entry and a journal transaction carry different information. Buchfink leaves account mapping and conversion to a separate step.

- `Reader::new(source)` accepts any `Read`, including a byte slice. Use `header()` where applicable and iterate over `records()` for fallible, owned records. Read to the end to validate the entire input.
- `Writer::new(sink, ...)` accepts any `Write`, including `Vec<u8>`. Call `write_record(&record)` for each record, then `finish()` to validate the end of the document, flush and recover the sink. Discard partial output on error.
