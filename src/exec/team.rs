//! A shared action needs a restricted compiler or a complete trace of its inputs.

use super::{
    Done,
    action::{Exec, Failed},
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    engine::{
        Cx,
        inputs::{Digest, DirEntries, PathKind, Tree, sources},
    },
    format::{native, team::Manifest, trace::OBSERVATION},
    model::Interner,
    project::{CrateKind, config},
    store::{
        self, Look, Observed, Operation, Recorded,
        team::{Lookup, Team},
    },
    sys::{
        fs::{EntryKind, list},
        rt,
    },
    toolchain::Basis,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

// rustc probes this file to resolve the source locations of inlined standard library functions.
fn standard_source(sysroot: &Path) -> PathBuf {
    sysroot.join(crate::toolchain::library_dir()).join("std/src/lib.rs")
}

pub(super) struct Policy {
    pub(super) remote: Arc<Team>,
    targets: Vec<Target>,
    /// An unobserved effect disqualifies each consumer, including one that re-exports a macro.
    pub(super) unverified: Vec<bool>,
    source: bool,
    /// The linker and SDK of a host executable or procedural macro.
    link: Option<(B3, Arc<Vec<PathBuf>>)>,
    pub(super) offline: bool,
    sample: std::num::NonZeroU32,
}

/// Each lock domain grants access to its own compiler and just the selected target library.
struct Target {
    compiler: usize,
    triple: crate::model::Sym,
    key: B3,
    tools: Arc<Vec<PathBuf>>,
    #[cfg(windows)]
    image: Option<PathBuf>,
}

impl Target {
    fn serves(&self, unit: &crate::plan::Unit) -> bool {
        self.compiler == unit.compiler && self.triple == unit.triple
    }
}

pub(crate) async fn connection(cx: &mut Cx<'_>) -> Result<Option<(Team, bool)>, Failed> {
    let setting = cx.get::<config::Machine>(&"remote".to_owned()).await?;
    let required = cx.get::<config::Machine>(&"remote-required".to_owned()).await?;
    let required = match required.as_deref() {
        Some("true") => true,
        None | Some("false") => false,
        _ => return Err(vec![Diagnostic::error("SR1016", "remote-required takes true or false")]),
    };
    let Some(setting) = setting.as_ref() else {
        if required {
            return Err(vec![Diagnostic::error(
                "SR1016",
                "remote-required needs a remote store",
            )]);
        }
        return Ok(None);
    };
    let stage = cx.get::<config::Machine>(&"remote-stage".to_owned()).await?;
    let net = cx
        .lent::<crate::source::Origins>()
        .ok_or_else(|| vec![Diagnostic::error("SR5080", "the team store has no network client")])?
        .net
        .clone();
    let offline = net.offline();
    let remote = Team::new(setting, required, stage.as_deref().map(PathBuf::from), net)
        .map_err(|e| vec![Diagnostic::error("SR1016", e.to_string())])?;
    Ok(Some((remote, offline)))
}

pub(super) async fn policy(
    cx: &mut Cx<'_>,
    toolchains: &[crate::engine::Value<crate::toolchain::Toolchain>],
    compilers: &[super::action::Compiler],
    (root, request): (&crate::project::Root, &crate::plan::Request),
    (units, lowering): (&crate::plan::Units, &crate::toolchain::Lowering),
) -> Result<Option<Policy>, Failed> {
    let Some((remote, offline)) = connection(cx).await? else {
        return Ok(None);
    };
    let sample = cx.get::<config::Machine>(&"verify-sample".to_owned()).await?;
    let sample = sample
        .as_deref()
        .unwrap_or("1/64")
        .strip_prefix("1/")
        .and_then(|n| n.parse::<std::num::NonZeroU32>().ok())
        .ok_or_else(|| {
            vec![Diagnostic::error(
                "SR1016",
                "verify-sample takes 1/N with a positive denominator",
            )]
        })?;
    let source = cx.lent::<super::library::Source>().map(|parent| parent.0);
    let mut targets = Vec::new();
    let mut host = None;
    for (at, compiler) in toolchains.iter().enumerate() {
        let lowered = &lowering.compilers[at];
        let sysroot = &compilers[at].sysroot;
        if source.is_some_and(|identity| identity != compiler.identity.digest()) {
            continue;
        }
        let manifest = match (&compiler.manifest, &compiler.identity.basis) {
            (
                None,
                Basis::Local {
                    archive: Some(archive), ..
                },
            ) if source.is_some() => archive,
            (Some(manifest), _) => manifest,
            (None, Basis::Installed(archive)) if lowered.selection.custom.is_some() => archive,
            _ => continue,
        };
        if crate::toolchain::host().as_deref() != Some(&compiler.host)
            || !matches!(
                compiler.host.as_str(),
                "aarch64-apple-darwin"
                    | "x86_64-unknown-linux-gnu"
                    | "aarch64-unknown-linux-gnu"
                    | "x86_64-pc-windows-msvc"
            )
        {
            continue;
        }
        #[cfg(target_os = "linux")]
        let mut system = Vec::new();
        let Some(os) = runtime(
            cx,
            &compiler.host,
            #[cfg(target_os = "linux")]
            &mut system,
        )
        .await?
        else {
            continue;
        };
        let libraries = if matches!(compiler.identity.basis, Basis::Local { archive: None, .. }) {
            crate::toolchain::compiler_libraries(cx, &compiler.sysroot).await?
        } else {
            None
        };
        'target: for (triple, facts) in &lowered.facts {
            if facts.library.is_none() && source.is_none() {
                continue;
            }
            if facts.sanitizer.is_some() || !crate::format::team::namespace_name(&facts.target) {
                continue;
            }
            #[cfg(target_os = "linux")]
            let mut tools = system.clone();
            #[cfg(not(target_os = "linux"))]
            let mut tools = Vec::new();
            let mut identity = Encoder::new(Domain::Fingerprint);
            identity.digest(&os);
            if source.is_some() {
                let marker = *cx.get::<PathKind>(&standard_source(sysroot)).await?;
                identity.option(marker.as_ref(), |key, kind| key.u32(*kind));
            }
            identity.digest(&compiler.identity.digest());
            identity.str(&facts.target);
            identity.option(facts.library.as_ref(), |e, library| e.digest(&library.digest));
            identity.option(libraries.as_ref(), |e, libraries| e.digest(libraries));
            identity.str(&remote.verifier().to_string());
            identity.bytes(manifest.as_bytes());
            let library = format!("lib/rustlib/{}/lib", facts.target);
            // An enforced compiler reads no file of another component. So a toolchain has one key with them and without them.
            let others = crate::toolchain::beside(cx, sysroot, &facts.target).await?;
            let runtime = if cfg!(windows) { "bin" } else { "lib" };
            for subdir in std::iter::once(runtime).chain(facts.library.as_ref().map(|_| library.as_str())) {
                let dir = sysroot.join(subdir);
                let entries = cx.get::<DirEntries>(&dir).await?;
                let Some(entries) = entries.as_ref() else {
                    continue 'target;
                };
                tools.push(dir.clone());
                for entry in entries {
                    if subdir == library && entry.name.to_str().is_some_and(|name| others.contains(name)) {
                        continue;
                    }
                    if tools.len() > 1024 {
                        continue 'target;
                    }
                    let file = dir.join(entry.name);
                    if !matches!(
                        file.extension().and_then(|s| s.to_str()),
                        Some("dylib" | "rlib" | "rmeta" | "a" | "so" | "dll" | "lib")
                    ) && !entry.name.to_str().is_some_and(|name| name.contains(".so."))
                    {
                        continue;
                    }
                    identity.bytes(&native::bytes(entry.name));
                    tools.push(file);
                }
            }

            let key = identity.finish();
            if at == 0 && facts.target == compiler.host {
                host = Some(key);
            }
            targets.push(Target {
                compiler: lowered.name,
                triple: *triple,
                key,
                tools: Arc::new(tools),
                #[cfg(windows)]
                image: None,
            });
        }
    }
    if targets.is_empty() {
        cx.runtime().notices().write(&Diagnostic::warning(
            "SR5080",
            "team builds need a locked compiler, a target library and a supported native runtime. Building locally",
        ));
    }
    let link = if let Some(host) = host.filter(|_| {
        (cfg!(target_os = "macos") || cfg!(target_os = "linux") && lowering.compilers[0].lld)
            && units.units.iter().any(host_link)
    }) {
        let mut key = Encoder::new(Domain::Fingerprint);
        key.str("team link");
        key.digest(&host);
        if let Some(selector) = &request.tool {
            let lock = cx
                .get::<crate::resolve::ToolSolution>(&(root.clone(), selector.clone()))
                .await?;
            key.str(&crate::format::lock::write(&lock));
        }
        let bin = compilers[0]
            .sysroot
            .join("lib/rustlib")
            .join(&compilers[0].host)
            .join("bin");
        link_inputs(cx, key, bin).await?
    } else {
        None
    };
    Ok(Some(Policy {
        remote: Arc::new(remote),
        link,
        offline,
        targets,
        unverified: vec![false; lowering.len()],
        source: source.is_some(),
        sample,
    }))
}

/// The linked products that have one loadable file. A test result has a separate execution contract.
fn host_link(unit: &crate::plan::Unit) -> bool {
    matches!(
        unit.kind,
        CrateKind::Build | CrateKind::ProcMacro | CrateKind::Bin | CrateKind::Test
    ) || unit.kind == CrateKind::Lib && unit.harness
}

/// The protected link uses the SDK and the native linker directly. Give it no compiler driver or shell.
#[cfg(not(target_os = "linux"))]
async fn linker(cx: &mut Cx<'_>, bin: &Path) -> Result<Option<Vec<PathBuf>>, Failed> {
    let Some(xcode) = crate::toolchain::xcode(cx).await? else {
        return Ok(None);
    };
    let linker = xcode.clang.with_file_name("ld");
    let lib = linker.with_file_name("../lib");
    let sdk = xcode.sdk.join("usr/lib");
    // Only the first two entries can execute. rustc uses its own objcopy to strip the binary.
    let mut inputs = vec![linker, bin.join("rust-objcopy"), xcode.sdk.join("SDKSettings.json")];
    for file in ["libLTO", "libtapi", "libswiftDemangle", "libcodedirectory"] {
        inputs.push(lib.join(format!("{file}.dylib")));
    }
    for file in ["libSystem", "libc", "libm", "libiconv", "libresolv", "libobjc"] {
        inputs.push(sdk.join(format!("{file}.tbd")));
    }
    let system = sdk.join("system");
    let entries = cx.get::<DirEntries>(&system).await?;
    let Some(entries) = entries.as_ref() else {
        return Ok(None);
    };
    if entries.len() > 256 {
        return Ok(None);
    }
    for entry in entries {
        if Path::new(entry.name).extension().is_some_and(|ext| ext == "tbd") {
            inputs.push(system.join(entry.name));
        }
    }
    Ok(Some(inputs))
}

/// The default GNU link uses cc, collect2, the toolchain wrapper and rust-lld. No other input can execute.
#[cfg(target_os = "linux")]
const LINK_PROGRAMS: usize = 4;

#[cfg(target_os = "linux")]
async fn linker(cx: &mut Cx<'_>, bin: &Path) -> Result<Option<Vec<PathBuf>>, Failed> {
    use crate::engine::inputs::{EnvOs, RealPath};
    let search = cx.get::<EnvOs>(&"PATH".to_owned()).await?;
    let mut driver = None;
    for dir in std::env::split_paths(search.as_deref().unwrap_or_default()).take(256) {
        if !dir.is_absolute() {
            return Ok(None);
        }
        if let Some(found) = cx.get::<RealPath>(&dir.join("cc")).await?.as_ref() {
            driver = Some(found.clone());
            break;
        }
    }
    let Some(driver) = driver else { return Ok(None) };
    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64-linux-gnu"
    } else {
        "aarch64-linux-gnu"
    };
    let prefix = format!("/usr/bin/{arch}-gcc-");
    let Some(version) = driver.to_str().and_then(|path| path.strip_prefix(&prefix)) else {
        return Ok(None);
    };
    if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let gcc = Path::new("/usr/lib/gcc").join(arch).join(version);
    let tools = Path::new("/usr/libexec/gcc").join(arch).join(version);
    let system = Path::new("/usr/lib").join(arch);
    let helper = if cx.get::<Digest>(&tools.join("collect2")).await?.is_some() {
        &tools
    } else {
        &gcc
    };
    let programs: [PathBuf; LINK_PROGRAMS] = [
        driver,
        helper.join("collect2"),
        bin.join("gcc-ld/ld.lld"),
        bin.join("rust-lld"),
    ];
    let mut inputs = programs.to_vec();
    inputs.push(helper.join("liblto_plugin.so"));
    inputs.extend(["crtbeginS.o", "crtendS.o", "libgcc.a", "libgcc_s.so"].map(|file| gcc.join(file)));
    inputs.extend(
        [
            "Scrt1.o",
            "crti.o",
            "crtn.o",
            "libc.so",
            "libc_nonshared.a",
            "libdl.a",
            "libm.so",
            "libpthread.a",
            "librt.a",
            "libutil.a",
        ]
        .map(|file| system.join(file)),
    );
    // The libm linker script can also name the vector library on either host architecture.
    let vector = system.join("libmvec.so.1");
    if cx.get::<Digest>(&vector).await?.is_some() {
        inputs.push(vector);
    }
    Ok(Some(inputs))
}

async fn link_inputs(
    cx: &mut Cx<'_>,
    mut key: Encoder<crate::digest::Hashing>,
    bin: PathBuf,
) -> Result<Option<(B3, Arc<Vec<PathBuf>>)>, Failed> {
    let Some(inputs) = linker(cx, &bin).await? else {
        return Ok(None);
    };
    for path in &inputs {
        let Some(digest) = *cx.get::<Digest>(path).await? else {
            return Ok(None);
        };
        key.bytes(&native::bytes(
            path.file_name().expect("each tool input has a file name"),
        ));
        key.digest(&digest);
    }
    Ok(Some((key.finish(), Arc::new(inputs))))
}

/// Bind the host runtime separately from the distribution. The Linux loader gets only the named files.
async fn runtime(
    cx: &mut Cx<'_>,
    host: &str,
    #[cfg(target_os = "linux")] tools: &mut Vec<PathBuf>,
) -> Result<Option<B3>, Failed> {
    if host == "aarch64-apple-darwin" {
        return Ok(*cx
            .get::<Digest>(&PathBuf::from("/System/Library/CoreServices/SystemVersion.plist"))
            .await?);
    }
    let mut key = Encoder::new(Domain::Fingerprint);
    key.str(host);
    #[cfg(windows)]
    {
        let Some(root) = std::env::var_os("SystemRoot") else {
            return Ok(None);
        };
        for file in [
            "ntdll.dll",
            "kernel32.dll",
            "KernelBase.dll",
            "ucrtbase.dll",
            "userenv.dll",
        ] {
            let Some(digest) = *cx.get::<Digest>(&Path::new(&root).join("System32").join(file)).await? else {
                return Ok(None);
            };
            key.digest(&digest);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let Some(digest) = *cx.get::<Digest>(&PathBuf::from(crate::sys::process::LOADER)).await? else {
            return Ok(None);
        };
        key.digest(&digest);
        let arch = if cfg!(target_arch = "x86_64") {
            "/lib/x86_64-linux-gnu"
        } else {
            "/lib/aarch64-linux-gnu"
        };
        for dir in [arch, "/lib64", "/lib"] {
            for name in [
                "libc.so.6",
                "libgcc_s.so.1",
                "libm.so.6",
                "libpthread.so.0",
                "libdl.so.2",
                "librt.so.1",
                "libz.so.1",
                "libstdc++.so.6",
            ] {
                let file = Path::new(dir).join(name);
                if let Some(digest) = *cx.get::<Digest>(&file).await? {
                    key.str(dir);
                    key.str(name);
                    key.digest(&digest);
                    tools.push(file);
                }
            }
        }
    }
    Ok(Some(key.finish()))
}

#[derive(Debug)]
pub(super) struct Build {
    pub(super) key: B3,
    /// The package and its version, which each message names.
    pub(super) unit: String,
    pub(super) observed: Observed,
    /// Scripts, expansions and lints need the full trace of their normal invocation.
    pub(super) traced: bool,
    /// The snapshot of a package of the store, and the package itself.
    pub(super) stored: Option<(PathBuf, PathBuf)>,
    expected: Option<Box<Manifest>>,
    source: Option<(String, B3)>,
    pub(super) cwd: PathBuf,
    pub(super) tmp: PathBuf,
    stage: PathBuf,
    namespace: String,
    notices: rt::Notices,
    #[cfg(unix)]
    link: Option<Arc<Vec<PathBuf>>>,
    #[cfg(unix)]
    tools: Arc<Vec<PathBuf>>,
    #[cfg(windows)]
    image: PathBuf,
    pub(super) private: Vec<Vec<u8>>,
    pub(super) portable: Arc<std::sync::atomic::AtomicBool>,
}

/// Checks the source limits before hashing. With a destination, freezes the same tree that the engine observes.
fn snapshot(
    budget: &rt::Budget,
    src: &Path,
    dest: Option<&Path>,
    depth: usize,
    remaining: &mut (usize, u64),
) -> io::Result<Option<B3>> {
    if depth > 96 {
        return Err(io::Error::other("the team source exceeds 96 directory levels"));
    }
    let listed = list(src, budget)?
        .1
        .ok_or_else(|| io::Error::other("the team source is not a directory"))?
        .sort()?;
    let Some(entries) = sources(&listed, depth == 0) else {
        return Ok(None);
    };
    if let Some(dest) = dest {
        fs::create_dir_all(dest)?;
    }
    let mut key = Encoder::new(Domain::Sources);
    for entry in entries {
        remaining.0 = remaining
            .0
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("the team source exceeds 65536 entries"))?;
        let path = src.join(entry.name);
        let to = dest.map(|dest| dest.join(entry.name));
        let meta = fs::symlink_metadata(&path)?;
        let (kind, hash) = match entry.kind {
            EntryKind::Dir if meta.is_dir() => (1, snapshot(budget, &path, to.as_deref(), depth + 1, remaining)?),
            // The source tree keys a directory by its contents. Freeze a local alias as that same directory.
            EntryKind::Other if meta.is_symlink() => {
                let relative = fs::read_link(&path)?;
                let target = crate::sys::fs::real(&path)?;
                if !relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                    || target != crate::sys::fs::real(src)?.join(relative)
                    || !target.is_dir()
                {
                    return Err(io::Error::other(
                        "a team source link does not name a directory below its parent",
                    ));
                }
                (1, snapshot(budget, &target, to.as_deref(), depth + 1, remaining)?)
            }
            EntryKind::File if meta.is_file() => {
                let length = meta.len();
                remaining.1 = remaining
                    .1
                    .checked_sub(length)
                    .ok_or_else(|| io::Error::other("the team source exceeds 512 MiB"))?;
                let Some(to) = to else { continue };
                if !crate::sys::fs::cloned(&path, &to)? {
                    use std::io::Read as _;
                    let (source, _) = crate::sys::fs::open_regular(&path)?.ok_or_else(crate::format::team::invalid)?;
                    let mut target = fs::File::create_new(&to)?;
                    if io::copy(&mut source.take(length + 1), &mut target)? != length {
                        return Err(io::Error::other("the team source changed during capture"));
                    }
                }
                let copied = fs::symlink_metadata(&to)?;
                if !copied.is_file() || copied.len() != length {
                    return Err(io::Error::other("the team source changed during capture"));
                }
                (0, Some(crate::sys::fs::digest(&to)?))
            }
            _ => return Err(io::Error::other("a team source entry is a special file")),
        };
        if let Some(hash) = hash {
            key.bytes(&native::bytes(entry.name));
            key.tag(kind);
            key.digest(&hash);
        }
    }
    Ok(dest.map(|_| key.finish()))
}

impl Exec<'_> {
    /// The key of action `index` in the team store, from the key `base` of its invocation. `None` when the store leaves its
    /// unit out. It names the signer, so no build that trusts another one takes a result of it.
    pub(super) fn team_key(&self, index: usize, base: &B3) -> Option<B3> {
        let host = self.team_host(self.team.as_ref()?, &self.names.read(), index).ok()?;
        let mut shared = Encoder::new(Domain::Fingerprint);
        shared.str("subrosa team action v3");
        shared.u64(OBSERVATION);
        shared.digest(&host);
        shared.digest(base);
        Some(shared.finish())
    }

    /// Rustdoc builds its own test programs. Its invocation needs every linked library, including dev dependencies.
    pub(super) fn test_scope(&self, run: super::runner::RunUnit) -> Option<B3> {
        let mut base = Encoder::new(Domain::Fingerprint);
        base.str("test pass");
        if let super::runner::RunUnit::Doctests { lib, .. } = run {
            let policy = self.team.as_ref()?;
            let names = self.names.read();
            let unit = &self.units.units[lib];
            if names.text(unit.triple) != self.compiler(lib).host
                || self.units.codegen[unit.codegen.index()].linker.is_some()
            {
                return None;
            }
            base.digest(&policy.link.as_ref()?.0);
            for need in run.needs(self.units) {
                let at = need.action as usize;
                if policy.unverified[at] || self.done[at].as_ref()?.impure.is_some() {
                    return None;
                }
                base.digest(&self.closure_digest(&names, at, false));
            }
        }
        self.team_key(run.unit(), &base.finish())
    }

    /// Whether this build shares its results. Its enforced compiler builds each of them, so each has the key of the store.
    pub(super) fn produces(&self) -> bool {
        self.team.as_ref().is_some_and(|team| team.remote.stage.is_some())
    }

    /// The key of the result that this machine took from the team store for action `index` with the invocation `base`.
    pub(super) fn restored(&self, index: usize, base: &B3) -> Option<B3> {
        let shared = self.team_key(index, base).filter(|_| !self.produces())?;
        self.store.invocation_path(&shared).exists().then_some(shared)
    }

    /// Only the planned OUT_DIR or a child of it can supply a native library.
    fn native_dirs(&self, names: &Interner, run: u32, found: &crate::toolchain::Found) -> bool {
        if found.search.is_empty() {
            return true;
        }
        let dir = self.out_dir(names, run as usize, Path::new(""));
        let Ok(out) = dir.strip_prefix(std::path::MAIN_SEPARATOR_STR) else {
            return false;
        };
        found
            .search
            .iter()
            .all(|part| crate::format::team::native_dir(part).is_some_and(|path| Path::new(path).starts_with(out)))
    }

    /// What the team key of action `index` holds of the compiler and the host, or why the store leaves its unit out.
    fn team_host(&self, policy: &Policy, names: &Interner, index: usize) -> Result<B3, &'static str> {
        if index >= self.lowering.len() || self.candidate.is_some() {
            return Err("outside a build");
        }
        if policy.unverified[index]
            || self
                .dependencies
                .get(index)
                .iter()
                .any(|need| policy.unverified[need.action as usize])
        {
            return Err("with an unverified dependency or effect");
        }
        let (unit, run) = self.lowering.unit(index);
        let u = &self.units.units[unit];
        let code = &self.units.codegen[u.codegen.index()];
        let link = !run && host_link(u) && !self.lowering.checks(unit);
        let library = u.kind == CrateKind::Lib && !crate::toolchain::lower::linked(u);
        if !run && !link && !library && !self.lowering.checks(unit) {
            return Err("with an unsupported output type");
        }
        if let Some(run) = self.lowering.run_of[unit]
            && let Some(done) = &self.done[run as usize]
            && (done.impure.is_some()
                || done
                    .found
                    .as_ref()
                    .is_none_or(|found| found.private || !crate::format::team::native_links(found)))
        {
            return Err("with an unverified build script output");
        }
        if self.lowering.searches(self.units, names, index, |run| {
            self.found(run).filter(|found| !self.native_dirs(names, run, found))
        }) {
            return Err("with unverified native search paths");
        }
        if !policy.source && !crate::project::rustflags::portable(code.flags(names)) {
            return Err("with nonportable `rustflags`");
        }
        let Some(target) = policy.targets.iter().find(|target| target.serves(u)) else {
            return Err("with no verified target library or compiler");
        };
        if link
            && (self.lowering.compiler(u).identity != self.lowering.compilers[0].identity
                || names.text(u.triple) != self.compiler(unit).host)
        {
            return Err("with no verified linker for this target");
        }
        if self.lowering.slot_unit(self.units, names, index).is_some() {
            return Err("with incremental state");
        }
        if crate::toolchain::lower::package_dir(names, u, None).0 == crate::toolchain::Symbol::ExternalRoot {
            return Err("outside the workspace");
        }
        if u.set.is_some()
            || self.lowering.opaque_backend(self.units, names, unit)
            || self.lowering.backend_library(self.units, names, unit).is_some()
            || code.coverage
            || link
                && (code.linker.is_some()
                    || code.debug != "none"
                        && !(cfg!(target_os = "linux") && self.lowering.holds_debug(self.units, names, unit)))
        {
            return Err("with a test set, coverage, a custom backend, debug link or custom linker");
        }
        if !link {
            return Ok(target.key);
        }
        let Some((host, _)) = &policy.link else {
            return Err("with no verified host linker");
        };
        let mut key = Encoder::new(Domain::Fingerprint);
        key.digest(host);
        key.digest(&target.key);
        key.str(names.text(u.krate));
        Ok(key.finish())
    }

    /// SR5080 for a producer: the number of units that the team store leaves out, for each reason. `None` when it takes each
    /// unit, and for a build that shares nothing.
    pub(super) fn left_out(&self) -> Option<Diagnostic> {
        let policy = (self.team.as_ref()).filter(|policy| self.produces() && !policy.targets.is_empty())?;
        let names = self.names.read();
        let mut reasons = std::collections::BTreeMap::<&str, usize>::new();
        for index in 0..self.lowering.len() {
            if let Err(reason) = self.team_host(policy, &names, index) {
                *reasons.entry(reason).or_default() += 1;
            }
        }
        let mut reasons: Vec<_> = reasons.into_iter().collect();
        reasons.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
        let (out, all) = (
            reasons.iter().map(|(_, count)| count).sum::<usize>(),
            self.lowering.len(),
        );
        let warning = Diagnostic::warning("SR5080", format!("the team store leaves out {out} of {all} units"));
        (out > 0).then(|| {
            (reasons.iter()).fold(warning, |warning, (reason, count)| {
                warning.note(format!("{count} {reason}"))
            })
        })
    }

    /// A producer already used the team key for its invocation. A reader also checks its local store.
    pub(super) fn shared_invocation(&self, index: usize, invocation: B3) -> Option<B3> {
        match self.produces() {
            true => self
                .team_host(self.team.as_ref()?, &self.names.read(), index)
                .ok()
                .map(|_| invocation),
            false => self.team_key(index, &invocation),
        }
    }

    pub(super) async fn team_build(
        &mut self,
        cx: &mut Cx<'_>,
        index: usize,
        shared: B3,
        operation: &Arc<Operation>,
        dir: &str,
    ) -> Result<Option<Result<Done, Build>>, Failed> {
        let Some(policy) = &self.team else { return Ok(None) };
        let (remote, sample) = (Arc::clone(&policy.remote), policy.sample);
        let (unit, run) = self.lowering.unit(index);
        let label = {
            let names = self.names.read();
            format!(
                "{}-{}",
                names.text(self.units.units[unit].package),
                self.lowering.version(unit)
            )
        };
        let package = self.package_dir(unit, &self.names.read());
        // The store replaces an unchanged script copy with a link to the locked source package.
        let stored = crate::toolchain::lower::base(&self.units.units[unit]) == crate::toolchain::Symbol::Store;
        let traced = run || self.lowering.expands[unit] || self.lowering.runs_clippy(unit);
        let source = if run && stored {
            let out = self.store.path(dir);
            let (_, original, copy) = self.copy(index, &out);
            let relative = crate::sys::fs::relative(
                copy.parent().ok_or_else(|| failed(crate::format::team::invalid()))?,
                &original,
            );
            let name = copy
                .strip_prefix(&out)
                .map_err(|_| failed(crate::format::team::invalid()))?;
            Some((
                crate::sys::fs::slashed(name),
                B3::of(&native::bytes(relative.as_os_str())),
            ))
        } else {
            None
        };
        let (src, store, stage, budget) = (
            package.clone(),
            self.store.root().to_owned(),
            remote.stage.clone(),
            cx.runtime().buffers().clone(),
        );
        let checked = cx
            .runtime()
            .blocking(0, move || {
                let src = crate::sys::fs::real(&src)?;
                for storage in [Some(store), stage].into_iter().flatten() {
                    let storage = crate::sys::fs::real(&storage)?;
                    if let Ok(rel) = storage.strip_prefix(&src)
                        && !rel.starts_with("target")
                        && !rel
                            .components()
                            .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
                    {
                        return Err(io::Error::other(
                            "the package contains its team store or handoff directory",
                        ));
                    }
                }
                snapshot(&budget, &src, None, 0, &mut (65536, 512 << 20))
            })
            .await;
        if let Err(error) = checked {
            cx.runtime().notices().write(&Diagnostic::warning(
                "SR5080",
                format!("`{label}` stays local: {error}"),
            ));
            return Ok(None);
        }
        let tree = *cx.get::<Tree>(&(package.clone(), true)).await?;
        let Some(tree) = tree else {
            return Ok(None);
        };
        let name = package.strip_prefix(&self.root).unwrap_or(&package);
        let mut observed = Observed {
            paths: vec![(name.as_os_str().to_owned(), Look::Tree, Some(tree))],
            env: Vec::new(),
        };
        let mut action = Encoder::new(Domain::Fingerprint);
        action.str("team build v3");
        action.u64(OBSERVATION);
        action.digest(&shared);
        action.digest(&tree);
        // rust-src includes modules from other packages by relative path.
        let mut modules = Vec::new();
        if policy.source {
            let siblings: &[&str] = match name.to_str() {
                Some("core") => &["stdarch/crates/core_arch", "portable-simd/crates/core_simd"],
                Some("compiler-builtins/compiler-builtins") => &["compiler-builtins/libm"],
                _ => &[],
            };
            for &module in siblings {
                let path = self.root.join(module);
                let Some(digest) = *cx.get::<Tree>(&(path.clone(), true)).await? else {
                    return Ok(None);
                };
                action.str(module);
                action.digest(&digest);
                observed.paths.push((module.into(), Look::Tree, Some(digest)));
                modules.push((path, module, digest));
            }
        }
        // Dep-info names no variable that rustc reads for itself, such as `RUSTC_BOOTSTRAP`. A path below the root counts
        // by its place, so each checkout gives one key.
        action.seq(&self.entries, |e, (name, value)| {
            let place = Path::new(value).strip_prefix(&self.root);
            e.bytes(&native::bytes(name));
            e.tag(u8::from(place.is_ok()));
            e.bytes(&native::bytes(place.map_or(value.as_os_str(), Path::as_os_str)));
        });
        let key = action.finish();
        let mut expected = None;
        if !policy.offline && remote.available() {
            let transfer = operation.file("team-transfer");
            let lookup = match remote.lookup(cx.runtime(), &key).await {
                Ok(None) => Ok(Lookup::Miss),
                Err(error) => Err(error),
                Ok(Some((mut manifest, mut measured))) => {
                    if manifest.pass.is_some()
                        || manifest.probe.is_some()
                        || manifest.effects.is_some() != traced
                        || manifest.script().is_some() != run
                        || manifest.script().and_then(|script| script.link.as_ref()) != source.as_ref()
                    {
                        return Err(failed(crate::format::team::invalid()));
                    }
                    if let Some(script) = manifest.script() {
                        let run = u32::try_from(index).map_err(|_| failed(crate::format::team::invalid()))?;
                        if !self.native_dirs(&self.names.read(), run, &script.found) {
                            return Err(failed(crate::format::team::invalid()));
                        }
                    }
                    if let Some(effects) = &mut manifest.effects {
                        let inputs = &mut effects.inputs;
                        let start = std::time::Instant::now();
                        if self.now(cx, index, &inputs.path_set()).await? != *inputs {
                            // The signed record belongs to a different runtime environment. Leave it untouched.
                            return Ok(None);
                        }
                        measured.verify += start.elapsed();
                        observed.paths.extend(inputs.paths.iter().cloned());
                        observed.env.clone_from(&inputs.env);
                    }
                    remote.restore(cx.runtime(), (manifest, measured), &transfer).await
                }
            };
            if matches!(lookup, Ok(Lookup::Incomplete) | Err(_)) {
                let path = transfer.clone();
                cx.runtime()
                    .blocking(0, move || match fs::remove_dir_all(path) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                        other => other,
                    })
                    .await
                    .map_err(failed)?;
            }
            match lookup {
                Ok(Lookup::Hit(manifest, _))
                    if !run && !self.lowering.checks(unit) && host_link(&self.units.units[unit]) && {
                        let mut artifacts = manifest.files.iter().filter(|file| file.artifact);
                        !artifacts
                            .next()
                            .is_some_and(|file| file.executable || cfg!(windows) && file.name.ends_with(".exe"))
                            || artifacts.next().is_some()
                    } =>
                {
                    return Err(vec![Diagnostic::error(
                        "SR5080",
                        "the team receipt does not identify one executable",
                    )]);
                }
                Ok(Lookup::Hit(manifest, _))
                    if remote.stage.is_some()
                        && u32::from_le_bytes(key.as_bytes()[..4].try_into().expect("BLAKE3 has 32 bytes"))
                            .is_multiple_of(sample.get()) =>
                {
                    expected = Some(Box::new(manifest));
                }
                Ok(Lookup::Hit(manifest, measured)) => {
                    super::report(cx, |report| report.remote += measured);
                    let (held, op, dir, inputs, workspace) = (
                        self.store.clone(),
                        Arc::clone(operation),
                        dir.to_owned(),
                        observed.clone(),
                        self.workspace.clone(),
                    );
                    let local_inputs = inputs.digest();
                    let consumed = self.consumed(index).into_iter().map(|(_, digest)| digest).collect();
                    let lines = self.text(index);
                    let (record, written) = cx
                        .runtime()
                        .blocking(0, move || {
                            restore(
                                (&held, &op, &dir),
                                shared,
                                inputs,
                                &workspace,
                                (manifest, &transfer, &package),
                                consumed,
                                &lines,
                            )
                        })
                        .await
                        .map_err(failed)?;
                    self.written.extend(written);
                    return Ok(Some(Ok(self.done(index, (shared, local_inputs), record))));
                }
                Ok(Lookup::Miss) => (),
                Ok(Lookup::Incomplete) => cx.runtime().notices().write(&Diagnostic::warning(
                    "SR5080",
                    format!("a team blob of `{label}` is missing. Building the unit locally"),
                )),
                Err(error) => {
                    if remote.required || error.kind() == io::ErrorKind::InvalidData {
                        return Err(vec![Diagnostic::error(
                            "SR5080",
                            format!("{}: {error}", remote.endpoint()),
                        )]);
                    }
                    if remote.unavailable() {
                        super::report(cx, |report| {
                            report.remote_error = Some(Diagnostic::warning(
                                "SR5080",
                                format!("{} is unavailable. Building locally: {error}", remote.endpoint()),
                            ));
                        });
                    }
                }
            }
        }
        let Some(stage) = &remote.stage else {
            return Ok(None);
        };
        let cwd = operation.file("team-src");
        let place = match stored {
            true => PathBuf::from(&label),
            false => name.to_owned(),
        };
        let tmp = operation.file("team-tmp");
        let (budget, src, dest, temp, top) = (
            cx.runtime().buffers().clone(),
            package.clone(),
            cwd.join(&place),
            tmp.clone(),
            cwd.clone(),
        );
        // A traced action reads the original package. Its trace must account for every additional input.
        let result = if traced {
            Ok(Some(package.clone()))
        } else {
            cx.runtime()
                .blocking(0, move || {
                    fs::create_dir(&temp)?;
                    #[cfg(windows)]
                    crate::sys::fs::grant(&temp)?;
                    let mut remaining = (65536, 512 << 20);
                    for (path, module, digest) in modules {
                        if snapshot(&budget, &path, Some(&top.join(module)), 0, &mut remaining)? != Some(digest) {
                            return Ok(None);
                        }
                    }
                    let actual = snapshot(&budget, &src, Some(&dest), 0, &mut remaining)?;
                    Ok((actual == Some(tree)).then_some(crate::sys::fs::real(&top)?))
                })
                .await
        };
        let cwd = match result {
            Ok(Some(cwd)) => cwd,
            result => {
                let reason = result.err().map_or_else(
                    || "the source changed during capture".to_owned(),
                    |e: io::Error| e.to_string(),
                );
                cx.runtime().notices().write(&Diagnostic::warning(
                    "SR5080",
                    format!("`{label}` stays local: {reason}"),
                ));
                return Ok(None);
            }
        };
        let u = &self.units.units[unit];
        let Some(at) = policy.targets.iter().position(|target| target.serves(u)) else {
            return Ok(None);
        };
        #[cfg(windows)]
        let image = {
            let root = self.compiler(unit).sysroot.clone();
            let target = &mut self.team.as_mut().expect("a team build has a policy").targets[at];
            if target.image.is_none() {
                let dest = operation.file("compiler");
                let tools = Arc::clone(&target.tools);
                let copied = cx
                    .runtime()
                    .blocking(0, move || {
                        fs::create_dir(&dest)?;
                        crate::sys::fs::grant_read(&dest)?;
                        for input in tools.iter().chain([&root.join("bin/rustc.exe")]) {
                            let target = dest.join(input.strip_prefix(&root).map_err(io::Error::other)?);
                            if input.is_dir() {
                                fs::create_dir_all(&target)?;
                            } else {
                                fs::copy(input, target)?;
                            }
                        }
                        let system = std::env::var_os("SystemRoot").ok_or_else(crate::format::team::invalid)?;
                        fs::copy(
                            Path::new(&system).join("System32/userenv.dll"),
                            dest.join("bin/userenv.dll"),
                        )?;
                        Ok::<_, io::Error>(dest)
                    })
                    .await;
                match copied {
                    Ok(path) => target.image = Some(path),
                    Err(error) => {
                        cx.runtime().notices().write(&Diagnostic::warning(
                            "SR5080",
                            format!("cannot isolate the compiler: {error}"),
                        ));
                        return Ok(None);
                    }
                }
            }
            target.image.clone().expect("the compiler image exists")
        };
        let mut private = Vec::new();
        let home = std::env::home_dir();
        for path in [
            self.root.as_path(),
            &self.compilers[self.lowering.compiler_at(u)].sysroot,
            self.store.root(),
            &cwd,
        ]
        .into_iter()
        .chain(home.as_deref())
        {
            for value in [Some(path.to_owned()), fs::canonicalize(path).ok()]
                .into_iter()
                .flatten()
            {
                let bytes = value.as_os_str().as_encoded_bytes();
                if bytes.len() > 1 && !private.iter().any(|prior: &Vec<u8>| bytes.starts_with(prior)) {
                    private.push(bytes.to_vec());
                }
            }
        }
        Ok(Some(Err(Build {
            key,
            unit: label,
            private,
            observed,
            traced,
            stored: (stored && !traced).then(|| (cwd.join(place), package)),
            expected,
            source,
            cwd,
            tmp,
            stage: stage.clone(),
            namespace: remote.namespace().to_owned(),
            notices: cx.runtime().notices(),
            #[cfg(unix)]
            link: policy
                .link
                .as_ref()
                .filter(|_| host_link(&self.units.units[unit]))
                .map(|(_, files)| Arc::clone(files)),
            #[cfg(unix)]
            tools: Arc::clone(&policy.targets[at].tools),
            #[cfg(windows)]
            image,
            portable: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        })))
    }
}

pub(crate) fn failed(error: io::Error) -> Failed {
    vec![Diagnostic::error("SR5080", error.to_string())]
}

fn restore(
    (store, op, dir): (&store::Store, &Operation, &str),
    invocation: B3,
    observed: Observed,
    workspace: &str,
    (manifest, temp, package): (Manifest, &Path, &Path),
    consumed: Vec<B3>,
    lines: &[String],
) -> io::Result<(Recorded, Vec<PathBuf>)> {
    let out = store.path(dir);
    let mut written = Vec::new();
    for dir in &manifest.dirs {
        fs::create_dir(out.join(dir))?;
    }
    if let Some((name, _)) = manifest.script().and_then(|script| script.link.as_ref()) {
        crate::sys::fs::link_entry(package, &out.join(name), true)?;
    }
    for file in &manifest.files {
        let path = out.join(&file.name);
        fs::rename(temp.join(&file.name), &path)?;
        let modified = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(file.modified_ns);
        fs::set_times(&path, fs::FileTimes::new().set_modified(modified))?;
        crate::sys::fs::protect(&path, &fs::metadata(&path)?, manifest.script().is_some())?;
        written.push(path);
    }
    for dir in manifest.dirs.iter().rev() {
        fs::remove_dir(temp.join(dir))?;
        crate::sys::fs::settle(&out.join(dir))?;
    }
    fs::remove_dir(temp)?;
    store.grew(store::Class::Outputs, manifest.files.iter().map(|f| f.length).sum());
    crate::sys::fs::settle(&out)?;
    let found = manifest
        .effects
        .and_then(|effects| effects.script)
        .map(|script| script.found);
    let artifacts = if found.is_some() {
        vec![(String::new(), manifest.tree)]
    } else {
        manifest
            .files
            .into_iter()
            .filter(|f| f.artifact)
            .map(|f| (f.name, f.digest))
            .collect()
    };
    let set = observed.path_set();
    let row = Recorded {
        dir: dir.to_owned(),
        tree: manifest.tree,
        artifacts,
        shared: Vec::new(),
        consumed,
        runs: Vec::new(),
        observed,
        diagnostics: Vec::new(),
        found,
        duration: 0,
        front: 0,
        purity: store::Purity::Tracked,
        operation: op.id().to_owned(),
    };
    let key = row
        .publication_key(&invocation, workspace)
        .ok_or_else(crate::format::team::invalid)?;
    let (row, path) = op.record(store, (&key, &invocation), row)?;
    written.push(path);
    written.extend(op.observe(store, &invocation, (store.sets(&invocation), set), lines)?);
    Ok((row, written))
}

impl Build {
    pub(super) fn stage(&self, store: &store::Store, record: &Recorded, verified: bool) -> io::Result<()> {
        if let Some(expected) = &self.expected
            && (!verified
                || record.tree != expected.tree
                || expected.effects.as_ref().map(|effects| &effects.inputs) != self.traced.then_some(&record.observed)
                || expected.script().map(|script| &script.found) != record.found.as_ref()
                || !self.portable.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "team verification of {} disagrees with the signed outputs or script effects",
                    self.key
                ),
            ));
        }
        let reason = if !verified {
            Some("the source or output changed during compilation")
        } else if let store::Purity::Local(reason) | store::Purity::Impure(reason) = &record.purity {
            Some(reason.as_str())
        } else if record.purity == store::Purity::ToolBound {
            Some("a compiler child did not report its inputs")
        } else if !self.traced && !record.observed.env.is_empty()
            || !self.portable.load(std::sync::atomic::Ordering::Relaxed)
        {
            Some("the compiler used inputs outside the portable policy")
        } else if record.diagnostics.iter().any(crate::format::rustc::Reported::renders) {
            Some("the compiler emitted diagnostics")
        } else {
            store::team::stage(
                &self.stage,
                &self.namespace,
                self.key,
                store,
                record,
                &self.private,
                (self.source.as_ref(), self.traced),
            )?
        };
        if let Some(reason) = reason {
            self.notices.write(&Diagnostic::warning(
                "SR5080",
                format!("the result of `{}` stays local: {reason}", self.unit),
            ));
        }
        Ok(())
    }
}

/// A protected compiler first uses the declared source snapshot. A failed qualification can produce only a local result.
pub(super) async fn compile(
    (runtime, token, stop): (&rt::Context, &rt::Token, &super::action::Stop),
    spec: io::Result<(crate::sys::process::ProcessSpec, Option<(PathBuf, String)>)>,
    (name, portable): (&str, &std::sync::atomic::AtomicBool),
    (store, dir): (&store::Store, &str),
    (index, heard): (usize, &super::action::Heard),
) -> io::Result<Option<crate::sys::process::ProcessResult>> {
    use crate::{
        format::rustc::message,
        sys::process::{Status, run_holding_output},
    };
    let mut messages = Vec::new();
    let mut size = 0_usize;
    const LIMIT: usize = 1 << 20;
    let attempt = match spec {
        Ok((spec, file)) => {
            if let Some((path, text)) = file {
                runtime.blocking(text.len(), move || fs::write(path, text)).await?;
            }
            run_holding_output(
                runtime,
                &spec,
                token,
                stop.wait(),
                |line| {
                    size = size.saturating_add(line.len() + 1);
                    if size <= LIMIT
                        && let Some(msg) = message(line)
                    {
                        messages.push((index, msg));
                    }
                },
                None,
                #[cfg(windows)]
                None,
            )
            .await
        }
        Err(e) => Err(e),
    };
    if let Ok(ref result) = attempt
        && (size <= LIMIT && result.status == Status::Exited(0)
            || !matches!(result.status, Status::Exited(_))
            || result.memory.oom)
    {
        heard.borrow_mut().extend(messages);
        return attempt.map(Some);
    }
    portable.store(false, std::sync::atomic::Ordering::Relaxed);
    let detail = match &attempt {
        Err(e) => e.to_string(),
        Ok(result) => messages
            .iter()
            .find_map(|(_, item)| match item {
                crate::format::rustc::Message::Diagnostic(d) if d.is_error() => {
                    // The linker reports the missing input in a note below the exit status.
                    let detail = crate::cli::render::uncolored(d.rendered().trim_end());
                    Some(if detail.is_empty() { d.message() } else { detail })
                }
                crate::format::rustc::Message::Text(line) if !line.trim().is_empty() => Some(line.clone()),
                _ => None,
            })
            .unwrap_or_else(|| result.status.ended(None)),
    };
    runtime.notices().write(
        &Diagnostic::warning(
            "SR5080",
            format!(
                "the compiler of `{name}` could not complete within the team read policy. Building the unit locally"
            ),
        )
        .note(detail),
    );
    let (store, dir) = (store.clone(), dir.to_owned());
    runtime.blocking(0, move || store.clear_out(&dir)).await?;
    Ok(None)
}

impl Build {
    pub(super) fn confine(
        &self,
        spec: &mut crate::sys::process::ProcessSpec,
        (store, sysroot, library): (&Path, &Path, Option<&str>),
        out: &Path,
        (mut deps, generated): (Vec<PathBuf>, Option<PathBuf>),
        op: &Operation,
    ) -> io::Result<Option<(PathBuf, String)>> {
        // The snapshot of a package of the store takes the place of the package. So rustc names each file as in an ordinary
        // compile, and both compiles give the same bytes.
        if let Some((snapshot, package)) = &self.stored {
            for arg in &mut spec.args {
                if let Ok(suffix) = Path::new(arg).strip_prefix(package) {
                    *arg = snapshot.join(suffix).into_os_string();
                }
            }
        }
        spec.dir = self.stored.as_ref().map_or(&self.cwd, |(snapshot, _)| snapshot).clone();
        let physical_store = crate::sys::fs::real(store)?;
        if physical_store != store {
            // The kernel grants the physical path. rustc probes each --extern and -L input by the spelling it receives.
            for arg in &mut spec.args {
                if let Some((option, value)) = arg.to_str().and_then(|arg| arg.split_once('='))
                    && let Ok(tail) = Path::new(value).strip_prefix(store)
                {
                    let mut canonical = std::ffi::OsString::from(option);
                    canonical.push("=");
                    canonical.push(physical_store.join(tail));
                    *arg = canonical;
                }
            }
        }
        // Only the sealed directory of the declared run can supply generated files.
        for (_, path) in spec.env.iter_mut().filter(|(name, _)| name == "OUT_DIR") {
            let dir = Path::new(path);
            if Some(dir) != generated.as_deref() {
                return Err(crate::format::team::invalid());
            }
            let tail = dir.strip_prefix(store).map_err(io::Error::other)?;
            let physical = physical_store.join(tail);
            if crate::sys::fs::real(dir)? != physical {
                return Err(crate::format::team::invalid());
            }
            *path = physical.clone().into_os_string();
            deps.push(physical);
        }
        // Lowering keys each referenced script tree. Never follow a link out of its native directory.
        for pair in spec.args.windows(2).filter(|pair| pair[0] == "-L") {
            if let Some(path) = pair[1].to_str().and_then(|arg| arg.strip_prefix("native=")) {
                let path = Path::new(path);
                if !path.starts_with(&physical_store) || crate::sys::fs::real(path)? != path {
                    return Err(crate::format::team::invalid());
                }
                deps.push(path.to_owned());
            }
        }
        spec.writes.clear();
        spec.keeps.clear();
        spec.observation = None;
        spec.env.retain(|(k, _)| {
            !k.to_str().is_some_and(|k| {
                crate::exec::trace::temporary(k)
                    || k.starts_with("DYLD_")
                    || k.starts_with("LD_")
                    || k.starts_with("SUBROSA_TRACE_")
            })
        });
        spec.env
            .extend(crate::exec::trace::temporaries(&crate::sys::fs::real(&self.tmp)?));
        #[cfg(windows)]
        {
            spec.program = self.image.join("bin/rustc.exe");
            spec.terminal = false;
        }
        // rustc uses the last matching prefix. Keep the normal mapping of generated files to target.
        for (from, to) in [(&*physical_store, "=/subrosa/store"), (sysroot, "=/subrosa/toolchain")] {
            let mut fallback = std::ffi::OsString::from("--remap-path-prefix=");
            fallback.push(from);
            fallback.push(to);
            spec.args.insert(0, fallback);
        }
        for (from, to) in [
            #[cfg(windows)]
            (self.image.as_path(), "/subrosa/toolchain"),
            (out, "/subrosa/store/output"),
            // rustc takes the last prefix that matches, and the snapshot is in the store.
            (
                &spec.dir,
                self.stored
                    .as_ref()
                    .map_or_else(|| library.unwrap_or("."), |_| &self.unit),
            ),
        ] {
            let mut value = std::ffi::OsString::from("--remap-path-prefix=");
            value.push(from);
            value.push("=");
            value.push(to);
            spec.args.push(value);
        }
        #[cfg(target_os = "macos")]
        if let Some(link) = &self.link {
            let mut arg = std::ffi::OsString::from("-Clinker=");
            arg.push(&link[0]);
            // rustc probes SDKROOT before passing it to ld. The policy grants the physical SDK paths.
            for (name, value) in &mut spec.env {
                if name == "SDKROOT" {
                    *value = fs::canonicalize(&*value)?.into_os_string();
                }
            }
            // The debug map of an unstripped host tool lists the local path of each toolchain archive.
            spec.args
                .extend([arg, "-Clinker-flavor=ld".into(), "-Clink-arg=-S".into()]);
        }
        let file = super::action::argument_file(op, &mut spec.args);
        let argfile = file.as_ref().map(|(path, _)| path.as_path());
        #[cfg(target_os = "macos")]
        {
            fn literal(path: &Path) -> io::Result<String> {
                let text = path
                    .to_str()
                    .filter(|s| !s.chars().any(char::is_control))
                    .ok_or_else(|| io::Error::other("a team input path has no portable spelling"))?;
                Ok(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")))
            }
            let quote = |path: &Path| -> io::Result<String> {
                let path = match fs::canonicalize(path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound && Some(path) == argfile => {
                        fs::canonicalize(path.parent().ok_or_else(crate::format::team::invalid)?)?
                            .join(path.file_name().ok_or_else(crate::format::team::invalid)?)
                    }
                    result => result?,
                };
                literal(&path)
            };
            let (src, tmp, dst, compiler, tools) = (
                quote(&self.cwd)?,
                quote(&self.tmp)?,
                quote(out)?,
                quote(&spec.program)?,
                quote(sysroot)?,
            );
            let mut files = String::new();
            let mut parents = String::new();
            let marker = if library.is_some() {
                format!(" (literal {})", literal(&standard_source(sysroot))?)
            } else {
                String::new()
            };
            let link = self.link.as_deref().map_or(&[][..], Vec::as_slice);
            let child = match link {
                [ld, objcopy, ..] => {
                    let mut rules = format!(
                        "(allow process-fork)(allow process-exec (literal {}) (literal {}))",
                        quote(ld)?,
                        quote(objcopy)?
                    );
                    for path in link {
                        if fs::symlink_metadata(path)?.is_symlink() {
                            // A symlink has its own metadata before the kernel checks its destination.
                            let parent = path.parent().ok_or_else(crate::format::team::invalid)?;
                            let alias = fs::canonicalize(parent)?
                                .join(path.file_name().ok_or_else(crate::format::team::invalid)?);
                            use std::fmt::Write as _;
                            write!(rules, "(allow file-read-metadata (literal {}))", literal(&alias)?)
                                .expect("writing a String succeeds");
                        }
                    }
                    rules
                }
                _ => String::new(),
            };
            use std::fmt::Write as _;
            // A plan can have hundreds of libraries, so each one gives one short rule: its directory, which rustc lists.
            let dirs = deps
                .iter()
                .filter(|path| path.is_dir())
                .map(|path| ("subpath", path.as_path()));
            let inputs =
                (self.tools.iter().chain(link).map(PathBuf::as_path).chain(argfile)).map(|path| ("literal", path));
            let mut above = std::collections::BTreeSet::new();
            for (rule, path) in inputs.chain(dirs) {
                let name = quote(path)?;
                write!(files, " ({rule} {name})").expect("writing a String succeeds");
                if above.insert(path.parent()) {
                    write!(parents, " {name}").expect("writing a String succeeds");
                }
            }
            if files.len() + parents.len() > 80000 {
                return Err(io::Error::other(
                    "the team compiler input policy exceeds its size limit",
                ));
            }
            // The sysroot of a view holds links to its base, and a link has its own metadata.
            spec.read_policy = Some(format!(
                r#"(version 1)(deny default)(import "dyld-support.sb")
(allow process-exec (literal {compiler})){child}(allow sysctl-read)(allow signal (target self))
(allow file-map-executable (literal {compiler}){files})
(allow file-read* (literal {compiler}) (subpath {src}) (subpath {dst}) (subpath {tmp}) (literal "/dev/null"){files})
(allow file-read-metadata file-test-existence{marker} (path-ancestors {src} {dst} {tmp} {tools} {compiler}{parents}))
(allow file-read-metadata (require-all (subpath {tools}) (vnode-type SYMLINK)))
(allow file-write* (subpath {dst}) (subpath {tmp}) (literal "/dev/null"))"#
            ));
        }
        #[cfg(not(target_os = "macos"))]
        {
            spec.writes = vec![out.to_owned(), self.tmp.clone()];
            #[cfg(target_os = "linux")]
            let inputs = {
                if let Some(link) = &self.link {
                    let (programs, files) = link.split_at(LINK_PROGRAMS);
                    spec.link_programs.extend_from_slice(programs);
                    deps.extend_from_slice(files);
                }
                self.tools.iter().cloned()
            };
            #[cfg(windows)]
            let inputs = [self.cwd.clone(), self.image.clone()].into_iter();
            // The files of a directory take its grant on Windows, and a token holds a limited number of grants. On Linux, a
            // directory gives only its names.
            let deps = deps.iter().filter(|path| cfg!(target_os = "linux") || path.is_dir());
            spec.read_policy = Some(inputs.chain(deps.cloned()).chain(argfile.map(Path::to_owned)).collect());
        }
        Ok(file)
    }
}
