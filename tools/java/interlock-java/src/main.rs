use std::{path::PathBuf, process::ExitCode};

use anyhow::Result;
use clap::{Parser, Subcommand};

/// Describes the public interface of Java packages.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Write the .ilock files into the source folder.
    Emit {
        /// The folder that contains the top-level packages, such as src/main/java.
        source: PathBuf,
        /// The classpath used to compile the code.
        #[arg(long, default_value = "")]
        classpath: std::ffi::OsString,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let Action::Emit { source, classpath } = cli.command;
    let classpath: Vec<PathBuf> = std::env::split_paths(&classpath)
        .filter(|path| !path.as_os_str().is_empty())
        .collect();
    let output = interlock_java::emit(&source, &classpath, &interlock_java::java_home()?)?;
    for warning in &output.warnings {
        eprintln!("warning: {warning}");
    }
    interlock_java::write_files(&source, &output.files)
}
