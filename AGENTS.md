# Buchfink

Follow the reader and writer conventions in `README.md`. Keep each codec in `src/<format>.rs` and its submodules. Link authoritative online specifications instead of checking them in. Use synthetic fixtures only. Never include financial data in diagnostics or test logs.

Use a format-specific `Error` with a location and static reason for malformed input. Preserve I/O errors as sources. Readers own their buffers, stop after a fatal error and never silently skip unsupported records. Validate a record before sending its bytes to `crate::output::Output<W>` with `write_all`. Return the sink from `finish`. Do not perform I/O in destructors.

Use `jiff::civil::Date` for complete calendar dates and `rust_decimal::Decimal` for exact amounts where appropriate. Reject excess precision rather than rounding. Preserve partial dates, identifiers and commodity notation in their native forms. Do not infer missing accounting decisions.

Run `./format.sh`, `./check.sh` and `./test.sh` before committing.
