//! Command-line behavior, pinned by snapshots in `src/cli/snapshots/`.
//! Run with `SUBROSA_BLESS=1` to rewrite snapshots after an intended change, then
//! review the diff.

use std::{ffi::OsString, fs, path::PathBuf, process::Command as Process};

use super::{
    surface::{Group, Opt},
    *,
};
use crate::diagnostic::Diagnostic;

/// The variable that names the scratch workspace of the process of `json_mode_writes_only_typed_json_records`.
const JSON_MODE_DIR: &str = "SUBROSA_JSON_MODE_DIR";

// The exit codes, written out so that a changed constant fails.
const OK: u8 = 0;
const FAILED: u8 = 1;
const USAGE: u8 = 2;

const PLAIN: Environment = Environment {
    stdout_color: false,
    stderr_color: false,
    width: 80,
    live: false,
    plain_progress: false,
    accent: false,
    cases: false,
    check: None,
    github: None,
    worker: Worker::Never,
    before: Duration::ZERO,
};

/// What one command line wrote.
struct Ran {
    stdout: String,
    stderr: String,
    code: u8,
}

/// Runs `words` against `surface` with plain output.
fn ran(surface: &'static Surface, words: &[impl AsRef<std::ffi::OsStr>]) -> Ran {
    let args: Vec<OsString> = words.iter().map(|word| word.as_ref().to_os_string()).collect();
    let mut stdout = Vec::new();
    let output = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| run(runtime, surface, &args, PLAIN, &mut stdout).await);
    Ran {
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: output.stderr,
        code: output.code,
    }
}

fn sr(words: &[&str]) -> Ran {
    ran(&SURFACE, words)
}

/// Compares `actual` with `src/cli/snapshots/<name>.txt`, or writes it when
/// `SUBROSA_BLESS` is set. The file ends a line after each object of a JSON record, so two branches that change
/// different objects merge.
fn snapshot(name: &str, actual: &str) {
    let actual = match actual.starts_with('{') {
        true => &actual.replace("},", "},\n"),
        false => actual,
    };
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/cli/snapshots")
        .join(format!("{name}.txt"));
    if std::env::var_os("SUBROSA_BLESS").is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, actual).unwrap();
        return;
    }
    let expected =
        fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing snapshot {name}; run with SUBROSA_BLESS=1"));
    assert_eq!(
        actual, expected,
        "snapshot {name} changed; rerun with SUBROSA_BLESS=1 if intended"
    );
}

/// Bare `sr` shows starting commands for this host. Explicit help lists the commands.
/// The reviewed snapshots catch the full catalog on the start screen or missing entries in help.
/// Both command help forms agree, also for a nested command, which `sr help` once refused (SR0005). `-V` gives the version and
/// the revision that the build got, also as a JSON record. A build of Cargo gets no revision.
#[test]
fn help_and_version() {
    let start = sr(&[]);
    assert_eq!((start.code, start.stderr.as_str()), (OK, ""));
    snapshot(if RUN_ONLY { "start-run-only" } else { "start" }, &start.stdout);
    let top = sr(&["--help"]);
    snapshot("help", &top.stdout);
    assert_eq!(sr(&["help"]).stdout, top.stdout);
    snapshot("help-explain", &sr(&["help", "explain"]).stdout);
    assert_eq!(sr(&["explain", "--help"]).stdout, sr(&["help", "explain"]).stdout);
    // The words after `sr cargo` are a Cargo command line, so this help lists no `--format`, `--set`, `--jobs`, or
    // `--trace`, which `sr cargo metadata` refuses.
    snapshot("help-cargo-metadata", &sr(&["help", "cargo", "metadata"]).stdout);
    assert_eq!(
        sr(&["self", "update", "--help"]).stdout,
        sr(&["help", "self", "update"]).stdout
    );
    snapshot("help-debug", &sr(&["debug"]).stdout);
    let (text, json) = match crate::REVISION {
        Some(revision) => (format!(" ({revision})"), format!("\"{revision}\"")),
        None => (String::new(), "null".to_owned()),
    };
    assert_eq!(sr(&["-V"]).stdout, format!("subrosa {}{text}\n", crate::VERSION));
    assert_eq!(
        sr(&["--version", "--format=json"]).stdout,
        format!(
            "{{\"type\":\"version\",\"version\":\"{}\",\"revision\":{json}}}\n",
            crate::VERSION
        )
    );
}

/// Contract: a usage error exits with code 2, writes nothing to
/// stdout, and writes a coded diagnostic to stderr. In JSON mode, the
/// diagnostic is a record on stdout. `sr help` reads command words as the
/// parser does. Snapshots are reviewed by hand. Catches a usage error with the
/// wrong exit code or stream.
#[test]
fn usage_errors_exit_2_with_coded_diagnostics() {
    for (words, name) in [
        (&["explian"][..], "error-unknown-command"),
        (&["explain", "--frobnicate"], "error-unknown-option"),
        (&["explain"], "error-missing-argument"),
        (&["completions", "tcsh"], "error-invalid-value"),
        (&["explain", "SR9999"], "error-unknown-code"),
        (&["--color", "sometimes"], "error-invalid-option-value"),
    ] {
        let output = sr(words);
        assert_eq!((output.code, output.stdout.as_str()), (USAGE, ""), "{words:?}");
        snapshot(name, &output.stderr);
    }
    let json = sr(&["--format", "json", "explian"]);
    assert_eq!((json.code, json.stderr.as_str()), (USAGE, ""));
    snapshot("error-json", &json.stdout);
    // `sr help` resolves command words exactly as the parser does.
    let help = sr(&["help", "explian"]);
    assert_eq!((help.code, help.stderr), (USAGE, sr(&["explian"]).stderr));
}

/// Contract: `sr explain` explains every documented code, in any letter case,
/// and starts with the code and its summary. Expected text comes from the
/// surface table. Catches a code lookup that is case-sensitive.
#[test]
fn explain_every_code() {
    for code in SURFACE.codes {
        let output = sr(&["explain", &code.code.to_lowercase()]);
        assert_eq!(output.code, OK);
        assert!(output.stdout.starts_with(&format!("{}: {}", code.code, code.summary)));
    }
    snapshot("explain", &sr(&["explain", "SR0002"]).stdout);
    snapshot("explain-json", &sr(&["explain", "SR0002", "--format", "json"]).stdout);
}

/// Contract: diagnostics render like rustc's (header, `-->` location,
/// gutter, underlines in display columns, labels, notes, help) and as one
/// JSON object whose `line`/`column` count characters. Snapshots reviewed by
/// hand. Catches misaligned underlines under tabs and wide characters, a
/// wrong location, and byte-counted JSON columns.
#[test]
fn diagnostics_render_like_rustc() {
    let source = "[package]\nname = \"demo\"\ndependecies = { serde = \"1\" }\n";
    let start = source.find("dependecies").unwrap();
    let diagnostic = Diagnostic::error("SR1003", "unknown key `dependecies` in `[package]`")
        .with_source("subrosa.toml", source)
        .label(start..start + "dependecies".len(), "not a package key")
        .secondary(0..9, "in this table")
        .help("did you mean `[deps]`?")
        .note("manifest keys are checked strictly in native projects");
    snapshot("diagnostic", &render::human(&diagnostic, Style { color: false }));
    snapshot("diagnostic-color", &render::human(&diagnostic, Style { color: true }));

    // Several labels on one line, wide characters, and tabs.
    let source = "\tkey = \"日本\" + other + third\n";
    let find = |needle: &str| {
        let start = source.find(needle).unwrap();
        start..start + needle.len()
    };
    let diagnostic = Diagnostic::error("SR1004", "values cannot be added")
        .with_source("subrosa.toml", source)
        .label(find("+ other"), "this operator")
        .secondary(find("\"日本\""), "a string")
        .secondary(find("third"), "and a third")
        .help("convert one side first")
        .note("strings and numbers do not mix");
    snapshot("diagnostic-multi", &render::human(&diagnostic, Style { color: false }));
    // Columns count characters, checked by hand: `"日本"` 8, `+ other` 13,
    // `third` 23 (byte counting would give 8, 17, 27).
    snapshot("diagnostic-json", &render::json(&diagnostic));
}

/// Contract: a byte offset inside a multi-byte character locates that
/// character, not line 1, column 1. Such an offset comes from a byte-oriented
/// parser or a corrupt span. Hand-derived: in `"a\nxé\n"`, byte 4 is the second
/// byte of `é`, which is line 2, column 2.
#[test]
fn offsets_inside_a_character_locate_that_character() {
    assert_eq!(render::line_column("a\nxé\n", 4), (2, 2));
}

/// Contract: a label whose span edges are inside characters shows the line of the character it starts in. It
/// underlines each character it touches, whole. Catches two defects. One slices the source at a raw start offset,
/// which fails off a character boundary. The other rounds the end edge down or leaves it raw, which marks too little.
/// Hand-derived: in `"a = 1\n日本 = 2\n"`, `日` is bytes 6..9 and `本` is bytes 9..12. A span 7..10 is on line 2 at
/// column 1 and marks both, four display columns wide.
#[test]
fn labels_inside_a_character_mark_that_character() {
    let source = "a = 1\n日本 = 2\n";
    let diagnostic = Diagnostic::error("SR1004", "x")
        .with_source("subrosa.toml", source)
        .label(7..10, "here");
    assert_eq!(
        render::human(&diagnostic, Style { color: false }),
        "error[SR1004]: x\n --> subrosa.toml:2:1\n  |\n2 | 日本 = 2\n  | ^^^^ here\n"
    );
}

/// Each `sr` invocation to check in JSON mode. The list comes from the surface
/// table, so a new command is in it without an edit to this test:
/// - bare `sr`, `--version`, and `--help`
/// - each command path, alone and with `--help`
/// - each closed argument value
/// - a valid and an unknown code, for commands that take one
/// - usage errors, including an argument that is not UTF-8
fn json_mode_invocations() -> Vec<Vec<OsString>> {
    fn walk(path: &mut Vec<OsString>, commands: &[Command], out: &mut Vec<Vec<OsString>>) {
        for command in commands {
            path.push(command.name.into());
            out.push(path.clone());
            out.push([path.clone(), vec!["--help".into()]].concat());
            out.push([path.clone(), vec!["--no-such-option".into()]].concat());
            if let Some(arg) = command.args.first() {
                for value in arg.values.iter().chain(&["no-such-value"]) {
                    out.push([path.clone(), vec![value.into()]].concat());
                }
                if arg.values.is_empty() {
                    out.push([path.clone(), vec![SURFACE.codes[0].code.into()]].concat());
                }
            }
            walk(path, command.subcommands, out);
            path.pop();
        }
    }
    let mut out = vec![vec![], vec!["--version".into()], vec!["--help".into()]];
    out.push(vec!["no-such-command".into()]);
    out.push(vec![not_utf8()]);
    walk(&mut Vec::new(), SURFACE.commands, &mut out);
    out
}

/// An argument the platform can pass but that is not valid Unicode.
fn not_utf8() -> OsString {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    #[cfg(windows)]
    return std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);
}

/// Contract: with `--format json`, stdout
/// holds only JSON Lines. Each line is one object whose first member is its
/// `type`, and nothing goes to any other stream. The flag comes last, so the
/// parser must find it after every other word. Each invocation names no index
/// and no dist, so no command reads the network, and no store, so no command
/// changes the store of the host. Each one runs in a scratch workspace, so no
/// command reads or writes this checkout. Catches a command or path (help,
/// completions, errors, warnings) that prints human text, truncates a record,
/// or adds non-JSON content in JSON mode.
#[test]
fn json_mode_writes_only_typed_json_records() {
    // Each command starts in the working directory, which belongs to the process. So a process of this test alone
    // takes the scratch workspace as its working directory, also when the tests share a process.
    let Some(dir) = std::env::var_os(JSON_MODE_DIR) else {
        let dir = crate::scratch::Scratch::new("json-mode").unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        // A dependency needs the index, which no invocation names, so each command that resolves gives a record.
        fs::write(
            dir.join("subrosa.toml"),
            "[package]\nname = \"scratch\"\n\n[deps]\nlog = \"0.4\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), "").unwrap();
        let name = "cli::tests::json_mode_writes_only_typed_json_records";
        let output = Process::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env(JSON_MODE_DIR, &dir)
            .output()
            .unwrap();
        fs::remove_dir_all(&dir).unwrap_or_default();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        assert!(
            output.status.success() && text(&output.stdout).contains("test result: ok. 1 passed"),
            "{}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        return;
    };
    std::env::set_current_dir(dir).unwrap();
    for words in json_mode_invocations() {
        let last = [
            "--set", "index=", "--set", "dist=", "--set", "store=", "--format", "json",
        ]
        .map(OsString::from);
        let words: Vec<OsString> = words.into_iter().chain(last).collect();
        let output = ran(&SURFACE, &words);
        assert_eq!(output.stderr, "", "{words:?} wrote to stderr");
        assert!(output.stdout.ends_with('\n'), "{words:?}: {:?}", output.stdout);
        for line in output.stdout.lines() {
            let mut reader = crate::format::json::Reader::new(line.as_bytes())
                .unwrap_or_else(|error| panic!("{words:?}: {error}: {line}"));
            let mut next = || {
                reader
                    .next_event()
                    .unwrap_or_else(|error| panic!("{words:?}: {error}: {line}"))
            };
            assert!(
                matches!(next(), Some(crate::format::json::Event::ObjectStart)),
                "{words:?}: {line}"
            );
            assert!(
                matches!(next(), Some(crate::format::json::Event::Key(key)) if key.is("type")),
                "{words:?}: {line}"
            );
            assert!(
                matches!(next(), Some(crate::format::json::Event::Str(_))),
                "{words:?}: {line}"
            );
            while next().is_some() {}
        }
    }
}

/// JSON help must match the human help for each command.
/// The reviewed snapshots catch hidden commands, missing arguments and missing local or global options.
#[test]
fn help_has_a_json_record() {
    snapshot("help-json", &sr(&["--format", "json"]).stdout);
    snapshot(
        "help-explain-json",
        &sr(&["help", "explain", "--format", "json"]).stdout,
    );
}

/// Contract: in JSON mode, a `completions` record holds the whole completion
/// script, byte for byte as human mode prints it. The `completions-*` snapshots
/// pin that script. Catches a truncated, escaped, or mislabeled script.
#[test]
fn completions_json_carries_the_exact_script() {
    let shells = SURFACE
        .commands
        .iter()
        .find(|command| command.name == "completions")
        .and_then(|command| command.args.first())
        .map(|arg| arg.values)
        .unwrap();
    for &shell in shells {
        let json = sr(&["completions", shell, "--format", "json"]).stdout;
        let mut reader = crate::format::json::Reader::new(json.trim_end().as_bytes()).unwrap();
        let mut members = Vec::new();
        while let Some(event) = reader.next_event().unwrap() {
            match event {
                crate::format::json::Event::Key(key) => members.push((key.decode().into_owned(), String::new())),
                crate::format::json::Event::Str(text) => members.last_mut().unwrap().1 = text.decode().into_owned(),
                _ => {}
            }
        }
        let human = sr(&["completions", shell]).stdout;
        assert_eq!(
            members,
            [
                ("type".to_owned(), "completions".to_owned()),
                ("shell".to_owned(), shell.to_owned()),
                ("script".to_owned(), human),
            ]
        );
    }
}

/// Tools use the field names that `sr debug surface` exports.
/// The snapshot matches the tables in `surface/` and catches missing or renamed fields.
#[test]
fn surface_dump_is_the_whole_table() {
    let output = sr(&["debug", "surface"]);
    assert_eq!(output.code, OK);
    snapshot("surface", &output.stdout);
}

/// Contract: each page of `sr debug reference` holds each entry of its table with its text: each visible command with its
/// help, each code, each key of the manifest below the heading of its table, each legacy form, each configuration key,
/// and each variable. Catches an entry that a page leaves out or cuts. Oracle: the tables, which the reviewed snapshots
/// `surface` and `schema` pin, and the help of each command.
#[test]
fn the_reference_pages_hold_each_command_code_key_and_variable() {
    let help = |path: &str| {
        let words: Vec<&str> = path.split(' ').skip(1).collect();
        let help = sr(&[&["help"], &words[..]].concat()).stdout;
        format!("\n## `{path}`\n\n```text\n{help}```\n")
    };
    let mut helps = vec![help("sr")];
    let mut open: Vec<_> = SURFACE
        .commands
        .iter()
        .map(|command| ("sr".to_owned(), command))
        .collect();
    while let Some((parent, command)) = open.pop() {
        if !command.hidden {
            let path = format!("{parent} {}", command.name);
            helps.push(help(&path));
            open.extend(command.subcommands.iter().map(|command| (path.clone(), command)));
        }
    }
    let variable = |key: &super::surface::ConfigKey| key.env.map_or_else(String::new, |name| format!("`{name}`"));
    let pages = [
        ("commands", helps),
        (
            "codes",
            (SURFACE.codes.iter())
                .map(|code| format!("\n## {}: {}\n\n{}\n", code.code, code.summary, code.explanation))
                .collect(),
        ),
        (
            "configuration",
            (SURFACE.keys.iter())
                .map(|key| format!("\n| `{}` | {} | {}. |\n", key.name, variable(key), key.summary))
                .collect(),
        ),
        (
            "environment",
            (SURFACE
                .env
                .iter()
                .map(|var| format!("\n| `{}` | {}. |\n", var.name, var.summary)))
            .chain(
                (SURFACE.keys.iter().filter(|key| key.env.is_some()))
                    .map(|key| format!("\n| {} | Sets the configuration key [`{}`]", variable(key), key.name)),
            )
            .collect(),
        ),
        (
            "manifest-keys",
            (SURFACE
                .legacy
                .iter()
                .map(|legacy| format!("\n| {} | {} |", legacy.form, legacy.code)))
            .collect(),
        ),
    ];
    let read = |page: &str| sr(&["debug", "reference", page]).stdout;
    for (name, rows) in pages {
        let page = read(name);
        for row in rows {
            assert!(page.contains(&row), "the page `{name}` lacks {row}");
        }
    }
    let page = read("manifest-keys");
    for (heading, keys) in [("The top level", crate::project::TOP)]
        .iter()
        .chain(crate::project::TABLES)
    {
        let table = (page.split("\n## ")).find_map(|section| section.strip_prefix(heading)?.strip_prefix('\n'));
        for key in *keys {
            let row = format!("\n| `{}` | {}", key.name, key.summary);
            assert!(table.is_some_and(|table| table.contains(&row)), "{heading} lacks {row}");
        }
    }
}

/// Contract: `sr debug reference --site <dir>` writes the pages of the website with no edit: each code and each
/// command has a page of its own, each page has its title in the frontmatter, and a link to another reference page has
/// the path of the site. Catches a page that keeps its own heading, which the site shows twice, a title whose colon
/// breaks the frontmatter, a command that has no page, and a link to `configuration.md`, which is dead on the site.
/// The expected text comes from the diagnostic contract (`SR0001: unknown command`) and the site paths.
#[test]
fn the_site_pages_have_frontmatter_and_site_links() {
    let dir = crate::scratch::Scratch::new("site-pages").unwrap();
    for page in ["codes", "commands", "environment"] {
        let output = sr(&["debug", "reference", "--site", dir.to_str().unwrap(), page]);
        assert_eq!(output.code, OK, "{page}: {}", output.stderr);
    }
    let read = |path: &str| fs::read_to_string(dir.join(path)).unwrap();
    assert!(
        read("codes/sr0001.mdx")
            .starts_with("---\ntitle: \"SR0001: unknown command\"\ndescription: \"unknown command\"\n---\n")
    );
    assert!(read("codes/index.mdx").contains("| [SR0001](/docs/reference/codes/sr0001) | unknown command |"));
    let build = read("commands/sr-build.mdx");
    assert!(build.starts_with("---\ntitle: \"sr build\"\ndescription: \"Build the project\"\n---\n"));
    assert!(build.contains("```text\nsr build"));
    assert!(read("commands/index.mdx").contains("| [`sr query config`](/docs/reference/commands/sr-query-config) |"));
    let environment = read("environment.mdx");
    assert!(environment.starts_with("---\ntitle: \"Environment variables\"\n"));
    assert!(environment.contains("](/docs/reference/configuration)"));
    assert!(!environment.contains("# Environment variables") && !environment.contains(".md)"));
}

/// Contract: no line of the help of `sr` or of a command is wider than its 80 columns. Catches a row whose summary
/// wraps as if its first line started at the margin: that line then passes the width by the width of the names.
/// Oracle: the command page, which holds each help at 80 columns.
#[test]
fn no_line_of_help_passes_its_width() {
    let page = sr(&["debug", "reference", "commands"]).stdout;
    let wide: Vec<&str> = page.lines().filter(|line| super::term::text_width(line) > 80).collect();
    assert_eq!(wide, Vec::<&str>::new());
}

/// Contract: `sr debug schema` is the JSON schema of `subrosa.toml`, written from the key tables of the
/// strict parse. Each table that the parse closes is a closed object with the keys of its table, so the snapshot
/// fails when a key table changes and the schema does not. A top-level key with no shape in the schema stops the
/// command, so the test fails before any snapshot. Catches a stale schema, a key of the parse that the schema leaves
/// out, and a closed table that the schema leaves open. Oracle: the snapshot, read by hand against the key tables of
/// the native manifest.
#[test]
fn the_manifest_schema_holds_each_key_of_the_parse() {
    let output = sr(&["debug", "schema"]);
    assert_eq!(output.code, OK);
    snapshot("schema", &output.stdout);
}

/// Contract: the surface table documents each `SR####` code that production
/// emits, production emits each documented code, and no code is in the list
/// twice. Thus `sr explain` is always complete, and no code is orphaned or
/// ambiguous. Catches an undocumented new code, a code that only a test module
/// keeps alive, and a duplicate entry anywhere in the list.
///
/// The production text is each file up to its first `#[cfg(test)]`. By
/// convention, test modules come last. A file that breaks this convention hides
/// codes, so this test fails loudly and never passes silently.
#[test]
fn diagnostic_codes_are_documented_and_used() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let surface = root.join("cli").join("surface");
    let mut used = std::collections::BTreeSet::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path == surface {
                continue;
            } else if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && !path.ends_with("surface.rs")
                && !path.ends_with("tests.rs")
            {
                let text = fs::read_to_string(&path).unwrap();
                let production = text.split("#[cfg(test)]").next().unwrap();
                for (index, _) in production.match_indices("\"SR") {
                    let code = production.get(index + 1..index + 7).unwrap_or_default();
                    if code.len() == 6 && code.chars().skip(2).all(|c| c.is_ascii_digit()) {
                        used.insert(code.to_owned());
                    }
                }
            }
        }
    }
    let codes = SURFACE.codes.iter().chain(super::surface::TOOLCHAIN_CODES);
    let documented: std::collections::BTreeSet<String> = codes.clone().map(|code| code.code.to_owned()).collect();
    assert_eq!(used, documented);
    let mut sorted: Vec<&str> = codes.map(|code| code.code).collect();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        SURFACE.codes.len() + super::surface::TOOLCHAIN_CODES.len(),
        "codes are unique"
    );
}

/// Contract: each shell that the surface accepts gets a script that offers
/// exactly the visible surface. The snapshots were reviewed against the table.
/// Catches a shell added to the surface without a generator (the dispatch would
/// hit SR9001), and hidden commands that leak into completions.
#[test]
fn completion_scripts() {
    // Every shell the surface accepts has a script.
    let shells = SURFACE
        .commands
        .iter()
        .find(|command| command.name == "completions")
        .and_then(|command| command.args.first())
        .map(|arg| arg.values)
        .unwrap();
    assert!(!shells.is_empty());
    for &shell in shells {
        let output = sr(&["completions", shell]);
        assert_eq!(output.code, OK);
        snapshot(&format!("completions-{shell}"), &output.stdout);
        assert!(!output.stdout.contains("debug"), "hidden commands are not completed");
    }
}

/// Runs a required shell and reports its diagnostic if it rejects the script.
fn run_shell(command: &mut Process) -> std::process::Output {
    let result = command.output();
    let shell = command.get_program().to_string_lossy();
    let output = result.unwrap_or_else(|error| panic!("cannot run the required shell `{shell}`: {error}"));
    assert!(
        output.status.success(),
        "{shell}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// Contract: every Unix completion script is valid syntax for its shell, as
/// that shell's own parser decides. Catches generator bugs that produce a
/// script the shell rejects (unbalanced blocks, bad quoting).
#[cfg(unix)]
#[test]
fn completion_scripts_parse() {
    for (shell, flag) in [("bash", "-n"), ("zsh", "-n"), ("fish", "--no-execute")] {
        let script = sr(&["completions", shell]).stdout;
        run_shell(Process::new(shell).args([flag, "-c", &script]));
    }
}

/// Contract: the PowerShell completion script is valid PowerShell, as
/// PowerShell's own parser decides. Catches generator bugs that produce a
/// script `Register-ArgumentCompleter` would never load.
#[cfg(windows)]
#[test]
fn completion_script_parses_in_powershell() {
    let script = sr(&["completions", "powershell"]).stdout;
    let check = "$errors = $null; \
                 [System.Management.Automation.Language.Parser]::ParseInput(\
                 $env:SUBROSA_COMPLETION_SCRIPT, [ref]$null, [ref]$errors) | Out-Null; \
                 if ($errors.Count) { $errors | ForEach-Object { $_.ToString() }; exit 1 }";
    run_shell(Process::new("pwsh").env("SUBROSA_COMPLETION_SCRIPT", script).args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        check,
    ]));
}

/// Contract: the bash script, driven the way bash drives it, offers the
/// subcommands, argument values, option values, and options the surface
/// defines at each position. Catches a script that parses but completes
/// the wrong words.
#[cfg(unix)]
#[test]
fn bash_completion_offers_the_right_words() {
    let script = sr(&["completions", "bash"]).stdout;
    let complete = |line: &str| {
        let program = format!(
            "{script}\nCOMP_WORDS=('{}')\nCOMP_CWORD={}\n_sr\necho \"${{COMPREPLY[*]}}\"",
            line.replace(' ', "' '"),
            line.bytes().filter(|&byte| byte == b' ').count()
        );
        let output = run_shell(Process::new("bash").args(["-c", &program]));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    assert_eq!(complete("sr ex"), "export explain");
    assert_eq!(
        complete("sr completions ").split(' ').take(4).collect::<Vec<_>>(),
        ["bash", "zsh", "fish", "powershell"]
    );
    assert_eq!(complete("sr --format "), "human json");
    assert_eq!(complete("sr --format json completions z"), "zsh");
    assert_eq!(complete("sr --col"), "--color");
}

/// A visible command with a hidden subcommand, and a hidden `debug surface`
/// to dump the table.
static HIDING: Surface = Surface {
    commands: &[
        Command {
            name: "tool",
            summary: "A visible command",
            detail: "",
            group: Group::Help,
            hidden: false,
            options: &[],
            args: &[],
            subcommands: &[
                Command {
                    name: "run",
                    summary: "A visible subcommand",
                    detail: "",
                    group: Group::Help,
                    hidden: false,
                    options: &[],
                    args: &[],
                    subcommands: &[],
                },
                Command {
                    name: "secret",
                    summary: "A hidden subcommand",
                    detail: "",
                    group: Group::Help,
                    hidden: true,
                    options: &[],
                    args: &[],
                    subcommands: &[],
                },
            ],
        },
        Command {
            name: "debug",
            summary: "Hidden tools",
            detail: "",
            group: Group::Debug,
            hidden: true,
            options: &[],
            args: &[],
            subcommands: &[Command {
                name: "surface",
                summary: "Dump the table",
                detail: "",
                group: Group::Debug,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            }],
        },
    ],
    global_options: &[Opt {
        long: "format",
        short: None,
        value: Some("format"),
        values: &["human", "json"],
        repeatable: false,
        summary: "human or json",
    }],
    hidden_options: &[],
    env: &[],
    keys: &[],
    codes: &[],
    legacy: &[],
};

/// Every command `name` in a JSON record, at any depth, in document order.
fn command_names(json: &str) -> Vec<String> {
    let mut reader = crate::format::json::Reader::new(json.trim_end().as_bytes()).unwrap();
    let mut names = Vec::new();
    let mut name_key = false;
    while let Some(event) = reader.next_event().unwrap() {
        if name_key && let crate::format::json::Event::Str(name) = event {
            names.push(name.decode().into_owned());
        }
        name_key = matches!(event, crate::format::json::Event::Key(key) if key.is("name"));
    }
    names
}

/// Contract (`Command::hidden`): JSON help leaves out hidden commands at every
/// depth, as human help does. The surface dump still documents them. The
/// expected names come from `HIDING`, which has no arguments, so each `name` is
/// a command. Catches a filter on the top level only, and a filter on the dump
/// too.
#[test]
fn json_help_hides_hidden_commands_at_every_depth() {
    let run = |words: &[&str]| ran(&HIDING, words).stdout;
    assert_eq!(command_names(&run(&["--format", "json"])), ["tool", "run"]);
    assert_eq!(
        command_names(&run(&["debug", "surface"])),
        ["tool", "run", "secret", "debug", "surface"]
    );
}

/// Contract: no text in a human diagnostic can act on the terminal or on the
/// reading order. Control characters (C0 except the `\n` that notes and help
/// continue on, DEL, C1) and bidirectional overrides become U+FFFD. This
/// applies to the message, source name, snippet line, label, note, and help.
/// The `render` fuzz target checks that color adds only SGR codes.
/// Hand-derived: ESC, BEL, the C1 CSI U+009B, and RLO U+202E each show as
/// U+FFFD. Catches a field written without this filter, which let `sr
/// $'\e]0;PWNED\a'` change the window title.
#[test]
fn diagnostics_cannot_write_terminal_controls() {
    let bad = "\u{1b}]0;x\u{7}\u{9b}\u{202e}";
    let shown = "\u{fffd}]0;x\u{fffd}\u{fffd}\u{fffd}";
    let diagnostic = Diagnostic::error("SR1004", format!("m{bad}"))
        .with_source(format!("n{bad}"), format!("k = \"{bad}\"\n"))
        .label(0..1, format!("l{bad}"))
        .note(format!("o{bad}"))
        .help(format!("h{bad}"));
    let plain = render::human(&diagnostic, Style { color: false });
    assert_eq!(
        plain,
        format!(
            concat!(
                "error[SR1004]: m{shown}\n",
                " --> n{shown}:1:1\n",
                "  |\n",
                "1 | k = \"{shown}\"\n",
                "  | ^ l{shown}\n",
                "  |\n",
                "  = note: o{shown}\n",
                "  = help: h{shown}\n",
            ),
            shown = shown
        )
    );
}

/// Contract: `sr debug hash <file>` prints file-byte BLAKE3 beside its path. Unreadable files exit 1 with SR0012.
/// Catches hashing the argument instead of the file and a dropped read error. Oracle: the official BLAKE3 vector for
/// 1,025 pattern bytes.
#[test]
fn debug_hash_prints_the_content_digest() {
    let path = std::env::temp_dir().join(format!("sr-hash-{}", std::process::id()));
    fs::write(&path, (0..=250).cycle().take(1025).collect::<Vec<u8>>()).unwrap();
    let file = path.to_str().unwrap();
    let hashed = sr(&["debug", "hash", file]);
    fs::remove_file(&path).unwrap();
    assert_eq!(
        (hashed.code, hashed.stdout),
        (
            OK,
            format!("b3:d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444  {file}\n")
        )
    );
    let missing = sr(&["debug", "hash", file]);
    assert_eq!((missing.code, missing.stdout.as_str()), (FAILED, ""));
    assert!(
        missing.stderr.starts_with("error[SR0012]: cannot read"),
        "{}",
        missing.stderr
    );
}

/// Contract: a plan, its shards, and `sr ci verify` run one release of subrosa.
/// A shard and `sr ci verify` refuse an intact plan of another release with SR5036, before they read a project or a
/// record. Catches a shard or a check that reads the records of another release as its own. Oracle: a plan that the
/// writer of plans gives another release.
#[test]
fn a_plan_of_another_release_of_subrosa_is_sr5036() {
    let plan = crate::format::ci::Plan {
        subrosa: "0.0.0-other".to_owned(),
        shards: 1,
        head: format!("sha1:{}", "a".repeat(40)),
        overlay: crate::digest::B3::of(b""),
        toolchain: crate::digest::B3::of(b"rustc"),
        policy: vec!["fmt".to_owned()],
        obligations: vec![("fmt".to_owned(), true)],
        items: vec![crate::format::ci::Item {
            shard: 1,
            obligation: "fmt".to_owned(),
            weight: 1,
            context: None,
            unit: None,
        }],
    };
    let path = std::env::temp_dir().join(format!("sr-plan-{}", std::process::id()));
    fs::write(&path, plan.lines()).unwrap();
    let file = path.to_str().unwrap();
    let ran = [
        sr(&["ci", "verify", file]),
        sr(&["ci", "--partition", "1/1", "--plan-file", file]),
    ];
    fs::remove_file(&path).unwrap();
    let refused = format!(
        "error[SR5036]: the plan file `{file}` is of subrosa 0.0.0-other, and this is subrosa {}\n",
        crate::VERSION
    );
    for ran in ran {
        assert_eq!((ran.code, ran.stdout.as_str()), (FAILED, ""));
        assert!(ran.stderr.starts_with(&refused), "{}", ran.stderr);
    }
}

/// Contract: the colors of rustc (SGR, `ESC [ … m`) stay when stderr gets color, and go when it
/// does not. Dependency text is untrusted. Each other control becomes U+FFFD, including cursor moves, window titles
/// (OSC), bells, and bidirectional overrides. Catches a control sequence that reaches the terminal, and color that
/// leaks into a pipe. Oracle: ECMA-48, where SGR is the control sequence that ends in `m`.
#[test]
fn compiler_text_keeps_only_its_colors() {
    let text = "\u{1b}[1m\u{1b}[38;5;9merror\u{1b}[0m: x\u{1b}[2J\u{1b}]0;title\u{7}\u{202e}y\tz\n";
    let rest = "\u{fffd}[2J\u{fffd}]0;title\u{fffd}\u{fffd}y    z\n";
    let colored = format!("\u{1b}[1m\u{1b}[38;5;9merror\u{1b}[0m: x{rest}");
    assert_eq!(render::compiler(text, true), colored);
    assert_eq!(render::compiler(text, false), format!("error: x{rest}"));
}

/// Contract: human output holds a bounded part of its text. Past 64 KiB, the text that a
/// command holds goes to stderr after the results that stdout holds, so a run with thousands of diagnostics keeps a
/// bounded buffer, and each text still comes after each result before it. Catches a buffer that holds each diagnostic
/// of a command, a bound that is not 64 KiB, and a spill before the results. Oracle: by hand, each warning renders in
/// 48 bytes, so the text passes 65536 bytes at the 1366th one, which goes out with the 1365 before it. Between two
/// calls, subrosa holds at most 1365 warnings (65520 bytes). 3000 warnings spill twice and hold 268.
#[test]
fn thousands_of_human_diagnostics_keep_a_bounded_buffer() {
    /// Results that count their flushes.
    struct Results(usize);
    impl std::io::Write for Results {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0 += 1;
            Ok(())
        }
    }
    let (mut results, mut stderr, mut most) = (Results(0), String::new(), 0);
    for at in 0..3000 {
        let warning = Diagnostic::warning("SR5005", format!("action {at:04} built another tree"));
        report(&mut stderr, &mut results, &warning, Format::Human, PLAIN);
        most = most.max(stderr.len());
    }
    assert_eq!((results.0, most, stderr.len()), (2, 1365 * 48, 268 * 48));
}

/// Contract: `sr cargo <command> --help` asks subrosa for help, and each other command line after `sr cargo` goes to
/// the Cargo interface whole. The defect: the interface refused `--help` with SR0004, so the command gave no help.
#[test]
fn a_help_request_after_sr_cargo_goes_to_subrosa() {
    let words = |words: &[&str]| words.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    assert_eq!(super::cargo::selected(&words(&["cargo", "metadata", "--help"])), None);
    assert_eq!(
        super::cargo::selected(&words(&["cargo", "metadata", "--no-deps"])).as_deref(),
        Some(&words(&["metadata", "--no-deps"])[..])
    );
}
