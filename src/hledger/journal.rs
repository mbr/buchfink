//! Line grammar and validation shared by both directions of the codec.

use std::collections::HashMap;

use jiff::civil::Date;
use rust_decimal::Decimal;

use super::{
    Comments, Error, Posting, Record, SecondaryDate, Status, Transaction, amount::InvalidAmount,
};

/// Decodes a line only once its record is being read.
pub(super) fn decode(bytes: &[u8], line: usize) -> Result<&str, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Invalid {
        line,
        reason: "invalid UTF-8",
    })?;
    check_line(text, line)?;
    Ok(text)
}

/// Restricts layout to spaces and tabs, including in constructed fields.
fn check_line(text: &str, line: usize) -> Result<(), Error> {
    if text
        .chars()
        .any(|c| !matches!(c, ' ' | '\t') && (c.is_control() || c.is_whitespace()))
    {
        return Err(Error::Invalid {
            line,
            reason: "unsupported whitespace or control character",
        });
    }
    Ok(())
}

/// Parses a date with uniform separators and an optional secondary year.
fn date_parts(text: &str) -> Option<(Option<i16>, i8, i8)> {
    let separator = text.chars().find(|c| matches!(c, '-' | '/' | '.'))?;
    let (left, day) = text.rsplit_once(separator)?;
    let (year, month) = if let Some((year, month)) = left.split_once(separator) {
        if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (Some(year.parse().ok()?), month)
    } else {
        (None, left)
    };
    let component = |s: &str| {
        if s.len() > 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<i8>().ok()
    };
    Some((year, component(month)?, component(day)?))
}

/// Parses a complete primary date and optional `=DATE` suffix.
fn dates(text: &str) -> Option<(Date, Option<SecondaryDate>)> {
    let (primary, secondary) = text
        .split_once('=')
        .map_or((text, None), |(a, b)| (a, Some(b)));
    let (year, month, day) = date_parts(primary)?;
    let date = Date::new(year?, month, day).ok()?;
    let secondary = if let Some(text) = secondary {
        let (year, month, day) = date_parts(text)?;
        Some(match year {
            Some(y) => SecondaryDate::Full(Date::new(y, month, day).ok()?),
            None => SecondaryDate::MonthDay { month, day },
        })
    } else {
        None
    };
    Some((date, secondary))
}

/// Checks that dates and optional fields retain their meaning when written.
fn check_header(tx: &Transaction, line: usize) -> Result<(), Error> {
    let valid_secondary = match tx.secondary_date {
        Some(SecondaryDate::Full(date)) => date.year() > 0,
        Some(SecondaryDate::MonthDay { month, day }) => {
            Date::new(tx.date.year(), month, day).is_ok()
        }
        None => true,
    };
    if tx.date.year() <= 0 || !valid_secondary {
        return Err(Error::Invalid {
            line,
            reason: "invalid transaction date",
        });
    }
    if let Some(code) = &tx.code {
        check_line(code, line)?;
        if code.is_empty() || code.contains([')', ';']) {
            return Err(Error::Invalid {
                line,
                reason: "invalid transaction code",
            });
        }
    }
    let description = &tx.description;
    check_line(description, line)?;
    if description.trim() != description
        || description.contains(';')
        || (tx.code.is_none()
            && (description.starts_with('(')
                || (tx.status == Status::Unmarked && description.starts_with(['!', '*']))))
    {
        return Err(Error::Invalid {
            line,
            reason: "ambiguous or invalid transaction description",
        });
    }
    Ok(())
}

/// Consumes an optional status mark and its separating whitespace.
fn status(text: &str, line: usize) -> Result<(Status, &str), Error> {
    let mark = match text.as_bytes().first() {
        Some(b'!') => Status::Pending,
        Some(b'*') => Status::Cleared,
        _ => return Ok((Status::Unmarked, text)),
    };
    let tail = &text[1..];
    if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
        return Err(Error::Invalid {
            line,
            reason: "missing separator after status",
        });
    }
    Ok((mark, tail.trim_start()))
}

/// Separates same-line comment text from a header or amount field.
fn split_comment(text: &str) -> (&str, Option<String>) {
    match text.split_once(';') {
        Some((body, comment)) => (body.trim_end(), Some(comment_text(comment))),
        None => (text.trim_end(), None),
    }
}

/// Removes one optional space, preserving further indentation.
fn comment_text(text: &str) -> String {
    text.strip_prefix(' ').unwrap_or(text).into()
}

/// Begins a transaction, rejecting non-transaction top-level syntax.
pub(super) fn header(text: &str, line: usize) -> Result<Transaction, Error> {
    let (date, tail) = text.split_once([' ', '\t']).unwrap_or((text, ""));
    let (date, secondary_date) = dates(date).ok_or(Error::Invalid {
        line,
        reason: "expected a complete date; directives and rules are unsupported",
    })?;
    let (status, body) = status(tail.trim_start(), line)?;
    let (body, inline) = split_comment(body);
    let (code, description) = if let Some(text) = body.strip_prefix('(') {
        let (code, rest) = text.split_once(')').ok_or(Error::Invalid {
            line,
            reason: "unclosed transaction code",
        })?;
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return Err(Error::Invalid {
                line,
                reason: "missing separator after code",
            });
        }
        (Some(code.into()), rest.trim_start())
    } else {
        (None, body)
    };
    let mut tx = Transaction::new(date, description, Vec::new());
    tx.secondary_date = secondary_date;
    tx.status = status;
    tx.code = code;
    tx.comments.inline = inline;
    check_header(&tx, line)?;
    Ok(tx)
}

/// Rejects special posting syntax and unrepresentable account components.
fn check_account(account: &str, line: usize) -> Result<(), Error> {
    check_line(account, line)?;
    if account.starts_with(['!', '*', '#', '('])
        || account.contains([';', '[', ']', '=', '@', '{', '}', '\t'])
        || account.contains("  ")
        || account
            .split(':')
            .any(|part| part.is_empty() || part.trim() != part)
    {
        return Err(Error::Invalid {
            line,
            reason: "invalid or unsupported account name",
        });
    }
    Ok(())
}

/// Prevents a comment from silently changing the posting's effective date.
fn check_posting_comment(text: &str, line: usize) -> Result<(), Error> {
    let tagged = text
        .split([' ', '\t', ','])
        .map(|s| s.trim_start_matches(':'))
        .any(|s| s.starts_with("date:") || s.starts_with("date2:"));
    let bracketed = text.split('[').skip(1).any(|s| {
        s.split_once(']').is_some_and(|(body, _)| {
            body.contains(['-', '/', '.'])
                && body.contains(|c: char| c.is_ascii_digit())
                && body
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b"-/.=".contains(&b))
        })
    });
    if tagged || bracketed {
        return Err(Error::Invalid {
            line,
            reason: "posting dates are unsupported",
        });
    }
    Ok(())
}

/// Splits only at two or more horizontal spaces, not at a single tab.
fn account_field(text: &str) -> (&str, &str) {
    let boundary = text
        .as_bytes()
        .windows(2)
        .position(|pair| pair.iter().all(u8::is_ascii_whitespace));
    match boundary {
        Some(i) => (&text[..i], text[i..].trim_start()),
        None => (text.trim_end(), ""),
    }
}

/// Attaches an indented comment or parses a whole regular posting.
pub(super) fn append(tx: &mut Transaction, text: &str, line: usize) -> Result<(), Error> {
    if let Some(comment) = text.strip_prefix(';') {
        let comments = if let Some(posting) = tx.postings.last_mut() {
            check_posting_comment(comment, line)?;
            &mut posting.comments
        } else {
            &mut tx.comments
        };
        comments.continuation.push(comment_text(comment));
        return Ok(());
    }
    let (status, text) = status(text, line)?;
    let (account, tail) = account_field(text);
    check_account(account, line)?;
    let (amount, inline) = split_comment(tail);
    if let Some(comment) = &inline {
        check_posting_comment(comment, line)?;
    }
    let mut posting = Posting::new(account);
    posting.status = status;
    posting.comments.inline = inline;
    if !amount.is_empty() {
        posting.amount = Some(
            amount
                .parse()
                .map_err(|InvalidAmount(reason)| Error::Invalid { line, reason })?,
        );
    }
    tx.postings.push(posting);
    Ok(())
}

/// Checks exact balance without summing unlike scales in `Decimal`, which
/// can round even with checked addition. Carry only whole units from each
/// scale into the next, rejecting any nonzero remainder.
pub(super) fn check_postings(postings: &[Posting], line: usize) -> Result<(), Error> {
    if postings.len() < 2 {
        return Err(Error::Invalid {
            line,
            reason: "expected at least two postings",
        });
    }
    match postings.iter().filter(|p| p.amount.is_none()).count() {
        0 => (),
        1 => return Ok(()),
        _ => {
            return Err(Error::Invalid {
                line,
                reason: "multiple omitted amounts",
            });
        }
    }
    let overflow = || Error::Invalid {
        line,
        reason: "balance exceeds supported range",
    };
    let mut balances = HashMap::new();
    for amount in postings.iter().filter_map(|p| p.amount.as_ref()) {
        let sums = balances
            .entry(amount.commodity())
            .or_insert([0i128; Decimal::MAX_SCALE as usize + 1]);
        let quantity = amount.quantity();
        let sum = &mut sums[quantity.scale() as usize];
        *sum = sum.checked_add(quantity.mantissa()).ok_or_else(overflow)?;
    }
    for sums in balances.values() {
        let mut carry = 0i128;
        for &sum in sums.iter().rev() {
            if carry % 10 != 0 {
                return Err(Error::Invalid {
                    line,
                    reason: "unbalanced commodity",
                });
            }
            carry = sum.checked_add(carry / 10).ok_or_else(overflow)?;
        }
        if carry != 0 {
            return Err(Error::Invalid {
                line,
                reason: "unbalanced commodity",
            });
        }
    }
    Ok(())
}

/// Returns the optional mark without surrounding layout.
fn mark(status: Status) -> Option<char> {
    match status {
        Status::Unmarked => None,
        Status::Pending => Some('!'),
        Status::Cleared => Some('*'),
    }
}

/// Completes a header or posting and appends any continuation comments.
fn end_line(
    text: &mut String,
    comments: &Comments,
    posting: bool,
    line: &mut usize,
) -> Result<(), Error> {
    if comments.inline.is_none() {
        text.push('\n');
        *line += 1;
    }
    for comment in comments.inline.iter().chain(&comments.continuation) {
        check_line(comment, *line)?;
        if posting {
            check_posting_comment(comment, *line)?;
        }
        text.push_str("  ; ");
        text.push_str(comment);
        text.push('\n');
        *line += 1;
    }
    Ok(())
}

/// Renders a complete record in memory before any bytes reach the sink.
pub(super) fn encode(record: &Record, mut line: usize) -> Result<String, Error> {
    let tx = match record {
        Record::Blank => return Ok("\n".into()),
        Record::Comment(comment) => {
            check_line(comment, line)?;
            if !comment.starts_with([';', '#']) {
                return Err(Error::Invalid {
                    line,
                    reason: "missing comment marker",
                });
            }
            return Ok(format!("{comment}\n"));
        }
        Record::Transaction(tx) => tx,
    };
    check_header(tx, line)?;
    check_postings(&tx.postings, line)?;
    let mut text = tx.date.to_string();
    match tx.secondary_date {
        Some(SecondaryDate::Full(date)) => text.push_str(&format!("={date}")),
        Some(SecondaryDate::MonthDay { month, day }) => {
            text.push_str(&format!("={month:02}-{day:02}"))
        }
        None => (),
    }
    if let Some(mark) = mark(tx.status) {
        text.push(' ');
        text.push(mark);
    }
    if let Some(code) = &tx.code {
        text.push_str(" (");
        text.push_str(code);
        text.push(')');
    }
    if !tx.description.is_empty() {
        text.push(' ');
        text.push_str(&tx.description);
    }
    end_line(&mut text, &tx.comments, false, &mut line)?;
    for posting in &tx.postings {
        check_account(&posting.account, line)?;
        text.push_str("    ");
        if let Some(mark) = mark(posting.status) {
            text.push(mark);
            text.push(' ');
        }
        text.push_str(&posting.account);
        if let Some(amount) = &posting.amount {
            text.push_str("  ");
            text.push_str(amount.as_str());
        }
        end_line(&mut text, &posting.comments, true, &mut line)?;
    }
    Ok(text)
}
