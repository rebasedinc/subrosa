use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use super::{Tracer, read};
use crate::{format::trace, model::hash::FastSet, store::Purity, sys::rt};

/// A record by hand in the form of the tracer: the header of the process `process`, then a frame for each event.
fn record(process: (u32, u64), events: &[Vec<u8>]) -> Vec<u8> {
    let frames: Vec<u8> = (events.iter()).flat_map(|event| trace::frame(event).unwrap()).collect();
    [&trace::header(trace::HEADER + frames.len(), 0, process)[..], &frames].concat()
}

/// The event of a socket `tag` of the socket `socket`, with the numbers `numbers`, each in 8 bytes.
fn socket(tag: &[u8], socket: u64, numbers: &[u64]) -> Vec<u8> {
    let numbers = numbers.iter().flat_map(|number| number.to_le_bytes());
    tag.iter().copied().chain(socket.to_le_bytes()).chain(numbers).collect()
}

/// The event `tag` of the socket `fd` at `time`, from `local` to `remote`, with each address in the form of the table of
/// `src/format/trace.rs`.
fn joined(tag: &[u8], fd: u64, time: u64, (local, remote): (SocketAddr, SocketAddr)) -> Vec<u8> {
    let address = |address: SocketAddr| -> Vec<u8> {
        let port = address.port().to_le_bytes();
        match address {
            SocketAddr::V4(v4) => [&[4][..], &port, &v4.ip().octets()].concat(),
            SocketAddr::V6(v6) => [&[6][..], &port, &v6.ip().octets(), &v6.scope_id().to_le_bytes()].concat(),
        }
    };
    [socket(tag, fd, &[time]), address(local), address(remote)].concat()
}

/// Contract: the path of an observed name has the form that a listing gives each entry, so the engine, which keys a
/// path by its bytes, holds one node for a file. Each leading `..` of a name removes a directory of the root, and an
/// absolute name is its own path. Catches a path that keeps the `/` of the name on Windows, or a `..`, which gives one
/// directory two nodes. Oracle: the join of each part, by hand.
#[cfg(windows)]
#[test]
fn the_path_of_an_observed_name_has_the_separator_of_the_host() {
    let root = Path::new(r"C:\root");
    let paths = ["util/src/lib.rs", "../shared/f", r"D:\other\f"].map(|name| super::path(root, name.as_ref()));
    assert_eq!(
        paths.map(PathBuf::into_os_string),
        [r"C:\root\util\src\lib.rs", r"C:\shared\f", r"D:\other\f"].map(std::ffi::OsString::from)
    );
}

/// The trace of the run in `scope` whose records are `records`, each by its token, as `read` gives it. With `sdk`,
/// the tracer keys the SDK of macOS ([`Tracer::sdk`]). The packages of the lock are below `/store/`.
fn traced(records: &[(&str, Vec<u8>)], sdk: bool, scope: super::Scope<'_>) -> super::Trace {
    let dir = crate::scratch::Scratch::new("trace-sockets").unwrap();
    for (token, bytes) in records {
        fs::write(dir.join(format!("r-{token}")), bytes).unwrap();
    }
    let prefix = dir.join("r-");
    rt::Runtime::new().unwrap().run(async |context| {
        let tracer = Tracer {
            library: PathBuf::new(),
            prefixes: "/store/\n".to_owned(),
            runs: String::new(),
            embedded: Vec::new(),
            entered: None,
            sdk,
            path: FastSet::default(),
            programs: FastSet::default(),
            budget: context.buffers().clone(),
        };
        read(
            &tracer,
            &prefix,
            (Path::new(&*dir), None),
            &[],
            (None, None, None),
            (0, scope),
        )
    })
}

/// Checks an editor action whose first process wrote `bytes`, or no record.
fn draft(dir: &Path, bytes: Option<&[u8]>) -> Option<crate::diagnostic::Diagnostic> {
    if let Some(bytes) = bytes {
        fs::write(dir.join("r-0"), bytes).unwrap();
    }
    let mut refused = None;
    rt::Runtime::new().unwrap().run(async |context| {
        let tracer = Tracer {
            library: PathBuf::new(),
            prefixes: String::new(),
            runs: String::new(),
            embedded: Vec::new(),
            entered: None,
            sdk: false,
            path: FastSet::default(),
            programs: FastSet::default(),
            budget: context.buffers().clone(),
        };
        let view = crate::engine::inputs::Candidate {
            saved: dir.join("saved"),
            edits: vec![PathBuf::from("source.rs")],
            rename: None,
            document: Some((dir.join("draft"), PathBuf::from("source.rs"))),
            original: None,
            linked: None,
            #[cfg(windows)]
            sources: crate::sys::fs::DraftSources::default(),
        };
        read(
            &tracer,
            &dir.join("r-"),
            (dir, None),
            &[],
            (None, None, None),
            (
                0,
                super::Scope::Candidate(
                    &view,
                    (&[], &[]),
                    &mut refused,
                    (false, None),
                    #[cfg(windows)]
                    None,
                ),
            ),
        );
    });
    refused
}

/// A generator can read the saved manifest and the generated manifest. Its trace must retain both inputs.
/// The fixture needs both `Served` and `Content` lookups for the same logical path. Deduplicating by path loses
/// one input. The generator starts no program. On Windows its trace still holds the files of the compatibility check.
/// It leaves out the database that Windows merges from them, which a run reads only on a miss of the shim cache.
#[test]
fn a_saved_manifest_and_its_generated_file_are_distinct_inputs() {
    let dir = crate::scratch::Scratch::new("trace-cargo-files").unwrap();
    let root = dir.join("workspace");
    let store = dir.join("store");
    let served = store.join("views-v1/0123456789abcdef0123456789abcdef/cargo");
    let logical = "a%p/Cargo.toml";
    let saved = root.join(logical);
    let generated = served.join("a%25p%2FCargo.toml");
    fs::create_dir_all(saved.parent().unwrap()).unwrap();
    fs::create_dir_all(&served).unwrap();
    fs::write(&saved, "saved").unwrap();
    fs::write(&generated, "generated").unwrap();
    let opened = |path: &Path| [b"R".as_slice(), &crate::sys::fs::slashed_bytes(path), b"\0"].concat();
    let head = b"H0\0rustc\0".to_vec();
    for both in [false, true] {
        let mut events = vec![head.clone(), opened(&generated)];
        if both {
            events.push(opened(&saved));
        }
        if let Some(system) = std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
            let merged = Path::new(&system).join(r"apppatch\01DA54B25CE0D000.sysmain.sdb");
            events.push(opened(&merged));
        }
        events.push(b"Z".to_vec());
        fs::write(dir.join("r-0"), record((7, 9), &events)).unwrap();
        let trace = rt::Runtime::new().unwrap().run(async |context| {
            let tracer = Tracer {
                library: PathBuf::new(),
                prefixes: format!("{}/", crate::sys::fs::slashed(&store)),
                runs: String::new(),
                embedded: Vec::new(),
                entered: None,
                sdk: false,
                path: FastSet::default(),
                programs: FastSet::default(),
                budget: context.buffers().clone(),
            };
            read(
                &tracer,
                &dir.join("r-"),
                (&root, None),
                std::slice::from_ref(&saved),
                (None, None, Some(&served)),
                (0, super::Scope::Action((&[], Path::new("/none"), None))),
            )
        });
        let mut expected = vec![(logical.into(), crate::store::Look::Served)];
        if both {
            expected.push((logical.into(), crate::store::Look::Content));
        }
        if cfg!(windows) {
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            for file in [
                r"System32\apphelp.dll",
                r"AppPatch\sysmain.sdb",
                r"AppPatch\MergeSdbFilesSource\sysMerge.sdb",
            ] {
                expected.push((system.join(file).into(), crate::store::Look::Content));
            }
        }
        expected.sort();
        assert_eq!(trace.paths, expected);
        assert_eq!(trace.purity, Purity::Tracked);
    }
}

/// A draft needs every observed input before it can release diagnostics. A missing or interrupted trace loses those inputs.
/// The fixture supplies a missing trace and a trace with no footer. Both must refuse a verdict.
#[test]
fn an_editor_draft_requires_a_complete_trace() {
    let dir = crate::scratch::Scratch::new("draft-trace").unwrap();
    let head = b"H0\0rustc\0".to_vec();
    // The compiler received error 2 from GetFileInformationByHandle on its private document.
    let mut metadata = vec![b'v', 12, 4, 2, 0, 0, 0];
    metadata.extend_from_slice(dir.join("draft/source.rs").to_str().unwrap().as_bytes());
    metadata.push(0);
    let complete = record((7, 9), &[head.clone(), metadata, b"Z".to_vec()]);
    let cut = record((7, 9), std::slice::from_ref(&head));
    // The receipt names a private file. This draft captured no matching source handle.
    let mut receipt = vec![b'r'];
    receipt.extend_from_slice(&7u64.to_le_bytes());
    receipt.extend_from_slice(&[2; 16]);
    receipt.extend_from_slice(&91i64.to_le_bytes());
    receipt.extend_from_slice(dir.join("draft/source.rs").to_str().unwrap().as_bytes());
    receipt.push(0);
    let unbound = record((7, 9), &[head.clone(), receipt, b"Z".to_vec()]);
    let mut pending = record((7, 9), &[head, b"Rsource.rs\0".to_vec(), b"Z".to_vec()]);
    // The call reserved its frame before it ran. Its process ended before it committed that frame.
    pending[cut.len() + 3] |= 0xc0;
    pending[8..12].copy_from_slice(&trace::UNVERIFIED.to_le_bytes());
    for (bytes, expected) in [
        (None, Some("SR5038")),
        (Some(&b"SRT1"[..]), Some("SR5038")),
        (Some(cut.as_slice()), Some("SR5038")),
        (Some(unbound.as_slice()), Some("SR5038")),
        (Some(complete.as_slice()), None),
    ] {
        assert_eq!(draft(&dir, bytes).map(|error| error.code), expected);
    }
    let missed = draft(&dir, Some(&pending)).unwrap();
    assert_eq!(missed.code, "SR5038");
    assert_eq!(missed.notes, ["the record of `rustc` misses an event"]);
}

/// An uncacheable compiler still observes direct metadata reads of the saved document. Its draft must refuse the verdict.
/// The fixture names the saved path in a native lookup. A gap in the trace must not hide that lookup.
#[test]
fn an_editor_draft_rejects_a_native_lookup_of_the_saved_document() {
    let dir = crate::scratch::Scratch::new("draft-saved-metadata").unwrap();
    // NtQueryAttributesFile returned STATUS_OBJECT_NAME_NOT_FOUND for the saved path. No open read its contents.
    let mut lookup = vec![b'm', 14, 4];
    lookup.extend_from_slice(&0xc000_0034_u32.to_le_bytes());
    lookup.extend_from_slice(dir.join("saved/source.rs").to_str().unwrap().as_bytes());
    lookup.push(0);
    let mut bytes = record((7, 9), &[b"H0\0rustc\0".to_vec(), lookup, b"Z".to_vec()]);
    // Another metadata query in the same process prevents reuse.
    bytes[8..12].copy_from_slice(&trace::UNVERIFIED.to_le_bytes());
    assert_eq!(draft(&dir, Some(&bytes)).unwrap().code, "SR5038");
}

/// Contract (`Sockets` of `exec/trace.rs`): a socket of the internet stays inside the tree of its run only when it
/// listened, or when each connection of it has a mirror in the trace, with the reversed pair of addresses, open at a
/// time when it was open too. A connection is open from its event up to the next connect of its socket or its close,
/// and a connection with no close is open at its event alone. An IPv4 address that IPv6 maps is that IPv4 address. A
/// datagram socket stays inside only when each send goes to an address that a socket of the trace holds then, and when
/// each datagram comes from an address that sent to it before. A socket of `0.0.0.0` holds each address of loopback. A
/// Unix stream socket stays inside only when its peer is the process of a record. Each other socket keeps the result
/// in its workspace. Catches the main risk of the rule, a socket that reaches a process outside the tree and still lets
/// a test be reused: a connect or an accept with no mirror, a mirror of another time that a reused port gives, a
/// connection that the reader takes as open after its close or after the next connect of its socket, a datagram to or
/// from a peer that is not in the trace at that time, a datagram socket with no peer, and a Unix peer outside the tree.
/// Also catches a mirror that the reader misses in another record or in another family. Oracle: the verdict of each
/// case, by hand.
#[test]
fn a_socket_stays_inside_its_tree_only_with_its_peer_in_the_trace() {
    let at = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
    let mapped = |port: u16| format!("[::ffff:127.0.0.1]:{port}").parse::<SocketAddr>().unwrap();
    let (server, client, other) = (at(8080), at(40000), at(9000));
    let head = |program: &str| format!("H0\0/bin/{program}\0").into_bytes();
    let end = b"Z".to_vec();
    let one = |events: Vec<Vec<u8>>| {
        vec![(
            "0",
            record((7, 9), &[vec![head("t")], events, vec![end.clone()]].concat()),
        )]
    };
    let listener = || vec![socket(b"I", 3, &[]), socket(b"Y", 3, &[])];
    let connected = |time| vec![socket(b"I", 4, &[]), joined(b"J", 4, time, (client, server))];
    let accepted = |time| joined(b"T", 5, time, (server, client));
    let outside = |address: SocketAddr| Purity::Local(format!("`t` connected to `{address}` outside its tree"));
    let child = [
        head("sh"),
        socket(b"I", 4, &[]),
        joined(b"J", 4, 10, (client, server)),
        socket(b"B", 4, &[20]),
        end.clone(),
    ];
    let start = b"P0.1\0/w\0/bin/sh\x001\0sh\0".to_vec();
    // The socket 6 of `client` and the socket 7 of `server` bind, then `events` follow, then both close.
    let datagrams = |client: SocketAddr, server: SocketAddr, events: Vec<Vec<u8>>| {
        let bound = vec![
            joined(b"n", 6, 1, (client, client)),
            joined(b"n", 7, 2, (server, server)),
        ];
        one([bound, events, vec![socket(b"B", 6, &[20]), socket(b"B", 7, &[21])]].concat())
    };
    let every = |port: u16| SocketAddr::from(([0, 0, 0, 0], port));
    let cases = [
        (
            "a server and its client in one process",
            one([listener(), connected(10), vec![accepted(11)]]
                .concat()
                .into_iter()
                .chain([socket(b"B", 4, &[20]), socket(b"B", 5, &[21]), socket(b"B", 3, &[22])])
                .collect()),
            Purity::Tracked,
        ),
        (
            "a connect to a server outside the tree",
            one([connected(10), vec![socket(b"B", 4, &[20])]].concat()),
            outside(server),
        ),
        (
            "an accept of a client outside the tree",
            one([
                listener(),
                vec![accepted(11), socket(b"B", 5, &[21]), socket(b"B", 3, &[22])],
            ]
            .concat()),
            outside(client),
        ),
        (
            "a mirror that opened after the connection closed",
            one([
                connected(10),
                vec![socket(b"B", 4, &[12])],
                listener(),
                vec![accepted(15), socket(b"B", 5, &[20]), socket(b"B", 3, &[22])],
            ]
            .concat()),
            outside(server),
        ),
        (
            "a connection with no close",
            one([listener(), connected(10), vec![accepted(11)]].concat()),
            outside(server),
        ),
        (
            "an unconnected datagram socket",
            one(vec![socket(b"I", 6, &[]), socket(b"B", 6, &[5])]),
            Purity::Local("`t` opened a socket".to_owned()),
        ),
        (
            "a server and its client in two processes",
            vec![
                (
                    "0",
                    record(
                        (7, 9),
                        &[
                            vec![head("t"), start],
                            listener(),
                            vec![
                                accepted(11),
                                socket(b"B", 5, &[21]),
                                socket(b"B", 3, &[22]),
                                end.clone(),
                            ],
                        ]
                        .concat(),
                    ),
                ),
                ("0.1", record((8, 10), &child)),
            ],
            Purity::Tracked,
        ),
        (
            "a client of IPv6 that maps the IPv4 address of its server",
            one(vec![
                socket(b"I", 4, &[]),
                joined(b"J", 4, 10, (mapped(40000), mapped(8080))),
                socket(b"I", 3, &[]),
                socket(b"Y", 3, &[]),
                accepted(11),
                socket(b"B", 4, &[20]),
                socket(b"B", 5, &[21]),
                socket(b"B", 3, &[22]),
            ]),
            Purity::Tracked,
        ),
        (
            "a datagram socket whose first peer connected after its next connect",
            one(vec![
                socket(b"I", 6, &[]),
                joined(b"J", 6, 10, (client, server)),
                joined(b"J", 6, 20, (client, other)),
                socket(b"I", 7, &[]),
                joined(b"J", 7, 22, (server, client)),
                socket(b"I", 8, &[]),
                joined(b"J", 8, 25, (other, client)),
                socket(b"B", 6, &[30]),
                socket(b"B", 7, &[35]),
                socket(b"B", 8, &[35]),
            ]),
            outside(server),
        ),
        (
            "two datagram sockets that name their peer in each call",
            datagrams(
                client,
                server,
                vec![
                    joined(b"s", 6, 3, (client, server)),
                    joined(b"t", 7, 4, (server, client)),
                    joined(b"s", 7, 5, (server, client)),
                    joined(b"t", 6, 6, (client, server)),
                ],
            ),
            Purity::Tracked,
        ),
        (
            "a datagram between a socket of each address and one of IPv6 that takes IPv4",
            datagrams(
                "[::]:40000".parse().unwrap(),
                every(8080),
                vec![
                    joined(b"s", 6, 3, ("[::]:40000".parse().unwrap(), mapped(8080))),
                    joined(b"t", 7, 4, (every(8080), client)),
                ],
            ),
            Purity::Tracked,
        ),
        (
            "a datagram from a peer outside the tree",
            datagrams(client, server, vec![joined(b"t", 7, 4, (server, other))]),
            outside(other),
        ),
        (
            "a datagram that came before its peer sent one",
            datagrams(
                client,
                server,
                vec![
                    joined(b"t", 7, 4, (server, client)),
                    joined(b"s", 6, 5, (client, server)),
                ],
            ),
            outside(client),
        ),
        (
            "a datagram to a socket that closed",
            datagrams(
                client,
                server,
                vec![socket(b"B", 7, &[3]), joined(b"s", 6, 4, (client, server))],
            ),
            outside(server),
        ),
        (
            "a datagram to the port of a socket of each address on another host",
            datagrams(
                client,
                every(8080),
                vec![joined(b"s", 6, 3, (client, SocketAddr::from(([10, 0, 0, 1], 8080))))],
            ),
            outside(SocketAddr::from(([10, 0, 0, 1], 8080))),
        ),
        (
            "a datagram socket that has an address and no peer",
            datagrams(
                client,
                server,
                vec![
                    joined(b"s", 6, 3, (client, server)),
                    joined(b"t", 7, 4, (server, client)),
                    joined(b"n", 8, 5, (other, other)),
                    socket(b"B", 8, &[6]),
                ],
            ),
            Purity::Local("`t` opened a socket".to_owned()),
        ),
        (
            "a Unix stream socket whose peer is the process of the record",
            one(vec![[&b"M"[..], &7u32.to_le_bytes(), &9u64.to_le_bytes()].concat()]),
            Purity::Tracked,
        ),
        (
            "a Unix stream socket whose peer is another process",
            one(vec![[&b"M"[..], &8u32.to_le_bytes(), &9u64.to_le_bytes()].concat()]),
            Purity::Local("`t` connected to a Unix socket of a process outside its tree".to_owned()),
        ),
    ];
    for (case, records, expected) in cases {
        assert_eq!(
            traced(&records, false, super::Scope::Action((&[], Path::new("/none"), None))).purity,
            expected,
            "{case}"
        );
    }
}

/// Contract: the read of the time of day of a linker whose output holds no time keeps no test run from reuse (owner,
/// 2026-11-29): GNU ld, `/usr/bin/ld` or `/usr/bin/ld.bfd`, that `collect2` started. Each other image that reads the
/// time of day still marks the run. Catches doctests of a Linux library that are never reused, because GNU ld reads the
/// time once in each link. Oracle: on Linux with GNU ld 2.46, two links of one program 2 s apart gave identical bytes,
/// and a hook of the C library saw one call of `time` in each link.
#[test]
fn the_clock_read_of_gnu_ld_under_collect2_keeps_a_test_run_reusable() {
    let collect2 = "/usr/libexec/gcc/x86_64-linux-gnu/15/collect2";
    // Each field of an event ends with a NUL byte.
    let field = |text: &str| [text.as_bytes(), b"\0"].concat();
    // The record `0` of `parent` that starts `program` as the record `1`, which read the time of day.
    let link = |parent: &str, program: &str| {
        let head = [b"H".to_vec(), field("0"), field(parent)].concat();
        let start = [
            b"P".to_vec(),
            field("1"),
            field("/w"),
            field(program),
            field("1"),
            field(program),
        ]
        .concat();
        let mut child = record(
            (8, 9),
            &[[b"H".to_vec(), field("1"), field(program)].concat(), b"Z".to_vec()],
        );
        child[8..12].copy_from_slice(&trace::CLOCK.to_le_bytes());
        vec![("0", record((7, 9), &[head, start, b"Z".to_vec()])), ("1", child)]
    };
    let cases = [
        (collect2, "/usr/bin/ld", false),
        (collect2, "/usr/bin/ld.bfd", false),
        // The PE linker of MinGW writes the time of the link into its output.
        (collect2, "/usr/bin/x86_64-w64-mingw32-ld", true),
        ("/usr/bin/cc", "/usr/bin/ld", true),
        (collect2, "/usr/bin/date", true),
    ];
    for (parent, program, clock) in cases {
        assert_eq!(
            traced(&link(parent, program), false, super::Scope::Test(false)).clock,
            clock,
            "{program} under {parent}"
        );
    }
}

/// Contract: the `xcrun` of the host that a build script asks for the path or the version of the SDK of macOS leaves no
/// gap in the trace of the run, whose key holds the answer ([`crate::store::Look::Sdk`]). The query is `--sdk macosx`
/// with `--show-sdk-path` or `--show-sdk-version`, in each order. Each other start with no record keeps the result of
/// the run from reuse: another query, an SDK that `SDKROOT` selects, a tool that `xcrun` runs, another program of
/// that name, and each query when no key holds the SDK ([`Tracer::sdk`]). The run of a test takes no such key.
/// The script of a locked package also keeps its result beside each other program of macOS, and its key then holds the
/// state of Homebrew. A program of another directory, and the script of a member, still leave a gap. Catches
/// a build script of the `cc` crate or a `configure` that runs again in each build on macOS, and a kept result of a run
/// whose program read what no key holds. Oracle: the verdict of each case, by hand.
#[cfg(target_os = "macos")]
#[test]
fn only_a_program_of_macos_that_the_key_covers_leaves_no_gap_in_a_build_script() {
    use super::{BTreeSet, Look, Scope, trace::Call};
    let asked = |program: &str, args: &[&str], sdk: bool, scope: Scope<'_>| {
        let mut start = format!("P0.1\0/w\0{program}\0{}\0xcrun\0", args.len() + 1).into_bytes();
        for arg in args {
            start.extend_from_slice(arg.as_bytes());
            start.push(0);
        }
        let events = [b"H0\0/w/build-script-build\0".to_vec(), start, b"Z".to_vec()];
        let trace = traced(&[("0", record((7, 9), &events))], sdk, scope);
        (trace.purity, trace.system)
    };
    let host = crate::toolchain::XCRUN;
    let kept = (Purity::ToolBound, BTreeSet::from([("macosx", Look::Sdk)]));
    for query in [
        ["--show-sdk-version", "--sdk", "macosx"],
        ["--show-sdk-path", "--sdk", "macosx"],
        ["--sdk", "macosx", "--show-sdk-version"],
        ["--sdk", "macosx", "--show-sdk-path"],
    ] {
        assert_eq!(
            asked(host, &query, true, Scope::Action((&[], Path::new("/none"), None))),
            kept,
            "{query:?}"
        );
    }
    let gap = (Purity::Impure("`xcrun` wrote no record".to_owned()), BTreeSet::new());
    let version = ["--show-sdk-version", "--sdk", "macosx"];
    let gaps: [(&str, &[&str], bool); 9] = [
        ("/bin/sh", &["configure"], true),
        (host, &["--show-sdk-version"], true),
        (host, &["--show-sdk-version", "--sdk", "iphoneos"], true),
        (host, &["--find", "clang"], true),
        (host, &["--sdk", "macosx", "clang", "-E", "x.c"], true),
        (
            host,
            &["--sdk", "macosx", "--show-sdk-path", "--show-sdk-version"],
            true,
        ),
        (host, &[], true),
        ("/opt/tools/xcrun", &version, true),
        (host, &version, false),
    ];
    let missing = |program: &str| {
        let reason = format!(
            "missing process records. `build-script-build` started `{program}`. macOS System Integrity Protection (SIP) can remove DYLD_INSERT_LIBRARIES and hide child processes"
        );
        (Purity::Impure(reason), BTreeSet::new())
    };
    for (program, args, sdk) in gaps {
        assert_eq!(
            asked(program, args, sdk, Scope::Action((&[], Path::new("/none"), None))),
            missing(program),
            "{program} {args:?}"
        );
    }
    assert_eq!(asked(host, &version, true, Scope::Test(false)), gap);
    let locked = |program: &str| {
        asked(
            program,
            &["configure"],
            true,
            Scope::Action((&[], Path::new("/store/leaf"), None)),
        )
    };
    let state = |dir| (dir, Look::Metadata(Call::Stat));
    let keyed = [
        ("macosx", Look::Sdk),
        state("/opt/homebrew/opt"),
        state("/usr/local/opt"),
    ];
    assert_eq!(locked("/bin/sh"), (Purity::ToolBound, BTreeSet::from(keyed)));
    assert_eq!(locked("/opt/tools/sh"), missing("/opt/tools/sh"));
}
