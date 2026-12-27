//! From text to a YAML tree without `null` and with all variables replaced.

use std::collections::HashMap;

use yaml_serde::Value;

use crate::error::{Error, Problem, Problems, join};

type Var<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Paths of the settings with a variable. Messages never quote their values: it
/// can be the variable of a secret in the wrong setting.
#[derive(Default)]
pub struct Expanded(HashMap<String, Vec<String>>);

impl Expanded {
    pub fn contains(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    /// Variables of this setting, and of those in it and around it.
    pub fn names(&self, path: &str) -> impl Iterator<Item = &str> {
        let is_within = |path: &str, base: &str| {
            path.strip_prefix(base)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
        };
        self.0
            .iter()
            .filter(move |(other, _)| is_within(other, path) || is_within(path, other))
            .flat_map(|(_, names)| names.iter().map(String::as_str))
    }
}

pub fn read(text: &str, var: Var) -> Result<(Value, Expanded), Error> {
    let mut tree = yaml_serde::from_str(text).map_err(syntax_error)?;
    if tree == Value::Null {
        return Err(Problem::new("", "the config is empty").into());
    }

    let mut expanded = Expanded::default();
    let mut problems = Problems::default();
    prepare(&mut tree, "", var, &mut expanded, &mut problems);
    problems.finish()?;
    Ok((tree, expanded))
}

fn syntax_error(err: yaml_serde::Error) -> Problem {
    let message = err.to_string();

    // `buckets.a: duplicate entry with key "b" at line 2 column 3`. The line is
    // that of the map, so the path says more.
    if let Some((map, key)) = message.split_once("duplicate entry with key ") {
        let key = key.rsplit_once(" at line ").map_or(key, |(key, _)| key);
        let path = join(map.trim_end_matches(": "), key.trim_matches('"'));
        return Problem::new(path, "is set more than once");
    }

    let (path, message) = match err.location() {
        Some(at) => {
            let (line, column) = (at.line(), at.column());
            let place = format!(" at line {line} column {column}");
            (
                format!("line {line}, column {column}"),
                message.replacen(&place, "", 1),
            )
        }
        None => (String::new(), message),
    };
    // `!!int abc`, or a number of more than 64 bits. The message quotes the
    // value, which could be a secret.
    if message.contains("invalid value: ") || message.contains("invalid type: ") {
        return Problem::new(
            path,
            "a number is too large, put it in quotes, or a value does not match its YAML tag",
        );
    }
    Problem::new(path, message)
}

fn prepare(
    value: &mut Value,
    path: &str,
    var: Var,
    expanded: &mut Expanded,
    problems: &mut Problems,
) {
    match value {
        Value::Null => problems.add(path, "has no value, set one or remove the setting"),
        Value::Bool(_) | Value::Number(_) => {}
        Value::String(text) => match expand(text, var) {
            Ok((result, names)) => {
                // Also after `$${`, which does no harm.
                if result != *text {
                    expanded.0.insert(path.into(), names);
                }
                *text = result;
            }
            Err(messages) => {
                for message in messages {
                    problems.add(path, message);
                }
            }
        },
        Value::Sequence(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                prepare(
                    item,
                    &join(path, &format!("[{i}]")),
                    var,
                    expanded,
                    problems,
                );
            }
        }
        Value::Mapping(map) => {
            for (key, value) in map.iter_mut() {
                match key {
                    Value::String(key) if key == "<<" => {
                        problems.add(join(path, key), "merge keys are not supported");
                    }
                    Value::String(key) => prepare(value, &join(path, key), var, expanded, problems),
                    _ => problems.add(path, "every key must be text, put it in quotes"),
                }
            }
        }
        Value::Tagged(_) => problems.add(path, "YAML tags are not supported"),
    }
}

/// Replaces `${NAME}`. The values are not expanded again. `$${` stands for `${`,
/// any other `$` for itself.
///
/// Returns the names of the variables too, or every problem. They do not quote the text, it could be a secret.
fn expand(text: &str, var: Var) -> Result<(String, Vec<String>), Vec<String>> {
    let mut out = String::with_capacity(text.len());
    let mut names = Vec::new();
    let mut problems = Vec::new();
    let mut rest = text;

    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        rest = &rest[dollar..];

        if let Some(after) = rest.strip_prefix("$${") {
            out.push_str("${");
            rest = after;
        } else if let Some(after) = rest.strip_prefix("${") {
            let name = after.split_once('}').filter(|(name, _)| is_variable(name));
            let Some((name, after)) = name else {
                problems.push(
                    "`${` must start a variable such as `${NAME}`, write `$${` for the text itself"
                        .into(),
                );
                rest = after;
                continue;
            };
            match var(name) {
                Some(value) if !value.is_empty() => {
                    out.push_str(&value);
                    names.push(name.into());
                }
                Some(_) => problems.push(format!("the variable `{name}` is empty")),
                None => problems.push(format!("the variable `{name}` is not set")),
            }
            rest = after;
        } else {
            out.push('$');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);

    match problems.is_empty() {
        true => Ok((out, names)),
        false => Err(problems),
    }
}

/// `[A-Z_][A-Z0-9_]*`
fn is_variable(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && name
            .bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str) -> Option<String> {
        let value = match name {
            "A" => "1",
            "_B2" => "two",
            "EMPTY" => "",
            "NESTED" => "${A} $${A} $",
            _ => return None,
        };
        Some(value.into())
    }

    #[test]
    fn variables() {
        for (text, expected) in [
            ("", ""),
            ("${A}", "1"),
            ("https://${_B2}/é${A}${A}", "https://two/é11"),
            ("${NESTED}", "${A} $${A} $"),
            // Not a variable.
            ("$${A}", "${A}"),
            ("$$${A}", "$${A}"),
            ("$${A}${A}", "${A}1"),
            ("[0-9]+$", "[0-9]+$"),
            ("$A $ $$ $", "$A $ $$ $"),
        ] {
            assert_eq!(expand(text, &var).unwrap().0, expected, "{text}");
        }
    }

    #[test]
    fn invalid_variables() {
        for (text, count) in [
            ("${EMPTY}", 1),
            ("${MISSING} ${A} ${EMPTY}", 2),
            ("${a}", 1),
            ("${1A}", 1),
            ("${}", 1),
            ("${A", 1),
            ("${ A }", 1),
            ("${visible}", 1),
        ] {
            let problems = expand(text, &var).unwrap_err();
            assert_eq!(problems.len(), count, "{text}: {problems:?}");
            assert!(!problems.concat().contains("visible"), "{problems:?}");
        }
    }
}
