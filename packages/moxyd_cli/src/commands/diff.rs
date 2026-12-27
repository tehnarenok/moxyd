use std::{
    io::{Write, stderr},
    path::Path,
    process::ExitCode,
};

use moxyd_config::{Change, Level};

use super::print;
use crate::{
    args::FailOn,
    config::{is_stdin, read_or_stdin},
    error::{Error, Result},
};

pub fn diff(old: &Path, new: &Path, fail_on: FailOn, no_env: bool) -> Result<ExitCode> {
    if is_stdin(old) && is_stdin(new) {
        return Err(Error::invalid("only one of the configs can be `-`"));
    }
    let old = read_or_stdin(old, no_env)?;
    let new = read_or_stdin(new, no_env)?;
    let changes = old.changes(&new);

    if !changes.is_empty() {
        print(&table(&changes))?;
    }
    let count = |level| {
        changes
            .iter()
            .filter(|change| change.level == level)
            .count()
    };
    let (errors, warnings) = (count(Level::Error), count(Level::Warn));
    // The result does not depend on it.
    let _ = writeln!(
        stderr(),
        "{}, {}",
        number(errors, "error"),
        number(warnings, "warning")
    );

    let is_failure = match fail_on {
        FailOn::Error => errors > 0,
        FailOn::Warn => !changes.is_empty(),
        FailOn::Never => false,
    };
    Ok(match is_failure {
        true => ExitCode::FAILURE,
        false => ExitCode::SUCCESS,
    })
}

fn table(changes: &[Change]) -> String {
    let lengths = changes.iter().map(|change| change.path.len());
    let width = lengths.max().unwrap_or(0);
    let lines = changes.iter().map(|change| {
        let Change {
            level,
            effect,
            path,
            message,
        } = change;
        format!("{level:<5}  {effect:<6}  {path:<width$}  {message}")
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn number(count: usize, name: &str) -> String {
    match count {
        1 => format!("1 {name}"),
        _ => format!("{count} {name}s"),
    }
}
