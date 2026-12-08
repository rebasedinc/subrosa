//! Build-script output fuzz target. Reading never panics. Output that reads, written back with `cargo::` and one line
//! for each directive, reads back to the same directives. A value with a line feed or white space at its end, or a
//! name with `=`, has no such form, so it only reads.

#![no_main]

use subrosa::format::directives::{Directive, Scope, parse, read};

fn run(data: &[u8]) {
    let parsed = parse(data);
    let size = 1 + data.len() % 17;
    let streamed = read(std::io::BufReader::with_capacity(size, data)).expect("a slice has no read error");
    assert_eq!(streamed, parsed);
    let Ok(directives) = parsed else {
        return;
    };
    let lines: Option<Vec<String>> = directives.iter().map(line).collect();
    if let Some(lines) = lines {
        let written = lines.join("\n");
        assert_eq!(
            parse(written.as_bytes()).as_ref(),
            Ok(&directives),
            "{data:?} writes as {written:?}"
        );
    }
}

/// `directive` as one line with `cargo::`, or `None` when it has no such line.
fn line(directive: &Directive) -> Option<String> {
    let value = |value: &str| (!value.contains('\n') && value.trim_end() == value).then(|| value.to_owned());
    let name = |name: &str| (!name.contains(['=', '\n'])).then(|| name.to_owned());
    let (key, text) = match directive {
        Directive::Cfg(cfg) => ("rustc-cfg", value(cfg)?),
        Directive::CheckCfg(check) => ("rustc-check-cfg", value(check)?),
        Directive::Env(variable, text) => ("rustc-env", format!("{}={}", name(variable)?, value(text)?)),
        Directive::Lib(lib) => ("rustc-link-lib", value(lib)?),
        Directive::Search(path) => ("rustc-link-search", value(path)?),
        Directive::LinkArg(scope, arg) => {
            let key = match scope {
                Scope::All => "rustc-link-arg",
                Scope::Cdylib => "rustc-link-arg-cdylib",
                Scope::Bins => "rustc-link-arg-bins",
                Scope::Bin(bin) => return Some(format!("cargo::rustc-link-arg-bin={}={}", name(bin)?, value(arg)?)),
                Scope::Tests => "rustc-link-arg-tests",
                Scope::Benches => "rustc-link-arg-benches",
                Scope::Examples => "rustc-link-arg-examples",
            };
            (key, value(arg)?)
        }
        Directive::Metadata(key, text) => ("metadata", format!("{}={}", name(key)?, value(text)?)),
        Directive::Warning(text) => ("warning", value(text)?),
        Directive::Error(text) => ("error", value(text)?),
        Directive::Changed(path) => ("rerun-if-changed", value(path)?),
        Directive::EnvChanged(variable) => ("rerun-if-env-changed", value(variable)?),
    };
    Some(format!("cargo::{key}={text}"))
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
