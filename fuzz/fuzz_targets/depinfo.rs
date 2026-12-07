//! Dep-info fuzz target. Reading never panics. A file that parses keeps its paths and variables after writing and
//! parsing in rustc format. The writer escapes spaces in paths. It also escapes backslashes, line feeds, and carriage
//! returns in variables. A variable name with `=`, or a path that ends in a carriage return, has no such form, so it
//! only reads.

#![no_main]

use subrosa::format::depinfo::{DepInfo, parse};

fn run(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Some(info) = parse(text) else {
        return;
    };
    let unwritable =
        info.env.iter().any(|(name, _)| name.contains('=')) || info.paths.iter().any(|path| path.ends_with('\r'));
    if !unwritable {
        let written = write(&info);
        assert_eq!(parse(&written).as_ref(), Some(&info), "{text:?} writes as {written:?}");
    }
}

/// `info` in the form of rustc: one rule, a blank line, then one line for each variable.
fn write(info: &DepInfo) -> String {
    let paths: Vec<String> = info.paths.iter().map(|path| path.replace(' ', "\\ ")).collect();
    let mut file = format!("out: {}\n\n", paths.join(" "));
    let escape = |text: &str| text.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r");
    for (name, value) in &info.env {
        file.push_str("# env-dep:");
        file.push_str(&escape(name));
        if let Some(value) = value {
            file.push('=');
            file.push_str(&escape(value));
        }
        file.push('\n');
    }
    file
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
