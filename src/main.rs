use std::process::ExitCode;

use clap::Parser;
use shepard::cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(err) = shepard::run(cli) {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
