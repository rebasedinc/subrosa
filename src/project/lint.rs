//! Native rules read the same manifest, source listing and captured bytes as the build.
//! The outer query owns the policy. A source check depends only on its edition and the rules that can change a match.

// The catalog, the comparisons with Clippy and the checked Clippy edits belong to the native linter alone.
#[cfg(feature = "toolchain")]
pub(crate) mod catalog;
#[cfg(feature = "toolchain")]
pub(crate) mod compare;
#[cfg(feature = "toolchain")]
pub(crate) mod edits;
#[cfg(feature = "toolchain")]
pub(crate) mod krate;
mod modules;
#[cfg(feature = "toolchain")]
pub(crate) mod record;

pub(super) use modules::ModuleScopes;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use rsc_lint::{CheckError, DefinitionProblem, ExampleError, Level, Limits, Origin, RuleFile, Rules};

use super::{
    Edition, Lint, Load, Manifest, Resolve, Root, RustSources,
    import::{CargoMember, CargoMembership},
    role, syntax,
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    engine::{Cx, Failure, Query, Reads, Value},
    sys::fs::{normal, slashed},
};

pub(crate) const DEFINITIONS: &str = "subrosa.rules";

pub(crate) type Example = (String, Vec<(usize, usize)>);
pub(crate) type Rule = (String, String, String);
pub(crate) type Hit = (usize, (usize, usize), Option<String>);
pub(crate) type File = (PathBuf, B3, Vec<Hit>);
pub(crate) type Report = (PathBuf, (B3, Vec<Rule>), Vec<File>);

pub(crate) struct Check;
pub(crate) struct CheckedSource;

impl Query for CheckedSource {
    const NAME: &'static str = "LintSource";
    type Key = (PathBuf, (Edition, bool), B3);
    type Value = Vec<File>;

    // Only Check holds the compiled rules. It replaces this record after an input changes.
    async fn compute(_: &mut Cx<'_>, _: &Self::Key) -> Result<Self::Value, Failure> {
        Err(Vec::new())
    }
}

impl Query for Check {
    const NAME: &'static str = "NativeLint";
    type Key = (Root, Option<PathBuf>, Option<Example>);
    type Value = Vec<Report>;

    async fn compute(cx: &mut Cx<'_>, (root, selected, example): &Self::Key) -> Result<Self::Value, Failure> {
        // TrialLowering selects a build toolchain. Structural policy only needs each member's sources and edition.
        let members = Members::load(cx, root).await?;
        let dirs = members.dirs();
        let definitions = cx.take_hashed(&root.dir.join(DEFINITIONS)).await?;
        let bytes: &[u8] = definitions.as_ref().map_or(&[], |(_, raw)| raw);
        let owner = selected.as_ref().and_then(|path| owner(&dirs, path));
        let mut reports = Vec::new();
        let mut remaining = Limits::default().findings;
        for dir in dirs {
            if selected.is_some() && owner != Some(dir) {
                continue;
            }
            let package = package(cx, root, dir).await?;
            let levels = if example.is_some() {
                BTreeMap::new()
            } else {
                levels(cx, root, dir, package.apart).await?
            };
            let policy = Policy::compile(bytes, definitions.as_ref().map(|pair| &pair.0), levels)?;
            let mut revision = Encoder::new(Domain::Fingerprint);
            revision.digest(&policy.revision);
            revision.option(example.as_ref(), |out, (name, ranges)| {
                out.str(name);
                out.seq(ranges, |out, &(start, end)| {
                    out.u64(start as u64);
                    out.u64(end as u64);
                });
            });
            let inherit = example.is_none() && policy.rules.needs_syntax();
            let sources = sources(cx, root, &package, selected.as_ref(), inherit).await?;
            let mut checked = BTreeMap::new();
            // Visit crate roots first. An inherited expectation replaces the standalone result for its child.
            for (file, &context) in sources
                .iter()
                .filter(|(_, context)| context.1)
                .chain(sources.iter().filter(|(_, context)| !context.1))
            {
                if checked.contains_key(file) {
                    continue;
                }
                cx.cooperate().await;
                let key = (root.dir.join(file), context, policy.matching);
                let files = policy.check(cx, &key, &root.dir, (dir, file), example.as_ref()).await?;
                if selected
                    .as_ref()
                    .is_some_and(|wanted| !files.iter().any(|(path, ..)| path == wanted))
                {
                    continue;
                }
                for (path, digest, hits) in files {
                    revision.str(&slashed(&path));
                    revision.str(context.0.as_str());
                    revision.digest(&digest);
                    checked.insert(path, (digest, hits));
                }
            }
            let mut files = Vec::new();
            for (path, (digest, hits)) in checked {
                if selected.as_ref().is_some_and(|wanted| *wanted != path) {
                    continue;
                }
                remaining = remaining
                    .checked_sub(hits.len())
                    .ok_or_else(|| vec![Diagnostic::error("SR8102", "the workspace exceeds the finding limit")])?;
                files.push((path, digest, hits));
            }
            reports.push((dir.to_path_buf(), (revision.finish(), policy.registry), files));
        }
        if reports.is_empty() {
            return Err(vec![Diagnostic::error(
                "SR8102",
                "no workspace package covers this selection",
            )]);
        }
        Ok(reports)
    }
}

pub(super) enum Members {
    Native(Value<super::Outline>),
    Trial(Value<<CargoMembership as Query>::Value>),
}

impl Members {
    pub(super) async fn load(cx: &mut impl Reads, root: &Root) -> Result<Self, Failure> {
        if root.trial.is_some() {
            cx.get::<CargoMembership>(&root.dir.to_path_buf())
                .await
                .map(Self::Trial)
        } else {
            cx.get::<Load>(root).await.map(Self::Native)
        }
    }

    pub(super) fn dirs(&self) -> Vec<&Path> {
        match self {
            Self::Native(native) => native.packages.iter().collect(),
            Self::Trial(cargo) => cargo.members.iter().map(|member| Path::new(&member.dir)).collect(),
        }
    }
}

fn owner<'a>(dirs: &[&'a Path], path: &Path) -> Option<&'a Path> {
    super::owner(dirs.iter().map(|&dir| (dir, dir)), path)
}

pub(super) async fn package(cx: &mut impl Reads, root: &Root, dir: &Path) -> Result<Value<super::Package>, Failure> {
    if root.trial.is_some() {
        cx.get::<CargoMember>(&(root.dir.to_path_buf(), slashed(dir), None))
            .await
    } else {
        cx.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await
    }
}

pub(super) async fn levels(
    cx: &mut impl Reads,
    root: &Root,
    dir: &Path,
    apart: bool,
) -> Result<BTreeMap<String, Level>, Failure> {
    if root.trial.is_some() {
        return Ok(BTreeMap::new());
    }
    let mut levels = BTreeMap::new();
    let inherited = std::iter::once(Path::new("")).filter(|_| !apart);
    for at in inherited.chain(Some(dir).filter(|dir| !dir.as_os_str().is_empty())) {
        let draft = cx
            .get::<Manifest>(&(root.native(), at.to_path_buf(), role(root, at)))
            .await?;
        let Some(draft) = draft.as_ref() else { continue };
        let lints = if at.as_os_str().is_empty() {
            &draft.settings.lints
        } else {
            &draft.package.as_ref().expect("resolved member").lints
        };
        apply_native(&mut levels, lints)?;
    }
    Ok(levels)
}

/// Select the same member and effective levels as a one-file structural check.
pub(crate) async fn for_file(
    cx: &mut impl Reads,
    root: &Root,
    path: &Path,
) -> Result<(Value<super::Package>, BTreeMap<String, Level>), Failure> {
    let members = Members::load(cx, root).await?;
    let dir = owner(&members.dirs(), path).ok_or_else(|| {
        vec![Diagnostic::error(
            "SR4003",
            format!("no member owns `{}`", path.display()),
        )]
    })?;
    let package = package(cx, root, dir).await?;
    let levels = levels(cx, root, dir, package.apart).await?;
    Ok((package, levels))
}

fn level(text: &str) -> Result<Level, Failure> {
    match text {
        "allow" => Ok(Level::Allow),
        "warn" => Ok(Level::Warn),
        "deny" => Ok(Level::Deny),
        "forbid" => Ok(Level::Forbid),
        other => Err(vec![Diagnostic::error("SR8101", format!("invalid level `{other}`"))]),
    }
}

fn apply_native(levels: &mut BTreeMap<String, Level>, lints: &[Lint]) -> Result<(), Failure> {
    for lint in lints.iter().filter(|lint| lint.native()) {
        let level = level(lint.level)?;
        if levels.insert(lint.name.clone(), level) == Some(Level::Forbid) && level != Level::Forbid {
            return Err(vec![Diagnostic::error(
                "SR8101",
                format!("cannot lower forbidden rule `{}`", lint.name),
            )]);
        }
    }
    Ok(())
}

async fn sources(
    cx: &mut Cx<'_>,
    root: &Root,
    package: &super::Package,
    selected: Option<&PathBuf>,
    inherit: bool,
) -> Result<BTreeMap<PathBuf, (Edition, bool)>, Failure> {
    let dir = &package.dir;
    let mut sources = BTreeMap::new();
    if let Some(path) = selected {
        sources.insert(path.clone(), (package.edition, false));
        if inherit && let Ok(child) = path.strip_prefix(dir) {
            let roots = package
                .crates
                .iter()
                .map(|krate| (PathBuf::from(cx.names().read().text(krate.path)), krate.edition))
                .collect();
            let scopes = cx
                .get::<ModuleScopes>(&(root.dir.join(dir), package.edition, roots))
                .await?;
            for (parent, children) in scopes.iter() {
                if children.binary_search_by(|path| path.as_path().cmp(child)).is_ok() {
                    sources.insert(dir.join(parent), (package.edition, false));
                }
            }
        }
    } else {
        for (_, path) in cx.get::<RustSources>(&root.dir.join(dir)).await?.iter() {
            let path = path.strip_prefix(&root.dir).expect("package source");
            if path.to_str().is_none() {
                return Err(vec![super::not_utf8(path, "native lint source")]);
            }
            sources.insert(path.to_owned(), (package.edition, false));
        }
    }
    for krate in &package.crates {
        let path = dir.join(cx.names().read().text(krate.path));
        if selected.is_none() || sources.contains_key(&path) {
            sources.insert(path, (krate.edition, true));
        }
    }

    Ok(sources)
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Allow => "allow",
        Level::Warn => "warn",
        Level::Deny => "deny",
        Level::Forbid => "forbid",
    }
}

pub(crate) struct Policy<'a> {
    pub(crate) rules: Rules<'a>,
    pub(crate) indices: BTreeMap<&'a str, usize>,
    pub(crate) registry: Vec<Rule>,
    revision: B3,
    matching: B3,
}

impl<'a> Policy<'a> {
    fn rules(bytes: &'a [u8], mut levels: BTreeMap<String, Level>) -> Result<Rules<'a>, Failure> {
        let rules = Rules::compile(
            &[RuleFile {
                name: DEFINITIONS,
                bytes,
            }],
            |name, default| levels.remove(name).unwrap_or(default),
        )
        .map_err(|error| {
            let cause = match error.problem {
                DefinitionProblem::Limit => "the definitions exceed the size or rule limit",
                DefinitionProblem::Encoding => "the definition is not UTF-8",
                DefinitionProblem::Version => "start the definition with `v1`",
                DefinitionProblem::Name => "use a name such as `workspace::my_rule`",
                DefinitionProblem::Duplicate(_) => "this rule already has a definition",
                DefinitionProblem::Input => "use an `attribute`, `macro`, `method`, `call` or `path` pattern",
                DefinitionProblem::Attribute => {
                    "give an attribute or method name, or a path for a macro, call or path pattern"
                }
                DefinitionProblem::Predicate => "use a supported attribute predicate",
                DefinitionProblem::Message => "give one message after `=>`",
            };
            vec![
                Diagnostic::error("SR8101", format!("{DEFINITIONS} at {:?} — {cause}", error.range))
                    .label(error.range, cause),
            ]
        })?;
        if let Some(name) = levels.keys().next() {
            return Err(vec![Diagnostic::error(
                "SR8101",
                format!("unknown native lint `{name}`"),
            )]);
        }
        Ok(rules)
    }

    pub(crate) fn compile(
        bytes: &'a [u8],
        definition: Option<&B3>,
        levels: BTreeMap<String, Level>,
    ) -> Result<Self, Failure> {
        let rules = Self::rules(bytes, levels)?;
        let mut revision = Encoder::new(Domain::Fingerprint);
        revision.str("sr lint");
        revision.option(definition, |out, hash| out.digest(hash));
        let mut matching = Encoder::new(Domain::Fingerprint);
        matching.str("sr lint patterns");
        let mut registry = Vec::new();
        let mut indices = BTreeMap::new();
        for (index, rule) in rules.iter().enumerate() {
            let level = level_name(rule.level);
            indices.insert(rule.name, index);
            revision.str(rule.name);
            revision.str(level);
            matching.str(rule.name);
            matching.bool(rule.level == Level::Allow);
            matching.bool(rule.level == Level::Forbid);
            if let Origin::Workspace { range, .. } = &rule.origin {
                // Match identity excludes the diagnostic text of a validated single-line definition.
                let tail = &bytes[range.end..];
                let line = tail.split(|b| *b == b'\n').next().unwrap_or_default();
                matching.bytes(
                    line.trim_ascii_end()
                        .strip_suffix(rule.message.as_bytes())
                        .unwrap_or(line),
                );
            }
            registry.push((rule.name.to_owned(), level.to_owned(), rule.message.to_owned()));
        }
        let matching = matching.finish();

        Ok(Self {
            rules,
            indices,
            registry,
            matching,
            revision: revision.finish(),
        })
    }

    fn hit(&self, hit: &rsc_lint::Finding<'_>) -> Hit {
        (
            self.indices[hit.rule],
            (hit.range.start, hit.range.end),
            hit.expected_rule.map(str::to_owned),
        )
    }

    async fn check(
        &self,
        cx: &mut Cx<'_>,
        key: &<CheckedSource as Query>::Key,
        root: &Path,
        (dir, file): (&Path, &Path),
        example: Option<&Example>,
    ) -> Result<Vec<File>, Failure> {
        if example.is_none()
            && let Some(saved) = cx.recall::<CheckedSource>(key, |_| true).await?
        {
            return Ok((*saved).clone());
        }
        let since = cx.mark();
        let Some((digest, source)) = cx.take_hashed(&key.0).await? else {
            return Err(vec![Diagnostic::error(
                "SR8102",
                format!("missing source `{}`", file.display()),
            )]);
        };
        let empty = || vec![(file.to_owned(), digest, Vec::new())];
        if !self.rules.needs_syntax() {
            return Ok(empty());
        }
        let (edition, crate_root) = key.1;
        let mut tree = rsc_syntax::parse(&source, syntax(edition));
        if !crate_root
            && tree
                .diagnostics()
                .iter()
                .any(|error| error.reason == rsc_syntax::ParseError::Expected("item"))
            && cx
                .get::<ExpressionFiles>(&(root.join(dir), edition))
                .await?
                .binary_search(&key.0)
                .is_ok()
        {
            tree = rsc_syntax::parse_expression(&source, syntax(edition));
        }
        let failure = |error| incomplete(file, error);
        if let Some((name, expected)) = example {
            let checked = self.rules.check_file(&tree, Limits::default()).map_err(failure)?;
            let ranges: Vec<_> = expected.iter().map(|&(a, b)| a..b).collect();
            checked.verify_example(name, &ranges).map_err(|error| {
                let reason = match error {
                    ExampleError::UnknownRule(_) => "unknown rule".to_owned(),
                    ExampleError::Disabled(_) => "disabled rule".to_owned(),
                    ExampleError::Mismatch { expected, actual, .. } => {
                        let expected = expected.map_or_else(|| "no finding".to_owned(), |range| format!("{range:?}"));
                        let actual = actual.map_or_else(
                            || "no finding".to_owned(),
                            |hit| format!("{} at {:?}", hit.rule, hit.range),
                        );
                        format!("expected {expected}, found {actual}")
                    }
                };
                vec![Diagnostic::error(
                    "SR8104",
                    format!("example for `{name}` failed — {reason}"),
                )]
            })?;
            return Ok(empty());
        }
        let files = match self.rules.check(&tree, Limits::default()) {
            Ok(hits) => vec![(file.to_owned(), digest, hits.iter().map(|hit| self.hit(hit)).collect())],
            Err(CheckError::ExternalModule(_)) => self.linked(cx, root, (dir, file), digest, &tree, crate_root).await?,
            Err(error) => return Err(failure(error)),
        };
        cx.remember::<CheckedSource>(key, files.clone(), since).await?;
        Ok(files)
    }
}

/// Each failure names the physical range selected by rsc. An invalid encoding can still give a byte range.
fn incomplete(path: &Path, error: CheckError<'_>) -> Failure {
    let (range, reason) = check_error(error);
    vec![Diagnostic::error("SR8102", format!("{} at {range:?} — {reason}", slashed(path))).label(range, reason)]
}

pub(crate) fn check_error(error: CheckError<'_>) -> (std::ops::Range<usize>, String) {
    match error {
        CheckError::Syntax(diagnostic) => (diagnostic.range, super::syntax_reason(diagnostic.reason)),
        CheckError::Work(range) => (range, "the check exceeds the work limit".to_owned()),
        CheckError::RuleLimit { rule, range, .. } => (range, format!("`{rule}` exceeds the work or finding limit")),
        CheckError::InvalidExpectation(range) => (range, "invalid expectation arguments".to_owned()),
        CheckError::ExpectationScope(range) => (range, "cannot determine the scope of this expectation".to_owned()),
        CheckError::ExternalModule(range) => (range, "this expectation requires the child module".to_owned()),
        CheckError::UnknownExpectation(range) => (range, "this expectation names an unknown rule".to_owned()),
        CheckError::ForbiddenExpectation(range) => (range, "a forbidden rule cannot take an expectation".to_owned()),
        CheckError::DuplicateExpectation(range) => (range, "this scope already expects the rule".to_owned()),
    }
}

/// A file can contain an expression when an authored include uses it in expression position.
/// Each captured call site participates in invalidation. The editor selects grammar before it parses a draft.
pub(crate) struct ExpressionFiles;

impl Query for ExpressionFiles {
    const NAME: &'static str = "LintExpressionFiles";
    type Key = (PathBuf, Edition);
    type Value = Vec<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, (dir, edition): &Self::Key) -> Result<Self::Value, Failure> {
        use rsc_syntax::NodeKind;
        let mut sites = BTreeMap::new();
        for (_, path) in cx.get::<RustSources>(dir).await?.iter() {
            let Some(bytes) = cx.take(path).await? else { continue };
            if !str::from_utf8(&bytes).is_ok_and(|text| text.contains("include")) {
                continue;
            }
            let tree = rsc_syntax::parse(&bytes, syntax(*edition));
            if tree
                .diagnostics()
                .iter()
                .any(rsc_syntax::ParseDiagnostic::rejects_parse)
            {
                continue;
            }
            for node in tree
                .root()
                .descendants_pruned(|kind| matches!(kind, NodeKind::Attribute | NodeKind::TokenTree))
            {
                let mut children = node.child_nodes();
                let (Some(callee), Some(args)) = (children.next(), children.next()) else {
                    continue;
                };
                if callee.kind() != NodeKind::Path || callee.text() != b"include" || args.kind() != NodeKind::TokenTree
                {
                    continue;
                }
                let Some(literal) = args.text().strip_prefix(b"(").and_then(|s| s.strip_suffix(b")")) else {
                    continue;
                };
                let Some(name) = literal
                    .trim_ascii()
                    .strip_prefix(b"\"")
                    .and_then(|s| s.strip_suffix(b"\""))
                else {
                    continue;
                };
                let Ok(name) = str::from_utf8(name) else { continue };
                if name.contains(['\\', '"']) {
                    continue;
                }
                let source = normal(&path.with_file_name(name));
                let expression = node.kind() == NodeKind::Expression;
                sites
                    .entry(source)
                    .and_modify(|valid| *valid &= expression)
                    .or_insert(expression);
            }
        }
        Ok(sites
            .into_iter()
            .filter_map(|(path, expression)| expression.then_some(path))
            .collect())
    }
}
