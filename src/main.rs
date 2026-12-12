//! Command-line interface for Buchfink.

use clap::Parser;

/// Converts bank statements into accounting formats.
#[derive(Parser)]
#[command(version, about, arg_required_else_help = true)]
struct Cli {}

/// Parses the command line.
fn main() {
    Cli::parse();
}
