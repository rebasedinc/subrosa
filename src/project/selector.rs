//! The selector of the tests of `sr test`: its words before `--`.
//!
//! Each word is a term. `package:<pattern>`, `crate:<pattern>`, `kind:<pattern>`, and `test:<pattern>` take each test
//! whose package, crate, kind, or name the pattern takes whole, where `*` stands for any text. The kind is that of its
//! crate, or `doctest`. Each other word takes each test whose name holds it, as `cargo test <word>` does. A path
//! such as `tests::name` is such a word. `!` before a term keeps out each test that the term takes. A test is selected
//! when, for each key of the terms with no `!`, one term of that key takes it, and no term with `!` takes it. A test can
//! have more than one identity, and a term takes it when the term takes one of them: a case of a `ui` crate is also the
//! test that it replaces.

use super::CrateKind;
use crate::model::hash::FastSet;
use std::sync::Arc;

/// The keys of a term.
const KEYS: [&str; 4] = ["package", "crate", "kind", "test"];

/// The kind of a doctest, which is no kind of a crate.
pub(crate) const DOCTEST: &str = "doctest";

/// An identity of a test: its package, its crate, and its kind (`doctest` for a doctest), then its name when it is known.
pub type TestIdentity<'n> = ((&'n str, &'n str, &'n str), Option<&'n str>);

/// A selector of tests, with its text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selector {
    /// Its words, separated by one space.
    pub text: String,
    /// The terms with no `!`.
    taken: Arc<Terms>,
    /// Each term with `!`.
    excluded: Vec<Terms>,
}

/// Terms by their key. A test meets them when, for each key that holds a term, one term of that key takes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Terms {
    packages: Vec<String>,
    crates: Vec<String>,
    kinds: Vec<String>,
    tests: Vec<String>,
    /// Exact case names can cover thousands of cases. Share one index across all run units.
    exact: FastSet<String>,
}

impl Terms {
    fn names_tests(&self) -> bool {
        !self.exact.is_empty() || !self.tests.is_empty()
    }

    /// Whether a test with the identities `ids` meets the terms: for each key that holds a term, one term of that key
    /// takes one of its identities. `None` when that rests on a name that is not known.
    fn meet(&self, ids: &[TestIdentity<'_>]) -> Option<bool> {
        let any = |terms: &[String], at: usize| {
            terms.is_empty()
                || (terms.iter()).any(|term| {
                    ids.iter()
                        .any(|&((package, krate, kind), _)| glob(term, [package, krate, kind][at]))
                })
        };
        if !(any(&self.packages, 0) && any(&self.crates, 1) && any(&self.kinds, 2)) {
            return Some(false);
        }
        let named = |name: &str| self.exact.contains(name) || self.tests.iter().any(|term| glob(term, name));
        match !self.names_tests() || ids.iter().any(|(_, name)| name.is_some_and(named)) {
            true => Some(true),
            false if ids.iter().any(|(_, name)| name.is_none()) => None,
            false => Some(false),
        }
    }
}

impl Selector {
    /// The selector of the words of `text`.
    ///
    /// # Errors
    ///
    /// Why a word is no term: it names no pattern, or no kind.
    pub fn parse(text: &str) -> Result<Self, String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut selector = Self {
            text: words.join(" "),
            ..Self::default()
        };
        for word in words {
            let (term, excluded) = match word.strip_prefix('!') {
                Some(term) => (term, true),
                None => (word, false),
            };
            let mut own = Terms::default();
            let terms = match excluded {
                true => &mut own,
                false => Arc::make_mut(&mut selector.taken),
            };
            // A key is followed by one `:` alone, so `tests::name` is a word.
            let keyed = (term.split_once(':')).filter(|(key, pattern)| KEYS.contains(key) && !pattern.starts_with(':'));
            match keyed {
                None if term.is_empty() => return Err(format!("`{word}` names no term")),
                None => terms.tests.push(format!("*{term}*")),
                Some((_, "")) => return Err(format!("the term `{word}` names no pattern")),
                Some(("package", pattern)) => terms.packages.push(pattern.to_owned()),
                Some(("crate", pattern)) => terms.crates.push(pattern.to_owned()),
                Some(("test", pattern)) if pattern.contains('*') => terms.tests.push(pattern.to_owned()),
                Some(("test", name)) => {
                    terms.exact.insert(name.to_owned());
                }
                Some((_, pattern)) => {
                    let kinds: Vec<&str> = (CrateKind::ALL.into_iter().filter(|&kind| kind != CrateKind::Build))
                        .map(CrateKind::as_str)
                        .chain([DOCTEST])
                        .collect();
                    if !kinds.iter().any(|kind| glob(pattern, kind)) {
                        return Err(format!(
                            "`{pattern}` is no kind of a test: write one of {}",
                            kinds.join(", ")
                        ));
                    }
                    terms.kinds.push(pattern.to_owned());
                }
            }
            if excluded {
                selector.excluded.push(own);
            }
        }
        Ok(selector)
    }

    /// Whether a term of it, with or without `!`, names a test: a `test:` term, or a word that a name holds.
    #[must_use]
    pub fn names_tests(&self) -> bool {
        self.taken.names_tests() || self.excluded.iter().any(Terms::names_tests)
    }

    /// Whether a term with no `!` takes the kind `kind`. Only such a term brings the fuzz crates into `sr test`.
    #[must_use]
    pub fn takes_kind(&self, kind: CrateKind) -> bool {
        self.taken.kinds.iter().any(|term| glob(term, kind.as_str()))
    }

    /// Whether it takes the test with the identities `ids`. With no name, whether it can take a test of the crate.
    #[must_use]
    pub fn takes(&self, ids: &[TestIdentity<'_>]) -> bool {
        self.taken.meet(ids) != Some(false) && !(self.excluded.iter()).any(|terms| terms.meet(ids) == Some(true))
    }
}

/// Whether `pattern` takes the whole of `name`. Each `*` stands for any text, also an empty one.
pub(crate) fn glob(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(mut rest) = name.strip_prefix(parts.next().unwrap_or_default()) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        match rest.split_once(part) {
            Some((_, after)) => rest = after,
            None => return false,
        }
    }
    rest.ends_with(last)
}
