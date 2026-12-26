//! The inventory of a lock: the members of a domain, and each package of its `default` solution, with
//! its package URL, its scope, and the items that its edges bind. The documents of dependency tools come from it: a
//! GitHub dependency snapshot, CycloneDX, and SPDX. It reads the lock alone, so it reads no index file and no tree.
//!
//! [`merged`] combines the locks for a repository. Each item names its locks.
//! Each workspace contributes packages that only its Cargo lock lists. See [`Item::unbound`].

use std::fmt::Write as _;

use super::{Bound, Owner, ResolveRequest, Solved, identity_of};
use crate::{
    digest::{B3, Sha256},
    engine::Value,
    format::{
        json::Writer,
        lock::{self, Lock},
        semver::Version,
    },
    model::{
        Interner,
        hash::{FastMap, FastSet},
    },
    project::{DepClass, Source},
    source::CRATES_IO,
};

/// The inventory of the lock of one domain.
#[derive(Clone, Debug)]
pub struct Inventory {
    /// Each member of the domain, the roots of the inventory.
    pub members: Vec<Member>,
    /// Each record of the `default` solution, in the order of the lock.
    pub items: Vec<Item>,
}

/// A member of the domain.
#[derive(Clone, Debug)]
pub struct Member {
    /// The name of its package.
    pub name: String,
    /// Its version, when it has one.
    pub version: Option<Version>,
    /// The place of each item that its requirements bind, in the order of the lock, and whether only its `[test-deps]`
    /// bind it.
    pub deps: Vec<(usize, bool)>,
    /// The place of each other member that its entries name, in a document of several locks, and whether only its
    /// `[test-deps]` name it. The document of one lock gives such a member as an item.
    pub members: Vec<(usize, bool)>,
}

/// One package of the inventory of a lock.
#[derive(Clone, Debug)]
pub struct Item {
    /// Its identity in the lock.
    pub identity: String,
    /// The name of its package.
    pub name: String,
    /// Its version, when it has one.
    pub version: Option<Version>,
    /// Its package URL. `None` for a path package, which no registry or repository serves.
    pub purl: Option<String>,
    /// The SHA-256 of the archive of a registry package.
    pub checksum: Option<Sha256>,
    /// Whether a requirement of a member binds it.
    pub direct: bool,
    /// Whether only `[test-deps]` requirements reach it, directly or through edges.
    pub development: bool,
    /// The place of each item that one of its edges binds.
    pub deps: Vec<usize>,
    /// The file of each lock that holds it.
    pub locks: Vec<String>,
    /// Whether no edge of a solution binds it: a package of its workspace Cargo lock alone.
    pub unbound: bool,
}

impl Item {
    /// Its reference in a document: its package URL, else its identity in the lock.
    fn reference(&self) -> &str {
        self.purl.as_deref().unwrap_or(&self.identity)
    }
}

/// The inventory of `lock`, the lock of the domain of `request`. An item is development only when each requirement
/// that reaches it is of `[test-deps]`. A build dependency keeps the runtime scope of the host role.
#[must_use]
pub fn inventory(lock: &Value<Lock>, request: &Value<ResolveRequest>, names: &Interner) -> Inventory {
    let solved = Solved::new(lock.clone(), request.clone());
    // Each record that a requirement binds: its member, its identity, and whether the requirement is of `[test-deps]`.
    let roots: Vec<(u32, &str, bool)> = (request.requirements.iter())
        .filter_map(|requirement| {
            let member = names.text(request.roots[requirement.member as usize].name);
            match solved.bind(Owner::Member(member), &requirement.dep, names) {
                Bound::Record(record, _) => Some((
                    requirement.member,
                    record.identity.as_str(),
                    requirement.dep.class == DepClass::Test,
                )),
                Bound::Member | Bound::Broken => None,
            }
        })
        .collect();
    let reached = |test: bool| {
        let mut seen: FastSet<&str> = FastSet::default();
        let mut next: Vec<&str> = (roots.iter())
            .filter(|(_, _, root)| *root == test)
            .map(|(_, identity, _)| *identity)
            .collect();
        while let Some(identity) = next.pop() {
            if seen.insert(identity)
                && let Some(record) = solved.record(identity)
            {
                next.extend(record.deps.iter().map(String::as_str));
            }
        }
        seen
    };
    let (runtime, test) = (reached(false), reached(true));
    let places: FastMap<&str, usize> = (lock.packages.iter().enumerate())
        .map(|(at, record)| (record.identity.as_str(), at))
        .collect();
    let items = (lock.packages.iter())
        .map(|record| {
            let identity = record.identity.as_str();
            let (name, source) = identity_of(identity).map_or_else(
                || (lock::name_of(identity).to_owned(), None),
                |(name, _, source)| (name, Some(source)),
            );
            Item {
                identity: identity.to_owned(),
                purl: source.and_then(|source| {
                    purl(
                        &name,
                        &record.version,
                        &source,
                        record.revision.as_deref(),
                        &request.registries,
                    )
                }),
                name,
                version: Some(record.version.clone()),
                checksum: record.checksum,
                direct: roots.iter().any(|(_, root, _)| *root == identity),
                development: test.contains(identity) && !runtime.contains(identity),
                deps: (record.deps.iter())
                    .filter_map(|identity| places.get(identity.as_str()).copied())
                    .collect(),
                locks: Vec::new(),
                unbound: false,
            }
        })
        .collect();
    let members = (request.roots.iter().enumerate())
        .map(|(at, root)| {
            let mut deps: Vec<(usize, bool)> = Vec::new();
            for (_, identity, test) in roots.iter().filter(|(member, ..)| *member as usize == at) {
                let Some(&place) = places.get(identity) else {
                    continue;
                };
                match deps.iter_mut().find(|(held, _)| *held == place) {
                    Some((_, only)) => *only &= *test,
                    None => deps.push((place, *test)),
                }
            }
            deps.sort_unstable();
            Member {
                name: names.text(root.name).to_owned(),
                version: root.version.clone(),
                deps,
                members: Vec::new(),
            }
        })
        .collect();
    Inventory { members, items }
}

/// A member of the project, for [`joined`].
#[derive(Debug)]
pub struct Linked {
    /// The name of its package.
    pub name: String,
    /// Its domain, as an index into the inventories.
    pub domain: usize,
    /// Each member that an entry of it names, and whether only `[test-deps]` name it.
    pub members: Vec<(String, bool)>,
}

/// A part of an inventory that another domain reaches: a member, by its place in the `linked` of [`joined`], or an item,
/// by its domain and its place in the inventory of that domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Part {
    Member(usize),
    Item(usize, usize),
}

/// Joins to the inventory of each domain each member of another domain that a member of the domain names in `linked`,
/// and the closure of that member in the inventory of its own domain: the build of the domain links them, so a
/// scanner of the document of the domain alone finds each package of its binaries. Such a member is an item with no
/// package URL. It reaches each item and each member of another domain that its own entries name, but not those that
/// only its `[test-deps]` name, which the build of its library does not link. An item with the reference of an item of
/// the domain is that item. An item is development only when only the `[test-deps]` of the members of the domain reach
/// it.
pub fn joined(inventories: &mut [Inventory], linked: &[Linked]) {
    let own = inventories.to_vec();
    for (domain, inventory) in inventories.iter_mut().enumerate() {
        join(inventory, domain, (&own, linked));
    }
}

/// [`joined`] for the inventory of `domain`, with the inventory of each domain in `own`.
fn join(inventory: &mut Inventory, domain: usize, (own, linked): (&[Inventory], &[Linked])) {
    let foreign = |name: &str| (linked.iter()).position(|member| member.name == name && member.domain != domain);
    let held = |at: usize| {
        let member = &linked[at];
        (own.get(member.domain).into_iter())
            .flat_map(|of| &of.members)
            .find(|held| held.name == member.name)
    };
    let parts = |part: Part| -> Vec<Part> {
        match part {
            Part::Member(at) => {
                let items = (held(at).into_iter().flat_map(|held| &held.deps))
                    .filter(|(_, test)| !test)
                    .map(|&(place, _)| Part::Item(linked[at].domain, place));
                let members = (linked[at].members.iter()).filter(|(_, test)| !test);
                items
                    .chain(members.filter_map(|(name, _)| foreign(name)).map(Part::Member))
                    .collect()
            }
            Part::Item(of, at) => (own[of].items[at].deps.iter())
                .map(|&dep| Part::Item(of, dep))
                .collect(),
        }
    };
    // The members of other domains that each member of the domain names, and whether only `[test-deps]` name them.
    let named: Vec<Vec<(usize, bool)>> = (inventory.members.iter())
        .map(|root| {
            (linked.iter().filter(|member| member.name == root.name))
                .flat_map(|member| &member.members)
                .filter_map(|(name, test)| Some((foreign(name)?, *test)))
                .collect()
        })
        .collect();
    let mut walk = Vec::new();
    let mut seen: FastSet<Part> = FastSet::default();
    let mut next: Vec<Part> = named.iter().flatten().rev().map(|&(at, _)| Part::Member(at)).collect();
    while let Some(part) = next.pop() {
        if seen.insert(part) {
            walk.push(part);
            next.extend(parts(part).into_iter().rev());
        }
    }
    if walk.is_empty() {
        return;
    }
    let mut places: FastMap<String, usize> = (inventory.items.iter().enumerate())
        .map(|(at, item)| (item.reference().to_owned(), at))
        .collect();
    let mut place: FastMap<Part, usize> = FastMap::default();
    for &part in &walk {
        let item = match part {
            Part::Member(at) => Item {
                identity: format!("{} (member)", linked[at].name),
                name: linked[at].name.clone(),
                version: held(at).and_then(|held| held.version.clone()),
                purl: None,
                checksum: None,
                direct: false,
                development: false,
                deps: Vec::new(),
                locks: Vec::new(),
                unbound: false,
            },
            Part::Item(of, at) => Item {
                direct: false,
                deps: Vec::new(),
                ..own[of].items[at].clone()
            },
        };
        let at = *places.entry(item.reference().to_owned()).or_insert_with(|| {
            inventory.items.push(item);
            inventory.items.len() - 1
        });
        place.insert(part, at);
    }
    for &part in &walk {
        let at = place[&part];
        for dep in parts(part).iter().filter_map(|dep| place.get(dep).copied()) {
            if !inventory.items[at].deps.contains(&dep) {
                inventory.items[at].deps.push(dep);
            }
        }
    }
    for (root, named) in inventory.members.iter_mut().zip(&named) {
        for &(member, test) in named {
            let at = place[&Part::Member(member)];
            inventory.items[at].direct = true;
            match root.deps.iter_mut().find(|(held, _)| *held == at) {
                Some((_, only)) => *only &= test,
                None => root.deps.push((at, test)),
            }
        }
        root.deps.sort_unstable();
    }
    let reached = |test: bool| {
        let mut seen: FastSet<usize> = FastSet::default();
        let mut next: Vec<usize> = (inventory.members.iter().flat_map(|root| &root.deps))
            .filter(|(_, only)| *only == test)
            .map(|&(at, _)| at)
            .collect();
        while let Some(at) = next.pop() {
            if seen.insert(at) {
                next.extend(&inventory.items[at].deps);
            }
        }
        seen
    };
    let (runtime, test) = (reached(false), reached(true));
    for (at, item) in inventory.items.iter_mut().enumerate() {
        item.development = test.contains(&at) && !runtime.contains(&at);
    }
}

/// The one inventory of the inventories of each lock of a project, `inventories` by the file of each lock. An item that
/// two locks hold is one item, by its reference, with each of their files. It is direct when a requirement binds it in
/// one lock, and development only when it is in each lock. A member that the inventory of another lock gives as an item
/// is that member here.
#[must_use]
pub fn merged(inventories: &[(String, Inventory)]) -> Inventory {
    /// The place of an item of one inventory in the merged one.
    #[derive(Clone, Copy)]
    enum Place {
        Item(usize),
        Member(usize),
    }
    let mut members: Vec<Member> = Vec::new();
    let mut owners: FastMap<&str, usize> = FastMap::default();
    for (_, inventory) in inventories {
        for member in &inventory.members {
            owners.insert(&member.name, members.len());
            members.push(Member {
                deps: Vec::new(),
                members: Vec::new(),
                ..member.clone()
            });
        }
    }
    let (mut items, mut references): (Vec<Item>, FastMap<&str, usize>) = (Vec::new(), FastMap::default());
    let mut places: Vec<Vec<Place>> = Vec::new();
    for (_, inventory) in inventories {
        let mut here = Vec::with_capacity(inventory.items.len());
        for item in &inventory.items {
            let member = (item.purl.is_none())
                .then(|| item.identity.strip_suffix(" (member)"))
                .flatten()
                .and_then(|name| owners.get(name));
            if let Some(&member) = member {
                here.push(Place::Member(member));
                continue;
            }
            let at = *references.entry(item.reference()).or_insert_with(|| {
                items.push(Item {
                    direct: false,
                    development: true,
                    deps: Vec::new(),
                    locks: Vec::new(),
                    ..item.clone()
                });
                items.len() - 1
            });
            let merged = &mut items[at];
            merged.direct |= item.direct;
            merged.development &= item.development;
            for lock in &item.locks {
                if !merged.locks.contains(lock) {
                    merged.locks.push(lock.clone());
                }
            }
            here.push(Place::Item(at));
        }
        places.push(here);
    }
    for ((_, inventory), here) in inventories.iter().zip(&places) {
        for (item, &place) in inventory.items.iter().zip(here) {
            let Place::Item(at) = place else {
                continue;
            };
            for &dep in &item.deps {
                if let Place::Item(dep) = here[dep]
                    && !items[at].deps.contains(&dep)
                {
                    items[at].deps.push(dep);
                }
            }
        }
        for member in &inventory.members {
            let Some(&at) = owners.get(member.name.as_str()) else {
                continue;
            };
            for &(dep, test) in &member.deps {
                let (into, place) = match here[dep] {
                    Place::Item(place) => (&mut members[at].deps, place),
                    Place::Member(place) => (&mut members[at].members, place),
                };
                match into.iter_mut().find(|(held, _)| *held == place) {
                    Some((_, only)) => *only &= test,
                    None => into.push((place, test)),
                }
            }
        }
    }
    Inventory { members, items }
}

/// Add the Cargo packages outside this workspace's native solutions. Only a target restriction can
/// leave a runtime package of another platform unbound.
pub(crate) fn unbound(
    inventories: &mut [(String, Inventory)],
    (outline, workspace, file): (&crate::project::Outline, usize, &str),
    held: &[lock::cargo::Locked],
    restricted: bool,
) {
    let named: FastSet<_> = inventories
        .iter()
        .enumerate()
        .filter(|(at, _)| outline.workspace(*at) == workspace)
        .flat_map(|(_, (_, inventory))| inventory.items.iter().filter_map(|item| item.purl.as_deref()))
        .collect();
    let mut added = Vec::new();
    for package in held {
        let Some((source, revision)) = super::lock::cargo_source(package, &outline.settings.registries) else {
            continue;
        };
        let Some(purl) = purl(
            &package.name,
            &package.version,
            &source,
            revision.as_deref(),
            &outline.settings.registries,
        ) else {
            continue;
        };
        if named.contains(purl.as_str()) {
            continue;
        }
        added.push(Item {
            identity: format!(
                "{} {} ({})",
                package.name,
                package.version,
                package.source.as_deref().unwrap_or_default()
            ),
            name: package.name.clone(),
            version: Some(package.version.clone()),
            purl: Some(purl),
            checksum: package.checksum,
            direct: false,
            // No build reaches it, so it has the scope of no runtime: `excluded` and `development`.
            development: !restricted,
            deps: Vec::new(),
            locks: vec![file.to_owned()],
            unbound: !restricted,
        });
    }
    inventories[workspace].1.items.extend(added);
}

/// The package URL of a member or of a path package, `name` at `version`, as a scanner of `Cargo.lock` takes such a
/// package: by its name and its version.
fn local(name: &str, version: Option<&Version>) -> String {
    let at = version.map(|version| format!("@{}", encoded(&version.to_string())));
    format!("pkg:cargo/{name}{}", at.unwrap_or_default())
}

/// The package URL of `name` `version` from `source` (purl, type `cargo`), or `None` for a path package. An
/// alternative registry adds the URL of its index as `repository_url`, and a git source adds its repository and
/// `revision` as `vcs_url`. So no other source shares the URL of a package of crates.io.
fn purl(
    name: &str,
    version: &Version,
    source: &Source,
    revision: Option<&str>,
    registries: &[(String, String)],
) -> Option<String> {
    let mut purl = format!("pkg:cargo/{name}@{}", encoded(&version.to_string()));
    let qualifier = match source {
        Source::Registry(registry) if &**registry != CRATES_IO => (registries.iter())
            .find(|(named, _)| **named == **registry)
            .map(|(_, index)| format!("repository_url={}", encoded(index))),
        Source::Git { url, .. } => {
            let commit = revision.map(|revision| revision.split_once(':').map_or(revision, |(_, hex)| hex));
            let at = commit.map(|commit| format!("@{commit}")).unwrap_or_default();
            Some(format!("vcs_url={}", encoded(&format!("git+{url}{at}"))))
        }
        Source::Registry(_) => None,
        Source::Path(_) => return None,
    };
    if let Some(qualifier) = qualifier {
        purl.push('?');
        purl.push_str(&qualifier);
    }
    Some(purl)
}

/// `text` with each byte but an ASCII letter, a digit, `.`, `-`, `_`, `~`, `:`, and `/` as `%` and two upper-case hex
/// digits, as a package URL writes a version and a qualifier value.
fn encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' | b'~' | b':' | b'/' => {
                out.push(char::from(byte))
            }
            _ => write!(out, "%{byte:02X}").unwrap_or_default(),
        }
    }
    out
}

/// The run of GitHub Actions that submits a snapshot: the commit, its full ref, the identifier of the run, and the
/// correlator, which each run of one job repeats.
#[derive(Debug)]
pub struct Run<'a> {
    /// The commit.
    pub sha: &'a str,
    /// The full ref of the commit, such as `refs/heads/main`.
    pub reference: &'a str,
    /// The identifier of the run.
    pub id: &'a str,
    /// The workflow and the job.
    pub correlator: String,
}

/// The GitHub dependency snapshot of the locks `manifests`, each by its file, scanned at `scanned` (RFC 3339), with the
/// fields of `run`: one manifest for each lock, with each item by its package URL. A path package has no package URL,
/// which the snapshot needs, so the snapshot leaves it out. Its edges still reach items.
#[must_use]
pub fn github(manifests: &[(&str, &Inventory)], scanned: &str, run: Option<&Run<'_>>) -> String {
    let mut w = Writer::new();
    w.object_start();
    w.key("version");
    w.u64(0);
    w.key("detector");
    w.object_start();
    w.key("name");
    w.string(crate::PROGRAM);
    w.key("version");
    w.string(crate::VERSION);
    w.key("url");
    w.string(crate::REPOSITORY);
    w.object_end();
    if let Some(run) = run {
        w.key("sha");
        w.string(run.sha);
        w.key("ref");
        w.string(run.reference);
        w.key("job");
        w.object_start();
        w.key("id");
        w.string(run.id);
        w.key("correlator");
        w.string(&run.correlator);
        w.object_end();
    }
    w.key("scanned");
    w.string(scanned);
    w.key("manifests");
    w.object_start();
    for &(file, inventory) in manifests {
        manifest(&mut w, file, inventory);
    }
    w.object_end();
    w.object_end();
    w.finish()
}

/// The manifest of the lock `file` of a GitHub dependency snapshot.
fn manifest(w: &mut Writer, file: &str, inventory: &Inventory) {
    w.key(file);
    w.object_start();
    w.key("name");
    w.string(file);
    w.key("file");
    w.object_start();
    w.key("source_location");
    w.string(file);
    w.object_end();
    w.key("resolved");
    w.object_start();
    let items = &inventory.items;
    for item in items {
        let Some(purl) = &item.purl else {
            continue;
        };
        w.key(purl);
        w.object_start();
        w.key("package_url");
        w.string(purl);
        w.key("relationship");
        w.string(if item.direct { "direct" } else { "indirect" });
        w.key("scope");
        w.string(if item.development { "development" } else { "runtime" });
        w.key("dependencies");
        w.array_start();
        for purl in item.deps.iter().filter_map(|&at| items[at].purl.as_deref()) {
            w.string(purl);
        }
        w.array_end();
        w.object_end();
    }
    w.object_end();
    w.object_end();
}

/// The CycloneDX 1.6 document of the lock `file`. Its component is the lock, with each member as a component of it.
/// Each item is a library by its package URL, or by its identity in the lock for a path package. A member and a path
/// package take `pkg:cargo/<name>@<version>`, as SPDX gives them. A development item has the scope
/// `excluded`, which CycloneDX gives to a test component. The property `subrosa:lock` names each lock of an item, and
/// `subrosa:unbound` marks an item that no edge of a solution binds. `serialNumber` is a UUID of the BLAKE3 of the document
/// with no such number, so an unchanged lock keeps it. The attest action of GitHub refuses a document that has none.
#[must_use]
pub fn cyclonedx(file: &str, inventory: &Inventory) -> String {
    let body = cyclonedx_document(file, inventory, None);
    let hash = B3::of(body.as_bytes());
    let bits = u128::from_be_bytes(*hash.as_bytes().first_chunk().expect("a digest has 32 bytes"));
    // Each digit 8 is fixed: version 8, for bits of an own choice, and the variant (RFC 9562, sections 4 and 5.8).
    let serial = format!(
        "urn:uuid:{:08x}-{:04x}-8{:03x}-8{:03x}-{:012x}",
        bits >> 96,
        bits >> 80 & 0xffff,
        bits >> 64 & 0xfff,
        bits >> 48 & 0xfff,
        bits & 0xffff_ffff_ffff
    );
    cyclonedx_document(file, inventory, Some(&serial))
}

/// The CycloneDX document of [`cyclonedx`], with the serial number `serial` or with none.
fn cyclonedx_document(file: &str, inventory: &Inventory, serial: Option<&str>) -> String {
    let items = &inventory.items;
    let members: Vec<String> = (inventory.members.iter())
        .map(|root| format!("{} (member)", root.name))
        .collect();
    let mut w = Writer::new();
    w.object_start();
    w.key("bomFormat");
    w.string("CycloneDX");
    w.key("specVersion");
    w.string("1.6");
    if let Some(serial) = serial {
        w.key("serialNumber");
        w.string(serial);
    }
    w.key("version");
    w.u64(1);
    w.key("metadata");
    w.object_start();
    w.key("tools");
    w.object_start();
    w.key("components");
    w.array_start();
    component(
        &mut w,
        ("application", crate::PROGRAM, crate::PROGRAM),
        (Some(crate::VERSION), ""),
    );
    w.array_end();
    w.object_end();
    w.key("component");
    w.object_start();
    w.key("type");
    w.string("application");
    w.key("bom-ref");
    w.string(file);
    w.key("name");
    w.string(file);
    w.key("components");
    w.array_start();
    for (root, reference) in inventory.members.iter().zip(&members) {
        let version = root.version.as_ref().map(ToString::to_string);
        let purl = local(&root.name, root.version.as_ref());
        component(
            &mut w,
            ("application", reference, &root.name),
            (version.as_deref(), &purl),
        );
    }
    w.array_end();
    w.object_end();
    w.object_end();
    w.key("components");
    w.array_start();
    for item in items {
        w.object_start();
        w.key("type");
        w.string("library");
        w.key("bom-ref");
        w.string(item.reference());
        w.key("name");
        w.string(&item.name);
        if let Some(version) = &item.version {
            w.key("version");
            w.display(version);
        }
        w.key("scope");
        w.string(if item.development { "excluded" } else { "required" });
        if let Some(checksum) = item.checksum {
            w.key("hashes");
            w.array_start();
            w.object_start();
            w.key("alg");
            w.string("SHA-256");
            w.key("content");
            w.string(checksum.hex().digits(64));
            w.object_end();
            w.array_end();
        }
        w.key("purl");
        match &item.purl {
            Some(purl) => w.string(purl),
            None => w.string(&local(&item.name, item.version.as_ref())),
        }
        let unbound = item.unbound.then_some(("unbound", "true"));
        let properties: Vec<(&str, &str)> = (item.locks.iter().map(|lock| ("lock", lock.as_str())))
            .chain(unbound)
            .collect();
        // A member of another lock, which no lock holds, has none.
        if !properties.is_empty() {
            w.key("properties");
            w.array_start();
            for (name, value) in properties {
                w.object_start();
                w.key("name");
                w.display(format_args!("{}:{name}", crate::NAME));
                w.key("value");
                w.string(value);
                w.object_end();
            }
            w.array_end();
        }
        w.object_end();
    }
    w.array_end();
    w.key("dependencies");
    w.array_start();
    let depends = |w: &mut Writer, reference: &str, on: &mut dyn Iterator<Item = &str>| {
        w.object_start();
        w.key("ref");
        w.string(reference);
        w.key("dependsOn");
        w.array_start();
        on.for_each(|reference| w.string(reference));
        w.array_end();
        w.object_end();
    };
    depends(&mut w, file, &mut members.iter().map(String::as_str));
    for (root, reference) in inventory.members.iter().zip(&members) {
        let named = root.members.iter().map(|&(at, _)| members[at].as_str());
        depends(
            &mut w,
            reference,
            &mut root.deps.iter().map(|&(at, _)| items[at].reference()).chain(named),
        );
    }
    for item in items {
        depends(
            &mut w,
            item.reference(),
            &mut item.deps.iter().map(|&at| items[at].reference()),
        );
    }
    w.array_end();
    w.object_end();
    w.finish()
}

fn component(w: &mut Writer, (kind, reference, name): (&str, &str, &str), (version, purl): (Option<&str>, &str)) {
    w.object_start();
    w.key("type");
    w.string(kind);
    w.key("bom-ref");
    w.string(reference);
    w.key("name");
    w.string(name);
    if let Some(version) = version {
        w.key("version");
        w.string(version);
    }
    if !purl.is_empty() {
        w.key("purl");
        w.string(purl);
    }
    w.object_end();
}

/// The SPDX 2.3 document of the lock `file`, created at `created` (RFC 3339). It describes each member. A member
/// `DEPENDS_ON` each item that a runtime requirement of it binds, and each item that only its `[test-deps]` bind is its
/// `DEV_DEPENDENCY_OF`. Each edge is `DEPENDS_ON`. Each package has a package URL, because a scanner of SPDX takes the
/// ecosystem of a package from it: with none, Grype matches a name to the advisories of npm and PyPI. A member and a path
/// package take `pkg:cargo/<name>@<version>`, as a scanner of `Cargo.lock` takes them by name and version. An
/// annotation names each lock of a package, and one marks a package that no edge of a solution binds. `documentNamespace` is `urn:sr:spdx:` and the BLAKE3 of the document
/// with no namespace.
#[must_use]
pub fn spdx(file: &str, inventory: &Inventory, created: &str) -> String {
    let body = spdx_document(file, inventory, created, None);
    let namespace = format!(
        "urn:{}:spdx:{}",
        crate::PROGRAM,
        B3::of(body.as_bytes()).hex().digits(64)
    );
    spdx_document(file, inventory, created, Some(&namespace))
}

/// The SPDX document of [`spdx`], with `namespace` or with none.
fn spdx_document(file: &str, inventory: &Inventory, created: &str, namespace: Option<&str>) -> String {
    let member = |at: usize| format!("SPDXRef-Member-{at}");
    let package = |at: usize| format!("SPDXRef-Package-{at}");
    let mut w = Writer::new();
    w.object_start();
    w.key("spdxVersion");
    w.string("SPDX-2.3");
    w.key("dataLicense");
    w.string("CC0-1.0");
    w.key("SPDXID");
    w.string("SPDXRef-DOCUMENT");
    w.key("name");
    w.string(file);
    if let Some(namespace) = namespace {
        w.key("documentNamespace");
        w.string(namespace);
    }
    w.key("creationInfo");
    w.object_start();
    w.key("created");
    w.string(created);
    w.key("creators");
    w.array_start();
    w.display(format_args!("Tool: {}-{}", crate::PROGRAM, crate::VERSION));
    w.array_end();
    w.object_end();
    w.key("documentDescribes");
    w.array_start();
    (0..inventory.members.len()).for_each(|at| w.string(&member(at)));
    w.array_end();
    w.key("packages");
    w.array_start();
    let header = |w: &mut Writer, (name, id): (&str, &str), version: Option<&str>| {
        w.key("name");
        w.string(name);
        w.key("SPDXID");
        w.string(id);
        if let Some(version) = version {
            w.key("versionInfo");
            w.string(version);
        }
        w.key("downloadLocation");
        w.string("NOASSERTION");
        w.key("filesAnalyzed");
        w.bool(false);
    };
    let reference = |w: &mut Writer, purl: &str| {
        w.key("externalRefs");
        w.array_start();
        w.object_start();
        w.key("referenceCategory");
        w.string("PACKAGE-MANAGER");
        w.key("referenceType");
        w.string("purl");
        w.key("referenceLocator");
        w.string(purl);
        w.object_end();
        w.array_end();
    };
    for (at, root) in inventory.members.iter().enumerate() {
        let version = root.version.as_ref().map(ToString::to_string);
        w.object_start();
        header(&mut w, (&root.name, &member(at)), version.as_deref());
        reference(&mut w, &local(&root.name, root.version.as_ref()));
        w.object_end();
    }
    for (at, item) in inventory.items.iter().enumerate() {
        w.object_start();
        let version = item.version.as_ref().map(ToString::to_string);
        header(&mut w, (&item.name, &package(at)), version.as_deref());
        if let Some(checksum) = item.checksum {
            w.key("checksums");
            w.array_start();
            w.object_start();
            w.key("algorithm");
            w.string("SHA256");
            w.key("checksumValue");
            w.string(checksum.hex().digits(64));
            w.object_end();
            w.array_end();
        }
        match &item.purl {
            Some(purl) => reference(&mut w, purl),
            None => reference(&mut w, &local(&item.name, item.version.as_ref())),
        }
        let unbound = item
            .unbound
            .then(|| "unbound: no edge of a solution binds it".to_owned());
        let notes: Vec<String> = (item.locks.iter().map(|lock| format!("lock: {lock}")))
            .chain(unbound)
            .collect();
        if !notes.is_empty() {
            w.key("annotations");
            w.array_start();
        }
        for comment in &notes {
            w.object_start();
            w.key("annotationDate");
            w.string(created);
            w.key("annotationType");
            w.string("OTHER");
            w.key("annotator");
            w.display(format_args!("Tool: {}-{}", crate::PROGRAM, crate::VERSION));
            w.key("comment");
            w.string(comment);
            w.object_end();
        }
        if !notes.is_empty() {
            w.array_end();
        }
        w.object_end();
    }
    w.array_end();
    w.key("relationships");
    w.array_start();
    let relationship = |w: &mut Writer, (from, kind, to): (&str, &str, &str)| {
        w.object_start();
        w.key("spdxElementId");
        w.string(from);
        w.key("relationshipType");
        w.string(kind);
        w.key("relatedSpdxElement");
        w.string(to);
        w.object_end();
    };
    for (at, root) in inventory.members.iter().enumerate() {
        let deps = (root.deps.iter()).map(|&(dep, test)| (package(dep), test));
        for (dep, test) in deps.chain(root.members.iter().map(|&(dep, test)| (member(dep), test))) {
            match test {
                true => relationship(&mut w, (&dep, "DEV_DEPENDENCY_OF", &member(at))),
                false => relationship(&mut w, (&member(at), "DEPENDS_ON", &dep)),
            }
        }
    }
    for (at, item) in inventory.items.iter().enumerate() {
        for &dep in &item.deps {
            relationship(&mut w, (&package(at), "DEPENDS_ON", &package(dep)));
        }
    }
    w.array_end();
    w.object_end();
    w.finish()
}
