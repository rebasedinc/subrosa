use std::fs;

use super::Credentials;
use crate::{format::credential::Operation, sys::rt::Runtime, vcs::tests::Scratch};

/// Contract: the token of a registry comes from the first of `--token`, the variable of
/// Cargo for the registry, and its provider. `CARGO_REGISTRIES_MY_CORP_TOKEN` is the variable of `my-corp`, and
/// `CARGO_REGISTRY_TOKEN` is that of `crates-io` alone. A provider gets the operation of the request: a publish with
/// `name`, `vers`, and `cksum`. `cargo:token`, with which Cargo reads `credentials.toml`, reads only the variable, so
/// with none it is SR7005, whose help names the keychain providers. Catches the variable over `--token`, a name that
/// keeps its `-`, the variable of one registry given to another, the token to read given to a publish, and a request
/// with no operation. Oracle: the credential protocol of Cargo, version 1 (`cargo-credential` 0.4 at the pinned Cargo
/// `3960fa69b`), and the names of its variables (`ConfigKey::push`), read by hand.
#[test]
fn the_token_comes_from_its_first_source() {
    let scratch = Scratch::new();
    // The provider writes its request line beside its script, and answers the token `p`.
    #[cfg(unix)]
    let provider = {
        use std::os::unix::fs::PermissionsExt;
        let script = scratch.0.join("provider");
        fs::write(
            &script,
            "#!/bin/sh\nprintf '{\"v\":[1]}\\n'\nread -r request\nprintf '%s\\n' \"$request\" > \"$0.request\"\n\
             printf '{\"Ok\":{\"kind\":\"get\",\"token\":\"p\"}}\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        vec![script.display().to_string()]
    };
    #[cfg(windows)]
    let provider = {
        let script = scratch.0.join("provider.ps1");
        fs::write(
            &script,
            concat!(
                r#"[Console]::Out.WriteLine('{"v":[1]}')"#,
                "\n$request = [Console]::In.ReadLine()\n",
                "[IO.File]::WriteAllText(\"$PSCommandPath.request\", \"$request`n\")\n",
                r#"[Console]::Out.WriteLine('{"Ok":{"kind":"get","token":"p"}}')"#,
                "\n",
            ),
        )
        .unwrap();
        ["pwsh", "-NoProfile", "-File"]
            .map(str::to_owned)
            .into_iter()
            .chain([script.display().to_string()])
            .collect::<Vec<String>>()
    };
    let request = scratch.0.join(if cfg!(windows) {
        "provider.ps1.request"
    } else {
        "provider.request"
    });
    let providers = ["my-corp", "crates-io", "corp", "plain"]
        .map(|registry| {
            let words = match registry {
                "plain" => vec!["cargo:token".to_owned()],
                _ => provider.clone(),
            };
            (registry.to_owned(), words)
        })
        .into();
    let variables = [("CARGO_REGISTRIES_MY_CORP_TOKEN", "v"), ("CARGO_REGISTRY_TOKEN", "c")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
    let credentials = Credentials::new(providers, variables);
    let publish = Operation::Publish {
        name: "app",
        vers: "0.1.0",
        cksum: "3f1c",
    };
    Runtime::new().unwrap().run(async |context| {
        let token = async |registry: &str, operation| {
            let url = format!("https://{registry}.example/index");
            credentials.token(context, (registry, &url), operation, None).await
        };
        // The variable of each registry comes before its provider, which never runs.
        assert_eq!(token("my-corp", publish).await.unwrap(), "v");
        assert_eq!(token("crates-io", Operation::Read).await.unwrap(), "c");
        assert!(!request.exists());
        // `--token` comes before the variable, for its registry alone.
        credentials.give("my-corp", "t".to_owned());
        assert_eq!(token("my-corp", publish).await.unwrap(), "t");
        assert_eq!(token("crates-io", publish).await.unwrap(), "c");
        // A registry with no variable asks its provider, with the operation and its arguments.
        assert_eq!(token("corp", publish).await.unwrap(), "p");
        assert_eq!(
            fs::read_to_string(&request).unwrap(),
            "{\"v\":1,\"registry\":{\"index-url\":\"sparse+https://corp.example/index/\",\"name\":\"corp\"},\
             \"kind\":\"get\",\"operation\":\"publish\",\"name\":\"app\",\"vers\":\"0.1.0\",\"cksum\":\"3f1c\",\
             \"args\":[]}\n"
        );
        let refused = token("plain", publish).await.unwrap_err();
        assert_eq!(
            (refused.code, refused.message.as_str(), refused.help.as_slice()),
            (
                "SR7005",
                "the registry `plain` asks for a credential, and its provider gave none: `cargo:token` reads only \
                 `CARGO_REGISTRIES_PLAIN_TOKEN`, which is not set",
                &[
                    "set `CARGO_REGISTRIES_PLAIN_TOKEN`, or name a provider in the machine key \
                   `registries.plain.credential-provider`: `cargo:macos-keychain`, `cargo:wincred`, \
                   `cargo:libsecret`, or a program. subrosa reads no token in plain text, such as `credentials.toml`"
                        .to_owned()
                ][..],
            )
        );
    });
}
