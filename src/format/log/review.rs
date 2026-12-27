//! The exact package and evidence that a reviewer signed.

use super::{AdvisorySet, Broken, Key, NOTE_LIMIT, base64, decimal, sha256, signatures};
use crate::{
    digest::Sha256,
    format::{semver::Version, team::namespace_name},
};

/// A version review. Only the active machine keys can give it authority.
#[derive(Debug)]
pub struct Review<'a> {
    pub(crate) auditor: &'a str,
    pub(crate) observed: i64,
    pub(crate) expires: i64,
    pub(crate) origin: String,
    pub(crate) package: &'a str,
    pub(crate) version: Version,
    pub(crate) archive: Sha256,
    pub(crate) criteria: Vec<&'a str>,
    pub(crate) evidence: Sha256,
}

pub(crate) fn criteria(text: &str) -> Option<Vec<&str>> {
    let mut list = Vec::new();
    for id in text.split(',') {
        if !namespace_name(id) || list.len() == 64 || list.last().is_some_and(|last| *last >= id) {
            return None;
        }
        list.push(id);
    }
    Some(list)
}

fn decoded(text: &str, limit: usize) -> Option<String> {
    let bytes = base64::decode(text)?;
    (1..=limit)
        .contains(&bytes.len())
        .then(|| String::from_utf8(bytes).ok())?
}

impl<'a> Review<'a> {
    /// Parse the full body of a review before signing or after authentication.
    ///
    /// # Errors
    ///
    /// Refuse extra fields, noncanonical encodings and ambiguous criteria.
    pub fn parse(body: &'a str) -> Result<Self, Broken> {
        let invalid = Broken("expected an auditor, observation and expiry in a subrosa-audit-v1 header");
        if body.len() > NOTE_LIMIT || !body.is_ascii() {
            return Err(invalid);
        }
        let (header, row) = body
            .strip_suffix('\n')
            .and_then(|b| b.split_once('\n'))
            .ok_or(invalid)?;
        let mut fields = header.split(' ');
        let time = |s: &str| {
            decimal(s)
                .filter(|n| *n > 0)
                .and_then(|n| i64::try_from(n).ok())
                .ok_or(invalid)
        };
        if fields.next() != Some("subrosa-audit-v1") {
            return Err(invalid);
        }
        let auditor = fields.next().filter(|s| namespace_name(s)).ok_or(invalid)?;
        let observed = time(fields.next().ok_or(invalid)?)?;
        let expires = time(fields.next().ok_or(invalid)?)?;
        if fields.next().is_some() || expires <= observed {
            return Err(invalid);
        }
        let invalid = Broken("expected registry, package, version, archive hash, sorted criteria and evidence hash");
        let mut fields = row.split(' ');
        let origin = decoded(fields.next().ok_or(invalid)?, 2048)
            .filter(|s| s == crate::source::CRATES_IO || AdvisorySet::source(s.strip_prefix("sparse+").unwrap_or(s)))
            .ok_or(invalid)?;
        let package = fields
            .next()
            .filter(|s| crate::project::is_crate_name(s, false))
            .ok_or(invalid)?;
        let version = decoded(fields.next().ok_or(invalid)?, 256)
            .and_then(|s| Version::parse(&s).ok())
            .ok_or(invalid)?;
        let archive = fields.next().and_then(sha256).ok_or(invalid)?;
        let criteria = fields.next().and_then(criteria).ok_or(invalid)?;
        let evidence = fields.next().and_then(sha256).ok_or(invalid)?;
        if fields.next().is_some() {
            return Err(invalid);
        }
        Ok(Self {
            auditor,
            observed,
            expires,
            origin,
            package,
            version,
            archive,
            criteria,
            evidence,
        })
    }

    // A receipt proves which bytes we kept. Only the policy evaluator can establish current trust.
    pub(crate) fn receipt(bytes: &'a [u8]) -> bool {
        let Ok(note) = std::str::from_utf8(bytes) else {
            return false;
        };
        let mut signer = "";
        Key::single(note)
            && signatures(note, |_, name, _, bytes| {
                signer = name;
                (bytes.len() == 64)
                    .then_some(())
                    .ok_or(Broken("invalid review signature size"))
            })
            .and_then(Self::parse)
            .is_ok_and(|review| review.auditor == signer)
    }
}
