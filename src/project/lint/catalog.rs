//! Capture manifest settings once. Join them with the catalog without caching a copy of every rule per member.

use std::{collections::BTreeMap, path::Path};

use rsc_lint::{
    catalog::{CHANNEL, Change, Entry, Provider, clippy_change},
    clippy::LevelLimit,
};

use super::{Cx, Diagnostic, Failure, Lint, Manifest, Policy, Query, Root, apply_native, level_name, role, slashed};
use crate::{
    project::{
        Load, cargo,
        discover::display,
        import::{self, CargoMembership},
        manifest::LEVELS,
    },
    toolchain::lower::ordered_lints,
};

/// Qualified selector, level and manifest in compiler order.
pub(super) type Setting = (String, String, String);
pub(crate) type Packages = Vec<(String, Vec<Setting>)>;

pub(crate) struct Settings;

impl Query for Settings {
    const NAME: &'static str = "LintSettings";
    type Key = Root;
    type Value = Packages;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Packages, Failure> {
        let here = Path::new("");
        let mut packages = Vec::new();
        if root.trial.is_some() {
            let (config, flags) = import::lint_flags(cx, &root.dir).await?;
            let members = cx.get::<CargoMembership>(&root.dir.to_path_buf()).await?;
            let workspace = cargo::load(cx, &root.dir, here).await?;
            for member in &members.members {
                let dir = Path::new(&member.dir);
                let manifest = cargo::load(cx, &root.dir, dir).await?;
                let local = import::apart(&workspace, &member.dir, &manifest);
                let owner = if local { &manifest } else { &workspace };
                let inherited = matches!(manifest.lints, Some(cargo::Field::Inherited));
                let origin = if inherited && !local { here } else { dir };
                let given = import::given_lints(&manifest, owner.workspace.as_ref());
                let file = display(origin, "Cargo.toml");
                if flags.is_empty() || local {
                    packages.push(package(dir, (&cargo_lints(given)?, &file), (&[], &config)));
                } else {
                    let (merged, split) = import::flag_sources(given, &flags);
                    let (base, extra) = merged.split_at(split);
                    packages.push(package(
                        dir,
                        (&cargo_lints(base)?, &file),
                        (&cargo_lints(extra)?, &config),
                    ));
                }
            }
        } else {
            let loaded = cx.get::<Load>(root).await?;
            let workspace = cx
                .get::<Manifest>(&(root.native(), here.to_owned(), role(root, here)))
                .await?;
            let Some(workspace) = workspace.as_ref() else {
                return Err(vec![Diagnostic::error("SR8102", "missing workspace lint settings")]);
            };
            let shared = &workspace.settings.lints;
            for dir in loaded.packages.iter() {
                let draft = cx
                    .get::<Manifest>(&(root.native(), dir.to_owned(), role(root, dir)))
                    .await?;
                let Some(draft) = draft.as_ref() else {
                    return Err(vec![Diagnostic::error(
                        "SR8102",
                        format!("missing lint settings for `{}`", slashed(dir)),
                    )]);
                };
                let member = draft.package.as_ref().filter(|_| !dir.as_os_str().is_empty());
                let root_lints = if member.is_some_and(|p| p.apart) {
                    &[][..]
                } else {
                    shared
                };
                let own = member.map_or(&[][..], |p| &p.lints[..]);
                // Check a forbidden native override before the compiler drops the shadowed root setting.
                let mut native = BTreeMap::new();
                apply_native(&mut native, root_lints)?;
                apply_native(&mut native, own)?;
                packages.push(package(dir, (root_lints, crate::MANIFEST), (own, &draft.file)));
            }
        }
        if packages.is_empty() {
            return Err(vec![Diagnostic::error(
                "SR8102",
                "no workspace package covers this selection",
            )]);
        }
        Ok(packages)
    }
}

fn cargo_lints(entries: &[cargo::CargoLint]) -> Result<Vec<Lint>, Failure> {
    let mut lints = Vec::new();
    for lint in entries {
        let tool = match lint.tool.as_deref() {
            Some("clippy") => Some("clippy"),
            None if policy_level(&lint.name) => None,
            _ => continue,
        };
        let level = LEVELS.iter().find(|&&word| word == lint.level).ok_or_else(|| {
            vec![Diagnostic::error(
                "SR8101",
                format!("invalid level `{}` for `{}`", lint.level, lint.name),
            )]
        })?;
        lints.push(Lint {
            tool,
            name: lint.name.clone(),
            level,
            priority: lint.priority.unwrap_or(0),
        });
    }
    Ok(lints)
}

fn policy_level(name: &str) -> bool {
    matches!(
        name,
        "cap-lints" | "warnings" | "renamed_and_removed_lints" | "renamed-and-removed-lints"
    )
}

fn package(dir: &Path, (root, file): (&[Lint], &str), (overrides, origin): (&[Lint], &str)) -> (String, Vec<Setting>) {
    let settings = ordered_lints(root, overrides, false, true)
        .into_iter()
        .filter_map(|lint| {
            let name = match lint.tool {
                Some("clippy") => format!("clippy::{}", lint.name.replace('-', "_")),
                None if lint.cap() || lint.native() => lint.name.clone(),
                None if policy_level(&lint.name) => lint.name.replace('-', "_"),
                _ => return None,
            };
            let origin = if overrides.contains(lint) { origin } else { file };
            Some((name, lint.level.to_owned(), origin.to_owned()))
        })
        .collect();
    (
        if dir.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            slashed(dir)
        },
        settings,
    )
}

pub(crate) struct Catalog<'a> {
    entries: Vec<Entry<'a>>,
    pub(crate) scopes: Vec<Scope<'a>>,
    pub(crate) notices: Vec<Diagnostic>,
}

pub(crate) struct Scope<'a> {
    pub(crate) name: &'a str,
    settings: BTreeMap<&'a str, (usize, &'a Setting)>,
}

impl<'a> Scope<'a> {
    // The driver checks old names in argument order, before it reads source. The level of the old
    // rule does not set the level of the migration diagnostic. A final -A warnings silences warnings.
    fn migration(&self, setting: &Setting, change: Change, silent: bool) -> Result<Option<Diagnostic>, Failure> {
        let selected = self.settings.get("renamed_and_removed_lints").map(|(_, s)| *s);
        let selected = self.compiler_setting(selected, "warn");
        let severity = selected.map_or("warn", |s| s.1.as_str());
        if severity == "allow" || (silent && severity == "warn") {
            return Ok(None);
        }
        let (old, _, file) = setting;
        let (message, help) = match change {
            Change::Renamed(new) => (
                format!("lint `{old}` has been renamed to `{new}`"),
                format!("use `{new}` instead of `{old}`"),
            ),
            Change::Removed(reason) => (
                format!("lint `{old}` has been removed: {reason}"),
                format!("remove the setting for `{old}`"),
            ),
        };
        let warning = matches!(severity, "warn" | "force-warn");
        let notice = if warning {
            Diagnostic::warning("SR8101", message)
        } else {
            Diagnostic::error("SR8101", message)
        }
        .note(format!("setting in `{file}` for `{}` on `{CHANNEL}`", self.name))
        .help(help);
        if warning { Ok(Some(notice)) } else { Err(vec![notice]) }
    }

    /// The first forbid or forced warning wins. Otherwise the last applicable flag wins.
    /// Only Clippy warnings take the separate rustc warnings level.
    pub(super) fn project(&self, entry: Entry<'_>) -> Option<&'a Setting> {
        let selected = self.selected(entry);
        if entry.provider == Provider::Clippy {
            self.compiler_setting(selected, level_name(entry.default))
        } else {
            selected
        }
    }

    pub(super) fn compiler_setting(&self, mut selected: Option<&'a Setting>, default: &str) -> Option<&'a Setting> {
        if selected.is_some_and(|s| s.1 == "force-warn") {
            return selected;
        }
        if selected.map_or(default, |s| s.1.as_str()) == "warn"
            && let Some((_, warnings)) = self.settings.get("warnings")
            && warnings.1 != "warn"
        {
            selected = Some(*warnings);
        }
        let level = selected.map_or(default, |s| s.1.as_str());
        if let Some((_, cap)) = self.settings.get("cap-lints")
            && matches!(
                (cap.1.as_str(), level),
                ("allow", "warn" | "deny" | "forbid") | ("warn", "deny" | "forbid") | ("deny", "forbid")
            )
        {
            // The compiler can silence a denial that the cap lowered to a warning.
            if cap.1 == "warn"
                && let Some((_, warnings)) = self.settings.get("warnings")
                && warnings.1 == "allow"
            {
                return Some(*warnings);
            }
            return Some(*cap);
        }
        selected
    }

    /// A source warning can activate a different project setting from the one in the catalog.
    pub(super) fn limiter(&self, limit: LevelLimit) -> Option<&'a Setting> {
        let name = match limit {
            LevelLimit::Warnings => "warnings",
            LevelLimit::Cap => "cap-lints",
        };
        self.settings.get(name).map(|(_, setting)| *setting)
    }

    pub(super) fn selected(&self, entry: Entry<'_>) -> Option<&'a Setting> {
        entry
            .selectors()
            .filter_map(|name| self.settings.get(name))
            .max_by_key(|(order, setting)| {
                let fixed = matches!(setting.1.as_str(), "forbid" | "force-warn");
                (fixed, if fixed { usize::MAX - order } else { *order })
            })
            .map(|(_, setting)| *setting)
    }
}

pub(crate) struct Row<'a> {
    pub(crate) entry: Entry<'a>,
    pub(crate) provider: &'static str,
    pub(crate) default: &'static str,
    pub(crate) level: &'a str,
    pub(crate) setting: Option<(&'a str, &'a str)>,
}

impl<'a> Catalog<'a> {
    pub(crate) fn read(bytes: &'a [u8], packages: &'a Packages) -> Result<Self, Failure> {
        let rules = Policy::rules(bytes, BTreeMap::new())?;
        let entries: Vec<_> = rules.catalog().collect();
        let known: std::collections::BTreeSet<_> = entries.iter().flat_map(|entry| entry.selectors()).collect();
        let mut scopes = Vec::new();
        let mut notices = Vec::new();
        for (name, settings) in packages {
            let mut scope = Scope {
                name,
                settings: BTreeMap::new(),
            };
            // The driver applies its final cap even to notices about earlier arguments.
            if let Some(cap) = settings.iter().rev().find(|s| s.0 == "cap-lints") {
                scope.settings.insert("cap-lints", (0, cap));
            }
            let silent = settings
                .iter()
                .rev()
                .find(|s| s.0 == "warnings")
                .is_some_and(|s| s.1 == "allow");
            for (order, setting) in settings.iter().enumerate() {
                let selector = setting.0.as_str();
                if selector == "cap-lints" {
                    continue;
                }
                if let Some(change) = clippy_change(selector) {
                    notices.extend(scope.migration(setting, change, silent)?);
                    // Only an active alias can supply a level to a Clippy entry.
                    if !known.contains(selector) {
                        continue;
                    }
                } else if !policy_level(selector) && !known.contains(selector) {
                    return Err(vec![Diagnostic::error(
                        "SR8101",
                        format!("unknown lint or group `{selector}` in `{}`", setting.2),
                    )]);
                }
                // A hyphen and an underscore can name the same flag.
                if !scope
                    .settings
                    .get(selector)
                    .is_some_and(|(_, previous)| matches!(previous.1.as_str(), "forbid" | "force-warn"))
                {
                    scope.settings.insert(selector, (order, setting));
                }
            }
            scopes.push(scope);
        }
        Ok(Self {
            entries,
            scopes,
            notices,
        })
    }

    pub(crate) fn rows(&self, scope: &Scope<'a>) -> impl Iterator<Item = Row<'a>> {
        self.entries.iter().map(move |&entry| {
            let default = level_name(entry.default);
            let selected = scope.project(entry);
            Row {
                entry,
                provider: match entry.provider {
                    Provider::Clippy => "clippy",
                    Provider::Native => "native",
                },
                default,
                level: selected.map_or(default, |s| s.1.as_str()),
                setting: selected.map(|s| (s.0.as_str(), s.2.as_str())),
            }
        })
    }
}
