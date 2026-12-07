//! Credentials: the token of a registry comes from the first of `--token`, the variable of Cargo
//! for the registry, the provider that the machine config names, and for a publish in GitHub Actions, trusted
//! publishing. A provider takes the operation of the request:
//! a read, a publish, a yank, or an unyank. Uses Cargo protocol version 1, so existing company Cargo providers work
//! unchanged. A provider is a program, which subrosa runs with `--cargo-plugin`, or `cargo:token-from-stdout` and a program,
//! whose output is the token. subrosa reads the keychains of Cargo itself, the item that Cargo writes for each registry:
//! `cargo:macos-keychain`, `cargo:wincred`, and `cargo:libsecret`. `cargo:token` is the variable alone, and subrosa reads no
//! token file in plain text. A token to read holds for the run, so a provider runs at most once for each registry to
//! read it. A change asks its provider each time.

use std::{ffi::OsString, io::Read, path::PathBuf, sync::Arc, time::Duration};

use crate::{
    diagnostic::Diagnostic,
    format::{
        credential::{self, Answer, OIDC, Operation},
        json::{Event, Reader, Writer},
    },
    model::hash::FastMap,
    sys::{
        net::client::{Class, Method, Net},
        process::{self, ProcessSpec, Status},
        rt,
        rt::Mutex,
    },
};

/// The longest run of a provider, which can ask its user for a password.
const DEADLINE: Duration = Duration::from_secs(300);

/// The most bytes of the output of a provider.
const OUTPUT: u64 = 64 << 10;

/// The sources of the token of each registry: `--token`, the variables of Cargo, and the credential provider that the
/// machine config names. Also each token to read that a provider gave in the run.
#[derive(Debug, Default)]
pub struct Credentials {
    /// Each registry and the words of its provider.
    providers: Vec<(String, Vec<String>)>,
    /// Each token variable of Cargo in the environment of subrosa, with its value.
    variables: Vec<(String, String)>,
    /// The token of `--token`, by its registry.
    given: Mutex<FastMap<String, String>>,
    /// The token to read each registry, once its provider gave one.
    tokens: Mutex<FastMap<String, String>>,
    /// Each token of trusted publishing that the run made, by the root of the API of its registry.
    minted: Mutex<FastMap<String, String>>,
}

impl Credentials {
    /// The credentials of the providers that the machine names, and of the token variables of Cargo.
    #[must_use]
    pub fn new(providers: Vec<(String, Vec<String>)>, variables: Vec<(String, String)>) -> Self {
        Self {
            providers,
            variables,
            given: Mutex::default(),
            tokens: Mutex::default(),
            minted: Mutex::default(),
        }
    }

    /// Takes `token`, the `--token` of a command, for each request to `registry` in the run.
    pub fn give(&self, registry: &str, token: String) {
        let mut given = self.given.lock();
        given.insert(registry.to_owned(), token);
    }

    /// Whether the machine names a provider for `registry`.
    pub(crate) fn provides(&self, registry: &str) -> bool {
        self.providers.iter().any(|(name, _)| name == registry)
    }

    /// The token of `operation` on `registry`, whose sparse index is at `url`: that of `--token`, else that of the
    /// variable of Cargo for `registry`, else that of its provider. With no provider, a publish in GitHub Actions takes
    /// a token of trusted publishing from the API that `trusted` names, with its client. SR7005 when none gives one.
    pub(crate) async fn token(
        &self,
        context: &rt::Context,
        (registry, url): (&str, &str),
        operation: Operation<'_>,
        trusted: Option<(&Net, &str)>,
    ) -> Result<String, Diagnostic> {
        if let Some(token) = self.given.lock().get(registry) {
            return Ok(token.clone());
        }
        let variable = credential::variable(registry);
        if let Some((_, token)) = (self.variables.iter()).find(|(name, _)| process::same_variable(name, &variable)) {
            return Ok(token.clone());
        }
        let read = operation == Operation::Read;
        if read && let Some(token) = self.tokens.lock().get(registry) {
            return Ok(token.clone());
        }
        let refused = |why: String| {
            Diagnostic::error(
                "SR7005",
                format!("the registry `{registry}` asks for a credential, and {why}"),
            )
            .help(format!(
                "set `{variable}`, or name a provider in the machine key `registries.{registry}.credential-provider`: \
                 `cargo:macos-keychain`, `cargo:wincred`, `cargo:libsecret`, or a program. subrosa reads no token in plain \
                 text, such as `credentials.toml`"
            ))
        };
        let Some((_, words)) = self.providers.iter().find(|(name, _)| name == registry) else {
            if let (Operation::Publish { .. }, Some(trusted)) = (operation, trusted)
                && let Some(token) = self.trusted(trusted).await?
            {
                return Ok(token);
            }
            return Err(refused("the machine names no credential provider for it".to_owned()));
        };
        let token = match words.as_slice() {
            [first, command @ ..] if first == "cargo:token-from-stdout" => {
                stdout(context, command, (registry, url)).await
            }
            [first, ..] if first == "cargo:token" => {
                Err(format!("`cargo:token` reads only `{variable}`, which is not set"))
            }
            [first] if KEYCHAINS.contains(&first.as_str()) => keychain(context, first, url).await,
            [first, ..] if first.starts_with("cargo:") => Err(format!(
                "subrosa runs no built-in provider `{first}` of Cargo: name the program of a provider"
            )),
            words => provider(context, words, (registry, url), operation).await,
        };
        let token = token.map_err(|why| refused(format!("its provider gave none: {why}")))?;
        if read {
            let mut tokens = self.tokens.lock();
            tokens.insert(registry.to_owned(), token.clone());
        }
        Ok(token)
    }

    /// The token of trusted publishing for the API at `api`: in GitHub Actions, the OIDC token of the
    /// workflow for the audience of the host of `api`, which `POST <api>/api/v1/trusted_publishing/tokens` exchanges
    /// for a token of a short life. A token that the run made holds for the run. `None` outside GitHub Actions, and for a
    /// registry with no trusted publishing (404).
    ///
    /// # Errors
    ///
    /// SR7005 when GitHub gives no OIDC token, or the registry refuses it.
    async fn trusted(&self, (net, api): (&Net, &str)) -> Result<Option<String>, Diagnostic> {
        let variable = |name: &str| {
            (self.variables.iter())
                .find(|(known, _)| process::same_variable(known, name))
                .map(|(_, value)| value.as_str())
        };
        let (Some(request), Some(bearer)) = (variable(OIDC[0]), variable(OIDC[1])) else {
            return Ok(None);
        };
        if let Some(token) = self.minted.lock().get(api) {
            return Ok(Some(token.clone()));
        }
        let refused = |why: String| {
            Diagnostic::error(
                "SR7005",
                format!("trusted publishing gives no token for `{api}`: {why}"),
            )
            .help("set `permissions: id-token: write` in the job, and add the workflow as a trusted publisher")
        };
        let audience = api.split_once("://").map_or(api, |(_, host)| host);
        let separator = if request.contains('?') { '&' } else { '?' };
        let url = format!("{request}{separator}audience={audience}");
        let fields = vec![
            ("authorization".to_owned(), format!("Bearer {bearer}")),
            ("accept".to_owned(), "application/json".to_owned()),
        ];
        let (status, _, body) = super::send(net, (Method::Get, &url, None), Class::Wait, fields).await?;
        let jwt = (status == 200).then(|| field(&body, "value")).flatten();
        let jwt = jwt.ok_or_else(|| refused(format!("GitHub Actions answered {status} for the OIDC token")))?;
        let mut w = Writer::new();
        w.object_start();
        w.key("jwt");
        w.string(&jwt);
        w.object_end();
        let url = format!("{api}/api/v1/trusted_publishing/tokens");
        let fields = vec![
            ("content-type".to_owned(), "application/json".to_owned()),
            ("accept".to_owned(), "application/json".to_owned()),
        ];
        let body = Some(Arc::from(w.finish().into_bytes()));
        let (status, _, body) = super::send(net, (Method::Post, &url, body), Class::Wait, fields).await?;
        let token = match (status, field(&body, "token")) {
            (404, _) => return Ok(None),
            (200, Some(token)) => token,
            (status, _) => return Err(refused(format!("the registry answered {status}"))),
        };
        let mut minted = self.minted.lock();
        minted.insert(api.to_owned(), token.clone());
        Ok(Some(token))
    }

    /// Revokes each token of trusted publishing that the run made, with `net`: `DELETE
    /// <api>/api/v1/trusted_publishing/tokens`. Gives the warning SR7015 for each one that its registry did not revoke.
    pub(crate) async fn revoke(&self, net: &Net) -> Vec<Diagnostic> {
        let minted = std::mem::take(&mut *self.minted.lock());
        let mut warnings = Vec::new();
        for (api, token) in minted {
            let url = format!("{api}/api/v1/trusted_publishing/tokens");
            let fields = vec![("authorization".to_owned(), format!("Bearer {token}"))];
            let status = (super::send(net, (Method::Delete, &url, None), Class::Wait, fields).await)
                .map(|(status, ..)| status.to_string());
            if !matches!(status.as_deref(), Ok("200" | "204")) {
                let why = status.unwrap_or_else(|error| error.message.clone());
                warnings.push(
                    Diagnostic::warning("SR7015", format!("the token of trusted publishing for `{api}` stays")).note(
                        format!("its revoke failed ({why}), so the token holds until it ends, in at most 30 minutes"),
                    ),
                );
            }
        }
        warnings
    }
}

/// The string member `key` of the JSON object `body`.
fn field(body: &[u8], key: &str) -> Option<String> {
    let mut reader = Reader::new(body).ok()?;
    if !matches!(reader.next_event().ok()?, Some(Event::ObjectStart)) {
        return None;
    }
    while let Some(Event::Key(name)) = reader.next_event().ok()? {
        match &*name.decode() == key {
            true => return reader.next_string(),
            false => reader.skip_value().ok()?,
        }
    }
    None
}

/// The built-in providers of Cargo that read a keychain of the host.
const KEYCHAINS: [&str; 3] = ["cargo:macos-keychain", "cargo:wincred", "cargo:libsecret"];

/// The keychain token held by built-in provider `name` for sparse index `url`. Uses Cargo's `cargo-registry:<index
/// URL>` item. libsecret finds it by schema `org.rust-lang.cargo.registry`'s `url` attribute (`cargo-credential-*` of
/// Cargo 3960fa69b). The read runs on a helper thread, because a keychain can wait for its user.
async fn keychain(context: &rt::Context, name: &str, url: &str) -> Result<String, String> {
    let index = format!("sparse+{url}/");
    let name = name.to_owned();
    let read = move || -> Result<Option<Vec<u8>>, String> {
        match name.as_str() {
            #[cfg(target_os = "macos")]
            "cargo:macos-keychain" => crate::sys::secret::keychain(&format!("cargo-registry:{index}"), ""),
            #[cfg(target_os = "linux")]
            "cargo:libsecret" => crate::sys::secret::secret(c"org.rust-lang.cargo.registry", c"url", &index),
            #[cfg(windows)]
            "cargo:wincred" => crate::sys::secret::credential(&format!("cargo-registry:{index}")),
            name => Err(format!("`{name}` reads a keychain that this host does not have")),
        }
    };
    match context.tokens().run(read).await.map_err(|error| error.to_string())?? {
        Some(token) => String::from_utf8(token).map_err(|_| "its token is not UTF-8".to_owned()),
        None => Err("it holds no token for the registry".to_owned()),
    }
}

/// The token of the provider program of `words` for `operation` on the registry `name` at `url`, through the protocol of
/// version 1.
async fn provider(
    context: &rt::Context,
    words: &[String],
    (name, url): (&str, &str),
    operation: Operation<'_>,
) -> Result<String, String> {
    let request = credential::request(name, &format!("sparse+{url}/"), operation);
    let output = run(context, words, Some(request.into_bytes()), &[("--cargo-plugin", None)]).await?;
    let mut lines = output.split(|&byte| byte == b'\n').filter(|line| !line.is_empty());
    match lines.next().map(credential::hello) {
        Some(Some(true)) => {}
        Some(Some(false)) => return Err("it offers no version 1 of the protocol".to_owned()),
        _ => return Err("its first line is no hello of the protocol".to_owned()),
    }
    match lines.next().and_then(credential::response) {
        Some(Answer::Token(token)) => Ok(token),
        Some(Answer::NotFound) => Err("it holds no token for the registry".to_owned()),
        Some(Answer::Failed(messages)) => Err(messages.join(": ")),
        None => Err("its answer is no response of the protocol".to_owned()),
    }
}

/// The token that the program of `command` writes, as `cargo:token-from-stdout` runs it: its output with no space at its
/// ends, with `CARGO_REGISTRY_INDEX_URL` and `CARGO_REGISTRY_NAME_OPT` set.
async fn stdout(context: &rt::Context, command: &[String], (name, url): (&str, &str)) -> Result<String, String> {
    let index = format!("sparse+{url}/");
    let variables = [
        ("CARGO_REGISTRY_INDEX_URL", index.as_str()),
        ("CARGO_REGISTRY_NAME_OPT", name),
    ];
    let output = run(
        context,
        command,
        None,
        &variables.map(|(name, value)| (name, Some(value))),
    )
    .await?;
    let token = String::from_utf8(output).map_err(|_| "its output is not UTF-8".to_owned())?;
    match token.trim() {
        "" => Err("its output is empty".to_owned()),
        token => Ok(token.to_owned()),
    }
}

/// The output of the program of `words`, found on `PATH` when it names no path, with `input`. Each item of `extra`
/// with no value is one more argument, and each one with a value is a variable.
async fn run(
    context: &rt::Context,
    words: &[String],
    input: Option<Vec<u8>>,
    extra: &[(&str, Option<&str>)],
) -> Result<Vec<u8>, String> {
    let [program, args @ ..] = words else {
        return Err("it names no program".to_owned());
    };
    let program = crate::sys::process::found(program).ok_or_else(|| format!("`{program}` is no program on `PATH`"))?;
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let mut args: Vec<OsString> = args.iter().map(OsString::from).collect();
    for (name, value) in extra {
        match value {
            Some(value) => env.push((name.into(), value.into())),
            None => args.push(name.into()),
        }
    }
    let dir = program.parent().map(PathBuf::from).unwrap_or_default();
    let spec = ProcessSpec {
        deadline: Some(DEADLINE),
        stdin: input,
        ..ProcessSpec::new(program, args, env, dir)
    };
    let token = context.tokens().acquire().await.map_err(|error| error.to_string())?;
    let ran = process::run(context, &spec, &token, std::future::pending(), |_| {}).await;
    let ran = ran.map_err(|error| error.to_string())?;
    match ran.status {
        Status::Exited(0) if ran.stdout.bytes() <= OUTPUT => {
            let mut output = Vec::new();
            (ran.stdout
                .reader()
                .and_then(|mut reader| reader.read_to_end(&mut output)))
            .map_err(|error| error.to_string())?;
            Ok(output)
        }
        Status::Exited(0) => Err(format!("it wrote more than {OUTPUT} bytes")),
        status => Err(status.ended(Some(DEADLINE))),
    }
}

#[cfg(test)]
mod tests;
