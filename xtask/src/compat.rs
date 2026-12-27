//! The comparisons of `sr` with Cargo on public projects.
//!
//! `cargo xtask compat list [--count N]` writes [`LIST`]: the `N` crates of crates.io with the most downloads of all time
//! (1,000 by default), each at its newest stable version, and the time of the list. It reads the web API of crates.io, one
//! page of 100 crates each second.
//!
//! Each comparison is a program of `benches/` that takes one [`selection`].

use std::{
    collections::BTreeSet,
    env::{self, consts::EXE_SUFFIX},
    fs,
    io::ErrorKind,
    path::Path,
    process::Command,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use subrosa::{
    digest::Sha256,
    format::{index, semver::Version, toml::Datetime},
    source::archive::Unpack,
    sys::{
        net::client::{Class, Config, Method, Net, Part, Request},
        rt::Runtime,
    },
};

use crate::{
    bench::{self, Oracle},
    oracle::Json,
    run::{self, named, root, write},
};

const USAGE: &str = "usage: cargo xtask compat list [--count N]\n       cargo xtask compat build PROJECTS [--sr PATH]\n       \
                     cargo xtask compat pull-request (ripgrep | tokio) --sr PATH\n       \
                     cargo xtask compat editor (ripgrep | tokio | uv)... --sr PATH\n       \
                     cargo xtask compat format PROJECTS [tokio | uv | zed]... --sr PATH";

/// The list of crates, under the root of the repository.
const LIST: &str = "benches/compat/crates.txt";

const COUNT: usize = 1000;

/// The crates of one page of the web API of crates.io: its largest page.
const PAGE: usize = 100;

/// The most bytes of one page of the web API or of one index file. The index file of a crate with many versions holds
/// a few MiB.
const BODY: usize = 16 << 20;

const INDEX: &str = "https://index.crates.io/";

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    match args {
        [verb, rest @ ..] if verb == "list" => list(rest),
        [verb, rest @ ..] if ["build", "editor", "format", "pull-request"].contains(&verb.as_str()) => {
            projects(verb, rest)
        }
        [verb, selector] if verb == "select" => selection(selector),
        [verb, name, version, dir] if verb == "unpack" => {
            let (name, version) = entry(name, version)?;
            let dir = Path::new(dir);
            unpack(&name, &version, dir, &dir.join("project"))
        }
        _ => Err(USAGE.to_owned()),
    }
}

/// Compares a selection of public projects on this host, with the `sr` of `--sr` or that of this checkout. A resolution
/// reads the newest index of crates.io, or that of the commit of `--index`. A benchmark takes the path of an earlier `sr`, and
/// then the projects that it measures.
pub(crate) fn projects(operation: &str, args: &[String]) -> Result<(), String> {
    let mut args = args;
    let mut options = Vec::new();
    while let [rest @ .., flag, value] = args {
        options.push(match flag.as_str() {
            "--sr" => {
                // A name such as `sr-0.3.0` keeps its dots.
                let sr = format!("{}{EXE_SUFFIX}", value.strip_suffix(EXE_SUFFIX).unwrap_or(value));
                ("SR", fs::canonicalize(&sr).map_err(named(&sr))?)
            }
            "--index" => ("INDEX", value.into()),
            _ => break,
        });
        args = rest;
    }
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let run = |title: &str, script: &str, args: &[&str]| {
        let mut command = python(script);
        command
            .args(args)
            .env("XTASK", &exe)
            .envs(options.iter().map(|(name, value)| (name, value)));
        run::step(title, run::qualified(&mut command))
    };
    // Each of these programs takes the names of its own projects.
    let script = match operation {
        "benchmark" if args.is_empty() => return Err("give the path of an earlier sr, then --sr PATH".into()),
        "benchmark" => Some("speed.py"),
        "editor" => Some("editor.py"),
        "format" => Some("format.py"),
        "pull-request" => Some("pull_request.py"),
        _ => None,
    };
    if let Some(script) = script {
        return run(operation, script, &args);
    }
    let selector = match *args {
        [] if operation == "resolution" => "all",
        [selector] => selector,
        _ => return Err("give one project selection, such as pinned, top:100 or tokio,serde, then --sr PATH".into()),
    };
    // One part of the pinned repositories also runs the commands of the skill.
    if operation == "migration" && (selector == "pinned" || selector.starts_with("pinned:1/")) {
        run("migration skill", "skill.py", &[])?;
    }
    run(operation, "projects.py", &[operation, selector])
}

/// Python with the program `script` of the comparisons. It keeps the working directory, which a selection can name.
pub(crate) fn python(script: &str) -> Command {
    let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
    command.arg("-B").arg(root().join("benches").join(script));
    command
}

/// Writes the publication cutoff and the exact roots: `pinned` or its part `K` of `N` (`pinned:K/N`), `top:N`, a list of
/// crates, or the part `K` of `N` of [`LIST`] with the pinned repositories that `sr` builds (`list:K/N`).
fn selection(selector: &str) -> Result<(), String> {
    let mut published = now()?;
    let mut roots = Vec::new();
    let (name, part) = selector.split_once(':').unwrap_or((selector, "1/1"));
    let listed = selector.starts_with("list:");
    if name == "pinned" || listed {
        // Cargo alone builds none of these three, and their checkouts hold up to 150,000 files. The corpus names the large
        // repositories one after the other, so each part of `pinned` gets as many of them.
        let projects = bench::CORPUS.iter().chain(bench::LARGE);
        for project in projects.filter(|project| !["bun", "rust", "servo"].contains(&project.name)) {
            let repository = project
                .url
                .trim_start_matches("https://github.com/")
                .trim_end_matches(".git");
            // A free machine cannot build the others in the time of a check. On Windows, their copies alone take too long,
            // and neither tool builds axum, because its examples link `libpq`.
            let how = match project.oracle {
                _ if cfg!(windows) && project.name == "axum" => continue,
                Oracle::Build([feature]) if listed => format!(" {feature}"),
                Oracle::Build(_) => String::new(),
                _ if cfg!(windows) => continue,
                _ if !listed => " plan".to_owned(),
                // The machine of `list:` also has the CPUs for its C++ library. Each test program links that library, so
                // the tests alone take more than ten minutes.
                _ if project.name == "rust-rocksdb" => " build".to_owned(),
                _ => continue,
            };
            roots.push(format!("github:{repository} {}{how}\n", project.rev));
        }
        if listed {
            let crates;
            (published, crates) = read_list()?;
            roots.extend(crates);
            roots.sort();
        }
        let (part, parts) = (part.split_once('/'))
            .and_then(|(part, parts)| Some((part.parse::<usize>().ok()?, parts.parse::<usize>().ok()?)))
            .filter(|(part, parts)| (1..=*parts).contains(part))
            .ok_or("give a part of the selection, such as `list:1/4`")?;
        roots = roots.into_iter().skip(part - 1).step_by(parts).collect();
    } else if let Some(text) = selector.strip_prefix("top:") {
        let count: usize = number(text)?;
        if count > 100_000 {
            return Err("select at most 100000 crates by rank".into());
        }
        roots.extend(popular(count)?);
    } else {
        let runtime = Runtime::new().map_err(|error| error.to_string())?;
        let net = Net::new(Config::default());
        for item in selector.split(',').map(str::trim) {
            let (name, version) = item.split_once('@').map_or((item, None), |(n, v)| (n, Some(v)));
            if !valid_name(name) {
                return Err(format!("invalid crate name `{name}`"));
            }
            let url = format!("{INDEX}{}", index::path(name));
            let file = runtime.run(async |_| body(&net, &url).await)?;
            let selected = file
                .split(|&byte| byte == b'\n')
                .filter_map(index::read)
                .filter(|record| !record.yanked && record.name == name)
                .map(|record| record.vers)
                .filter(|v| version.map_or_else(|| v.pre.is_empty(), |exact| v.to_string() == exact))
                .max()
                .ok_or_else(|| format!("no eligible crates.io version for {item}"))?;
            roots.push(format!("{name} {selected}\n"));
        }
    }
    println!("{published}");
    for root in roots {
        print!("{root}");
    }
    Ok(())
}

/// `compat list`: writes [`LIST`] from the web API of crates.io.
fn list(args: &[String]) -> Result<(), String> {
    let count = match args {
        [] => COUNT,
        [flag, count] if flag == "--count" => number(count)?,
        _ => return Err(USAGE.to_owned()),
    };
    let published = now()?;
    let lines = popular(count)?;
    let text = format!(
        "# The crates of crates.io with the most downloads of all time, each at its newest stable version, at the time \
         of\n# `published`. `cargo xtask compat list --count {count}` writes this file.\npublished = {published}\n{}",
        lines.concat()
    );
    let path = root().join(LIST);
    write(&path, text)?;
    eprintln!("wrote {count} crates to {LIST}");
    Ok(())
}

/// The time now, as crates.io writes it. A selection and each Cargo lock share one such time.
pub(crate) fn now() -> Result<String, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    Ok(Datetime::utc(i64::try_from(now.as_secs()).map_err(|error| error.to_string())?).to_string())
}

/// The newest stable version of each of the first `count` crates by lifetime downloads.
fn popular(count: usize) -> Result<Vec<String>, String> {
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let net = Net::new(Config::default());
    let mut lines = Vec::new();
    let mut seen = BTreeSet::new();
    let mut query = format!("?page=1&per_page={PAGE}&sort=downloads");
    // A crate with no stable version takes no line, so the list can need one more page.
    for page in 0..=count.div_ceil(PAGE) {
        if lines.len() == count || query.is_empty() {
            break;
        }
        // The policy of crates.io for crawlers asks for at most one request each second.
        if page > 0 {
            thread::sleep(Duration::from_secs(1));
        }
        let url = format!("https://crates.io/api/v1/crates{query}");
        let body = runtime.run(async |_| body(&net, &url).await)?;
        let document = Json::parse(&String::from_utf8_lossy(&body))?;
        for krate in document.get("crates").items() {
            let version = krate.get("max_stable_version").text();
            if !version.is_empty() && lines.len() < count && seen.insert(krate.get("name").text().to_owned()) {
                let (name, version) = entry(krate.get("name").text(), version)?;
                lines.push(format!("{name} {version}\n"));
            }
        }
        document.get("meta").get("next_page").text().clone_into(&mut query);
    }
    if lines.len() < count {
        return Err(format!(
            "crates.io lists {} crates with a stable version, not {count}",
            lines.len()
        ));
    }
    Ok(lines)
}

/// Gets the archive of `name` `version` from crates.io, and unpacks it into `project`. The unpack of subrosa checks the
/// checksum of the index and each entry, into a store under `dir` that it removes after.
pub(crate) fn unpack(name: &str, version: &Version, dir: &Path, project: &Path) -> Result<(), String> {
    let store = dir.join("unpack");
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let net = Net::new(Config::default());
    let tree = runtime.run(async |context| {
        let config = index::config(&body(&net, &format!("{INDEX}config.json")).await?)
            .ok_or("the index of crates.io serves no valid config.json")?;
        let file = body(&net, &format!("{INDEX}{}", index::path(name))).await?;
        let record = (file.split(|&byte| byte == b'\n').filter_map(index::read))
            .find(|record| record.vers == *version)
            .ok_or_else(|| format!("the index of crates.io has no {name} {version}"))?;
        let checksum: Sha256 = format!("sha256:{}", record.cksum)
            .parse()
            .map_err(|_| format!("the index gives {name} {version} the checksum `{}`", record.cksum))?;
        let mut unpack = Unpack::new(context, &store, ("crates-io", name, version), checksum, None)
            .map_err(|error| error.to_string())?;
        let url = config.download(name, version, &record.cksum);
        get(&net, &url, |bytes| {
            unpack.feed(bytes).map_err(|error| format!("{url}: {error}"))
        })
        .await?;
        unpack.finish().map_err(|error| format!("{url}: {error}"))
    })?;
    fs::rename(&tree, project).map_err(named(project))?;
    fs::remove_dir_all(&store).map_err(named(&store))
}

/// Resolves the lock of `project` at `published` with the pinned Cargo, then commits the crate and its lock.
pub(crate) fn lock(project: &Path, published: &str) -> Result<(), String> {
    // The archive can hold a lock. The unpack makes each file read-only, so Cargo cannot write over it.
    let packaged = project.join("Cargo.lock");
    match fs::remove_file(&packaged) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(format!("{}: {error}", packaged.display())),
        _ => {}
    }
    crate::oracle::prepare_home(project)?;
    let args = ["-Zunstable-options", "generate-lockfile", "--publish-time", published];
    run::output(&mut crate::oracle::cargo_in(project, &args))?;
    bench::git(
        project,
        &["init", "-q", "--object-format=sha1", "--initial-branch=main"],
    )?;
    // `--force`: the archive can hold a file that its own `.gitignore` names.
    bench::git(project, &["add", "--all", "--force"])?;
    bench::git(project, &["commit", "-q", "-m", "crate"])
}

/// The time of [`LIST`], and each line of it that names a crate.
fn read_list() -> Result<(String, Vec<String>), String> {
    let text = run::read(root().join(LIST))?;
    let mut lines = text.lines().skip_while(|line| line.starts_with('#'));
    let published = (lines.next())
        .and_then(|line| line.strip_prefix("published = "))
        .filter(|time| Datetime::parse(time).is_some())
        .ok_or_else(|| format!("{LIST} has no line `published = <time>`"))?;
    let crates = lines.map(|line| {
        let (name, version) = line.split_once(' ').unwrap_or((line, ""));
        entry(name, version).map(|(name, version)| format!("{name} {version}\n"))
    });
    Ok((published.to_owned(), crates.collect::<Result<_, _>>()?))
}

/// A crate of a list: its name and its version. A name holds only ASCII letters, digits, `-`, and `_`, so it makes a
/// safe path and URL.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && (name.bytes()).all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn entry(name: &str, version: &str) -> Result<(String, Version), String> {
    match Version::parse(version) {
        Ok(version) if valid_name(name) => Ok((name.to_owned(), version)),
        _ => Err(format!("`{name} {version}` is no crate of crates.io")),
    }
}

/// A count above 0.
fn number<T: std::str::FromStr + PartialOrd + Default>(text: &str) -> Result<T, String> {
    (text.parse().ok())
        .filter(|value| *value > T::default())
        .ok_or_else(|| format!("`{text}` is no count above 0"))
}

/// GETs `url` through the client of subrosa, and gives each chunk of its body to `take`. A status other than 200 fails.
pub(crate) async fn get(net: &Net, url: &str, mut take: impl FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
    let mut response = net.fetch(Request {
        method: Method::Get,
        url: url.to_owned(),
        class: Class::Download,
        fields: Vec::new(),
        body: None,
    });
    while let Some(part) = response.next().await.map_err(|error| format!("{url}: {error:?}"))? {
        match part {
            Part::Head { status: 200, .. } => {}
            Part::Head { status, .. } => return Err(format!("{url}: status {status}")),
            Part::Body(bytes) => take(&bytes)?,
        }
    }
    Ok(())
}

/// The body of `url`, of at most [`BODY`] bytes.
async fn body(net: &Net, url: &str) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    get(net, url, |bytes| {
        if body.len() + bytes.len() > BODY {
            return Err(format!("{url}: the body holds more than {BODY} bytes"));
        }
        body.extend_from_slice(bytes);
        Ok(())
    })
    .await?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    /// Contract (`CONTRIBUTING.md`, compare public projects): the report counts each selected project one time, and it
    /// fails when a project or its evidence is missing. Catches a comparison that reads as complete after a lost batch.
    #[test]
    fn a_comparison_accounts_for_each_project() -> Result<(), String> {
        crate::run::step("check the comparison programs", &mut super::python("test_projects.py"))
    }
}
