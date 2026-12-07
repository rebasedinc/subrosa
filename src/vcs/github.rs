//! GitHub commits API for resolution. One `sys::net` request replaces `git ls-remote`. Every answer that is not a
//! revision falls back to `ls-remote`. Stores no API note.

use std::fmt::Write as _;

use super::{Origin, Reference, Revision};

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
