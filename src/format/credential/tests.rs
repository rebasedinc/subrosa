use super::{Answer, Operation, hello, named, request, response};

/// Contract: Cargo credential protocol version 1 matches `cargo-credential` serialization. Uses serde's
/// externally tagged `Result`, kebab-case keys, and ignored unknown keys. The request asks for a token to read, with
/// the index URL and the name of its registry. Catches errors read as tokens, missing version 1, duplicate keys,
/// trailing bytes, and incorrect request `kind` or `operation`. It also catches `caused-by` read in a token answer,
/// which the `Get` answer of Cargo does not name. Oracle: the protocol of Cargo (`cargo-credential` 0.4
/// at the pinned Cargo `3960fa69b`, `credential/cargo-credential/src/lib.rs`), read by hand.
#[test]
fn the_lines_of_a_provider_read_as_cargo_reads_them() {
    assert_eq!(
        request("corp", "sparse+https://index.corp.example/", Operation::Read),
        "{\"v\":1,\"registry\":{\"index-url\":\"sparse+https://index.corp.example/\",\"name\":\"corp\"},\
         \"kind\":\"get\",\"operation\":\"read\",\"args\":[]}\n"
    );
    assert_eq!(hello(br#"{"v":[1]}"#), Some(true));
    assert_eq!(hello(br#"{"v":[2,1],"other":{"x":[3]}}"#), Some(true));
    assert_eq!(hello(br#"{"v":[2]}"#), Some(false));
    for refused in [
        &br#"{"v":1}"#[..],
        br#"{"v":[1],"v":[1]}"#,
        br#"{"v":[1]} x"#,
        b"{}",
        b"[1]",
    ] {
        assert_eq!(hello(refused), None, "{}", String::from_utf8_lossy(refused));
    }
    let token = |text: &str| Some(Answer::Token(text.to_owned()));
    assert_eq!(
        response(br#"{"Ok":{"kind":"get","token":"s3cret","cache":"session","operation_independent":true}}"#),
        token("s3cret")
    );
    assert_eq!(
        response(br#"{"Ok":{"token":"t","kind":"get","cache":{"expires":1},"caused-by":1}}"#),
        token("t")
    );
    for kind in ["not-found", "url-not-supported", "operation-not-supported"] {
        let line = format!("{{\"Err\":{{\"kind\":\"{kind}\"}}}}");
        assert_eq!(response(line.as_bytes()), Some(Answer::NotFound), "{kind}");
    }
    assert_eq!(
        response(br#"{"Err":{"kind":"other","message":"locked","caused-by":["no agent"]}}"#),
        Some(Answer::Failed(vec!["locked".to_owned(), "no agent".to_owned()]))
    );
    for refused in [
        &br#"{"Ok":{"kind":"get"}}"#[..],
        br#"{"Ok":{"kind":"login","token":"t"}}"#,
        br#"{"Ok":{"kind":"get","token":"t","token":"u"}}"#,
        br#"{"Ok":{"kind":"get","kind":"get","token":"t"}}"#,
        br#"{"Err":{"kind":"other","message":"a","message":"b"}}"#,
        br#"{"Ok":{"kind":"get","token":"t"},"Err":{}}"#,
        br#"{"Ok":{"kind":"get","token":1}}"#,
    ] {
        assert_eq!(response(refused), None, "{}", String::from_utf8_lossy(refused));
    }
}

/// Contract: a variable holds a credential when a word of its name says so, by the words of Docker for a build argument.
/// Catches a token of a real service that a dependency could read, and an ordinary name that only holds the letters of such
/// a word. Oracle: names of real tools, each one read by hand.
#[test]
fn the_words_of_a_name_say_that_it_holds_a_credential() {
    for name in [
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "OPENAI_API_KEY",
        "DATABASE_PASSWORD",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "SSH_AUTH_SOCK",
        "APIKEY",
        "npm_config__auth",
    ] {
        assert!(named(name), "{name}");
    }
    for name in [
        "TOKENIZERS_PARALLELISM",
        "KEYBOARD_LAYOUT",
        "GIT_AUTHOR_NAME",
        "MINISIGN_PUBLIC_KEY",
        "DOCKER_TOKEN_FILE",
        "SIGNING_KEY_VERSION",
        "OPENSSL_DIR",
        "",
    ] {
        assert!(!named(name), "{name}");
    }
}
