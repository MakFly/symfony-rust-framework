//! `symfony new <directory> [--rust]`: generates a project from the
//! skeleton at the repository root. `--rust` is accepted so the command
//! reads as documented for the Symfony CLI; this binary only generates Rust
//! projects.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Arg, ArgAction, Command, value_parser};

fn main() -> ExitCode {
    let matches = Command::new("symfony")
        .about("Symfony Rust installer")
        .subcommand_required(true)
        .subcommand(
            Command::new("new")
                .about("Create a project from the skeleton")
                .arg(
                    Arg::new("directory")
                        .required(true)
                        .value_parser(value_parser!(PathBuf))
                        .help("Directory to create; its name is the package name"),
                )
                .arg(
                    Arg::new("rust")
                        .long("rust")
                        .action(ArgAction::SetTrue)
                        .help("Generate a Rust project (the only kind)"),
                ),
        )
        .get_matches();
    let Some(("new", args)) = matches.subcommand() else {
        unreachable!("`new` is the only subcommand and one is required");
    };
    let target = args
        .get_one::<PathBuf>("directory")
        .expect("directory is required");
    match symfony_installer::new_project(target) {
        Ok(()) => {
            println!(
                "Created {}\nNext: cd {} && cargo run --bin console -- serve",
                target.display(),
                target.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
