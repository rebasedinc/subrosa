//! Project tools use the ordinary resolver with one host root per tool.

use super::*;

pub(super) struct Declaration {
    pub(super) name: String,
    spec: project::Requirement,
    from: Option<String>,
    requirement: String,
}

impl Declaration {
    pub(super) fn new(spec: &project::Requirement, from: Option<Sym>, names: &Interner) -> Self {
        let name = names.text(spec.name).to_owned();
        let from = from.map(|symbol| names.text(symbol).to_owned());
        let mut parts = Vec::new();
        if let Some(library) = &from {
            parts.push(format!("version-from = {}", toml::quote(library)));
        } else if let Some(version) = &spec.version {
            parts.push(format!("version = {}", toml::quote(&version.to_string())));
        }
        source_parts(&spec.source, &mut parts);
        Self {
            name,
            spec: spec.clone(),
            from,
            requirement: parts.join(", "),
        }
    }

    pub(super) fn matches(&self, tool: &lock::Tool) -> bool {
        self.name == tool.name && self.requirement == tool.requirement
    }

    pub(super) fn request(
        &self,
        owner: Sym,
        base: &ResolveRequest,
        application: &[Package],
    ) -> Result<ResolveRequest, Failure> {
        let mut spec = self.spec.clone();
        if let Some(library) = &self.from {
            let mut versions = application
                .iter()
                .filter(|package| lock::name_of(&package.identity) == library);
            let Some(version) = versions.next().filter(|_| versions.next().is_none()) else {
                return Err(vec![Diagnostic::error(
                    "SR6008",
                    format!(
                        "tool `{}` needs exactly one locked package named `{library}`",
                        self.name
                    ),
                )]);
            };
            spec.version = Some(
                VersionReq::parse(&format!("={}", version.version))
                    .map_err(|_| vec![Diagnostic::error("SR6007", "the locked tool version is invalid")])?,
            );
        }
        let path = format!("tools.{}", self.name);
        let requirement = super::super::Requirement {
            id: Key {
                manifest: crate::MANIFEST.to_owned(),
                path: path.clone(),
            },
            entry: path,
            member: 0,
            targets: None,
            dep: Dep {
                name: spec.name,
                class: DepClass::Normal,
                krate: None,
                target: Target::External(Box::new(spec)),
                spec: None,
            },
        };
        Ok(ResolveRequest {
            roots: vec![super::super::Member {
                name: owner,
                dir: PathBuf::new(),
                links: None,
                rust_version: None,
                version: None,
            }],
            requirements: vec![requirement],
            removed: Vec::new(),
            targets: Vec::new(),
            policy: base.policy.clone(),
            patches: base.patches.clone(),
            indexes: base.indexes.clone(),
            registries: base.registries.clone(),
        })
    }
}

/// Solves one tool under the project policy. Only this tool's previous records supply preferences.
pub(super) async fn solve_tool<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    location: (&Root, &str),
    request: &ResolveRequest,
    declaration: &Declaration,
    old: Option<&Read>,
    settings: (Option<&Update>, i64),
) -> Result<
    (
        lock::Tool,
        Stats,
        Vec<Diagnostic>,
        Vec<(Source, Arc<super::super::LogEntry>)>,
    ),
    Failure,
> {
    let (update, now) = settings;
    let scope = |lock: &Lock| Lock {
        packages: lock
            .tools
            .iter()
            .find(|tool| tool.name == declaration.name)
            .map(|tool| tool.packages.clone())
            .unwrap_or_default(),
        ..Lock::default()
    };
    let previous = old.map(|read| match read {
        Read::One(lock) => Read::One(scope(lock)),
        Read::Merge(ours, theirs) => Read::Merge(scope(ours), scope(theirs)),
    });
    let mut prefer = Arc::new(preferences(previous.as_ref(), cx.names(), update, Some(request)).map_err(resource)?);
    let (solution, said, more) = solve_default(cx, metadata, location, request, &mut prefer, Settle::Lock, now).await?;
    let Some(candidate) = solution
        .requirements()
        .first()
        .copied()
        .flatten()
        .and_then(|at| solution.records().get(at as usize))
        .map(|record| record.candidate())
    else {
        return Err(vec![Diagnostic::error(
            "SR6008",
            format!("tool `{}` has no external package in its solution", declaration.name),
        )]);
    };
    let root = identity(&candidate.source, &declaration.name, candidate.version.compat_bucket());
    let packages = solved(Lock::default(), request, &solution, &cx.names().read(), &prefer).packages;
    checksums(cx, previous.as_ref(), location.1, &packages)?;
    let tool = lock::Tool {
        name: declaration.name.clone(),
        requirement: declaration.requirement.clone(),
        root,
        packages,
    };
    Ok((tool, more, said, super::entering(&solution)))
}

/// The selected tool executable and its package records, independent of each application record.
#[derive(Debug)]
pub(crate) struct ToolSolution;

/// A tool's external dependencies bind within its solution, including root source patches.
#[derive(Debug)]
pub(crate) struct ToolBindings;

impl Query for ToolBindings {
    const NAME: &'static str = "ToolBindings";
    type Key = Root;
    type Value = ResolveRequest;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<ResolveRequest, Failure> {
        let base = cx.get::<Request>(&(root.clone(), 0)).await?;
        Ok(ResolveRequest {
            roots: Vec::new(),
            requirements: Vec::new(),
            removed: Vec::new(),
            targets: Vec::new(),
            policy: base.policy.clone(),
            patches: base.patches.clone(),
            registries: base.registries.clone(),
            indexes: base.indexes.clone(),
        })
    }
}

impl Query for ToolSolution {
    const NAME: &'static str = "ToolSolution";
    type Key = (Root, String);
    type Value = Lock;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<Lock, Failure> {
        let (root, selector) = key;
        let (name, exact) = selector
            .split_once('@')
            .map_or((selector.as_str(), None), |(name, version)| (name, Some(version)));
        if !project::is_name(name) || exact.is_some_and(|version| Version::parse(version).is_err()) {
            return Err(vec![
                Diagnostic::error("SR0004", format!("invalid tool `{selector}`"))
                    .help("give a package name or a package name followed by @ and an exact version"),
            ]);
        }
        let app = cx.get::<Locked>(&(root.clone(), 0)).await?;
        let tool = if let Some(tool) = app.tools.iter().find(|tool| tool.name == name) {
            let entry = tool.packages.iter().find(|package| package.identity == tool.root);
            if let Some(version) = exact
                && !entry.is_some_and(|entry| entry.version.to_string() == version)
            {
                return Err(vec![
                    Diagnostic::error(
                        "SR6008",
                        format!("the locked tool `{name}` does not select `{version}`"),
                    )
                    .help("change the root tool declaration and run `sr lock`"),
                ]);
            }
            tool.clone()
        } else {
            let version = exact
                .map(|version| VersionReq::parse(&format!("={version}")))
                .transpose()
                .map_err(|_| {
                    vec![Diagnostic::error(
                        "SR0004",
                        format!("invalid tool version in `{selector}`"),
                    )]
                })?;
            let spec = project::Requirement {
                name: cx.intern(name)?,
                version,
                source: Source::Registry(CRATES_IO.into()),
                shared: false,
                features: Vec::new(),
                default_features: None,
            };
            let declaration = Declaration::new(&spec, None, &cx.names().read());
            let base = cx.get::<Request>(&(root.clone(), 0)).await?;
            let selection = cx.get::<project::Selected>(root).await?;
            let compiler = cx.get::<crate::toolchain::Find>(&selection).await?;
            let request = declaration.request(
                cx.intern("<tool>")?,
                &bounded(&base, Some(&compiler.release)),
                &app.packages,
            )?;
            let outline = cx.get::<project::Load>(root).await?;
            let (mut metadata, now) = service(cx, root, &outline.packages, &outline.settings.registries);
            let (tool, _, _, entering) = solve_tool(
                cx,
                &mut metadata,
                (root, "subrosa.lock"),
                &request,
                &declaration,
                None,
                (None, now),
            )
            .await?;
            let runtime = cx.runtime();
            let proof = metadata.prove(runtime, entering);
            metadata.beside(runtime, proof).await.map_err(|error| vec![error])?;
            metadata.end(runtime, ()).await;
            tool
        };
        Ok(Lock {
            members: vec![Member {
                name: "<tool>".to_owned(),
                deps: vec![tool.root],
                ..Member::default()
            }],
            packages: tool.packages,
            ..Lock::default()
        })
    }
}
