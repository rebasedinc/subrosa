//! GitHub commits API for resolution. One `sys::net` request replaces `git ls-remote`. Every answer that is not a
//! revision falls back to `ls-remote`. Stores no API note. [`head`] has no fallback, so it does not use the API.

use std::fmt::Write as _;

use super::{Origin, Reference, Revision};
use crate::{
    diagnostic::Diagnostic,
    source::{answered, send},
    sys::net::client::{Class, Method, Net},
};

/// The `accept` field that makes the API answer with the hex digits of the commit alone.
pub(super) const ACCEPT: &str = "application/vnd.github.sha";

/// The URL of the commit that `reference` names at the GitHub origin `origin`. `None` for an origin of another host,
/// and for a revision.
pub(super) fn url(origin: &Origin, reference: &Reference) -> Option<String> {
    let named = match reference {
        Reference::Revision(_) => return None,
        Reference::Head => "HEAD".to_owned(),
        Reference::Branch(branch) => format!("heads/{branch}"),
        Reference::Tag(tag) => format!("tags/{tag}"),
        Reference::Named(name) => name.strip_prefix("refs/").unwrap_or(name).to_owned(),
    };
    commit(origin, &named)
}

/// The URL of the commit that `named` names at the GitHub origin `origin`: a reference in the form of the API, or a
/// short revision. `None` for an origin of another host.
pub(super) fn commit(origin: &Origin, named: &str) -> Option<String> {
    let (owner, repository) = origin.github()?;
    Some(format!(
        "https://api.github.com/repos/{owner}/{repository}/commits/{}",
        encoded(named)
    ))
}

/// The revision of an answer of the API: a 200 whose body is the 40 hex digits of a commit.
pub(super) fn answer(status: u16, body: &[u8]) -> Option<Revision> {
    let hex = std::str::from_utf8(body).ok()?.trim();
    (status == 200).then(|| Revision::of_hex(hex)).flatten()
}

pub(super) async fn lookup(net: &Net, url: &str) -> Result<Revision, Diagnostic> {
    let fields = vec![("accept".to_owned(), ACCEPT.to_owned())];
    let (status, _, body) = send(net, (Method::Get, url, None), Class::Wait, fields).await?;
    answer(status, &body).ok_or_else(|| answered(url, status))
}

/// The request of [`head`]: the command `ls-refs` of the Git protocol, version 2, for `HEAD` alone.
pub(super) const LS_HEAD: &[u8] = b"0014command=ls-refs\n00010014ref-prefix HEAD\n0000";

/// The commit that `HEAD` names in the GitHub repository `url`, from the Git protocol. The commits API takes 60 requests
/// in one hour from one address, and the hosts of a CI service share their addresses.
pub(crate) async fn head(net: &Net, url: &str) -> Result<Revision, Diagnostic> {
    let url = format!("{url}/git-upload-pack");
    let fields = vec![
        ("git-protocol".to_owned(), "version=2".to_owned()),
        (
            "content-type".to_owned(),
            "application/x-git-upload-pack-request".to_owned(),
        ),
    ];
    let (status, _, body) = send(net, (Method::Post, &url, Some(LS_HEAD.into())), Class::Wait, fields).await?;
    listed(status, &body).ok_or_else(|| answered(&url, status))
}

/// The revision of an answer to [`LS_HEAD`]: a 200 with one packet, whose length is 50 bytes, and the last packet.
pub(super) fn listed(status: u16, body: &[u8]) -> Option<Revision> {
    let hex = body.strip_prefix(b"0032")?.strip_suffix(b" HEAD\n0000")?;
    Revision::of_hex(str::from_utf8(hex).ok()?).filter(|_| status == 200)
}

fn encoded(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for &byte in name.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(char::from(byte)),
            byte => drop(write!(out, "%{byte:02X}")),
        }
    }
    out
}
