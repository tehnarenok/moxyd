//! The only place where storage paths are put together.

/// Joins parts with exactly one `/` between them. Parts may contain slashes
/// anywhere: extra ones are removed, also at the start and the end.
pub fn join<S: AsRef<str>>(parts: impl IntoIterator<Item = S>) -> String {
    let mut path = String::new();

    for part in parts {
        for segment in part.as_ref().split('/').filter(|s| !s.is_empty()) {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(segment);
        }
    }

    path
}

/// Like [`join`], but ends with `/`, which marks a folder for OpenDAL. The
/// storage root is an empty string.
pub fn join_dir<S: AsRef<str>>(parts: impl IntoIterator<Item = S>) -> String {
    let mut path = join(parts);
    if !path.is_empty() {
        path.push('/');
    }

    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_one_slash_between_parts() {
        for (parts, expected) in [
            (&["a", "b"][..], "a/b"),
            (&["a/", "b"], "a/b"),
            (&["a", "/b"], "a/b"),
            (&["a//", "//b"], "a/b"),
            (&["a//b", "c"], "a/b/c"),
            (&["/a/", "/b/"], "a/b"),
            (&["", "a", "", "/", "b"], "a/b"),
            (&["a"], "a"),
        ] {
            assert_eq!(join(parts), expected, "{parts:?}");
            assert_eq!(join_dir(parts), format!("{expected}/"), "{parts:?}");
        }
    }

    #[test]
    fn nothing_to_join_is_the_root() {
        for parts in [&[][..], &[""], &["/", "//"]] {
            assert_eq!(join(parts), "", "{parts:?}");
            assert_eq!(join_dir(parts), "", "{parts:?}");
        }
    }
}
