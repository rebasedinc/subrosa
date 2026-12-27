use std::fmt::Write;

use super::{Pattern, expanded, takes};
use crate::vcs::tests::Scratch;

/// Each form of a line: a name, a place, a directory, a star, two and more stars, `?`, a class, a `\`, and `!`.
const PATTERNS: &[&str] = &[
    "secret.txt",
    "/secret.txt",
    "secret",
    "secret/",
    "/secret/",
    "a/secret",
    "/a/secret/",
    "/",
    "//",
    "!secret.txt",
    "!a/",
    "*",
    "/*",
    "*/",
    "/*/",
    "*.txt",
    "/*.txt",
    "a/*.txt",
    "a*",
    "*a*b*",
    "a/*/c",
    "*/secret.txt",
    "*/*",
    "/*/*/",
    "**",
    "/**",
    "**/",
    "/**/",
    "**/secret.txt",
    "**/a/b",
    "**/a/*.txt",
    "a/**",
    "a/**/",
    "a/**/c",
    "a/**/b/**/c",
    "**/**/c",
    "a/**/**",
    "**/b*/**/c*",
    "***",
    "***/secret.txt",
    "a/***/c",
    "a/**.txt",
    "a/b**",
    "**a/c",
    "?",
    "??",
    "?.txt",
    "a?b",
    "a/?/c",
    "[ab]",
    "[!ab]",
    "[^ab]",
    "a[/]b",
    "a[!x]b",
    "/[a-c]/b",
    "[]]",
    "[!]]",
    "[]-a]",
    "[a-]",
    "[-a]",
    "[--0]",
    "[a-c-e]",
    "[c-a]",
    "[\\]]",
    "[\\\\-^]",
    "[\\a-\\c]",
    "[[]",
    "[[:]",
    "[[:alpha]x]",
    "[[:digit:]-z]",
    "[![:alnum:]_]",
    "[[:upper:][:digit:]]",
    "\\#a",
    "\\!a",
    "\\*",
    "\\a\\b",
    "a\\?b",
    "a\\[b",
    "a\\{b,c\\}",
    "a ",
    "a\\ ",
    "a\\  ",
    "é",
    "?é",
    "[é]?",
    "caf*",
];

/// The lines of [`PATTERNS`] that match the directory of the list too. Git asks no pattern about it. Cargo does, so
/// `cargo package --list` leaves out each file with one of these lines in `exclude`.
const WHOLE: &[&str] = &["/", "//", "*/", "/*/", "**/", "/**/"];

/// Paths of files, with each name of [`PATTERNS`] at its place and at another one.
const PATHS: &[&str] = &[
    "secret.txt",
    "secret",
    "Secret",
    "secret.txt.old",
    "a",
    "b",
    "ab",
    "abc",
    "a.b",
    "a/secret.txt",
    "a/secret",
    "a/secret/key",
    "secret/key",
    "secret/a/key",
    "b/secret/key",
    "a/b",
    "a/c",
    "a/b/c",
    "a/x/c",
    "a/b/c/c",
    "a/x/y/c",
    "a/x/b/y/c",
    "a/bc/d.txt",
    "a/one.txt",
    "a/b/one.txt",
    "x/a/b",
    "x/a/b/c",
    "x/a/one.txt",
    "x/ba/c",
    "x/b1/y/c1",
    "ba/c",
    "a.txt",
    "ab.txt",
    ".txt",
    ".hidden",
    "a/.hidden",
    "axb",
    "a?b",
    "a[b",
    "a{b,c}",
    "a ",
    "#a",
    "!a",
    "*",
    "]x]",
    "dx]",
    "é",
    "aé",
    "café",
];

/// Contract: a pattern matches each path that Git matches with it, in its own place and below a directory that it takes.
/// Catches a pattern that protects a private file from Git and not from crates.io, or the reverse. Oracle: Git, which
/// reads each pattern as the only line of a `.gitignore`, and Cargo for [`WHOLE`].
#[test]
fn a_pattern_matches_the_paths_that_git_matches() {
    let classes = [
        "alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space", "upper", "xdigit",
    ];
    let patterns: Vec<_> = (PATTERNS.iter().map(|&pattern| pattern.to_owned()))
        .chain(classes.map(|class| format!("[[:{class}:]]")))
        .collect();
    // Each name of one ASCII character. A path of Windows holds no `\`.
    let names = (1..128_u8)
        .map(char::from)
        .filter(|name| !['/', '\\', '.'].contains(name));
    let paths: Vec<_> = (PATHS.iter().map(|&path| path.to_owned()))
        .chain(names.map(String::from))
        .collect();
    let git = Scratch::new();
    let root = git.0.join("work");
    let mut input = String::new();
    for (at, pattern) in patterns.iter().enumerate() {
        let dir = root.join(at.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".gitignore"), format!("{pattern}\n")).unwrap();
        for path in &paths {
            write!(input, "{at}/{path}\0").unwrap();
        }
    }
    git.run(&root, &["init", "-q"], b"");
    let answer = git.run(
        &root,
        &[
            "-c",
            "core.ignoreCase=false",
            "check-ignore",
            "-v",
            "-n",
            "-z",
            "--no-index",
            "--stdin",
        ],
        input.as_bytes(),
    );
    // The file of the pattern, its line, the pattern, and the path. The first three are empty for no match.
    let fields: Vec<_> = answer.split_terminator('\0').collect();
    assert_eq!(fields.len(), 4 * patterns.len() * paths.len());
    let asked = patterns
        .iter()
        .flat_map(|pattern| paths.iter().map(move |path| (pattern, path)));
    let mut wrong = Vec::new();
    for ((pattern, path), field) in asked.zip(fields.as_chunks::<4>().0) {
        let parsed = Pattern::parse(pattern).unwrap().unwrap();
        let expected = WHOLE.contains(&&**pattern) || !field[2].is_empty() && !field[2].starts_with('!');
        if (takes(&[parsed], path, false) == Some(true)) != expected {
            wrong.push((pattern, path, expected));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// Contract: the last pattern of a list that matches the file decides, or else the last one that matches the nearest
/// directory above it. More stars inside a name are one star. Catches `!` that brings back no file of an excluded
/// directory, a directory that wins over its file, and `**` of a longer name that takes a directory. Oracle: the rule
/// of `matched_path_or_any_parents` in the crate `ignore`, which Cargo and rustfmt use, and the page of `.gitignore`
/// for the stars, applied by hand.
#[test]
fn the_last_pattern_for_the_nearest_place_decides() {
    let says = |patterns: &[&str], path| {
        let patterns: Vec<_> = (patterns.iter())
            .map(|pattern| Pattern::parse(pattern).unwrap().unwrap())
            .collect();
        takes(&patterns, path, false)
    };
    let list = ["data/", "!data/public", "data/public/key", "!*.md"];
    assert_eq!(says(&list, "data/a"), Some(true));
    assert_eq!(says(&list, "data/public/a"), Some(false));
    assert_eq!(says(&list, "data/public/key"), Some(true));
    assert_eq!(says(&list, "data/a.md"), Some(false));
    assert_eq!(says(&list, "src/lib.rs"), None);
    assert_eq!(says(&["*/", "!/src"], "src/lib.rs"), Some(false));
    assert_eq!(says(&["*/", "!/src"], "build.rs"), Some(true));
    assert_eq!(says(&["foo**/bar"], "foox/bar"), Some(true));
    assert_eq!(says(&["foo**/bar"], "foox/y/bar"), None);
}

/// Contract ([`Pattern::parse`]): a line that names no path is no pattern, and a malformed line has a reason. Catches a
/// typing error in `exclude` that protects nothing and shows no message. Oracle: the page of `.gitignore`, by hand.
#[test]
fn a_line_that_can_match_no_path_is_no_pattern() {
    for line in [
        "", "  ", "#a", "!", "//a", "a//b", "a//", "./a", "../a", "a/../b", "a/.",
    ] {
        assert_eq!(Pattern::parse(line), Ok(None), "{line:?}");
    }
    let class = "a `[` has no `]`, or names no class of characters";
    let brace = "Git has no `{a,b}`: write one pattern for each name, or a `\\` before the character";
    for (line, reason) in [
        ("[ab", class),
        ("[]", class),
        ("[[:word:]]", class),
        ("a\\", "a `\\` ends it"),
        ("a\\/", "a `\\` ends it"),
        ("{a,b}", brace),
        ("a}", brace),
    ] {
        assert_eq!(Pattern::parse(line), Err(reason), "{line:?}");
    }
}

/// Contract ([`expanded`]): `{a,b}` of a Cargo project becomes one pattern for each name, in its place in the list.
/// Catches an import that loses a name, so its file reaches crates.io. Oracle: the syntax of the crate `globset`, which
/// Cargo uses, by hand.
#[test]
fn a_brace_is_one_pattern_for_each_name() {
    let texts = |line| expanded(line).map(|all| all.into_iter().map(|(text, _)| text).collect::<Vec<_>>().join(" "));
    for (text, all) in [
        ("src/*.rs", "src/*.rs"),
        ("{src,tests}/**/*", "src/**/* tests/**/*"),
        ("!doc/man{3,5,7}", "!doc/man3 !doc/man5 !doc/man7"),
        ("{a,b{c,d}}.{x,y}", "a.x a.y bc.x bc.y bd.x bd.y"),
        ("a{,.txt}", "a.txt"),
        ("a{}", "a"),
        ("a\\{b,c\\}[{]", "a\\{b,c\\}[{]"),
    ] {
        assert_eq!(texts(text).as_deref(), Ok(all), "{text}");
    }
    // A `/` between the braces would give each name another place.
    let reason = "a `{` has no `}`, or a `/` before it, or the line stands for more than 1,024 patterns";
    for text in ["a{b", "{a/b,c}", &"{a,b}".repeat(11)] {
        assert_eq!(texts(text), Err(reason), "{text}");
    }
}
