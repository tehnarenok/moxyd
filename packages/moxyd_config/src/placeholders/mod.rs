//! Values for variables that are not set.

use std::{cell::RefCell, collections::BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use crate::{error::Error, text::Expanded};

/// Names of the variables that got a placeholder.
#[derive(Debug, Default)]
pub struct Placeholders(RefCell<BTreeSet<String>>);

impl Placeholders {
    /// The variables whose placeholder is in this text. It must not be used then.
    pub fn find_in(&self, text: &str) -> Vec<String> {
        let names = self.0.borrow();
        let found = names
            .iter()
            .filter(|name| text.contains(&placeholder(name)));
        found.cloned().collect()
    }

    pub(crate) fn add(&self, name: &str) -> String {
        self.0.borrow_mut().insert(name.into());
        placeholder(name)
    }

    /// Adds which variable is missing to every problem that can come from it.
    pub(crate) fn explain(&self, mut err: Error, expanded: &Expanded) -> Error {
        let names = self.0.borrow();
        for problem in &mut err.problems {
            let missing: BTreeSet<_> = match problem.path.as_str() {
                "" => BTreeSet::new(),
                path => expanded
                    .names(path)
                    .filter(|name| names.contains(*name))
                    .map(|name| format!("`{name}`"))
                    .collect(),
            };
            if !missing.is_empty() {
                let missing = missing.into_iter().collect::<Vec<_>>().join(", ");
                problem.message += &format!(" (not set, but needed here: {missing})");
            }
        }
        err
    }
}

/// 32 bytes in base64: fits every key and every text, is different for every
/// variable, and always the same for one.
fn placeholder(name: &str) -> String {
    STANDARD.encode(Sha256::digest(format!("moxyd placeholder {name}")))
}
