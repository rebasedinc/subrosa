//! The state encoding of each project record that the engine keeps. Each type
//! has one schema. Fields are in declaration order, and enums are a tag byte. A
//! word from a closed list decodes only back into that list.

use std::sync::Arc;

use super::{
    Allowance, Artifacts, CaseSet, Cfg, Cores, Crate, CrateKind, Dep, DepClass, DepSpec, DependencyFile, Domain,
    Edition, EnvValue, Feature, FeaturePolicy, GitRef, Index, Lint, Offers, Outline, Package, Patch, Process, Profile,
    ProfileSettings, Replaced, Requirement, Root, Scope, Selector, Settings, Source, Target, TargetFlags, TestGroup,
    TestSettings, Toolchain,
    manifest::{
        ALLOW, CrateDecl, DEBUG, DUPLICATES, DomainDraft, Draft, FEATURE_MODES, Fields, LEVELS, LTO, OPT_LEVEL, PANIC,
        PackageDraft, REQUIRED, Ref, Role, TOOLS, Use, WorkspaceDraft,
    },
};
use crate::format::{
    cfg::{Condition, Predicate},
    native,
    semver::{Bucket, Comparator, Version, VersionReq},
    state::{Decoder, Persist, Writer, persist},
    toml::Span,
};
use crate::{digest::Sink, model::Sym, sys::fs::Paths};

/// A word from `words`.
fn words(e: &mut Writer<'_, impl Sink>, words: &[&str]) {
    e.seq(words, |e, word| e.str(word));
}

fn decode_words(d: &mut Decoder<'_>, list: &[&'static str]) -> Option<Vec<&'static str>> {
    d.seq(|d| d.word(list))
}

fn optional_word(e: &mut Writer<'_, impl Sink>, word: Option<&str>) {
    e.option(word.as_ref(), |e, word| e.str(word));
}

fn decode_optional_word(d: &mut Decoder<'_>, list: &[&'static str]) -> Option<Option<&'static str>> {
    d.option(|d| d.word(list))
}

/// An enum's variant as its index in `variants`.
fn variant<T: PartialEq>(e: &mut Writer<'_, impl Sink>, value: &T, variants: &[T]) {
    let index = variants.iter().position(|variant| variant == value).unwrap_or_default();
    e.tag(u8::try_from(index).unwrap_or_default());
}

fn decode_variant<T: Copy>(d: &mut Decoder<'_>, variants: &[T]) -> Option<T> {
    variants.get(usize::from(d.u8()?)).copied()
}

const CLASSES: [DepClass; 3] = [DepClass::Normal, DepClass::Test, DepClass::Build];
const ROLES: [Role; 3] = [Role::Workspace, Role::Lone, Role::Member];

persist!(super::cargo::Member { dir, name, version });
persist!(super::cargo::CargoPatch {
    source,
    key,
    replace,
    dep
});
persist!(super::cargo::CargoLint {
    tool,
    name,
    level,
    priority,
    check_cfg
});
persist!(super::cargo::CargoDep {
    name,
    class,
    platform,
    version,
    registry,
    registry_index,
    artifact,
    artifact_target,
    lib,
    git,
    path,
    package,
    features,
    default_features,
    optional,
    public,
    workspace
});
persist!(super::cargo::CargoWorkspace {
    members,
    default_members,
    exclude,
    fields,
    publish,
    readme,
    lists,
    license_file,
    dependencies,
    lints,
    metadata
});

impl Persist for super::cargo::Publish {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.clone().registries().encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Option::decode(d)?.map_or(Self::On, Self::To))
    }
}

impl Persist for super::cargo::Shared {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.0.workspace.encode(e);
        self.0.patches.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self(super::cargo::CargoManifest {
            workspace: Option::decode(d)?,
            patches: Vec::decode(d)?,
            ..Default::default()
        }))
    }
}

impl Persist for Edition {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        variant(e, self, &Edition::ALL);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        decode_variant(d, &Edition::ALL)
    }
}

impl Persist for super::CrateTypes {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        words(e, &self.0);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let words = decode_words(d, &Self::NAMES)?;
        (words.len() <= Self::NAMES.len() && !words.iter().enumerate().any(|(i, word)| words[..i].contains(word)))
            .then_some(Self(words))
    }
}

impl Persist for CrateKind {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        variant(e, self, &CrateKind::ALL);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        decode_variant(d, &CrateKind::ALL)
    }
}

impl Persist for DepClass {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        variant(e, self, &CLASSES);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        decode_variant(d, &CLASSES)
    }
}

impl Persist for Role {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        variant(e, self, &ROLES);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        decode_variant(d, &ROLES)
    }
}

impl Persist for Span {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.u32(self.start);
        e.u32(self.end);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            start: d.u32()?,
            end: d.u32()?,
        })
    }
}

impl Persist for Version {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.pre.as_str().len() + self.build.as_str().len());
        e.display(self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let text = d.str()?;
        d.allocation(text.len())?;
        Self::parse(text).ok()
    }
}

/// A condition encodes as its text, which parses back to it.
impl Persist for Condition {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.allocated());
        e.display(self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let text = d.str()?;
        // Each predicate takes at least a byte of the text, and its list holds at most three times its size.
        d.allocation(text.len().checked_mul(1 + 3 * size_of::<Predicate>())?)?;
        Self::parse(text).ok()
    }
}

// Keep the existing single string. Parsing on read recovers the condition without changing the target key.
impl Persist for super::DependencyTarget {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.condition.allocated());
        self.key.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let key = String::decode(d)?;
        d.allocation(key.len().checked_mul(1 + 3 * size_of::<Predicate>())?)?;
        let condition = Condition::parse(&key).ok()?;
        Some(Self { key, condition })
    }
}

impl Persist for VersionReq {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.allocated());
        e.display(self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let text = d.str()?;
        // Parsing admits at most 32 comparators, including vector growth.
        d.allocation(text.len().checked_add(64 * size_of::<Comparator>())?)?;
        Self::parse(text).ok()
    }
}

impl Persist for Root {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.dir.encode(e);
        e.bool(self.workspace);
        self.trial.encode(e);
        e.bool(self.deps);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            dir: Arc::decode(d)?,
            workspace: d.bool()?,
            trial: Persist::decode(d)?,
            deps: d.bool()?,
        })
    }
}

impl Persist for GitRef {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        let (tag, text) = match self {
            Self::Rev(text) => (0, text),
            Self::Tag(text) => (1, text),
            Self::Branch(text) => (2, text),
        };
        e.tag(tag);
        text.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let tag = d.u8()?;
        let text = String::decode(d)?;
        match tag {
            0 => Some(Self::Rev(text)),
            1 => Some(Self::Tag(text)),
            2 => Some(Self::Branch(text)),
            _ => None,
        }
    }
}

impl Persist for Source {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Registry(name) => {
                e.tag(0);
                e.allocation(name.len());
                e.str(name);
            }
            Self::Git { url, reference } => {
                e.tag(1);
                url.encode(e);
                reference.encode(e);
            }
            Self::Path(path) => {
                e.tag(2);
                path.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => {
                let name = d.str()?;
                d.allocation(name.len())?;
                Some(Self::Registry(name.into()))
            }
            1 => Some(Self::Git {
                url: String::decode(d)?,
                reference: GitRef::decode(d)?,
            }),
            2 => Some(Self::Path(String::decode(d)?)),
            _ => None,
        }
    }
}

impl Persist for Requirement {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.name.encode(e);
        self.version.encode(e);
        self.source.encode(e);
        e.bool(self.shared);
        self.features.encode(e);
        self.default_features.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            name: Persist::decode(d)?,
            version: Persist::decode(d)?,
            source: Persist::decode(d)?,
            shared: d.bool()?,
            features: Persist::decode(d)?,
            default_features: Persist::decode(d)?,
        })
    }
}

impl Persist for Crate {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.name.encode(e);
        self.kind.encode(e);
        self.crate_types.encode(e);
        self.path.encode(e);
        self.edition.encode(e);
        e.bool(self.discovered);
        e.bool(self.harness);
        self.requires.encode(e);
        e.bool(self.test);
        e.bool(self.doctest);
        e.bool(self.doc);
        self.set.encode(e);
        self.when.encode(e);
        self.ignore.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            name: Persist::decode(d)?,
            kind: Persist::decode(d)?,
            crate_types: Persist::decode(d)?,
            path: Persist::decode(d)?,
            edition: Persist::decode(d)?,
            discovered: d.bool()?,
            harness: d.bool()?,
            requires: Persist::decode(d)?,
            test: d.bool()?,
            doctest: d.bool()?,
            doc: d.bool()?,
            set: Persist::decode(d)?,
            when: Persist::decode(d)?,
            ignore: Persist::decode(d)?,
        })
    }
}

/// A set encodes each predicate as its condition `cfg(…)`, which parses back to it.
impl Persist for CaseSet {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        let cfg = |predicate: &Option<Predicate>| predicate.clone().map(Condition::Cfg);
        let entries = |entries: &[(String, Option<Predicate>)]| -> Vec<(String, Option<Condition>)> {
            (entries.iter())
                .map(|(pattern, when)| (pattern.clone(), cfg(when)))
                .collect()
        };
        entries(&self.fail).encode(e);
        entries(&self.pass).encode(e);
        self.requires.encode(e);
        cfg(&self.when).encode(e);
        cfg(&self.ignore).encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        // The predicate of a condition `cfg(…)`, and `None` for a target name, which no set holds.
        let predicate = |condition: Option<Condition>| match condition {
            None => Some(None),
            Some(Condition::Cfg(predicate)) => Some(Some(predicate)),
            Some(Condition::Target(_)) => None,
        };
        let entries = |d: &mut Decoder<'_>| {
            (Vec::<(String, Option<Condition>)>::decode(d)?.into_iter())
                .map(|(pattern, when)| Some((pattern, predicate(when)?)))
                .collect::<Option<Vec<_>>>()
        };
        Some(Self {
            fail: entries(d)?,
            pass: entries(d)?,
            requires: Persist::decode(d)?,
            when: predicate(Persist::decode(d)?)?,
            ignore: predicate(Persist::decode(d)?)?,
        })
    }
}

persist!(Replaced { ui, krate, test, set });

impl Persist for Target {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Crate(index) => {
                e.tag(0);
                index.encode(e);
            }
            Self::Member(name) => {
                e.tag(1);
                name.encode(e);
            }
            Self::External(requirement) => {
                e.tag(2);
                requirement.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Crate(Persist::decode(d)?)),
            1 => Some(Self::Member(Persist::decode(d)?)),
            2 => Some(Self::External(Persist::decode(d)?)),
            _ => None,
        }
    }
}

impl Persist for DependencyFile {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.name.encode(e);
        self.path.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Self::new(Persist::decode(d)?, Persist::decode(d)?)
    }
}

impl Persist for DepSpec {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.member_version.encode(e);
        self.features.encode(e);
        e.bool(self.default_features);
        e.bool(self.optional);
        e.bool(self.public);
        self.when.encode(e);
        self.cfg.encode(e);
        self.files.encode(e);
        self.artifact.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            member_version: Persist::decode(d)?,
            features: Persist::decode(d)?,
            default_features: d.bool()?,
            optional: d.bool()?,
            public: d.bool()?,
            when: Persist::decode(d)?,
            cfg: Persist::decode(d)?,
            files: Persist::decode(d)?,
            artifact: Persist::decode(d)?,
        })
    }
}

persist!(Artifacts { kinds, target, lib });

/// A default use writes the bytes of [`DepSpec::default`], so the encoding does not show whether it was boxed.
impl Persist for Dep {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.name.encode(e);
        self.class.encode(e);
        self.krate.encode(e);
        self.target.encode(e);
        self.spec().encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let (name, class, krate, target): (_, _, Option<u32>, _) = (
            Persist::decode(d)?,
            Persist::decode(d)?,
            Persist::decode(d)?,
            Persist::decode(d)?,
        );
        let spec: DepSpec = Persist::decode(d)?;
        if !spec.files.is_empty() && (class != DepClass::Normal || krate.is_some() || !spec.links()) {
            return None;
        }
        Some(Self {
            name,
            class,
            krate,
            target,
            spec: (spec != DepSpec::default()).then(|| Box::new(spec)),
        })
    }
}

persist!(Feature { name, enables });

persist!(Cfg { name, values });

impl Persist for Lint {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        optional_word(e, self.tool);
        self.name.encode(e);
        e.str(self.level);
        e.i64(self.priority);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let lint = Self {
            tool: decode_optional_word(d, TOOLS)?,
            name: Persist::decode(d)?,
            level: d.word(LEVELS)?,
            priority: d.i64()?,
        };
        lint.valid_limit().then_some(lint)
    }
}

impl Persist for FeaturePolicy {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Mode(mode) => {
                e.tag(0);
                e.str(mode);
            }
            Self::List(sets) => {
                e.tag(1);
                sets.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Mode(d.word(FEATURE_MODES)?)),
            1 => Some(Self::List(Persist::decode(d)?)),
            _ => None,
        }
    }
}

impl Persist for super::Generator {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.check().expect("the project validated each generator");
        self.name.encode(e);
        self.run.encode(e);
        self.outputs.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let task = Self {
            name: String::decode(d)?,
            run: Vec::decode(d)?,
            outputs: Vec::decode(d)?,
        };
        task.check().ok()?;
        Some(task)
    }
}

persist!(Package {
    name,
    dir,
    generators,
    links,
    default_run,
    version,
    publish,
    edition,
    rust_version,
    license,
    description,
    repository,
    homepage,
    documentation,
    keywords,
    categories,
    include,
    exclude,
    readme,
    license_file,
    metadata,
    crates,
    deps,
    features,
    feature_groups,
    cfgs,
    lints,
    apart,
    feature_policy,
    test_policy,
    target_policy,
    replaced,
    skipped
});

impl Persist for ProfileSettings {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        optional_word(e, self.opt_level);
        optional_word(e, self.debug);
        optional_word(e, self.split_debuginfo);
        optional_word(e, self.lto);
        self.codegen_units.encode(e);
        optional_word(e, self.panic);
        self.strip.encode(e);
        self.overflow_checks.encode(e);
        self.debug_assertions.encode(e);
        self.frame_pointers.encode(e);
        self.rustflags.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            opt_level: decode_optional_word(d, OPT_LEVEL)?,
            debug: decode_optional_word(d, DEBUG)?,
            split_debuginfo: decode_optional_word(d, super::SPLIT_DEBUGINFO)?,
            lto: decode_optional_word(d, LTO)?,
            codegen_units: Persist::decode(d)?,
            panic: decode_optional_word(d, PANIC)?,
            strip: Persist::decode(d)?,
            overflow_checks: Persist::decode(d)?,
            debug_assertions: Persist::decode(d)?,
            frame_pointers: Persist::decode(d)?,
            rustflags: Persist::decode(d)?,
        })
    }
}

persist!(Profile {
    name,
    inherits,
    cfg,
    own,
    deps,
    host,
    packages
});

persist!(TargetFlags {
    condition,
    linker,
    rustflags,
    runner,
    toolchain,
    profile
});

persist!(Toolchain {
    channel,
    targets,
    std,
    components,
    nightly
});

persist!(Patch {
    alias,
    domain,
    from,
    name,
    source,
    version
});

impl Persist for Settings {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.generators.encode(e);
        self.default_members.encode(e);
        self.default_target.encode(e);
        self.profiles.encode(e);
        self.targets.encode(e);
        self.toolchain.encode(e);
        self.toolchains.encode(e);
        self.patches.encode(e);
        self.registries.encode(e);
        self.vendor.encode(e);
        self.lints.encode(e);
        self.clippy.encode(e);
        optional_word(e, self.duplicates);
        e.allocation(self.required.capacity() * size_of::<&str>());
        words(e, &self.required);
        self.unify_exempt.encode(e);
        self.min_publish_age.encode(e);
        self.supply.encode(e);
        self.allow.encode(e);
        self.env.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            generators: Persist::decode(d)?,
            default_members: Persist::decode(d)?,
            default_target: Persist::decode(d)?,
            profiles: Persist::decode(d)?,
            targets: Persist::decode(d)?,
            toolchain: Persist::decode(d)?,
            toolchains: Persist::decode(d)?,
            patches: Persist::decode(d)?,
            registries: Persist::decode(d)?,
            vendor: Persist::decode(d)?,
            lints: Persist::decode(d)?,
            clippy: Persist::decode(d)?,
            duplicates: decode_optional_word(d, DUPLICATES)?,
            required: decode_words(d, REQUIRED)?,
            unify_exempt: Persist::decode(d)?,
            min_publish_age: Persist::decode(d)?,
            supply: Persist::decode(d)?,
            allow: Persist::decode(d)?,
            env: Persist::decode(d)?,
        })
    }
}

persist!(TestSettings {
    timeout,
    slow,
    retries,
    groups,
    reuse,
    unset_env,
    select
});

impl Persist for Selector {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.text.len());
        e.str(&self.text);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Self::parse(&String::decode(d)?).ok()
    }
}

impl Persist for TestGroup {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.name.encode(e);
        self.tests.encode(e);
        self.fixtures.encode(e);
        self.threads.encode(e);
        match self.cores {
            None => e.u8(0),
            Some(Cores::All) => e.u8(1),
            Some(Cores::Count(count)) => {
                e.u8(2);
                count.encode(e);
            }
        }
        self.timeout.encode(e);
        self.slow.encode(e);
        self.retries.encode(e);
        e.u8(match self.process {
            None => 0,
            Some(Process::Each) => 1,
            Some(Process::Shared) => 2,
        });
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let name = Persist::decode(d)?;
        let tests = Persist::decode(d)?;
        let fixtures = Persist::decode(d)?;
        let threads = Persist::decode(d)?;
        let cores = match d.u8()? {
            0 => None,
            1 => Some(Cores::All),
            2 => Some(Cores::Count(Persist::decode(d)?)),
            _ => return None,
        };
        Some(Self {
            name,
            tests,
            fixtures,
            threads,
            cores,
            timeout: Persist::decode(d)?,
            slow: Persist::decode(d)?,
            retries: Persist::decode(d)?,
            process: match d.u8()? {
                0 => None,
                1 => Some(Process::Each),
                2 => Some(Process::Shared),
                _ => return None,
            },
        })
    }
}

impl Persist for EnvValue {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Text(text) => {
                e.u8(0);
                text.encode(e);
            }
            Self::Path(path) => {
                e.u8(1);
                path.encode(e);
            }
            Self::Revision => e.u8(2),
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Text(Persist::decode(d)?)),
            1 => Some(Self::Path(Persist::decode(d)?)),
            2 => Some(Self::Revision),
            _ => None,
        }
    }
}

impl Persist for Allowance {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.str(self.rule);
        let (tag, name) = match &self.scope {
            Scope::Package(name) => (0, name),
            Scope::Registry(name) => (1, name),
        };
        e.tag(tag);
        name.encode(e);
        self.buckets.encode(e);
        self.aliases.encode(e);
        self.reason.encode(e);
        self.expires.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            rule: d.word(ALLOW)?,
            scope: match d.u8()? {
                0 => Scope::Package(String::decode(d)?),
                1 => Scope::Registry(String::decode(d)?),
                _ => return None,
            },
            buckets: Persist::decode(d)?,
            aliases: Persist::decode(d)?,
            reason: Persist::decode(d)?,
            expires: Persist::decode(d)?,
        })
    }
}

impl Persist for Bucket {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        let (tag, number) = match *self {
            Self::Major(number) => (0, number),
            Self::Minor(number) => (1, number),
            Self::Patch(number) => (2, number),
        };
        e.tag(tag);
        e.u64(number);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let (tag, number) = (d.u8()?, d.u64()?);
        Some(match tag {
            0 => Self::Major(number),
            1 => Self::Minor(number),
            2 => Self::Patch(number),
            _ => return None,
        })
    }
}

persist!(Domain {
    root,
    name,
    toolchain,
    target,
    profile,
    requirements
});

/// The same encoding as `(Vec<(String, PathBuf)>, Vec<u32>)`: each name with its directory, then the positions.
impl Persist for Index {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.names.capacity() * size_of::<Sym>() + self.dirs.capacity());
        e.count(self.names.len());
        for (name, dir) in self.names.iter().zip(self.dirs.iter()) {
            name.encode(e);
            e.bytes(&native::bytes(dir.as_os_str()));
        }
        self.by_name.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let count = d.count()?;
        d.allocation(count.checked_mul(size_of::<Sym>() + size_of::<u32>())?)?;
        let (mut names, mut dirs) = (Vec::with_capacity(count), Paths::default());
        for _ in 0..count {
            names.push(Sym::decode(d)?);
            let dir = d.bytes()?;
            d.allocation(dir.len())?;
            dirs.push_bytes(dir)?;
        }
        Some(Self {
            names,
            dirs,
            by_name: Persist::decode(d)?,
        })
    }
}

persist!(Outline {
    packages,
    package_domains,
    domains,
    settings
});

/// Tags 0 and 1 keep the previous optional registry list. Tag 2 permits any registry.
impl Persist for super::cargo::Field<super::cargo::Publish> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        use super::cargo::Publish;
        match self {
            Self::Inherited => e.tag(0),
            Self::Own(Publish::To(names)) => {
                e.tag(1);
                names.encode(e);
            }
            Self::Own(Publish::On) => e.tag(2),
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        use super::cargo::Publish;
        match d.u8()? {
            0 => Some(Self::Inherited),
            1 => Some(Self::Own(Publish::To(Vec::decode(d)?))),
            2 => Some(Self::Own(Publish::On)),
            _ => None,
        }
    }
}

persist!(Fields {
    version,
    publish,
    edition,
    rust_version,
    license,
    description,
    repository,
    homepage,
    documentation,
    keywords,
    categories,
    include,
    exclude,
    readme,
    license_file,
    metadata
});

persist!(CrateDecl {
    key,
    span,
    kind,
    crate_types,
    path,
    edition,
    harness,
    requires,
    test,
    doctest,
    doc,
    fail,
    pass,
    when,
    ignore,
    replaces
});

persist!(Use {
    name,
    span,
    class,
    krate,
    lookup,
    requirement,
    sourced,
    features,
    cfg,
    default_features,
    spec
});

persist!(Ref { name, feature, span });

persist!(PackageDraft {
    name,
    span,
    fields,
    links,
    default_run,
    discover,
    cargo_tests,
    uses,
    features,
    feature_groups,
    cfgs,
    crates,
    lints,
    apart,
    feature_policy,
    test_policy,
    target_policy,
    refs
});

persist!(DomainDraft {
    name,
    root,
    toolchain,
    target,
    profile,
    members,
    requirements
});

persist!(WorkspaceDraft {
    members,
    defaults,
    domains,
    metadata
});

// A draft keeps its file's name and text, so a later run can point a
// diagnostic into it without reading it again.
persist!(Draft {
    role,
    file,
    text,
    package,
    workspace,
    settings,
    test,
    rustfmt,
    tools,
    requirements
});

persist!(Offers { name, features, cfgs });
