//! The code of the sources that a version of a format pins.

use subrosa::{format::rustc::tokens, project::Edition};

/// The digest of the tokens of `sources`, in order. A comment and white space are not tokens, so an edit of them keeps
/// the digest. Each other edit changes it, except a change between a raw name `r#name` and the name `name`.
pub(crate) fn digest(sources: &[&str]) -> subrosa::digest::B3 {
    let mut e = subrosa::digest::Encoder::into(Vec::new());
    for source in sources {
        let tokens = tokens(source, Edition::E2024).expect("a pinned source has no lexical error");
        e.count(tokens.len());
        for (token, _) in tokens {
            e.str(token);
        }
    }
    subrosa::digest::B3::of(&e.into_bytes())
}
