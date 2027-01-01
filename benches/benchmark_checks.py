"""Pinned behavior checks. These run outside the client's measurement window."""

import json
import os
import re
import sys
import tomllib
import zipfile
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
EXE = ".exe" if os.name == "nt" else ""


class Incorrect(ValueError):
    """The products or workloads differ."""


def require(value, message):
    if not value:
        raise Incorrect(message)


def replace(file, before, after):
    source = file.read_text(encoding="utf-8")
    require(
        source.count(before) == 1, f"Expected one edit site for {before!r} in {file}"
    )
    file.write_text(source.replace(before, after), encoding="utf-8", newline="\n")


# The same pinned consumer runs against each tool's actual library. No second Cargo build can repair an output.
LIBRARIES = {
    "bevy": """
    use bevy::prelude::*;
    #[derive(Resource, Default)]
    struct Counter(u32);
    let mut app = App::new();
    app.init_resource::<Counter>().add_systems(Update, |mut n: ResMut<Counter>| n.0 += 3);
    for _ in 0..4 { app.update(); }
    println!("{}", app.world().resource::<Counter>().0);
    """,
    "tokio": """
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpStream, TcpListener}};
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let task = tokio::spawn(async move {
            TcpStream::connect(addr).await.unwrap().write_all(b"rust").await.unwrap()
        });
        let mut bytes = [0;4];
        socket.accept().await.unwrap().0.read_exact(&mut bytes).await.unwrap();
        task.await.unwrap();
        println!("{}", std::str::from_utf8(&bytes).unwrap());
    });
    """,
    "rscrypto": """
    for byte in rscrypto::hashes::crypto::Blake3::digest_const(b"abc") { print!("{byte:02x}"); }
    println!();
    """,
    "bun": """
    let mut output = vec![];
    bun_hpack::Encoder::new().block(&mut output).field(b":method", b"GET", bun_hpack::Indexing::Allowed);
    println!("{output:?}");
    """,
    "oxc": """
    use oxc::{allocator::Allocator, parser::Parser, span::SourceType, semantic::SemanticBuilder,
              transformer::{TransformOptions, Transformer}, codegen::Codegen};
    let arena = Allocator::default();
    let mut parsed = Parser::new(&arena, "const x: number = 7;", SourceType::ts()).parse();
    assert!(parsed.diagnostics.is_empty());
    let program = &mut parsed.program;
    let analysis = SemanticBuilder::new().build(program);
    assert!(analysis.diagnostics.is_empty());
    let options = TransformOptions::default();
    let result = Transformer::new(&arena, std::path::Path::new("in.ts"), &options)
        .build_with_scoping(analysis.semantic.into_scoping(), program);
    assert!(result.diagnostics.is_empty());
    println!("{}", Codegen::new().build(program).code.trim());
    let bad = Parser::new(&arena, "const =", SourceType::ts()).parse();
    assert!(!bad.diagnostics.is_empty());
    for diagnostic in bad.diagnostics { println!("{diagnostic}"); }
    """,
}
EXPECTED = {
    "bevy": "12",
    "tokio": "rust",
    "rscrypto": "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
    "bun": "[130]",
    "oxc": "const x = 7;",
}
EDITORS = {
    "zed": """
        let mut buffer = rope::Rope::from("red rose");
        buffer.replace(0..3, "blue");
        println!("{}", buffer.to_string());
    """,
    "helix": """
        use helix_core::{Rope, Selection, Transaction};
        let mut buffer = Rope::from("abc");
        let selection = Selection::point(2);
        let change = Transaction::change(&buffer, [(0, 1, Some("xy".into()))].into_iter());
        assert!(change.apply(&mut buffer));
        println!("{} {}", buffer, selection.map(change.changes()).primary().head);
    """,
}

# Tests use the upstream harness and their exact case names. The test edit changes a case in that harness.
TEST_FILES = {
    "ripgrep": "tests/feature.rs",
    "tokio": "tokio/tests/tcp_echo.rs",
    "zed": "crates/editor/src/editor_tests.rs",
    "bevy": "crates/bevy_app/src/app.rs",
    "uv": "crates/uv-pep440/src/version.rs",
    "oxc": "crates/oxc_parser/src/lib.rs",
    "helix": "helix-core/src/selection.rs",
    "rscrypto": "tests/blake3_official_vectors.rs",
    "bun": "src/hpack/tests/codec.rs",
    "hd-lang": "crates/hd_command/src/lib.rs",
}


def cases(project, edit=""):
    package, harness, case = project["test"]
    if case == "*":
        study = json.loads((ROOT / "benchmarks/bun/comparison.json").read_text())
        require(
            study["bun_revision"] == project["revision"],
            "Bun codec inventory has another revision",
        )
        names = [
            name for name, outcome in study["cargo_tests_original"] if outcome == "ok"
        ]
    else:
        names = [case]
    if edit:
        names[0] += "_" + edit
    return sorted((package, harness, name, "passed") for name in names)


def cargo_target(artifact):
    """Cargo can omit the package name when it equals the last directory of the source."""
    source, _, spec = artifact["package_id"].rpartition("#")
    package = spec.split("@")[0] if "@" in spec else unquote(source.rsplit("/", 1)[-1])
    target = artifact["target"]
    kind = target["kind"][0]
    if kind in ("rlib", "dylib", "staticlib", "cdylib", "proc-macro"):
        kind = "lib"
    return package, kind, target["name"]


def workspace_cases(sr, events, text):
    if sr:
        observed = [
            (
                r["package"],
                r["kind"],
                r["crate"],
                r["name"],
                r["outcome"],
            )
            for r in events
            if r.get("type") == "case"
        ]
        require(
            any(
                r.get("type") == "tests" and not r["filtered"] and not r["unstarted"]
                for r in events
            ),
            "Incomplete workspace test run",
        )
    else:
        # Join each libtest block to the exact artifact that Cargo reports on its Running line.
        owners = {}
        for r in events:
            if r.get("reason") != "compiler-artifact":
                continue
            identity = cargo_target(r)
            if identity[1] == "lib":
                owners[identity[2]] = identity
            if r["executable"] and r["profile"]["test"]:
                owners[Path(r["executable"]).name] = identity
        runs = re.findall(
            r"^ +(?:Running .*? \((.+)\)|Doc-tests (\S+))$", text, re.MULTILINE
        )
        blocks = re.split(r"^running \d+ tests?$", text, flags=re.MULTILINE)[1:]
        observed = []
        for (binary, doc), block in zip(runs, blocks, strict=True):
            key = Path(binary).name if binary else doc
            require(key in owners, f"Unidentified test harness {key}")
            cases = re.findall(
                r"^test (.+?) \.\.\. (ok|ignored)(?:, .*)?$", block, re.MULTILINE
            )
            total = re.search(
                r"^test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; .*?; 0 filtered out;",
                block,
                re.MULTILINE,
            )
            require(
                total and sum(map(int, total.groups())) == len(cases),
                f"Incomplete test inventory for {key}",
            )
            observed.extend(
                (
                    *owners[key],
                    name.removesuffix(" - should panic"),
                    "passed" if status == "ok" else "ignored",
                )
                for name, status in cases
            )
    require(
        observed and all(case[-1] in ("passed", "ignored") for case in observed),
        "Missing tests or unexpected workspace test outcome",
    )
    return sorted(observed)


def check_cases(project, sr, events, text, edit):
    package, harness, _ = project["test"]
    if sr:
        observed = [
            (
                r["package"],
                r["crate"],
                r["name"],
                r["outcome"],
            )
            for r in events
            if r.get("type") == "case" and r["outcome"] != "filtered"
        ]
    else:
        observed = [
            (package, harness, name, "passed" if status == "ok" else status)
            for name, status in re.findall(
                r"^test (\S+) \.\.\. (.+)$", text, re.MULTILINE
            )
        ]
    expected = cases(project, edit)
    require(sorted(observed) == expected, f"Expected {expected}, received {observed}")
    return expected


def prepare_probe(p, tree):
    name = p["project"]
    if name == "hd-lang":
        return
    # Both sides start with the same callable label. The deep patch can then change just one dependency.
    with (tree / p["deep"]).open("a", encoding="utf-8") as stream:
        stream.write(
            '\n/// The label of this build.\npub fn workload_label() -> &\'static str { "original" }\n'
        )
    if name in EDITORS:
        entry = "fn main() {" if name == "zed" else "fn main() -> Result<()> {"
        replace(
            tree / p["leaf"],
            entry,
            entry
            + """
    if std::env::var_os("SR_EDITOR_PROBE").is_some() {
        """
            + EDITORS[name]
            + """
        std::process::exit(0);
    }""",
        )


def apply(p, tree, phase, token):
    name = p["project"]
    if phase == "edit-test":
        case = cases(p)[0][2].split("::")[-1]
        needle = f"rgtest!({case}," if name == "ripgrep" else f"fn {case}("
        replace(
            tree / TEST_FILES[name], needle, needle.replace(case, case + "_" + token)
        )
        if name == "ripgrep":
            file = tree / TEST_FILES[name]
            body = (
                file.read_text(encoding="utf-8")
                .split("rgtest!(f1_sjis_" + token, 1)[1]
                .split("\n});", 1)[0]
            )
            require(
                body.count("foo") == 2, "The SJIS input and expected filename changed"
            )
            replace(file, body, body.replace("foo", token))
        return TEST_FILES[name]
    path = p["deep" if phase == "deep" else "leaf"]
    source = tree / path
    if phase in ("edit-check", "edit-clippy", "fix-check"):
        with source.open("a", encoding="utf-8") as stream:
            stream.write(
                f'\n#[deprecated(note = "{token}")]\nconst WORKLOAD: () = ();\nconst _: () = WORKLOAD;\n'
            )
    elif phase == "fail-check":
        with source.open("a", encoding="utf-8") as stream:
            stream.write(f'\ncompile_error!("{token}");\n')
    elif phase == "deep":
        if name == "hd-lang":
            call = "joined(src, toks, attached_above(src, toks, start, column))"
            replace(
                source,
                call,
                f'let mut doc = {call};\n    if !doc.is_empty() {{ doc.insert_str(0, "{token} "); }}\n    doc',
            )
        else:
            replace(
                source,
                'workload_label() -> &\'static str { "original" }',
                f'workload_label() -> &\'static str {{ "{token}" }}',
            )
    elif name == "hd-lang":
        replace(source, "error: {message}", f"error {token}: {{message}}")
    elif name == "ripgrep":
        replace(
            source,
            "lines = stats.matched_lines(),",
            f'lines = format_args!("{{}} {token} {{}}", stats.matched_lines(), grep::workload_label()),',
        )
    else:
        expr = f'format!("{token} {{}}", {p["dependency"]}::workload_label())'
        if name in LIBRARIES:
            with source.open("a", encoding="utf-8") as stream:
                stream.write(
                    f"\n/// The build label.\npub fn consumer_label() -> String {{ {expr} }}\n"
                )
        else:
            entry = {
                "helix": "fn main() -> Result<()> {",
                "zed": "fn main() {",
                "uv": "fn main() -> ExitCode {",
            }[name]
            replace(
                source,
                entry,
                entry
                + f"""
    if std::env::var_os("SR_BUILD_LABEL").is_some() {{
        println!("{{}}", {expr});
        std::process::exit(0);
    }}""",
            )
    return path


def check_label(observed, leaf, deep):
    expected = f"{leaf} {deep or 'original'}"
    require(
        observed == expected,
        f"Stale or foreign output. Expected {expected!r}, received {observed!r}",
    )


def product(root, name):
    products = [file for file in root.glob(name) if file.is_file()]
    require(len(products) == 1, f"Expected one {name} in {root}, got {products}")
    return products[0]


def library(p, root, tree, leaf, deep, scratch, rustc, run, events):
    name, crate = p["project"], p["product"]
    source = LIBRARIES[name]
    if leaf:
        source += f'println!("{{}}", {crate}::consumer_label());'
    (scratch / "check.rs").write_text("fn main() {" + source + "}", encoding="utf-8")
    # The two builders can keep libraries in separate directories and split metadata from the archive.
    outputs = [
        (event["target"]["name"], Path(file))
        for event in events
        if event.get("reason") == "compiler-artifact"
        for file in event["filenames"]
        if Path(file).suffix in (".rlib", ".rmeta", ".so", ".dylib", ".dll")
    ]
    args = ["--edition=2021", "check.rs"]
    if root.name == "release":
        manifest = tomllib.loads((tree / "Cargo.toml").read_text(encoding="utf-8"))
        release = manifest.get("profile", {}).get("release", {})
        if release.get("panic") == "abort":
            args.append("-Cpanic=abort")
        lto = release.get("lto")
        if lto in (True, "fat", "thin"):
            args.append("-Clto=" + ("thin" if lto == "thin" else "fat"))
    args.extend(
        f"-Ldependency={folder}"
        for folder in sorted({file.parent for _, file in outputs})
    )
    crates = [crate]
    if name in ("tokio", "rscrypto"):
        crates.append(p["dependency"])
    for package in crates:
        files = [
            file
            for target, file in outputs
            if target == package and file.suffix in (".rlib", ".rmeta")
        ]
        kinds = [file.suffix for file in files]
        require(
            kinds.count(".rlib") == 1 and kinds.count(".rmeta") <= 1,
            f"Invalid {package} outputs {files}",
        )
        for file in files:
            require(file.is_file(), f"Missing library file {file}")
            args += ["--extern", f"{package}={file}"]
    # A large dependency graph can exceed the Windows command line limit.
    require(
        all("\n" not in arg and "\r" not in arg for arg in args),
        "Line break in a compiler argument",
    )
    (scratch / "check.args").write_text("\n".join(args), encoding="utf-8", newline="\n")
    exe = scratch / ("check" + EXE)
    run([rustc, "@check.args", "-o", exe], scratch)
    lines = run([exe], scratch).splitlines()
    if leaf:
        check_label(lines.pop(), leaf, deep)
    require(lines and lines[0] == EXPECTED[name], f"Incorrect {name} result {lines}")
    return lines


def uv_install(binary, scratch, run):
    # A wheel with no build backend, registry, or network requirement.
    wheel = scratch / "local_probe-1.0-py3-none-any.whl"
    dist = "local_probe-1.0.dist-info/"
    files = {
        "local_probe.py": "answer = 42\n",
        dist + "METADATA": "Metadata-Version: 2.1\nName: local-probe\nVersion: 1.0\n",
        dist
        + "WHEEL": "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
    }
    files[dist + "RECORD"] = "".join(
        f"{path},,\n" for path in [*files, dist + "RECORD"]
    )
    with zipfile.ZipFile(wheel, "w") as archive:
        for path, text in files.items():
            archive.writestr(path, text)
    run(
        [
            binary,
            "--offline",
            "--no-cache",
            "pip",
            "install",
            "--no-index",
            "--target",
            "site",
            "--python",
            sys.executable,
            wheel,
        ],
        scratch,
    )
    output = run(
        [
            sys.executable,
            "-IS",
            "-c",
            "import sys,importlib.metadata as m\nsys.path.insert(0,'site')\nimport local_probe\n"
            "print(local_probe.answer,[(d.name,d.version) for d in m.distributions(path=['site'])])",
        ],
        scratch,
    )
    require(
        output.strip() == "42 [('local-probe', '1.0')]",
        f"Incorrect local installation {output}",
    )
    return output


def verify_build(p, root, tree, leaf, deep, scratch, rustc, run, events):
    name = p["project"]
    scratch.mkdir()
    if name in LIBRARIES:
        return library(p, root, tree, leaf, deep, scratch, rustc, run, events)
    binary = product(root, p["product"] + EXE)
    if name == "hd-lang":
        error = run([binary, "fix"], tree, expected=101, error=True).strip()
        prefix = "error" + (f" {leaf}" if leaf else "")
        require(
            error == f"{prefix}: `fix` is no command of hd; `hd help` lists them",
            f"Incorrect diagnostic {error}",
        )
        docs = scratch / "docs"
        docs.mkdir()
        run([binary, "doc", "--out", docs], tree / "examples/doctests")
        pages = {
            file.relative_to(docs): file.read_bytes()
            for file in docs.rglob("*")
            if file.is_file()
        }
        # Require the edited description in the summary and the body. An undo must restore both.
        for anchor, description in [
            ("slugify", "Turns a title into a URL slug: each space becomes a hyphen."),
            ("slug_len", "The length of a slug, which is a number, not text."),
        ]:
            text = (deep + " " if deep else "") + description
            for page in ["text.html", "text.md", "llms-full.txt"]:
                data = pages.get(Path(page), b"")
                if page == "text.html":
                    expected = (
                        f"<code>{anchor}</code></a>: {text}</li>",
                        f"<p>{text}</p>",
                    )
                else:
                    expected = (f"](#{anchor}): {text}\n", f"\n{text}\n")
                require(
                    all(data.count(part.encode()) == 1 for part in expected),
                    f"Missing or stale documentation for {anchor} in {page}",
                )
        return error, pages
    if name == "ripgrep":
        (scratch / "one.txt").write_bytes(b"needle\nother\n")
        args = [
            binary,
            "--no-config",
            "--color=never",
            "--with-filename",
            "--line-number",
            "--stats",
        ]
        output = run([*args, "needle", "one.txt"], scratch).splitlines()
        run([binary, "--no-config", "absent", "one.txt"], scratch, expected=1)
        require(
            output[:3] == ["one.txt:1:needle", "", "1 matches"]
            and output[4:8]
            == [
                "1 files contained matches",
                "1 files searched",
                "17 bytes printed",
                "13 bytes searched",
            ],
            f"Unexpected search output {output}",
        )
        if leaf:
            check_label(
                output[3].removeprefix("1 ").removesuffix(" matched lines"), leaf, deep
            )
        else:
            require(output[3] == "1 matched lines", "Incorrect matched line count")
        return output[:8]
    if leaf:
        check_label(
            run([binary], scratch, extra={"SR_BUILD_LABEL": "1"}).strip(), leaf, deep
        )
    if name == "uv":
        return uv_install(binary, scratch, run)
    text = run([binary], scratch, extra={"SR_EDITOR_PROBE": "1"}).strip()
    require(
        text == {"zed": "blue rose", "helix": "xybc 3"}[name],
        f"Incorrect editor state {text}",
    )
    return text
