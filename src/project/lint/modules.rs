//! A native expectation on a module declaration can cover a child file.
//! Select each child from the captured package sources. Only rsc can decide which expectations apply.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use rsc_lint::{Limits, ModuleError};
use rsc_syntax::SyntaxTree;

use super::{Edition, File, Policy, RustSources, syntax};
pub(super) use crate::project::modules::module_dir;
// The checked edits of the native linter read the name of a module declaration.
#[cfg(feature = "toolchain")]
pub(super) use crate::project::modules::module_name;
use crate::{
    digest::B3,
    engine::{Cx, Failure, Query},
    project::modules::{Children, Resolution, children, contains, failure},
};

/// A path attribute can name a child anywhere in the package. Index possible owners once for all file selections.
/// The text filter only rules out impossible owners. The ordinary linked check validates every selected scope.
pub(crate) struct ModuleScopes;

impl Query for ModuleScopes {
    const NAME: &'static str = "LintModuleScopes";
    type Key = (PathBuf, Edition, Vec<(PathBuf, Edition)>);
    type Value = Vec<(PathBuf, Vec<PathBuf>)>;

    async fn compute(cx: &mut Cx<'_>, (dir, edition, roots): &Self::Key) -> Result<Self::Value, Failure> {
        let sources = cx.get::<RustSources>(dir).await?;
        let captured = |path: &Path, _| contains(&sources, path);
        let mut scopes = Vec::new();
        let mut remaining = Limits::default().findings;
        for (_, path) in sources.iter() {
            let Some(bytes) = cx.take(path).await? else { continue };
            if !str::from_utf8(&bytes)
                .is_ok_and(|text| text.contains("cfg_attr") && text.contains("expect") && text.contains("mod"))
            {
                continue;
            }
            let file = path.strip_prefix(dir).expect("package source");
            let root = roots.iter().find(|(path, _)| path == file);
            let edition = syntax(root.map_or(*edition, |(_, edition)| *edition));
            let base = module_dir(file, root.is_some());
            let tree = rsc_syntax::parse(&bytes, edition);
            let mut pending = children(&tree, file, base, &captured, Resolution::Discover)?;
            let mut reachable = BTreeSet::new();
            // Each new link spends one slot. A repeated path already requires an error in the linked check.
            while let Some((_, child, base)) = pending.pop() {
                if child == file || !reachable.insert(child.clone()) {
                    continue;
                }
                remaining = remaining
                    .checked_sub(1)
                    .ok_or_else(|| failure(&child, "module limit"))?;
                let Some(bytes) = cx.take(&dir.join(&child)).await? else {
                    continue;
                };
                let tree = rsc_syntax::parse(&bytes, edition);
                pending.extend(children(&tree, &child, base, &captured, Resolution::Discover)?);
            }
            if !reachable.is_empty() {
                scopes.push((file.to_owned(), reachable.into_iter().collect()));
            }
        }
        Ok(scopes)
    }
}

/// Resolve each active declaration once. Callers assign file indices in the order they add trees.
pub(super) struct Links<'a> {
    dir: &'a Path,
    sources: &'a [(String, PathBuf)],
    seen: BTreeSet<PathBuf>,
    pending: Vec<(usize, Children)>,
}

impl<'a> Links<'a> {
    pub(super) fn new(dir: &'a Path, sources: &'a [(String, PathBuf)]) -> Self {
        Self {
            dir,
            sources,
            seen: BTreeSet::new(),
            pending: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, file: &Path, tree: &SyntaxTree<'_>, base: PathBuf) -> Result<usize, Failure> {
        let id = self.seen.len();
        if id >= Limits::default().findings || !self.seen.insert(file.to_owned()) {
            return Err(failure(file, "repeated module or module limit"));
        }
        let captured = |path: &Path, _| {
            path.strip_prefix(self.dir)
                .is_ok_and(|name| contains(self.sources, name))
        };
        let declarations = children(tree, file, base, &captured, Resolution::Check)?;
        if !declarations.is_empty() {
            self.pending.push((id, declarations));
        }
        Ok(id)
    }

    pub(super) fn next(&mut self) -> Option<(usize, Children)> {
        self.pending.pop()
    }
}

impl Policy<'_> {
    pub(super) async fn linked(
        &self,
        cx: &mut Cx<'_>,
        root: &Path,
        (dir, file): (&Path, &Path),
        digest: B3,
        tree: &SyntaxTree<'_>,
        crate_root: bool,
    ) -> Result<Vec<File>, Failure> {
        let sources = cx.get::<RustSources>(&root.join(dir)).await?;
        let prepare = |path: &Path, tree: &SyntaxTree<'_>| {
            self.rules
                .prepare_module(tree, Limits::default().work)
                .map_err(|error| super::incomplete(path, error))
        };
        let mut modules = vec![prepare(file, tree)?];
        let mut files = vec![(file.to_path_buf(), digest, Vec::new())];
        let mut traversal = Links::new(dir, &sources);
        let mut links = BTreeMap::new();
        traversal.add(file, tree, module_dir(file, crate_root))?;
        // Each new file consumes a slot in the bounded module set. The evaluator also bounds traversal work.
        while let Some((parent, declarations)) = traversal.next() {
            for (start, path, base) in declarations {
                let Some((digest, source)) = cx.take_hashed(&root.join(&path)).await? else {
                    return Err(failure(&path, "missing module source"));
                };
                let child_tree = rsc_syntax::parse(&source, tree.edition());
                modules.push(prepare(&path, &child_tree)?);
                let id = traversal.add(&path, &child_tree, base)?;
                files.push((path, digest, Vec::new()));
                links.insert((parent, start), id);
            }
        }
        let checked = modules[0]
            .check_linked(0, Limits::default(), |parent, range| {
                let id = *links.get(&(parent, range.start))?;
                Some((id, &modules[id]))
            })
            .map_err(|error| match error {
                ModuleError::Check { module, error } => super::incomplete(&files[module].0, error),
                ModuleError::Link { parent, range, .. } => {
                    failure(&files[parent].0, format!("cannot resolve the declaration at {range:?}"))
                }
                ModuleError::Unprepared(_) => failure(file, "missing module inputs"),
            })?;
        for (&id, findings) in checked.findings() {
            files[id].2.extend(findings.iter().map(|finding| self.hit(finding)));
        }
        Ok(files)
    }
}
