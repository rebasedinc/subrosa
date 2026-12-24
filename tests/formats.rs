//! Conformance tests of the source formats.

mod facts_files;
mod index_fixtures;
mod json_test_suite;
mod semver_fixtures;
mod toml_test_suite;

/// The machine distinguishes a waiting reader from the worker that holds the claim.
/// A reversed tag or a partial ID can stop another caller's compiler after a disconnect.
#[test]
fn coordinator_claim_operations_keep_the_complete_request_id() {
    use subrosa::{
        digest::B3,
        format::admission::{Message, read, write},
    };

    let id = B3::from_bytes(*b"0123456789abcdefABCDEFGHIJKLMNOP");
    for (tag, message) in [
        (24, Message::Caller(id)),
        (25, Message::Worker(id)),
        (26, Message::Need(id)),
        (27, Message::Hold(id)),
        (28, Message::Release(id)),
    ] {
        let mut frame = *b"sr-admit\x01\x000123456789abcdefABCDEFGHIJKLMNOP";
        frame[9] = tag;
        assert_eq!(read(&frame), Some(message.clone()));
        assert_eq!(write(&message).as_deref(), Some(frame.as_slice()));
        assert_eq!(read(&frame[..41]), None);
        assert_eq!(read(&[&frame[..], &[0]].concat()), None);
    }
}
