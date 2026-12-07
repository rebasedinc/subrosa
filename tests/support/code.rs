//! The code of the sources that a version of a format pins.

use subrosa::format::rustc::{Token, tokens};

/// The digest of the tokens of `sources`, in order. A comment and white space are not tokens, so an edit of them keeps
/// the digest. Each other edit changes it, except a change between a raw name `r#name` and the name `name`.
pub(crate) fn digest(sources: &[&str]) -> subrosa::digest::B3 {
    let mut e = subrosa::digest::Encoder::into(Vec::new());
    for source in sources {
        let tokens = tokens(source).expect("a pinned source has no lexical error");
        e.count(tokens.len());
        for (token, _) in tokens {
            match token {
                Token::Name(name) => {
                    e.tag(0);
                    e.str(name);
                }
                Token::Text(text) => {
                    e.tag(1);
                    e.str(text);
                }
                Token::Literal(text) => {
                    e.tag(2);
                    e.str(text);
                }
                Token::Mark(mark) => {
                    e.tag(3);
                    e.u32(u32::from(mark));
                }
            }
        }
    }
    subrosa::digest::B3::of(&e.into_bytes())
}
