use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::Result;
use clap::{Parser, Subcommand};
use interlock_java::{diff, emit, java_home, write_files};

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
        classpath: OsString,
    },
    /// List what changed for callers between two folders of .ilock files.
    ///
    /// The exit code is 1 if anything is graded "break".
    Diff {
        old: PathBuf,
        new: PathBuf,
        /// The classpath used to compile the old version.
        #[arg(long, default_value = "")]
        old_classpath: OsString,
        /// The classpath used to compile the new version.
        #[arg(long, default_value = "")]
        new_classpath: OsString,
        /// Write the changes as JSON.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    run(Cli::parse()).unwrap_or_else(|error| {
        eprintln!("error: {error:#}");
        ExitCode::from(2)
    })
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Action::Emit { source, classpath } => {
            let output = emit(&source, &split(&classpath), &java_home()?)?;
            for warning in &output.warnings {
                eprintln!("warning: {warning}");
            }
            write_files(&source, &output.files)?;
            Ok(ExitCode::SUCCESS)
        }
        Action::Diff {
            old,
            new,
            old_classpath,
            new_classpath,
            json,
        } => {
            let report = diff(
                &old,
                &new,
                &split(&old_classpath),
                &split(&new_classpath),
                &java_home()?,
            )?;
            if json {
                println!("{}", report.to_json());
            } else {
                print!("{report}");
            }
            Ok(if report.is_breaking() {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}

fn split(classpath: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(classpath)
        .filter(|path| !path.as_os_str().is_empty())
        .collect()
}
