mod commands;
mod error;
mod progress;
mod route;
mod signal;
mod wizard;

use lecturejet_cli::{Arguments, Command};

use crate::error::CliError;

fn main() {
    let arguments = Arguments::parse();
    let Some(command) = arguments.command else {
        print!("{}", lecturejet_cli::root_help());
        return;
    };
    let status: Result<i32, CliError> = match command {
        Command::Completions { shell } => {
            print!("{}", lecturejet_cli::completions(shell));
            Ok(0)
        }
        Command::Analyze { input, options } => commands::analyze(&input, options).map(|()| 0),
        Command::Probe {
            input,
            output,
            check_render,
        } => commands::probe(&input, output.format, check_render).map(|()| 0),
        Command::Doctor { options } => commands::doctor(options).map(|()| 0),
        Command::Render {
            input,
            output,
            options,
        } => commands::render(&input, output.as_deref(), options),
    };
    match status {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("lecturejet: {}", error.message);
            std::process::exit(error.code);
        }
    }
}
