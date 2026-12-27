use std::fmt;

use regex::Regex;

/// What a tenant is divided by, for example a user id. One rule for moxyd and
/// for the SDK.
#[derive(Clone, Debug)]
pub struct Parameter {
    name: String,
    pattern: String,
    regex: Regex,
}

/// Why a pattern is not one. One line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidPattern(String);

impl Parameter {
    /// `pattern` always matches the whole value.
    pub fn new(name: &str, pattern: &str) -> Result<Self, InvalidPattern> {
        // First on its own: `a)|(b` is valid only inside of the group, and would
        // then no longer match the whole value.
        compile(pattern)?;
        Ok(Self {
            name: name.into(),
            pattern: pattern.into(),
            regex: compile(&format!(r"\A(?:{pattern})\z"))?,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// As it was given.
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// The pattern may allow more than [`is_value`](crate::is_value).
    pub fn matches(&self, value: &str) -> bool {
        self.regex.is_match(value)
    }
}

impl PartialEq for Parameter {
    fn eq(&self, other: &Self) -> bool {
        (&self.name, &self.pattern) == (&other.name, &other.pattern)
    }
}

impl Eq for Parameter {}

impl fmt::Display for InvalidPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid regular expression: {}", self.0)
    }
}

impl std::error::Error for InvalidPattern {}

fn compile(pattern: &str) -> Result<Regex, InvalidPattern> {
    Regex::new(pattern).map_err(|err| {
        // The full text is a drawing of several lines.
        let text = err.to_string();
        let reason = text.lines().last().unwrap_or_default();
        InvalidPattern(reason.trim_start_matches("error: ").into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_the_whole_value() {
        for (pattern, matches, others) in [
            (
                "[0-9]{1,3}",
                &["1", "123"][..],
                &["", "1234", "a1", "1a", "1\n"][..],
            ),
            // Without a group, only the ends would be anchored.
            ("a|b", &["a", "b"], &["ab", "ax", "xb"]),
            ("^a$", &["a"], &["aa", "a\n"]),
            ("(?m)^a$", &["a"], &["a\nb", "a\n"]),
        ] {
            let parameter = Parameter::new("id", pattern).unwrap();
            for value in matches {
                assert!(parameter.matches(value), "{parameter:?} {value:?}");
            }
            for value in others {
                assert!(!parameter.matches(value), "{parameter:?} {value:?}");
            }
        }
    }

    #[test]
    fn invalid_patterns() {
        for text in ["(", "a)|(b", "[a", "*"] {
            let err = Parameter::new("id", text).unwrap_err().to_string();
            assert!(!err.contains('\n'), "{err}");
        }
        assert_eq!(
            Parameter::new("id", "(").unwrap_err().to_string(),
            "invalid regular expression: unclosed group"
        );
    }
}
