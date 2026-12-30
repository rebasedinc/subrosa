//! The variables of the shell in a build, against Cargo.

use std::{fs, process::Output};

use super::{Scratch, cargo, manifest, pinned, summary};

/// The source of a macro crate whose `emit!()` gives the text of the variable `name`, or `none`.
fn macro_of(name: &str) -> String {
    format!(
        "#[proc_macro]\npub fn emit(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \
         let input = std::env::var(\"{name}\").unwrap_or(\"none\".to_owned());\n    \
         proc_macro::TokenTree::from(proc_macro::Literal::string(&input)).into()\n}}\n"
    )
}

/// The Cargo manifest of the package `name`.
fn package(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2024\"\n")
}

/// The standard output of the passed command `ran` in one line.
fn printed(ran: &Output) -> String {
    assert_eq!(ran.status.code(), Some(0), "{}", String::from_utf8_lossy(&ran.stderr));
    String::from_utf8_lossy(&ran.stdout).trim_end().to_owned()
}

/// Contract: a build script, a program that it starts, a proc macro, `env!` and `option_env!` each get the variable of
/// the shell that they ask for, as with Cargo, and so does `sr doc`. Each name is an input, also when it is unset. A
/// variable that no code asks for changes nothing. Catches a program that differs from that of Cargo, an error for a
/// variable that the shell sets, a program or a page that keeps an old value, and a build that runs again for nothing.
/// Oracle: the program that Cargo builds with the same shell in an empty target directory.
#[test]
fn each_code_gets_the_variable_that_it_asks_for_as_with_cargo() {
    let scratch = Scratch::new("shell-variables");
    let script = "fn main() {\n    let read = |name: &str| std::env::var(name).unwrap_or(\"none\".to_owned());\n    \
                  if std::env::args().len() > 1 {\n        return print!(\"{}\", read(\"CHILD_INPUT\"));\n    }\n    \
                  let child = std::process::Command::new(std::env::current_exe().unwrap()).arg(\"child\").output().unwrap();\n    \
                  let child = String::from_utf8(child.stdout).unwrap();\n    \
                  println!(\"cargo::rustc-env=SCRIPT={} {} {child}\", std::env::var(\"NEEDED\").unwrap(), read(\"SCRIPT_INPUT\"));\n}\n";
    let library = "#![doc = kit::emit!()]\n#![doc = env!(\"NEEDED\")]\n\
                   pub const INPUT: Option<&str> = option_env!(\"CRATE_INPUT\");\n";
    let program = "fn main() {\n    let input = app::INPUT.unwrap_or(\"none\");\n    \
                   println!(\"{} {} {} {input}\", env!(\"SCRIPT\"), kit::emit!(), env!(\"NEEDED\"));\n}\n";
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"kit\"]\nresolver = \"3\"\n".to_owned(),
        ),
        (
            "rust-toolchain.toml",
            format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
        ),
        (
            "app/Cargo.toml",
            package("app") + "[dependencies]\nkit = { path = \"../kit\" }\n",
        ),
        ("app/build.rs", script.to_owned()),
        ("app/src/lib.rs", library.to_owned()),
        ("app/src/main.rs", program.to_owned()),
        ("kit/Cargo.toml", package("kit") + "[lib]\nproc-macro = true\n"),
        ("kit/src/lib.rs", macro_of("MACRO_INPUT")),
    ] {
        scratch.write(&format!("ws/{path}"), &text);
    }
    let ws = scratch.0.join("ws");
    let sr = |args: &[&str], shell: &[(&str, &str)]| {
        let mut command = scratch.command(args);
        command.current_dir(&ws).envs(shell.iter().copied()).output().unwrap()
    };
    let first = [
        ("NEEDED", "n1"),
        ("SCRIPT_INPUT", "s1"),
        ("CHILD_INPUT", "c1"),
        ("MACRO_INPUT", "m1"),
        ("CRATE_INPUT", "o1"),
    ];
    let other = [
        ("NEEDED", "n2"),
        ("SCRIPT_INPUT", "s2"),
        ("CHILD_INPUT", "c2"),
        ("MACRO_INPUT", "m2"),
        ("CRATE_INPUT", "o2"),
    ];
    for (turn, shell) in [&first[..], &other[..], &first[..1]].into_iter().enumerate() {
        let target = scratch.0.join(format!("cargo-{turn}"));
        let mut cargo = cargo::consumer(&ws, &scratch.0.join("cargo-home"));
        cargo.args(["run", "--offline", "--target-dir"]).arg(&target);
        let oracle = printed(&cargo.envs(shell.iter().copied()).output().unwrap());
        let ran = sr(&["run"], shell);
        assert_eq!(printed(&ran), oracle, "{shell:?}");
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(!said.contains("error") && !said.contains("SR5086"), "{said}");
        let documented = sr(&["doc", "-p", "app"], shell);
        let said = String::from_utf8_lossy(&documented.stderr);
        let page = said.split("Generated `").nth(1).and_then(|rest| rest.split('`').next());
        let page = fs::read_to_string(ws.join(page.expect(&said))).unwrap();
        let read = |name: &str| {
            shell
                .iter()
                .find(|(known, _)| *known == name)
                .map_or("none", |(_, value)| value)
        };
        assert!(
            page.contains(&format!("<p>{}\n{}</p>", read("MACRO_INPUT"), read("NEEDED"))),
            "{shell:?} {page}"
        );
    }
    // The first values again, with a variable that no code asks for.
    let back = sr(&["run"], &[&first[..], &[("UNRELATED", "1")]].concat());
    assert_eq!(printed(&back), "n1 s1 c1 m1 n1 o1");
    assert!(
        summary(&back).starts_with("profile=dev · 0 compiled, "),
        "{}",
        summary(&back)
    );
}

/// Contract: the run of a build script ends when a program of it asks for a variable of the shell that it lacks, and starts
/// again with it. A script that ran for one second then finds each other name in one more run. Catches a first build that
/// repeats the whole work of a script, such as each file of a C library when the shell sets `CFLAGS`, and one that repeats
/// it for each late question. Oracle: the steps of the script, by hand.
#[test]
fn a_script_that_lacks_a_variable_ends_at_its_question() {
    let scratch = Scratch::new("shell-early-end");
    let steps = scratch.0.join("steps");
    let script = format!(
        "use std::io::Write;\nfn main() {{\n    let ask = |name: &str| std::env::var(name).unwrap_or(\"none\".to_owned());\n    \
         if std::env::args().len() > 1 {{\n        return print!(\"{{}}\", ask(\"CHILD_INPUT\"));\n    }}\n    \
         let step = |text: &str| {{\n        \
         let mut steps = std::fs::OpenOptions::new().create(true).append(true).open({steps:?}).unwrap();\n        \
         write!(steps, \"{{text}} \").unwrap();\n    }};\n    step(\"start\");\n    \
         std::thread::sleep(std::time::Duration::from_millis(1100));\n    \
         let child = std::process::Command::new(std::env::current_exe().unwrap()).arg(\"child\").output().unwrap();\n    \
         assert!(child.status.success());\n    step(&String::from_utf8(child.stdout).unwrap());\n    \
         step(&ask(\"FIRST_LATE\"));\n    step(&ask(\"SECOND_LATE\"));\n}}\n"
    );
    scratch.write("ws/subrosa.toml", &manifest(&["app"], ""));
    scratch.write("ws/app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("ws/app/build.rs", &script);
    scratch.write("ws/app/src/main.rs", "fn main() {}\n");
    let mut command = scratch.command(&["build"]);
    command.current_dir(scratch.0.join("ws"));
    let shell = [("CHILD_INPUT", "c1"), ("FIRST_LATE", "l1"), ("SECOND_LATE", "l2")];
    assert_eq!(printed(&command.envs(shell).output().unwrap()), "");
    assert_eq!(
        fs::read_to_string(&steps).unwrap(),
        "start start c1 none none start c1 l1 l2 "
    );
}

/// Contract: a library that a build script loads is a tool, as a program that it starts is. So its question for a variable
/// of the session starts no script again, and another value of the shell keeps the result. Catches a script with `bindgen`
/// that runs two times in each first build, and again in each other directory: libclang asks for `PWD`. Oracle: the steps
/// of the script, by hand.
#[test]
#[cfg(unix)]
fn a_library_that_a_script_loads_asks_as_a_tool() {
    let scratch = Scratch::new("shell-library");
    let steps = scratch.0.join("steps");
    let script = format!(
        r#"use std::{{env, ffi::{{CString, c_char, c_int, c_void}}, io::Write}};
unsafe extern "C" {{
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
}}
fn main() {{
    let library = CString::new(env::var("CARGO_CDYLIB_FILE_KIT").unwrap()).unwrap();
    let asked = unsafe {{
        let ask = dlsym(dlopen(library.as_ptr(), 2), c"ask".as_ptr());
        assert!(!ask.is_null());
        std::mem::transmute::<*mut c_void, extern "C" fn() -> bool>(ask)()
    }};
    let mut steps = std::fs::OpenOptions::new().create(true).append(true).open({steps:?}).unwrap();
    write!(steps, "{{asked}} ").unwrap();
}}
"#
    );
    scratch.write("ws/subrosa.toml", &manifest(&["app", "kit"], ""));
    let kit = "[package]\nname = \"kit\"\n\n[crates.kit]\nkind = \"cdylib\"\n";
    scratch.write("ws/kit/subrosa.toml", kit);
    let library = "#[unsafe(no_mangle)]\nextern \"C\" fn ask() -> bool {\n    std::env::var_os(\"PWD\").is_some()\n}\n";
    scratch.write("ws/kit/src/lib.rs", library);
    let app = "[package]\nname = \"app\"\n\n[build-deps]\nkit = { artifact = \"cdylib\" }\n";
    scratch.write("ws/app/subrosa.toml", app);
    scratch.write("ws/app/build.rs", &script);
    scratch.write("ws/app/src/main.rs", "fn main() {}\n");
    for shell in ["/one", "/other"] {
        let mut command = scratch.command(&["build"]);
        command.current_dir(scratch.0.join("ws")).env("PWD", shell);
        assert_eq!(printed(&command.output().unwrap()), "");
        assert_eq!(fs::read_to_string(&steps).unwrap(), "false ", "{shell}");
    }
}

/// A linked tool such as libclang must not restart a script for `PWD`. The same script still gets its own requests
/// through dynamic std. Catches a library treated as the script, or a script treated as a library.
#[test]
#[cfg(unix)]
fn a_linked_tool_and_its_script_have_separate_session_requests() {
    let scratch = Scratch::new("shell-linked");
    scratch.write("ws/subrosa.toml", &manifest(&["app", "kit"], ""));
    scratch.write(
        "ws/kit/subrosa.toml",
        "[package]\nname = \"kit\"\n\n[crates.kit]\nkind = \"lib\"\ncrate-type = [\"dylib\"]\n",
    );
    scratch.write(
        "ws/kit/src/lib.rs",
        r#"use std::ffi::{c_char, CStr};
unsafe extern "C" { fn getenv(name: *const c_char) -> *const c_char; }
pub fn asks(name: &CStr) -> bool { !unsafe { getenv(name.as_ptr()) }.is_null() }
"#,
    );
    scratch.write(
        "ws/app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[build-deps]\nkit = {}\n",
    );
    scratch.write(
        "ws/app/src/main.rs",
        "fn main() { println!(\"{}\", env!(\"HERE\")); }\n",
    );
    scratch.write(
        "ws/app/build.rs",
        "fn main() { println!(\"cargo::rustc-env=HERE={}\", kit::asks(c\"PWD\")); }\n",
    );
    let run = |pwd: &str| {
        let mut command = scratch.command(&["run", "-p", "app"]);
        command
            .current_dir(scratch.0.join("ws"))
            .env("PWD", pwd)
            .env("OLDPWD", "/old");
        printed(&command.output().unwrap())
    };
    assert_eq!(run("/one"), "false");
    scratch.write(
        "ws/app/build.rs",
        r#"fn main() {
    assert!(!kit::asks(c"OLDPWD"));
    println!("cargo::rustc-env=HERE={}", std::env::var("PWD").unwrap());
}
"#,
    );
    assert_eq!(run("/one"), "/one");
    assert_eq!(run("/two"), "/two");
}

/// Contract: a library of macOS that asks for a variable of its own in the process of a build script starts no script
/// again, and another value keeps the result. Each `fork` asks for `XPC_SERVICE_NAME`. Catches a script with `cc` that
/// compiles its whole C library two times in a first build, and again for an editor, which has another value. Oracle: the
/// steps of the script, by hand.
#[test]
#[cfg(target_os = "macos")]
fn a_library_of_macos_asks_for_itself() {
    let scratch = Scratch::new("shell-fork");
    let steps = scratch.0.join("steps");
    let script = format!(
        r#"use std::{{env, io::Write, os::unix::process::CommandExt, process::Command}};
fn main() {{
    if env::args().len() > 1 {{
        return;
    }}
    let mut child = Command::new(env::current_exe().unwrap());
    // The closure makes std call `fork`.
    unsafe {{ child.pre_exec(|| Ok(())) }};
    assert!(child.arg("child").status().unwrap().success());
    let mut steps = std::fs::OpenOptions::new().create(true).append(true).open({steps:?}).unwrap();
    write!(steps, "run ").unwrap();
}}
"#
    );
    scratch.write("ws/subrosa.toml", &manifest(&["app"], ""));
    scratch.write("ws/app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("ws/app/build.rs", &script);
    scratch.write("ws/app/src/main.rs", "fn main() {}\n");
    for value in ["0", "application.editor.1"] {
        let mut command = scratch.command(&["build"]);
        command.current_dir(scratch.0.join("ws")).env("XPC_SERVICE_NAME", value);
        assert_eq!(printed(&command.output().unwrap()), "");
        assert_eq!(fs::read_to_string(&steps).unwrap(), "run ", "{value}");
    }
}

/// Contract: the code of a dependency gets no credential of the shell, also when its script declares the name, and no
/// macro gets one. SR5086 names the package and the variable in each build, also in one that starts nothing, and never
/// the value. The script and `env!` of a member get it, and `--set` gives it to each one for one run. Catches a package
/// of another author that reads a token, and a warning that only the first build gives. Oracle: by hand, the length of
/// the value for each code that gets it, and the packages whose code asks for it.
#[test]
fn only_a_member_gets_a_credential_of_the_shell() {
    let scratch = Scratch::new("shell-credential");
    let value = "a-token-of-the-shell";
    let script = "fn main() {\n    println!(\"cargo::rerun-if-env-changed=API_TOKEN\");\n    \
                  println!(\"cargo::rustc-env=GOT={}\", std::env::var(\"API_TOKEN\").map_or(0, |value| value.len()));\n}\n";
    scratch.write("dep/Cargo.toml", &package("dep"));
    scratch.write("dep/build.rs", script);
    scratch.write("dep/src/lib.rs", "pub const GOT: &str = env!(\"GOT\");\n");
    let kind = "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"proc-macro\"\n";
    scratch.write("ws/util/subrosa.toml", kind);
    scratch.write("ws/util/src/lib.rs", &macro_of("API_TOKEN"));
    let deps = "[deps]\nutil = true\ndep = { path = \"../../dep\" }\n";
    scratch.write("ws/app/subrosa.toml", &format!("[package]\nname = \"app\"\n\n{deps}"));
    scratch.write("ws/app/build.rs", script);
    scratch.write("ws/app/src/lib.rs", "pub const MACRO: usize = util::emit!().len();\n");
    let program = "const OWN: usize = match option_env!(\"API_TOKEN\") { Some(value) => value.len(), None => 0 };\n\
                   fn main() {\n    println!(\"{} {} {OWN} {}\", dep::GOT, env!(\"GOT\"), app::MACRO);\n}\n";
    scratch.write("ws/app/src/main.rs", program);
    scratch.write("ws/subrosa.toml", &manifest(&["app", "util"], ""));
    // What the program prints, the head of each warning, and whether the build started nothing.
    let run = |args: &[&str], shell: &[(&str, &str)]| {
        let mut command = scratch.command(&[args, &["run"]].concat());
        command.current_dir(scratch.0.join("ws"));
        let ran = command.envs(shell.iter().copied()).output().unwrap();
        let said = String::from_utf8_lossy(&ran.stderr).into_owned();
        assert!(!said.contains(value), "{said}");
        let warnings: Vec<String> = (said.lines())
            .filter_map(|line| Some(line.split_once("warning[SR5086]: ")?.1.to_owned()))
            .collect();
        let still = summary(&ran).contains(" 0 compiled, ");
        (printed(&ran), warnings, still)
    };
    let named =
        |package: &str| format!("`{package}` asks for the credential `API_TOKEN` of the shell and gets no value");
    let warnings = vec![named("app"), named("dep")];
    // The macro gives `none`, which has 4 letters.
    let shell = [("API_TOKEN", value)];
    assert_eq!(run(&[], &shell), ("0 20 20 4".to_owned(), warnings.clone(), false));
    assert_eq!(run(&[], &shell), ("0 20 20 4".to_owned(), warnings, true));
    assert_eq!(run(&[], &[]), ("0 0 0 4".to_owned(), Vec::new(), false));
    let permit = ["--set", &format!("env.API_TOKEN=\"{value}\"")];
    assert_eq!(run(&permit, &[]), ("20 20 20 20".to_owned(), Vec::new(), false));
}

/// Contract: another worktree takes the result of a crate that reads a variable of the shell, for the same value only.
/// Catches a record that names its worktree, and one that leaves the variable out. Oracle: the values, by hand.
#[test]
fn another_worktree_takes_a_result_for_the_same_shell() {
    let scratch = Scratch::new("shell-worktrees");
    let program = "fn main() {\n    println!(\"{} {}\", env!(\"NEEDED\"), option_env!(\"CRATE_INPUT\").unwrap_or(\"none\"));\n}\n";
    for tree in ["one", "two"] {
        scratch.write(&format!("{tree}/subrosa.toml"), &manifest(&["app"], ""));
        scratch.write(&format!("{tree}/app/subrosa.toml"), "[package]\nname = \"app\"\n");
        scratch.write(&format!("{tree}/app/src/main.rs"), program);
    }
    let run = |tree: &str, input: &str| {
        let mut command = scratch.command(&["run"]);
        command
            .current_dir(scratch.0.join(tree))
            .env("NEEDED", "n1")
            .env("CRATE_INPUT", input);
        let ran = command.output().unwrap();
        (printed(&ran), summary(&ran).contains(" 0 compiled, "))
    };
    assert_eq!(run("one", "o1"), ("n1 o1".to_owned(), false));
    assert_eq!(run("two", "o1"), ("n1 o1".to_owned(), true));
    assert_eq!(run("two", "o2"), ("n1 o2".to_owned(), false));
}

/// Contract: a build script gets the variables that keep the time of its run out of its archives and of its C code. Each
/// script gets `ZERO_AR_DATE`. The script of a dependency also gets `SOURCE_DATE_EPOCH`. That of a member gets none,
/// because a program can show its users when it was built. The root `[env]` and the shell can set another date. Catches a
/// library that differs in each build of one source, a member that shows the date of 1980, and a date of a packager that
/// does not reach each script. Oracle: 1980-01-01 00:00 UTC, the first date of a ZIP archive: 3,652 days of 86,400 s.
#[test]
fn a_script_gets_the_variables_that_keep_the_time_out_of_its_output() {
    let scratch = Scratch::new("script-times");
    let script = "fn main() {\n    let read = |name| std::env::var(name).unwrap_or(\"none\".to_owned());\n    \
                  println!(\"cargo::rustc-env=TIMES={} {}\", read(\"ZERO_AR_DATE\"), read(\"SOURCE_DATE_EPOCH\"));\n}\n";
    scratch.write("dep/Cargo.toml", &package("dep"));
    scratch.write("dep/build.rs", script);
    scratch.write("dep/src/lib.rs", "pub const TIMES: &str = env!(\"TIMES\");\n");
    let deps = "[deps]\ndep = { path = \"../../dep\" }\n";
    scratch.write("ws/app/subrosa.toml", &format!("[package]\nname = \"app\"\n\n{deps}"));
    scratch.write("ws/app/build.rs", script);
    let program = "fn main() {\n    println!(\"{}, {}\", dep::TIMES, env!(\"TIMES\"));\n}\n";
    scratch.write("ws/app/src/main.rs", program);
    let run = |entries: &str, shell: &[(&str, &str)]| {
        scratch.write("ws/subrosa.toml", &manifest(&["app"], entries));
        let mut command = scratch.command(&["run"]);
        command.current_dir(scratch.0.join("ws")).envs(shell.iter().copied());
        printed(&command.output().unwrap())
    };
    let shell = [("SOURCE_DATE_EPOCH", "7")];
    assert_eq!(run("", &[]), "1 315532800, 1 none");
    assert_eq!(run("", &shell), "1 7, 1 7");
    assert_eq!(run("\n[env]\nSOURCE_DATE_EPOCH = \"8\"\n", &shell), "1 8, 1 8");
}
