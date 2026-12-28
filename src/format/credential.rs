//! The credential-provider protocol of Cargo, version 1: the request that subrosa writes to a provider, and the lines
//! that it reads back. A request asks for the token of one operation: a read, a publish, a yank, or an unyank.
//! A line that is no message of the protocol reads as `None`. A key that the protocol does not name is skipped,
//! as serde skips it for Cargo. Also the names of the variables that hold a token or another credential.

use std::borrow::Cow;

use super::json::{Event, Reader, Writer};

/// What a provider answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// A token, which goes in the `authorization` field of each request.
    Token(String),
    /// The provider holds no token for the registry: `not-found`, `url-not-supported`, or `operation-not-supported`.
    NotFound,
    /// The provider failed: its message, then each cause.
    Failed(Vec<String>),
}

/// The operation that a token is for, with its arguments, as `cargo-credential` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation<'a> {
    /// A read of the index or of an archive.
    Read,
    /// A publish of the version `vers` of the package `name`, whose archive has the SHA-256 `cksum` in hex.
    Publish {
        /// The name of the package.
        name: &'a str,
        /// The version.
        vers: &'a str,
        /// The SHA-256 of the archive, in hex.
        cksum: &'a str,
    },
    /// A yank of the version `vers` of the package `name`.
    Yank {
        /// The name of the package.
        name: &'a str,
        /// The version.
        vers: &'a str,
    },
    /// An undo of the yank of the version `vers` of the package `name`.
    Unyank {
        /// The name of the package.
        name: &'a str,
        /// The version.
        vers: &'a str,
    },
}

/// The request line of version 1 for a token of `operation` on the registry `name`, whose index is at `url`, with its
/// `\n`. The arguments of the operation follow its name, in the order of `cargo-credential`.
#[must_use]
pub fn request(name: &str, url: &str, operation: Operation<'_>) -> String {
    let mut w = Writer::new();
    w.object_start();
    w.key("v");
    w.u64(1);
    w.key("registry");
    w.object_start();
    w.key("index-url");
    w.string(url);
    w.key("name");
    w.string(name);
    w.object_end();
    w.key("kind");
    w.string("get");
    let (operation, args) = match operation {
        Operation::Read => ("read", [None; 3]),
        Operation::Publish { name, vers, cksum } => ("publish", [Some(name), Some(vers), Some(cksum)]),
        Operation::Yank { name, vers } => ("yank", [Some(name), Some(vers), None]),
        Operation::Unyank { name, vers } => ("unyank", [Some(name), Some(vers), None]),
    };
    w.key("operation");
    w.string(operation);
    for (key, value) in ["name", "vers", "cksum"].into_iter().zip(args) {
        if let Some(value) = value {
            w.key(key);
            w.string(value);
        }
    }
    w.key("args");
    w.array_start();
    w.array_end();
    w.object_end();
    let mut line = w.finish();
    line.push('\n');
    line
}

/// Whether the hello line of a provider, `{"v":[...]}`, offers version 1.
#[must_use]
pub fn hello(line: &[u8]) -> Option<bool> {
    let mut reader = Reader::new(line).ok()?;
    expect(&mut reader, &Event::ObjectStart)?;
    let mut offers = None;
    while let Some(key) = reader.next_key()? {
        match &*key {
            "v" if offers.is_none() => {
                expect(&mut reader, &Event::ArrayStart)?;
                let mut one = false;
                loop {
                    match reader.next_event().ok()?? {
                        Event::Number(number) => one |= number.as_u64()? == 1,
                        Event::ArrayEnd => break,
                        _ => return None,
                    }
                }
                offers = Some(one);
            }
            "v" => return None,
            _ => reader.skip_value().ok()?,
        }
    }
    reader.next_event().ok()?.is_none().then_some(offers?)
}

/// The answer of the response line of a provider: `{"Ok":{"kind":"get","token":...}}` or `{"Err":{"kind":...}}`.
#[must_use]
pub fn response(line: &[u8]) -> Option<Answer> {
    let mut reader = Reader::new(line).ok()?;
    expect(&mut reader, &Event::ObjectStart)?;
    let outcome = reader.next_key()??;
    expect(&mut reader, &Event::ObjectStart)?;
    let (mut kind, mut token, mut message, mut causes) = (None, None, None, Vec::new());
    while let Some(key) = reader.next_key()? {
        match &*key {
            "kind" if kind.is_none() => kind = Some(reader.next_string::<Cow<'_, str>>()?),
            "token" if token.is_none() && outcome == "Ok" => token = Some(reader.next_string()?),
            "message" if message.is_none() && outcome == "Err" => message = Some(reader.next_string()?),
            "caused-by" if outcome == "Err" => {
                expect(&mut reader, &Event::ArrayStart)?;
                loop {
                    match reader.next_event().ok()?? {
                        Event::Str(text) => causes.push(text.decode().into_owned()),
                        Event::ArrayEnd => break,
                        _ => return None,
                    }
                }
            }
            "kind" | "token" | "message" => return None,
            _ => reader.skip_value().ok()?,
        }
    }
    expect(&mut reader, &Event::ObjectEnd)?;
    if reader.next_event().ok()?.is_some() {
        return None;
    }
    match (&*outcome, &*kind?) {
        ("Ok", "get") => Some(Answer::Token(token?)),
        ("Err", "not-found" | "url-not-supported" | "operation-not-supported") => Some(Answer::NotFound),
        ("Err", "other") => Some(Answer::Failed(message.into_iter().chain(causes).collect())),
        _ => None,
    }
}

/// The variable of Cargo that holds the token of `registry`: `CARGO_REGISTRY_TOKEN` for `crates-io`, else
/// `CARGO_REGISTRIES_<NAME>_TOKEN`, with the name in upper case and each `-` and `.` as `_`, as Cargo names it.
#[must_use]
pub fn variable(registry: &str) -> String {
    match registry {
        "crates-io" => "CARGO_REGISTRY_TOKEN".to_owned(),
        name => format!(
            "CARGO_REGISTRIES_{}_TOKEN",
            name.replace(['-', '.'], "_").to_uppercase()
        ),
    }
}

/// The variables of GitHub Actions that give the OIDC token of a workflow (trusted publishing): the URL
/// of the request, and the bearer token of the request, which can make a token for each audience.
pub const OIDC: [&str; 2] = ["ACTIONS_ID_TOKEN_REQUEST_URL", "ACTIONS_ID_TOKEN_REQUEST_TOKEN"];

/// Whether the variable `name` gives a token: `CARGO_REGISTRY_TOKEN`, a name that starts with `CARGO_REGISTRIES_` and
/// ends with `_TOKEN`, or one of [`OIDC`]. Windows compares the names of variables with no case, so there the test takes
/// `name` in upper case.
#[must_use]
pub fn secret(name: &str) -> bool {
    let name = match cfg!(windows) {
        true => Cow::Owned(name.to_uppercase()),
        false => Cow::Borrowed(name),
    };
    name == "CARGO_REGISTRY_TOKEN"
        || OIDC.contains(&&*name)
        || name
            .strip_prefix("CARGO_REGISTRIES_")
            .is_some_and(|rest| rest.ends_with("_TOKEN"))
}

/// The words that name a credential, and the words of a name that holds none, such as a public key or the path of a file.
/// Docker reads the name of a build argument by the same words.
const WORDS: [&str; 11] = [
    "apikey",
    "auth",
    "credential",
    "credentials",
    "key",
    "passwd",
    "password",
    "psw",
    "pword",
    "secret",
    "token",
];
const PLAIN: [&str; 3] = ["file", "public", "version"];

/// Whether the name of the variable `name` says that it holds a credential: a [`secret`], or a word between its `_` is
/// one of `WORDS`, and none is one of `PLAIN`. The case of a letter says nothing.
#[must_use]
pub fn named(name: &str) -> bool {
    let has = |words: &[&str]| {
        name.split('_')
            .any(|word| words.iter().any(|known| word.eq_ignore_ascii_case(known)))
    };
    secret(name) || has(&WORDS) && !has(&PLAIN)
}

/// The next event, when it is `wanted`.
fn expect(reader: &mut Reader<'_>, wanted: &Event<'_>) -> Option<()> {
    (reader.next_event().ok()?? == *wanted).then_some(())
}

#[cfg(test)]
mod tests;
