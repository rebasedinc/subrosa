//! One source and grammar select the tree. Each operation keeps only the inputs that affect its result.

use std::{borrow::Cow, collections::BTreeMap, ops::Range};

use rsc_lint::{Level, Limits};
use rsc_syntax::SyntaxTree;

use super::{B3, Error, rt};
use crate::{
    diagnostic::Diagnostic,
    digest::{Domain, Encoder},
    project::{
        self,
        lint::{self, Policy},
    },
};

const POLICY_BYTES: usize = 1024 * 1024;
const LEVELS: usize = 1026;

/// Only the worker that wins admission copies the policy.
#[derive(Clone, Copy, Debug)]
pub enum Action<'a> {
    /// Read syntax, including recovery diagnostics.
    Syntax,
    /// Format this tree under the selected style.
    Format(rsc_fmt::Options),
    /// Check captured workspace definitions and effective levels.
    Lint {
        /// Contents of the workspace rule file.
        definitions: &'a [u8],
        /// Overrides after project policy resolution.
        levels: &'a BTreeMap<String, Level>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Key {
    Syntax,
    Format(rsc_fmt::Options),
    Lint(B3),
}

impl Key {
    /// Identify equal answers across invocations. Only a live ResultId authorizes reuse.
    pub(super) fn fingerprint(self, project: B3, source: super::Source) -> B3 {
        let mut out = Encoder::new(Domain::Fingerprint);
        out.str("editor analysis");
        out.digest(&project);
        out.digest(&source.digest);
        out.str(source.edition.as_str());
        out.bool(source.expression);
        match self {
            Self::Syntax => out.str("syntax"),
            Self::Format(options) => {
                out.str("format");
                out.u8(options.style_edition as u8);
                out.u64(options.width.max_width() as u64);
                out.u8(options.width.heuristics() as u8);
                out.u8(options.newline_style as u8);
            }
            Self::Lint(policy) => {
                out.str("lint");
                out.digest(&policy);
            }
        }
        out.finish()
    }

    pub(super) fn new(action: Action<'_>) -> Result<Self, Error> {
        Ok(match action {
            Action::Syntax => Self::Syntax,
            Action::Format(options) => Self::Format(options),
            Action::Lint { definitions, levels } => {
                if definitions.len() > POLICY_BYTES
                    || levels.len() > LEVELS
                    || levels.keys().map(String::len).sum::<usize>() > POLICY_BYTES
                {
                    return Err(Error::Limit("lint policy"));
                }
                let mut out = Encoder::new(Domain::Fingerprint);
                out.str("editor structural lint");
                out.bytes(definitions);
                out.u64(levels.len() as u64);
                for (name, &level) in levels {
                    out.str(name);
                    out.u8(level as u8);
                }
                Self::Lint(out.finish())
            }
        })
    }
}

/// One registry per result. Repeated findings share each rule's name, level and message.
#[derive(Debug)]
pub struct Findings {
    /// The ordered names, levels and messages from the project policy.
    pub rules: Vec<(String, String, String)>,
    /// Rule index, original byte range and optional expected rule index.
    pub hits: Vec<(usize, Range<usize>, Option<usize>)>,
}

#[derive(Debug)]
pub(super) enum Output {
    Syntax,
    Format(Option<Vec<u8>>),
    Lint(Findings),
    Incomplete(Vec<Diagnostic>),
}

impl Output {
    fn bytes(&self) -> usize {
        match self {
            Self::Syntax | Self::Format(None) => 0,
            Self::Format(Some(text)) => text.capacity(),
            Self::Lint(Findings { rules, hits }) => {
                rules.capacity() * size_of::<lint::Rule>()
                    + hits.capacity() * size_of::<(usize, Range<usize>, Option<usize>)>()
                    + rules
                        .iter()
                        .map(|(name, level, message)| name.capacity() + level.capacity() + message.capacity())
                        .sum::<usize>()
            }
            Self::Incomplete(errors) => {
                errors.capacity() * size_of::<Diagnostic>() + errors.iter().map(Diagnostic::allocated).sum::<usize>()
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Answer {
    pub(super) key: Key,
    pub(super) output: Output,
    _charge: rt::Reservation,
}

pub(super) enum Job {
    Syntax,
    Format(rsc_fmt::Options),
    Lint(Vec<u8>, BTreeMap<String, Level>, rt::Reservation),
}

impl Job {
    pub(super) fn capture(action: Action<'_>, budget: &rt::Budget) -> Result<Self, Error> {
        Ok(match action {
            Action::Syntax => Self::Syntax,
            Action::Format(options) => Self::Format(options),
            Action::Lint { definitions, levels } => {
                let bytes = definitions.len() + levels.keys().map(String::len).sum::<usize>() + 128 * levels.len();
                let charge = budget
                    .reserve(bytes)
                    .map_err(|_| Error::Limit("pending policy bytes"))?;
                Self::Lint(definitions.to_vec(), levels.clone(), charge)
            }
        })
    }

    pub(super) fn run(self, key: Key, tree: &SyntaxTree<'_>, budget: &rt::Budget) -> Result<Answer, Error> {
        let workspace = match self {
            Self::Syntax => 0,
            Self::Format(_) => 1024 * 1024 + tree.source().len() * 256,
            Self::Lint(..) => 16 * 1024 * 1024 + tree.source().len() * 128,
        };
        let mut charge = budget
            .reserve(workspace)
            .map_err(|_| Error::Limit("analysis workspace"))?;
        let output = match self {
            Self::Syntax => Output::Syntax,
            Self::Format(options) => match project::format_tree(tree, options) {
                Ok(Cow::Owned(text)) => Output::Format(Some(text)),
                Ok(Cow::Borrowed(_)) => Output::Format(None),
                Err(error) => Output::Incomplete(vec![error]),
            },
            Self::Lint(definitions, levels, _held) => check(tree, &definitions, levels),
        };
        charge
            .resize(output.bytes())
            .map_err(|_| Error::Limit("answer bytes"))?;
        Ok(Answer {
            key,
            output,
            _charge: charge,
        })
    }
}

fn incomplete(code: &'static str, range: Range<usize>, reason: String) -> Output {
    Output::Incomplete(vec![Diagnostic::error(code, &reason).label(range, reason)])
}

fn check(tree: &SyntaxTree<'_>, definitions: &[u8], levels: BTreeMap<String, Level>) -> Output {
    let policy = match Policy::compile(definitions, Some(&B3::of(definitions)), levels) {
        Ok(policy) => policy,
        Err(errors) => return Output::Incomplete(errors),
    };
    let found = match policy.rules.check(tree, Limits::default()) {
        Ok(found) => found,
        Err(error) => {
            let (range, reason) = lint::check_error(error);
            return incomplete("SR8102", range, reason);
        }
    };
    let hits = found
        .into_iter()
        .map(|finding| {
            (
                policy.indices[finding.rule],
                finding.range,
                finding.expected_rule.map(|name| policy.indices[name]),
            )
        })
        .collect();
    Output::Lint(Findings {
        rules: policy.registry,
        hits,
    })
}

/// Verified output and the original bytes. No second edit buffer is necessary.
#[derive(Debug)]
pub struct Changes<'a> {
    source: &'a [u8],
    pub(super) text: &'a [u8],
}

impl<'a> Changes<'a> {
    pub(crate) fn new(source: &'a [u8], text: Option<&'a [u8]>) -> Self {
        Self {
            source,
            text: text.unwrap_or(source),
        }
    }

    /// Yield disjoint ASCII replacements. A length or encoding change needs a whole-buffer edit.
    pub fn edits(&self) -> impl Iterator<Item = (Range<usize>, &'a [u8])> {
        let Self { source, text } = *self;
        let whole = source.len() != text.len()
            || source
                .iter()
                .zip(text)
                .any(|(a, b)| a != b && !(a.is_ascii() && b.is_ascii()));
        let mut at = 0;
        std::iter::from_fn(move || {
            if whole {
                return (std::mem::replace(&mut at, 1) == 0).then_some((0..source.len(), text));
            }
            while at < source.len() && source[at] == text[at] {
                at += 1;
            }
            let start = at;
            while at < source.len() && source[at] != text[at] {
                at += 1;
            }
            (start < at).then_some((start..at, &text[start..at]))
        })
    }
}
