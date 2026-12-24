//! Compare feature-name rules on one workspace graph. Only the driver decides whether the project passes.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use rsc_lint::{
    Level, Limits,
    clippy::{
        CrateLevel, CratePolicy, Decision, LevelLimit, NEGATIVE_FEATURE_NAMES, REDUNDANT_FEATURE_NAMES, RulePolicy,
        workspace_features,
    },
};

use super::{
    CargoMember, DEFINITIONS, Diagnostic, Failure, Resolve, Root,
    catalog::{Catalog, Settings},
    incomplete, level_name, slashed, syntax,
};
use crate::{
    digest::Sink,
    engine::{Cx, Query, Reads, Value},
    format::{
        cfg::constant_condition,
        state::{Decoder, Persist, Writer, persist},
        toml,
    },
    model::Sym,
    project::{CLIPPY, CrateKind, Edition, Package, display},
};

pub(crate) struct Comparison {
    pub(crate) rule: &'static str,
    pub(crate) scope: String,
    pub(crate) source: String,
    pub(crate) primary: (String, Range<usize>),
    pub(crate) project: &'static str,
    pub(crate) setting: Option<(String, String)>,
    pub(crate) directive: Option<Range<usize>>,
    pub(crate) effective: &'static str,
    pub(crate) outcome: &'static str,
    pub(crate) findings: Arc<[Finding]>,
}

pub(crate) struct Finding {
    pub(crate) feature: String,
    pub(crate) message: String,
    pub(crate) help: String,
    pub(crate) manifest: Option<(String, toml::Span)>,
}

persist!(Finding {
    feature,
    message,
    help,
    manifest
});

impl Persist for Arc<[Finding]> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(std::mem::size_of_val(self.as_ref()) + 2 * size_of::<usize>());
        e.seq(self, |e, hit| hit.encode(e));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.allocation(2 * size_of::<usize>())?;
        Some(d.seq(Finding::decode)?.into())
    }
}

fn unavailable(message: String) -> Failure {
    vec![Diagnostic::error("SR8102", message)]
}

struct Member {
    package: Value<Package>,
    manifest: String,
    keys: Vec<Sym>,
}

// Only resolved keys can match. Read TOML again only for the members that own a navigation link.
async fn findings(
    cx: &mut impl Reads,
    root: &Root,
    mut members: Vec<Member>,
    rules: &[String],
) -> Result<Vec<(String, Arc<[Finding]>)>, Failure> {
    crate::project::cargo_order(cx, root, &mut members, |member| &member.package).await?;
    let mut hits = BTreeMap::<_, Vec<Finding>>::new();
    let mut remaining = Limits::default().findings;
    let selected = |name: &str| {
        if rules.iter().any(|rule| rule == name) {
            Level::Warn
        } else {
            Level::Allow
        }
    };
    {
        let names = cx.names().read();
        let keys = members
            .iter()
            .flat_map(|member| &member.keys)
            .map(|&key| names.text(key));
        // Each invoking crate decides whether to report these matches.
        for issue in workspace_features(
            keys,
            selected(NEGATIVE_FEATURE_NAMES),
            selected(REDUNDANT_FEATURE_NAMES),
        ) {
            remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| unavailable("the workspace exceeds the finding limit".to_owned()))?;
            hits.entry(issue.rule).or_default().push(Finding {
                feature: issue.name.to_owned(),
                message: issue.to_string(),
                help: issue.help(),
                manifest: None,
            });
        }
    }
    // A prefix and a suffix can select the same key, even for different rules.
    let mut pending = BTreeMap::<_, Vec<_>>::new();
    for hit in hits.values_mut().flatten() {
        pending.entry(hit.feature.as_str()).or_default().push(&mut hit.manifest);
    }
    for Member {
        manifest: path, keys, ..
    } in members
    {
        if pending.is_empty() {
            break;
        }
        // Remove the first occurrence even when its location is unknown.
        let mut links = {
            let names = cx.names().read();
            keys.into_iter()
                .filter_map(|key| pending.remove_entry(names.text(key)))
                .collect::<BTreeMap<_, _>>()
        };
        if links.is_empty() {
            continue;
        }
        let bytes = cx
            .read(&root.dir.join(&path))
            .await?
            .ok_or_else(|| unavailable(format!("missing manifest `{path}`")))?;
        let doc = toml::parse(&bytes).map_err(|_| unavailable(format!("cannot locate feature keys in `{path}`")))?;
        for table in ["features", if root.trial.is_some() { "dependencies" } else { "deps" }] {
            if let Ok(Some(entries)) = doc.table(doc.root(), table) {
                for (key, _) in doc.entries(entries) {
                    if let Some(targets) = links.remove(key.name.as_ref()) {
                        for link in targets {
                            *link = Some((path.clone(), key.span));
                        }
                    }
                }
            }
        }
    }
    Ok(hits
        .into_iter()
        .map(|(name, hits)| (name.to_owned(), hits.into()))
        .collect())
}

pub(super) async fn member_config(cx: &mut impl Reads, root: &Root, dir: &Path) -> Result<Option<String>, Failure> {
    for at in dir.ancestors().filter(|at| !at.as_os_str().is_empty()) {
        if let Some(config) = CLIPPY.at_root(cx, &root.dir.join(at)).await? {
            let path = config
                .strip_prefix(&root.dir)
                .expect("configuration inside the workspace");
            return Ok(Some(slashed(path)));
        }
    }
    Ok(None)
}

fn decision_name(decision: &Decision) -> &'static str {
    match decision {
        Decision::Level(level) => level_name(*level),
        Decision::Expect(_) => "expect",
    }
}

fn outcome(decision: &Decision, empty: bool) -> &'static str {
    match decision {
        Decision::Expect(_) if empty => "unmatched",
        Decision::Expect(_) => "matched",
        Decision::Level(Level::Allow) => "allowed",
        Decision::Level(_) if empty => "clean",
        Decision::Level(Level::Warn) => "warning",
        Decision::Level(Level::Deny | Level::Forbid) => "denied",
    }
}

/// Only the winning selectors can change the source decision. A feature edit changes the
/// workspace links independently. The source may raise a warning even when the project did not.
#[derive(Clone, Debug)]
pub(crate) struct Selectors {
    rules: Vec<(String, Option<(String, String)>)>,
    warnings: Option<String>,
    cap: Option<String>,
}

persist!(Selectors { rules, warnings, cap });

pub(crate) struct RootLevels;

impl Query for RootLevels {
    const NAME: &'static str = "LintRootLevels";
    type Key = ((Arc<Path>, PathBuf), Edition, Selectors);
    type Value = Vec<Applied>;

    async fn compute(cx: &mut Cx<'_>, ((root, path), edition, selectors): &Self::Key) -> Result<Self::Value, Failure> {
        let bytes = cx
            .read(&root.join(path))
            .await?
            .ok_or_else(|| unavailable(format!("missing crate root `{}`", slashed(path))))?;
        let tree = rsc_syntax::parse(&bytes, syntax(*edition));
        let directives = CratePolicy::read(&tree, Limits::default().work, constant_condition)
            .map_err(|error| incomplete(path, error))?
            .ok_or_else(|| unavailable(format!("cannot read the crate lint directives in `{}`", slashed(path))))?;
        let cap = selectors.cap.as_deref().map_or(Ok(Level::Forbid), super::level)?;
        let warnings = selectors.warnings.as_deref().map_or(Ok(Level::Warn), super::level)?;
        let mut levels = Vec::with_capacity(selectors.rules.len());
        for (name, selected) in &selectors.rules {
            let entry = rsc_lint::catalog::clippy(name)
                .ok_or_else(|| unavailable(format!("missing `{name}` in the pinned Clippy catalog")))?;
            let forced = selected.as_ref().is_some_and(|s| s.1 == "force-warn");
            let initial = if forced {
                Level::Warn
            } else {
                selected.as_ref().map_or(Ok(entry.default), |s| super::level(&s.1))?
            };
            let policy = RulePolicy::new(entry.name, entry.groups, initial, warnings)
                .with_project_selector(selected.as_ref().map(|s| s.0.as_str()))
                .with_limits(cap, forced);
            let level = directives.level(&policy).ok_or_else(|| {
                unavailable(format!(
                    "cannot resolve conditional or forbidden levels for `{name}` in `{}`",
                    slashed(path)
                ))
            })?;
            let project = if forced {
                "force-warn"
            } else {
                decision_name(&policy.decision().1)
            };
            levels.push(Applied { project, level });
        }
        Ok(levels)
    }
}

/// A source decision never stores a copy of the matches or the path of the winning manifest.
pub(crate) struct Applied {
    project: &'static str,
    level: CrateLevel,
}

// The state uses level names, pairs of byte offsets and a one-byte tag for the controlling limit.
impl Persist for Applied {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.str(self.project);
        e.str(decision_name(&self.level.decision));
        let offsets = |span: &Range<usize>| (span.start, span.end);
        if let Decision::Expect(span) = &self.level.decision {
            offsets(span).encode(e);
        }
        self.level.selector.as_ref().map(offsets).encode(e);
        e.tag(match self.level.limit {
            None => 0,
            Some(LevelLimit::Warnings) => 1,
            Some(LevelLimit::Cap) => 2,
        });
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let project = d.word(crate::project::manifest::LEVELS)?;
        let range = |d: &mut Decoder<'_>| {
            // Source offsets can exceed the number of bytes left in this record.
            let span = usize::decode(d)?..usize::decode(d)?;
            (!span.is_empty()).then_some(span)
        };
        let decision = match d.str()? {
            "expect" => Decision::Expect(range(d)?),
            name => Decision::Level(super::level(name).ok()?),
        };
        let selector = d.option(range)?;
        let limit = match d.u8()? {
            0 => None,
            1 => Some(LevelLimit::Warnings),
            2 => Some(LevelLimit::Cap),
            _ => return None,
        };
        Some(Self {
            project,
            level: CrateLevel {
                decision,
                selector,
                limit,
            },
        })
    }
}

struct Roots {
    workspace: usize,
    config: Option<String>,
    sources: Vec<(PathBuf, Edition)>,
}

persist!(Roots {
    workspace,
    config,
    sources
});

/// Keep the matches once per Cargo workspace. An edit to a Rust source leaves this fact intact.
pub(crate) struct Features {
    roots: Vec<Roots>,
    groups: Vec<Vec<(String, Arc<[Finding]>)>>,
}

persist!(Features { roots, groups });

pub(crate) struct WorkspaceFeatures;

impl Query for WorkspaceFeatures {
    const NAME: &'static str = "LintWorkspaceFeatures";
    type Key = (Root, Vec<String>);
    type Value = Features;

    async fn compute(cx: &mut Cx<'_>, (root, rules): &Self::Key) -> Result<Features, Failure> {
        let packages = cx.get::<Settings>(root).await?;
        let root_config = crate::plan::clippy_config(cx, &root.dir).await?.map(|path| {
            slashed(
                path.strip_prefix(&root.dir)
                    .expect("configuration at the workspace root"),
            )
        });
        let trial = root.trial.is_some();
        let mut workspaces = BTreeMap::new();
        let mut groups = Vec::new();
        let mut work = Limits::default().work;
        let mut roots = Vec::new();
        for (name, _) in packages.iter() {
            let dir = Path::new(if name == "." { "" } else { name });
            let package = if trial {
                cx.get::<CargoMember>(&(root.dir.to_path_buf(), slashed(dir), None))
                    .await?
            } else {
                cx.get::<Resolve>(&(root.clone(), dir.to_owned())).await?
            };
            // Cargo metadata omits the package of cargo-fuzz when it has its own workspace.
            let separate = if trial {
                crate::project::import::separate_trial(cx, root, dir).await?
            } else {
                crate::view::read::cargo_fuzz(package.metadata.as_deref())
                    && *cx
                        .get::<crate::project::DomainOf>(&(root.native(), dir.to_owned()))
                        .await?
                        != 0
            };
            let workspace = separate.then_some(dir);
            let config = member_config(cx, root, dir).await?.or_else(|| root_config.clone());
            let manifest = display(dir, if trial { "Cargo.toml" } else { crate::MANIFEST });
            work = work
                .checked_sub(package.features.len())
                .ok_or_else(|| unavailable("the workspace exceeds the feature limit".to_owned()))?;
            let names = cx.names().read();
            let mut keys: Vec<_> = package.features.iter().map(|f| f.name).collect();
            keys.sort_unstable_by_key(|&key| names.text(key));
            let mut sources = BTreeMap::new();
            for krate in &package.crates {
                if krate.kind.is_library() || krate.kind == CrateKind::Bin {
                    let source = dir.join(names.text(krate.path));
                    if sources
                        .insert(source, krate.edition)
                        .is_some_and(|previous| previous != krate.edition)
                    {
                        return Err(unavailable(format!("ambiguous crate edition in `{manifest}`")));
                    }
                }
            }
            if sources.is_empty() {
                return Err(unavailable(format!("no library or binary root in `{manifest}`")));
            }
            let group = *workspaces.entry(workspace).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[group].push(Member {
                package,
                manifest,
                keys,
            });
            roots.push(Roots {
                workspace: group,
                config,
                sources: sources.into_iter().collect(),
            });
        }
        let mut shared = Vec::with_capacity(groups.len());
        for members in groups {
            shared.push(findings(cx, root, members, rules).await?);
        }
        Ok(Features { roots, groups: shared })
    }
}

pub(crate) async fn workspace(
    cx: &mut impl Reads,
    root: &Root,
    rules: &BTreeSet<&str>,
) -> Result<(Vec<Comparison>, Vec<Diagnostic>), Failure> {
    let packages = cx.get::<Settings>(root).await?;
    let definitions = cx.read(&root.dir.join(DEFINITIONS)).await?;
    let bytes: &[u8] = definitions.as_deref().map_or(&[], |bytes| bytes);
    let catalog = Catalog::read(bytes, &packages)?;
    let entries = rules
        .iter()
        .map(|name| rsc_lint::catalog::clippy(name).expect("pinned comparison rule"))
        .collect::<Vec<_>>();
    let key = (root.clone(), rules.iter().map(|name| (*name).to_owned()).collect());
    let features = cx.get::<WorkspaceFeatures>(&key).await?;
    if features.roots.len() != catalog.scopes.len() {
        return Err(unavailable("incomplete workspace policy".to_owned()));
    }
    let mut remaining = Limits::default().findings;
    let mut reports = Vec::new();
    for (
        scope,
        Roots {
            workspace,
            config,
            sources,
        },
    ) in catalog.scopes.iter().zip(&features.roots)
    {
        let findings = features
            .groups
            .get(*workspace)
            .ok_or_else(|| unavailable("missing workspace features".to_owned()))?;
        let policies = Selectors {
            rules: entries
                .iter()
                .map(|&entry| {
                    let direct = scope.selected(entry).map(|s| (s.0.clone(), s.1.clone()));
                    (entry.name.to_owned(), direct)
                })
                .collect(),
            warnings: scope.limiter(LevelLimit::Warnings).map(|s| s.1.clone()),
            cap: scope.limiter(LevelLimit::Cap).map(|s| s.1.clone()),
        };
        let instances = std::iter::repeat_n(policies, sources.len());
        for ((path, edition), selectors) in sources.iter().zip(instances) {
            let source = slashed(path);
            let key = ((root.dir.clone(), path.clone()), *edition, selectors);
            let levels = cx.get::<RootLevels>(&key).await?;
            if levels.len() != entries.len() {
                return Err(unavailable(format!("incomplete source policy in `{source}`")));
            }
            for (entry, Applied { project, level }) in entries.iter().zip(levels.iter()) {
                let setting = match level.limit {
                    Some(limit) => Some(
                        scope
                            .limiter(limit)
                            .ok_or_else(|| unavailable(format!("missing limit in `{source}`")))?,
                    ),
                    None => scope.project(*entry),
                };
                let candidates = findings
                    .iter()
                    .find(|(name, _)| name == entry.name)
                    .map(|(_, hits)| hits);
                let decision = &level.decision;
                let outcome = outcome(decision, candidates.is_none());
                let hits = if matches!(decision, Decision::Level(Level::Warn | Level::Deny | Level::Forbid)) {
                    candidates.cloned().unwrap_or_default()
                } else {
                    Arc::default()
                };
                remaining = remaining
                    .checked_sub(hits.len())
                    .ok_or_else(|| unavailable("the workspace exceeds the finding limit".to_owned()))?;
                reports.push(Comparison {
                    rule: entry.name,
                    scope: scope.name.to_owned(),
                    setting: setting.map(|s| (s.0.clone(), s.2.clone())),
                    primary: (config.clone().unwrap_or_else(|| source.clone()), 0..0),
                    source: source.clone(),
                    project,
                    directive: level.selector.clone(),
                    effective: decision_name(decision),
                    outcome,
                    findings: hits,
                });
            }
        }
    }
    Ok((reports, catalog.notices))
}
