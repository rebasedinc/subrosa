//! A registry in the process of a test: a sparse index, the archives, and the web API of a publish, a yank, and its
//! undo. It writes the index line of a publish by the rules of crates.io, written by hand: `version_req` as `req`,
//! `explicit_name_in_toml` as `name` with `package`, and each feature with `dep:` or `?/` in `features2` with `v` 2.

use std::{
    fs,
    net::Shutdown,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use super::{json::Json, origin};

/// What the fixture does with the next publish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fault {
    /// It writes the line and answers 200.
    #[default]
    None,
    /// It writes the line, then drops the connection before its answer.
    DropAfter,
    /// It drops the connection before it writes the line.
    DropBefore,
}

pub(crate) struct Registry {
    /// The URL of its sparse index, with no `/` at its end.
    pub(crate) index: String,
    pub(crate) api: String,
    /// Its directory: `index/` with `config.json` and the file of each package, and `dl/` with each archive.
    dir: PathBuf,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    fault: Fault,
    changes: usize,
    /// Each token of trusted publishing that it made and that is not revoked.
    minted: Vec<String>,
    revoked: usize,
}

/// The OIDC token of a workflow that the registry takes for a token of trusted publishing.
pub(crate) const JWT: &str = "the jwt of the workflow";

impl Registry {
    /// A registry in `dir` whose API takes the token `token` alone.
    pub(crate) fn new(dir: &Path, token: &'static str) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let (shared, root) = (Arc::clone(&state), dir.to_path_buf());
        let (url, _) = origin::origin(move |asked| answer(&root, (&shared, token), asked));
        fs::create_dir_all(dir.join("index")).unwrap();
        let config = format!(r#"{{"dl":"{url}/dl","api":"{url}"}}"#);
        fs::write(dir.join("index/config.json"), config).unwrap();
        Self {
            index: format!("{url}/index"),
            api: url,
            dir: dir.to_path_buf(),
            state,
        }
    }

    pub(crate) fn fault(&self, fault: Fault) {
        self.state.lock().unwrap().fault = fault;
    }

    /// The count of the requests of a change to its API so far: a publish, a yank, or an undo.
    pub(crate) fn changes(&self) -> usize {
        self.state.lock().unwrap().changes
    }

    /// The tokens of trusted publishing that it made, and the count of those that it revoked.
    pub(crate) fn trusted(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap();
        (state.minted.len() + state.revoked, state.revoked)
    }

    /// The index file of the package `name`, or empty when it has none.
    pub(crate) fn file(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join("index").join(path(name))).unwrap_or_default()
    }

    /// The metadata of the publish of `name` at `version`, as the registry took it.
    pub(crate) fn metadata(&self, name: &str, version: &str) -> Json {
        Json::parse(&fs::read_to_string(self.dir.join("dl").join(name).join(version).join("metadata.json")).unwrap())
    }

    pub(crate) fn write(&self, name: &str, text: &str) {
        let at = self.dir.join("index").join(path(name));
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, text).unwrap();
    }
}

/// The sparse path of the index file of `name`, by the rules of Cargo: `1/`, `2/`, `3/<first>/`, else
/// `<first two>/<next two>/`, in lower case.
fn path(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    let part = |range: std::ops::Range<usize>| name.get(range).unwrap_or_default();
    match name.len() {
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", part(0..1)),
        _ => format!("{}/{}/{name}", part(0..2), part(2..4)),
    }
}

fn answer(root: &Path, (state, token): (&Mutex<State>, &str), asked: &origin::Asked) -> origin::Answer {
    let file = |path: &Path| match fs::read(path) {
        Ok(bytes) => (200, Vec::new(), bytes),
        Err(_) => (404, Vec::new(), Vec::new()),
    };
    let path = asked.path.split('?').next().unwrap_or_default();
    match (asked.method.as_str(), path) {
        ("PUT", "/api/v1/crates/new") => {
            let (fault, minted) = {
                let mut state = state.lock().unwrap();
                state.changes += 1;
                (std::mem::take(&mut state.fault), state.minted.clone())
            };
            if asked.authorization.as_deref() != Some(token)
                && !minted
                    .iter()
                    .any(|minted| asked.authorization.as_deref() == Some(minted))
            {
                let refused = br#"{"errors":[{"detail":"the token is not valid"}]}"#;
                return (403, Vec::new(), refused.to_vec());
            }
            if let Some(detail) = refused(root, &asked.body) {
                let errors = format!(r#"{{"errors":[{{"detail":"{detail}"}}]}}"#);
                return (400, Vec::new(), errors.into_bytes());
            }
            if fault == Fault::DropBefore {
                drop(asked.stream.shutdown(Shutdown::Both));
                return (500, Vec::new(), Vec::new());
            }
            published(root, &asked.body);
            if fault == Fault::DropAfter {
                drop(asked.stream.shutdown(Shutdown::Both));
            }
            let warnings = br#"{"warnings":{"invalid_categories":[],"invalid_badges":[],"other":[]}}"#;
            (200, Vec::new(), warnings.to_vec())
        }
        // Trusted publishing, as crates.io gives it: the OIDC token of the workflow for a token of a short life, and
        // its revoke.
        ("POST", "/api/v1/trusted_publishing/tokens") => {
            let jwt = Json::parse(std::str::from_utf8(&asked.body).unwrap());
            if jwt.get("jwt").text() != JWT {
                return (
                    400,
                    Vec::new(),
                    br#"{"errors":[{"detail":"the jwt is not valid"}]}"#.to_vec(),
                );
            }
            let mut state = state.lock().unwrap();
            let minted = format!("minted {}", state.minted.len() + state.revoked);
            state.minted.push(minted.clone());
            (200, Vec::new(), format!(r#"{{"token":"{minted}"}}"#).into_bytes())
        }
        ("DELETE", "/api/v1/trusted_publishing/tokens") => {
            let mut state = state.lock().unwrap();
            let bearer = asked
                .authorization
                .as_deref()
                .and_then(|value| value.strip_prefix("Bearer "));
            match state.minted.iter().position(|minted| Some(minted.as_str()) == bearer) {
                Some(at) => {
                    state.minted.remove(at);
                    state.revoked += 1;
                    (204, Vec::new(), Vec::new())
                }
                None => (403, Vec::new(), Vec::new()),
            }
        }
        ("DELETE" | "PUT", path) if path.starts_with("/api/v1/crates/") => {
            state.lock().unwrap().changes += 1;
            if asked.authorization.as_deref() != Some(token) {
                let refused = br#"{"errors":[{"detail":"the token is not valid"}]}"#;
                return (403, Vec::new(), refused.to_vec());
            }
            let parts: Vec<&str> = path.trim_start_matches("/api/v1/crates/").split('/').collect();
            match (asked.method.as_str(), parts.as_slice()) {
                ("DELETE", [name, version, "yank"]) => yanked(root, (name, version), true),
                ("PUT", [name, version, "unyank"]) => yanked(root, (name, version), false),
                _ => (404, Vec::new(), Vec::new()),
            }
        }
        ("GET", path) => match path.strip_prefix('/') {
            Some(rest) => file(&root.join(rest)),
            None => (404, Vec::new(), Vec::new()),
        },
        _ => (405, Vec::new(), Vec::new()),
    }
}

/// Sets the yank state of `version` of `name`, and gives the answer of crates.io: 200 with `{"ok":true}`, or 404 for a
/// version that the index does not list.
fn yanked(root: &Path, (name, version): (&str, &str), yanked: bool) -> origin::Answer {
    let index = root.join("index").join(path(name));
    let text = fs::read_to_string(&index).unwrap_or_default();
    let mut found = false;
    let lines: Vec<String> = (text.lines())
        .map(|line| match Json::parse(line).get("vers").text() == version {
            true => {
                found = true;
                line.replace(r#""yanked":false"#, &format!(r#""yanked":{yanked}"#))
                    .replace(r#""yanked":true"#, &format!(r#""yanked":{yanked}"#))
            }
            false => line.to_owned(),
        })
        .collect();
    if !found {
        return (
            404,
            Vec::new(),
            br#"{"errors":[{"detail":"no such version"}]}"#.to_vec(),
        );
    }
    fs::write(index, lines.join("\n") + "\n").unwrap();
    (200, Vec::new(), br#"{"ok":true}"#.to_vec())
}

/// The metadata and the archive of the frame `body` of a publish, or `None` for a broken frame.
fn frame(body: &[u8]) -> Option<(&str, &[u8])> {
    let length = |at: usize| Some(u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?) as usize);
    let metadata = length(0)?;
    let json = std::str::from_utf8(body.get(4..4 + metadata)?).ok()?;
    let archive = body.get(8 + metadata..8 + metadata + length(4 + metadata)?)?;
    (8 + metadata + archive.len() == body.len()).then_some((json, archive))
}

/// Why the registry in `root` refuses the publish `body`, as crates.io does: a broken frame, or an edge of its own
/// registry to a package that its index does not list.
fn refused(root: &Path, body: &[u8]) -> Option<String> {
    let Some((json, _)) = frame(body) else {
        return Some("the frame of the publish is broken".to_owned());
    };
    let json = Json::parse(json);
    (json.get("deps").items().iter())
        .filter(|dep| dep.get("registry") == &Json::Null)
        .map(|dep| dep.get("name").text())
        .find(|name| !root.join("index").join(path(name)).is_file())
        .map(|name| format!("no known crate named `{name}`"))
}

fn published(root: &Path, body: &[u8]) {
    let (text, archive) = frame(body).unwrap();
    let json = Json::parse(text);
    let (name, version) = (json.get("name").text(), json.get("vers").text());
    let at = root.join("dl").join(name).join(version);
    fs::create_dir_all(&at).unwrap();
    fs::write(at.join("download"), archive).unwrap();
    fs::write(at.join("metadata.json"), text).unwrap();
    let mut line = subrosa::format::json::Writer::new();
    line.object_start();
    line.key("name");
    line.string(name);
    line.key("vers");
    line.string(version);
    line.key("deps");
    line.array_start();
    for dep in json.get("deps").items() {
        line.object_start();
        let explicit = dep.get("explicit_name_in_toml");
        line.key("name");
        line.string(match explicit {
            Json::Text(rename) => rename,
            _ => dep.get("name").text(),
        });
        line.key("req");
        line.string(dep.get("version_req").text());
        line.key("features");
        strings(&mut line, &dep.get("features").texts());
        line.key("optional");
        line.bool(dep.get("optional") == &Json::Bool(true));
        line.key("default_features");
        line.bool(dep.get("default_features") == &Json::Bool(true));
        line.key("target");
        nullable(&mut line, dep.get("target"));
        line.key("kind");
        line.string(dep.get("kind").text());
        if let Json::Text(registry) = dep.get("registry") {
            line.key("registry");
            line.string(registry);
        }
        if matches!(explicit, Json::Text(_)) {
            line.key("package");
            line.string(dep.get("name").text());
        }
        line.object_end();
    }
    line.array_end();
    line.key("cksum");
    // The checksum of a registry: the pinned Cargo checks it against each archive that it downloads.
    line.string(subrosa::digest::Sha256::of(archive).hex().digits(64));
    let Json::Object(features) = json.get("features") else {
        panic!("the metadata has no features");
    };
    let new = |entries: &Json| (entries.texts().iter()).any(|entry| entry.starts_with("dep:") || entry.contains("?/"));
    for (key, second) in [("features", false), ("features2", true)] {
        if second && !features.iter().any(|(_, entries)| new(entries)) {
            continue;
        }
        line.key(key);
        line.object_start();
        for (feature, entries) in features.iter().filter(|(_, entries)| new(entries) == second) {
            line.key(feature);
            strings(&mut line, &entries.texts());
        }
        line.object_end();
    }
    line.key("yanked");
    line.bool(false);
    line.key("links");
    nullable(&mut line, json.get("links"));
    if features.iter().any(|(_, entries)| new(entries)) {
        line.key("v");
        line.u64(2);
    }
    line.object_end();
    let index = root.join("index").join(path(name));
    fs::create_dir_all(index.parent().unwrap()).unwrap();
    let mut text = fs::read_to_string(&index).unwrap_or_default();
    text.push_str(&line.finish());
    text.push('\n');
    fs::write(index, text).unwrap();
}

fn strings(w: &mut subrosa::format::json::Writer, items: &[&str]) {
    w.array_start();
    for item in items {
        w.string(item);
    }
    w.array_end();
}

fn nullable(w: &mut subrosa::format::json::Writer, value: &Json) {
    match value {
        Json::Text(text) => w.string(text),
        _ => w.null(),
    }
}
