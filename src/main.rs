use std::process::ExitCode;

use clap::Parser;
use shepherd::cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(err) = shepherd::run(cli) {
        anstream::eprintln!("{} {err}", shepherd::style::red_bold("error:"));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
