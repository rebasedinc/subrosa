//! Exchange literal LSP 3.17 messages with sr. Parse the reply header independently.

use super::{
    RUSTFMT, Scratch, exit_of,
    json::Json,
    pinned,
    reaped::Reaped,
    sources::{registry_line, registry_tree},
    summary,
};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

const PUBLISH: &str = "textDocument/publishDiagnostics";

pub(super) struct Server {
    child: Reaped,
    replies: mpsc::Receiver<String>,
    pushed: VecDeque<String>,
    /// The number of work progresses that the server began, and the number that it ended.
    works: (usize, usize),
    /// The number of requests to read the inlay hints again. `None` for a client that does not support them.
    refreshes: Option<u32>,
}

impl Server {
    fn new(root: &Scratch) -> Self {
        Self::with(root, &[])
    }

    /// The server of `sr <global> lsp`, the public name of the editor preview.
    fn with(root: &Scratch, global: &[&str]) -> Self {
        Self::spawned(root, &[global, &["lsp"]].concat())
    }

    /// The server of the arguments `args` of `sr`, on a store with a fact collector.
    fn spawned(root: &Scratch, args: &[&str]) -> Self {
        root.collects();
        Self::of(root.command(args))
    }

    /// The server that `command` starts.
    pub(super) fn of(mut command: Command) -> Self {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (sender, replies) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            let mut header = String::new();
            while output.read_line(&mut header).unwrap() != 0 {
                let n: usize = header
                    .strip_prefix("Content-Length: ")
                    .unwrap()
                    .strip_suffix("\r\n")
                    .unwrap()
                    .parse()
                    .unwrap();
                assert!(n <= 65536);
                header.clear();
                output.read_line(&mut header).unwrap();
                assert_eq!(header, "\r\n");
                header.clear();
                let mut body = vec![0; n];
                output.read_exact(&mut body).unwrap();
                if sender.send(String::from_utf8(body).unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child: Reaped(Some(child)),
            replies,
            pushed: VecDeque::new(),
            works: (0, 0),
            refreshes: None,
        }
    }

    fn send(&mut self, body: &str) {
        let input = self.child.0.as_mut().unwrap().stdin.as_mut().unwrap();
        write!(input, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    }

    /// The next message, unless it belongs to the work progress. The client answers the request for each token.
    fn message(&mut self, seconds: u64) -> Option<String> {
        let body = self.replies.recv_timeout(Duration::from_secs(seconds)).unwrap();
        if body.contains(r#""method":"window/workDoneProgress/create""#) {
            let id = Json::parse(&body).get("id").text().to_owned();
            self.send(&format!(r#"{{"jsonrpc":"2.0","id":"{id}","result":null}}"#));
        } else if body.contains(r#"/refresh""#) {
            // A client that does not support this request gets none.
            *self.refreshes.as_mut().unwrap() += 1;
            let id = Json::parse(&body).get("id").text().to_owned();
            self.send(&format!(r#"{{"jsonrpc":"2.0","id":"{id}","result":null}}"#));
        } else if body.contains(r#""method":"$/progress""#) {
            self.works.0 += usize::from(body.contains(r#""kind":"begin""#));
            self.works.1 += usize::from(body.contains(r#""kind":"end""#));
        } else {
            return Some(body);
        }
        None
    }

    fn receive(&mut self) -> String {
        loop {
            if let Some(body) = self.message(5) {
                return body;
            }
        }
    }

    /// Waits until each saved check that began has its complete result. Keeps each message that comes before.
    fn checked(&mut self) {
        while self.works.0 > self.works.1 {
            self.ended(self.works.0);
        }
    }

    /// Waits until the server ended `count` pieces of work. Keeps each message that comes before.
    pub(super) fn ended(&mut self, count: usize) {
        while self.works.1 < count {
            if let Some(body) = self.message(120) {
                self.pushed.push_back(body);
            }
        }
    }

    /// Opens the document `uri` with the text `text`, saves it, and waits for its clean check.
    pub(super) fn saves(&mut self, uri: &str, text: &str) {
        self.notify("textDocument/didOpen", &opened(uri, text));
        self.notify(
            "textDocument/didSave",
            &format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#),
        );
        let clean = self.pushed(PUBLISH);
        assert_eq!(
            clean,
            Json::parse(&format!(r#"{{"uri":"{uri}","version":1,"diagnostics":[]}}"#))
        );
        self.checked();
    }

    /// The reply to `method` with `params`, also a declined one.
    pub(super) fn reply(&mut self, method: &str, params: &str) -> String {
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","method":"{method}","id":"pull","params":{params}}}"#
        ));
        // A compiler result can arrive before the reply.
        loop {
            let body = self.receive();
            if body.contains(r#""id":"pull""#) {
                break body;
            }
            self.pushed.push_back(body);
        }
    }

    fn call(&mut self, method: &str, params: &str) -> Json {
        let body = self.reply(method, params);
        assert!(!body.contains(r#""error":{"#), "{body}");
        let reply = Json::parse(&body);
        assert_eq!(reply.get("id").text(), "pull");
        reply
    }

    /// The parameters of the next message that the server starts. A cold compile can outlast a syntax reply.
    pub(super) fn pushed(&mut self, method: &str) -> Json {
        let body = loop {
            if let Some(body) = self.pushed.pop_front().or_else(|| self.message(120)) {
                break body;
            }
        };
        let params = body
            .strip_prefix(&format!(r#"{{"jsonrpc":"2.0","method":"{method}","params":"#))
            .and_then(|rest| rest.strip_suffix('}'));
        Json::parse(params.unwrap_or_else(|| panic!("{body}")))
    }

    pub(super) fn notify(&mut self, method: &str, params: &str) {
        self.send(&format!(r#"{{"jsonrpc":"2.0","method":"{method}","params":{params}}}"#));
    }

    pub(super) fn initialize(&mut self, encoding: &str) {
        let capabilities = if encoding == "utf-8" {
            r#"{"general":{"positionEncodings":["utf-8","utf-16"]},"textDocument":{"diagnostic":{}},"window":{"workDoneProgress":true}}"#
        } else {
            r#"{"textDocument":{"diagnostic":{},"signatureHelp":{"signatureInformation":{"parameterInformation":{"labelOffsetSupport":true}}}},"window":{"workDoneProgress":true},"workspace":{"codeLens":{"refreshSupport":true},"inlayHint":{"refreshSupport":true},"workspaceEdit":{"documentChanges":true,"resourceOperations":["rename"]}},"experimental":{"commands":{"commands":["subrosa.run"]}}}"#
        };
        self.refreshes = (encoding == "utf-16").then_some(0);
        let response = self.call(
            "initialize",
            &format!(r#"{{"processId":null,"rootUri":null,"capabilities":{capabilities}}}"#),
        );
        let caps = response.get("result").get("capabilities");
        let info = format!(r#"{{"name":"sr","version":"{} preview"}}"#, subrosa::VERSION);
        assert_eq!(response.get("result").get("serverInfo"), &Json::parse(&info));
        assert_eq!(caps.get("positionEncoding").text(), encoding);
        assert_eq!(caps.get("textDocumentSync").get("change"), &Json::Number(2));
        // Only a client with the command of a code lens gets code lenses.
        assert_eq!(caps.get("codeLensProvider") == &Json::Null, encoding == "utf-8");
        assert_eq!(
            caps.get("completionProvider"),
            &Json::parse(r#"{"triggerCharacters":[":","."]}"#)
        );
        self.notify("initialized", "{}");
    }

    /// The reply to a format request for `text`, a draft of the Rust file `uri`.
    pub(super) fn formats(&mut self, uri: &str, text: &str) -> String {
        let doc = format!(r#""uri":"{uri}""#);
        let text = text.replace('\n', "\\n");
        self.notify(
            "textDocument/didOpen",
            &format!(r#"{{"textDocument":{{{doc},"languageId":"rust","version":1,"text":"{text}"}}}}"#),
        );
        let options = r#"{"tabSize":4,"insertSpaces":true}"#;
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/formatting","id":"format","params":{{"textDocument":{{{doc}}},"options":{options}}}}}"#
        ));
        let reply = loop {
            if let Some(body) = self.message(120)
                && body.contains(r#""id":"format""#)
            {
                break body;
            }
        };
        self.notify("textDocument/didClose", &format!(r#"{{"textDocument":{{{doc}}}}}"#));
        reply
    }

    /// The reply to a rename of the name at `at` to `new`. A rename can wait for a compiler check, which can outlast the
    /// five seconds of [`Self::call`].
    fn rename(&mut self, at: &str, new: &str) -> String {
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/rename","id":"rename","params":{{{at},"newName":"{new}"}}}}"#
        ));
        loop {
            if let Some(body) = self.message(120)
                && body.contains(r#""id":"rename""#)
            {
                break body;
            }
        }
    }

    /// The rename of the name at `at` to `new` must decline with `reason`.
    fn declines(&mut self, at: &str, new: &str, reason: &str) {
        let body = self.rename(at, new);
        let message = format!(r#""message":"SR8302: {reason}""#);
        assert!(body.contains(r#""code":-32803"#) && body.contains(&message), "{body}");
    }

    /// The rename of the name at `at` to `new` must give the edits of each document of `documents`, then `moves`.
    fn renames(&mut self, at: &str, new: &str, documents: &[Document<'_>], moves: &[&str]) {
        let body = self.rename(at, new);
        let documents = documents.iter().map(|(uri, version, edits)| {
            let edits: Vec<String> = (edits.iter())
                .map(|&(line, columns, text)| format!(r#"{{"range":{},"newText":"{text}"}}"#, range(line, columns)))
                .collect();
            let edits = edits.join(",");
            format!(r#"{{"textDocument":{{"uri":"{uri}","version":{version}}},"edits":[{edits}]}}"#)
        });
        let changes: Vec<String> = documents.chain(moves.iter().map(|&moved| moved.to_owned())).collect();
        let expected = format!(r#"{{"documentChanges":[{}]}}"#, changes.join(","));
        assert_eq!(Json::parse(&body).get("result"), &Json::parse(&expected), "{body}");
    }

    pub(super) fn close(mut self) {
        assert_eq!(self.call("shutdown", "null").get("result"), &Json::Null);
        self.notify("exit", "null");
        assert_eq!(exit_of(self.child.0.take().unwrap(), "sr lsp").code(), Some(0));
    }
}

/// An edit: its line, its columns and its text.
type Edit<'a> = (u8, (u8, u8), &'a str);

/// The edits of a document: its URI, its version and each edit.
type Document<'a> = (&'a str, &'a str, &'a [Edit<'a>]);

/// The members of a request at a position of the document `uri`.
fn at(uri: &str, line: u8, column: u8) -> String {
    format!(r#""textDocument":{{"uri":"{uri}"}},"position":{{"line":{line},"character":{column}}}"#)
}

/// The columns `start` to `end` of `line`.
fn range(line: u8, (start, end): (u8, u8)) -> String {
    format!(r#"{{"start":{{"line":{line},"character":{start}}},"end":{{"line":{line},"character":{end}}}}}"#)
}

/// The parameters that open the document `uri` with the text `text`.
fn opened(uri: &str, text: &str) -> String {
    let text = (text.replace('"', "\\\"").replace('\n', "\\n")).replace('\r', "\\r");
    format!(r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"{text}"}}}}"#)
}

/// The parameters that change the whole text of the document `uri` to `text`.
fn changed(uri: &str, version: u8, text: &str) -> String {
    let text = (text.replace('"', "\\\"").replace('\n', "\\n")).replace('\r', "\\r");
    format!(r#"{{"textDocument":{{"uri":"{uri}","version":{version}}},"contentChanges":[{{"text":"{text}"}}]}}"#)
}

/// A server with the open document `util/src/lib.rs`, whose text is `util`, after a clean saved check.
fn saved_util(root: &Scratch, util: &str) -> Server {
    saved_util_in(root, util, (Server::new(root), "utf-16"))
}

/// [`saved_util`] of `server` for a client with `encoding`. That of UTF-8 moves no file ([`Server::initialize`]).
fn saved_util_in(root: &Scratch, util: &str, (mut server, encoding): (Server, &str)) -> Server {
    root.write("util/src/lib.rs", util);
    let lib = uri(root, "util/src/lib.rs");
    server.initialize(encoding);
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{lib}","languageId":"rust","version":1,"text":"{}"}}}}"#,
            util.replace('"', "\\\"").replace('\n', "\\n")
        ),
    );
    server.notify(
        "textDocument/didSave",
        &format!(r#"{{"textDocument":{{"uri":"{lib}"}}}}"#),
    );
    let clean = server.pushed(PUBLISH);
    assert_eq!(
        (clean.get("uri").text(), clean.get("diagnostics")),
        (lib.as_str(), &Json::Array(vec![]))
    );
    server.checked();
    server
}

fn uri(root: &Scratch, file: &str) -> String {
    uri_of(&root.0.join(file))
}

pub(super) fn uri_of(path: &Path) -> String {
    let path = path.display().to_string().replace('\\', "/").replace(' ', "%20");
    format!("file:///{}", path.trim_start_matches('/'))
}

/// Contract: `sr editor lsp`, the earlier name of `sr lsp`, serves the same editor preview. Catches
/// an earlier name that a client still starts and that no longer serves, or that reports no preview.
/// Oracle: the initialize reply that `Server::initialize` checks for `sr lsp`.
#[test]
fn the_earlier_command_name_serves_the_editor_preview() {
    let root = Scratch::new("lsp-earlier-name");
    let mut server = Server::spawned(&root, &["editor", "lsp"]);
    server.initialize("utf-16");
    server.close();
}

/// The crab takes four UTF-8 bytes and two UTF-16 units. A stale result must never clear or edit a newer draft.
/// The agent must see the saved file while the editor checks version 7 in a nested member.
#[test]
fn draft_and_saved_bytes_follow_the_negotiated_encoding() {
    let root = Scratch(super::scratch::Scratch::new("lsp").unwrap());
    root.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers=['nested']\n[toolchain]\nchannel='{}'\n",
            pinned::channel()
        ),
    );
    root.write("nested/subrosa.toml", "[package]\nname='member'\nedition='2024'\n");
    root.write(
        "subrosa.rules",
        "v1 workspace::handwritten_allow attribute allow => Explain the exception.\n",
    );
    let file = "nested/src/lib.rs";
    let saved = "/*🦀*/ fn f() {}\n";
    root.write(file, saved);
    let uri = uri(&root, file);
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    for (encoding, start, end) in [("utf-16", 7, 26), ("utf-8", 9, 28)] {
        let mut server = Server::new(&root);
        server.initialize(encoding);
        server.notify(
            "textDocument/didOpen",
            &format!(
                r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":7,"text":"/*🦀*/ #[allow(dead_code)] fn f() {{}}\n"}}}}"#
            ),
        );
        let first = server.call("textDocument/diagnostic", &doc);
        let report = first.get("result");
        let [item] = report.get("items").items() else {
            panic!("{first:?}")
        };
        assert_eq!(item.get("code").text(), "workspace::handwritten_allow");
        assert_eq!(item.get("severity"), &Json::Number(2));
        assert_eq!(item.get("range").get("start").get("character"), &Json::Number(start));
        assert_eq!(item.get("range").get("end").get("character"), &Json::Number(end));
        let data = item.get("data");
        assert_eq!(data.get("start"), &Json::Number(9));
        assert_eq!(data.get("end"), &Json::Number(28));
        assert_eq!(data.get("version"), &Json::Number(7));
        let previous = report.get("resultId").text();
        let pull = format!(r#"{{"textDocument":{{"uri":"{uri}"}},"previousResultId":"{previous}"}}"#);
        assert_eq!(
            server
                .call("textDocument/diagnostic", &pull)
                .get("result")
                .get("kind")
                .text(),
            "unchanged"
        );
        let (status, output) = root.sr_in(
            "agent",
            &[
                "query",
                "syntax",
                root.0.join(file).to_str().unwrap(),
                "--encoding",
                encoding,
            ],
        );
        assert_eq!(status, Some(0), "{output}");
        let agent = Json::parse(&output);
        assert_eq!(agent.get("member").text(), "nested");
        assert_eq!(agent.get("channel").text(), pinned::channel());
        assert_eq!(agent.get("project"), data.get("project"));
        assert_eq!(agent.get("result").get("items"), &Json::Array(vec![]));
        let stop = end + 1;
        server.notify(
            "textDocument/didChange",
            &format!(
                r#"{{"textDocument":{{"uri":"{uri}","version":8}},"contentChanges":[{{"range":{{"start":{{"line":0,"character":{start}}},"end":{{"line":0,"character":{stop}}}}},"text":""}}]}}"#
            ),
        );
        let cleared = server.call("textDocument/diagnostic", &pull);
        assert_eq!(cleared.get("result").get("kind").text(), "full");
        assert_eq!(cleared.get("result").get("items"), &Json::Array(vec![]));
        let symbols = server.call("textDocument/documentSymbol", &doc);
        assert_eq!(symbols.get("result").items()[0].get("name").text(), "f");
        server.notify("textDocument/didClose", &doc);
        server.close();
        assert_eq!(fs::read_to_string(root.0.join(file)).unwrap(), saved);
    }
}

/// Contract: the editor formats a draft as `sr fmt` writes the file, with the configuration of its crate root: with the
/// native formatter, also in a Cargo checkout, and with the rustfmt of the toolchain where `[format] engine` selects it.
/// A draft that does not parse gets the reason and no edit. The native formatter gives no edit for a file that `ignore`
/// takes. Catches a draft that the other engine takes, a configuration that the editor drops, and a reply that says only
/// that the format failed.
/// Oracle: pinned rustfmt gives both layouts at 30 columns. The native formatter refuses the visual indent (SR8202). The
/// Rust reference requires an identifier after `fn`.
#[test]
fn a_draft_takes_the_format_that_sr_fmt_writes() {
    let project = Scratch::new("lsp-format");
    let visual = "max_width = 30\nindent_style = 'Visual'\n";
    let cargo = Scratch(super::scratch::Scratch::new("lsp-format-cargo").unwrap());
    let pin = pinned::channel();
    cargo.write("Cargo.toml", "[package]\nname = \"util\"\nedition = \"2024\"\n");
    cargo.write("rust-toolchain.toml", &format!("[toolchain]\nchannel = \"{pin}\"\n"));
    cargo.write("src/lib.rs", "");
    let draft = "pub fn f(first: u8, second: u8) {\nlet _x = 1;\n}\n";
    let edit = |rows: &str| {
        format!(
            r#""result":[{{"range":{{"start":{{"line":0,"character":0}},"end":{{"line":2,"character":0}}}},"newText":"{rows}    let _x = 1;\n"}}]"#
        )
    };
    let block = edit(r"pub fn f(\n    first: u8,\n    second: u8,\n) {\n");
    let project_file = (&project, "util/src/lib.rs", "util/rustfmt.toml");
    let cargo_file = (&cargo, "src/lib.rs", "rustfmt.toml");
    let broken = "fn () {}\n";
    for (engine, (root, file, settings), config, draft, result) in [
        (
            RUSTFMT,
            project_file,
            visual,
            draft,
            &*edit(r"pub fn f(first: u8,\n         second: u8) {\n"),
        ),
        (
            RUSTFMT,
            project_file,
            visual,
            broken,
            r#""message":"SR5019: rustfmt cannot format the file: expected identifier""#,
        ),
        ("", project_file, "max_width = 30\n", draft, &block),
        ("", project_file, visual, draft, r#""message":"SR8202: "#),
        ("", project_file, "ignore = ['src/lib.rs']\n", draft, r#""result":[]"#),
        ("", cargo_file, "max_width = 30\n", draft, &block),
        ("", cargo_file, "", broken, r#""message":"SR8201: "#),
    ] {
        project.root(&["util", "app"], engine);
        root.write(settings, config);
        let mut server = Server::new(root);
        server.initialize("utf-16");
        let reply = server.formats(&uri(root, file), draft);
        assert!(reply.contains(result), "{config}: {reply}");
        server.close();
    }
}

/// Contract: with each engine, a format of a selection changes only the code that the selection touches, and a format of
/// the document changes no other row. A selection can end behind the last line, as those of some clients do. Catches a
/// format of the complete file for a selection, and an edit that replaces unchanged rows.
/// Oracle: the Rust style guide puts one space between the parameters and the body of a function.
#[test]
fn a_selection_formats_only_its_code() {
    let root = Scratch::new("lsp-range");
    let uri = uri(&root, "util/src/lib.rs");
    let place = |(line, column)| format!(r#"{{"line":{line},"character":{column}}}"#);
    let selected = |from, to| format!(r#""range":{{"start":{},"end":{}}},"#, place(from), place(to));
    let edit = |line, text| format!(r#"{{{}"newText":"{text}\n"}}"#, selected((line, 0), (line + 1, 0)));
    let (first, last) = (edit(0, "fn a() {}"), edit(2, "fn c() {}"));
    for engine in ["", RUSTFMT] {
        root.root(&["util", "app"], engine);
        let mut server = Server::new(&root);
        server.initialize("utf-16");
        let draft = "fn a()  {}\nfn b() {}\nfn c()  {}\n";
        server.notify("textDocument/didOpen", &opened(&uri, draft));
        for (method, range, edits) in [
            ("formatting", String::new(), format!("{first},{last}")),
            ("rangeFormatting", selected((0, 4), (0, 4)), first.clone()),
            ("rangeFormatting", selected((1, 0), (1, 9)), String::new()),
            ("rangeFormatting", selected((1, 0), (9, 0)), last.clone()),
        ] {
            let options = r#""options":{"tabSize":4,"insertSpaces":true}"#;
            let params = format!(r#"{{"textDocument":{{"uri":"{uri}"}},{range}{options}}}"#);
            let reply = server.call(&format!("textDocument/{method}"), &params);
            let expected = Json::parse(&format!("[{edits}]"));
            assert_eq!(reply.get("result"), &expected, "{engine} {method} {range}");
        }
        server.close();
    }
}

/// Contract: each document reads the settings of its own package, also when the server reuses the verified engine of
/// the document before it, so a new file reads only its package. Catches the edition of one member applied
/// to a document of another member and a second load when one document closes.
/// Oracle: `async` is a keyword from Rust 2018 on, so `let async = 1;` is a syntax error in a 2024 member and valid in
/// a 2015 member (the Rust reference, Keywords).
#[test]
fn each_document_reads_the_settings_of_its_package() {
    let root = Scratch(super::scratch::Scratch::new("lsp").unwrap());
    let workspace = format!(
        "[workspace]\nmembers=['new', 'old']\n[toolchain]\nchannel='{}'\n",
        pinned::channel()
    );
    root.write("subrosa.toml", &workspace);
    let text = "fn f() { let async = 1; }\n";
    let trace = root.0.join("members.trace");
    let mut server = Server::with(&root, &["--trace", trace.to_str().unwrap()]);
    server.initialize("utf-8");
    for (member, edition) in [("new", 2024), ("old", 2015)] {
        root.write(
            &format!("{member}/subrosa.toml"),
            &format!("[package]\nname='{member}'\nedition='{edition}'\n"),
        );
        root.write(&format!("{member}/src/lib.rs"), text);
        let uri = uri(&root, &format!("{member}/src/lib.rs"));
        let open = format!(
            r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"{}"}}}}"#,
            text.replace('\n', "\\n")
        );
        server.notify("textDocument/didOpen", &open);
    }
    for member in ["new", "old", "new"] {
        let uri = uri(&root, &format!("{member}/src/lib.rs"));
        let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
        let report = server.call("textDocument/diagnostic", &doc);
        let items = report.get("result").get("items").items();
        assert_eq!(items.is_empty(), member == "old", "{member}: {report:?}");
        if member == "old" {
            server.notify("textDocument/didClose", &doc);
        }
    }
    server.close();
    let log = fs::read_to_string(trace).unwrap();
    assert_eq!(log.matches(r#""name":"Load","cat":"query""#).count(), 1);
}

/// A malformed request must not consume the next frame. A closed draft cannot supply diagnostics to a new caller.
#[test]
fn rejects_invalid_messages_and_expired_documents() {
    let root = Scratch(super::scratch::Scratch::new("lsp-protocol").unwrap());
    let mut server = Server::new(&root);
    server.send("{");
    assert!(server.receive().contains(r#""code":-32700"#));
    server.send(r#"{"jsonrpc":"2.0","method":"textDocument/diagnostic","id":3}"#);
    assert!(server.receive().contains(r#""code":-32002"#));
    server.initialize("utf-16");
    server.send(r#"{"jsonrpc":"2.0","method":"sr/unknown","id":7}"#);
    assert!(server.receive().contains(r#""code":-32601"#));
    server.send(
        r#"{"jsonrpc":"2.0","method":"textDocument/diagnostic","params":{"textDocument":{"uri":"file:///closed.rs"}},"id":9}"#,
    );
    assert!(server.receive().contains(r#""code":-32801"#));
    server.close();
    for bytes in [
        b"Content-Length: 1\r\nContent-Length: 2\r\n\r\n{}".as_slice(),
        b"Content-Length: 4194305\r\n\r\n",
        b"Content-Length: 3\r\n\r\n{}",
    ] {
        assert_eq!(
            subrosa::format::json::frame(&mut &*bytes, 4194304).unwrap_err().kind(),
            if bytes.ends_with(b" 3\r\n\r\n{}") {
                std::io::ErrorKind::UnexpectedEof
            } else {
                std::io::ErrorKind::InvalidData
            }
        );
    }
}

/// A Cargo trial supplies grammar and item spans without import. A changed include site invalidates the same open bytes.
#[test]
fn trial_syntax_tracks_includes_and_multiline_ranges() {
    let root = Scratch(super::scratch::Scratch::new("lsp-trial").unwrap());
    let manifest = "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n";
    root.write("Cargo.toml", manifest);
    root.write("src/lib.rs", "fn a() -> Option<u8> { include!(\"value.rs\") }");
    // A function item is valid at a crate root. It cannot fill an expression include.
    root.write("src/value.rs", "fn a() {}");
    let (status, output) = root.sr_in("trial-reader", &["query", "syntax", "src/value.rs"]);
    assert_eq!(status, Some(0), "{output}");
    let direct = Json::parse(&output);
    assert_eq!(direct.get("trial"), &Json::Bool(true));
    assert_eq!(direct.get("grammar").text(), "expression");
    let error = &direct.get("result").get("items").items()[0];
    assert_eq!(error.get("message").text(), "expected expression");
    assert_eq!(error.get("data").get("end"), &Json::Number(2));
    let file = uri(&root, "src/value.rs");
    let doc = format!(r#"{{"textDocument":{{"uri":"{file}"}}}}"#);
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify(
        "textDocument/didOpen",
        &format!(r#"{{"textDocument":{{"uri":"{file}","languageId":"rust","version":1,"text":"Some(1)"}}}}"#),
    );
    let clean = server.call("textDocument/diagnostic", &doc);
    assert_eq!(clean.get("result").get("items"), &Json::Array(vec![]));
    let id = clean.get("result").get("resultId").text();
    root.write("src/lib.rs", "fn a() {\r\n    42\r\n}\r\n");
    let changed = server.call(
        "textDocument/diagnostic",
        &format!(r#"{{"textDocument":{{"uri":"{file}"}},"previousResultId":"{id}"}}"#),
    );
    let result = changed.get("result");
    assert_eq!(result.get("kind").text(), "full");
    let first = &result.get("items").items()[0];
    assert_eq!(first.get("code").text(), "syntax");
    assert_eq!(first.get("message").text(), "expected item");
    assert_eq!(first.get("data").get("coverage").text(), "syntax");
    assert_eq!(first.get("data").get("start"), &Json::Number(0));
    assert_eq!(first.get("data").get("end"), &Json::Number(4));
    let uri = uri(&root, "src/lib.rs");
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":2,"text":"fn a() {{\r\n    42\r\n}}\r\n"}}}}"#
        ),
    );
    assert_eq!(
        server
            .call("textDocument/semanticTokens/full", &doc)
            .get("result")
            .get("data"),
        &Json::parse("[0,0,2,0,0,1,4,2,3,0]")
    );
    assert_eq!(
        server.call("textDocument/foldingRange", &doc).get("result"),
        &Json::parse(r#"[{"startLine":0,"endLine":2}]"#)
    );
    let selection = server.call(
        "textDocument/selectionRange",
        &format!(r#"{{"textDocument":{{"uri":"{uri}"}},"positions":[{{"line":1,"character":5}}]}}"#),
    );
    let [number] = selection.get("result").items() else {
        panic!("{selection:?}")
    };
    assert_eq!(
        number.get("range"),
        &Json::parse(r#"{"start":{"line":1,"character":4},"end":{"line":1,"character":6}}"#)
    );
    assert_eq!(
        number.get("parent").get("range"),
        &Json::parse(r#"{"start":{"line":0,"character":7},"end":{"line":2,"character":1}}"#)
    );
    server.close();
    assert_eq!(fs::read_to_string(root.0.join("Cargo.toml")).unwrap(), manifest);
    for path in ["subrosa.toml", "subrosa.lock", "Cargo.lock"] {
        assert!(!root.0.join(path).try_exists().unwrap(), "{path}");
    }
}

/// A request of an editor answers while other commands write into the package, as an agent, a build or the check of a
/// save does. Catches a request that reads the project a fixed number of times: it failed with "Content modified" when
/// a file appeared during each read. Oracle: the document has the one function `f`.
#[test]
fn a_request_answers_after_files_appeared_during_its_reads() {
    let root = Scratch(super::scratch::Scratch::new("lsp-appear").unwrap());
    root.root(&["nested"], "");
    root.write("nested/subrosa.toml", "[package]\nname='member'\nedition='2024'\n");
    let file = "nested/src/lib.rs";
    root.write(file, "pub fn f() {}\n");
    let uri = uri(&root, file);
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify(
        "textDocument/didOpen",
        &format!(r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"pub fn f() {{}}\n"}}}}"#),
    );
    let dir = root.0.join("nested");
    let end = std::time::Instant::now() + std::time::Duration::from_millis(300);
    let symbols = std::thread::scope(|scope| {
        scope.spawn(|| {
            // Each file has a new name, so no two reads of the directory are equal.
            let mut names = 0..;
            while std::time::Instant::now() < end {
                fs::write(dir.join(names.next().unwrap().to_string()), "").unwrap();
            }
        });
        server.call("textDocument/documentSymbol", &doc)
    });
    assert_eq!(symbols.get("result").items()[0].get("name").text(), "f", "{symbols:?}");
    server.close();
}

/// A save delivers the verdict of `sr check` for the saved bytes of one document version, and syntax stays available.
/// The repair has the length of the error, so a check of the path and the length keeps the old error. Catches a
/// reply for a version that a newer edit replaced, and compiler diagnostics that stay after an edit.
/// Oracle: `false` is at bytes 25..30 of line 0, read by hand. A fresh `sr check` gives the same E0308.
/// A native project and a Cargo trial give the same result.
#[test]
fn a_save_delivers_the_compiler_verdict_of_the_saved_version() {
    for trial in [false, true] {
        saved_and_repaired(trial);
    }
}

fn saved_and_repaired(trial: bool) {
    let root = Scratch(super::scratch::Scratch::new(if trial { "lsp-save-trial" } else { "lsp-save" }).unwrap());
    let manifest = "[package]\nname='member'\nversion='0.1.0'\nedition='2024'\n";
    let file = if trial {
        root.write("Cargo.toml", manifest);
        // The trial names the pinned compiler, as the native root does. With no name, it takes `stable` from the host.
        let pin = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
        root.write("rust-toolchain.toml", &pin);
        "src/lib.rs"
    } else {
        root.root(&["nested"], "");
        root.write("nested/subrosa.toml", "[package]\nname='member'\nedition='2024'\n");
        "nested/src/lib.rs"
    };
    let source = |value: &str| format!("pub fn f() {{ let _: u8 = {value}; }}\n");
    root.write(file, &source("false"));
    let uri = uri(&root, file);
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    let change = |version: u8, value: &str| {
        format!(
            r#"{{"textDocument":{{"uri":"{uri}","version":{version}}},"contentChanges":[{{"range":{{"start":{{"line":0,"character":25}},"end":{{"line":0,"character":30}}}},"text":"{value}"}}]}}"#
        )
    };
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"pub fn f() {{ let _: u8 = false; }}\n"}}}}"#
        ),
    );
    let syntax = server.call("textDocument/diagnostic", &doc);
    assert_eq!(syntax.get("result").get("items"), &Json::Array(vec![]));
    server.notify("textDocument/didSave", &doc);
    let symbols = server.call("textDocument/documentSymbol", &doc);
    assert_eq!(symbols.get("result").items()[0].get("name").text(), "f");
    let failed = server.pushed(PUBLISH);
    assert_eq!(failed.get("uri").text(), uri);
    assert_eq!(failed.get("version"), &Json::Number(1));
    let [error] = failed.get("diagnostics").items() else {
        panic!("{failed:?}")
    };
    assert_eq!(error.get("source").text(), "rustc");
    assert_eq!(error.get("code").text(), "E0308");
    assert_eq!(error.get("severity"), &Json::Number(1));
    assert_eq!(error.get("message").text(), "mismatched types");
    assert_eq!(
        error.get("range"),
        &Json::parse(r#"{"start":{"line":0,"character":25},"end":{"line":0,"character":30}}"#)
    );
    assert_eq!(error.get("data").get("coverage").text(), "compiler");
    let (status, fresh) = root.sr_in("fresh", &["check", "--format", "json"]);
    assert_eq!(status, Some(1), "{fresh}");
    let [mismatch] = fresh
        .lines()
        .filter(|line| line.contains("E0308\""))
        .collect::<Vec<_>>()[..]
    else {
        panic!("{fresh}")
    };
    assert!(mismatch.contains(r#""byte_start":25,"byte_end":30"#), "{mismatch}");
    // The edit clears the error before the next save. The clean verdict names the repaired version.
    root.write(file, &source("42_u8"));
    server.notify("textDocument/didChange", &change(2, "42_u8"));
    let cleared = server.pushed(PUBLISH);
    assert_eq!(cleared.get("version"), &Json::Null);
    assert_eq!(cleared.get("diagnostics"), &Json::Array(vec![]));
    server.notify("textDocument/didSave", &doc);
    let clean = server.pushed(PUBLISH);
    assert_eq!(clean.get("version"), &Json::Number(2));
    assert_eq!(clean.get("diagnostics"), &Json::Array(vec![]));
    // Version 4 replaces version 3 while its compiler runs. The next result must belong to version 4.
    root.write(file, &source("'x'  "));
    server.notify("textDocument/didChange", &change(3, "'x'  "));
    server.notify("textDocument/didSave", &doc);
    root.write(file, &source("7_u8 "));
    server.notify("textDocument/didChange", &change(4, "7_u8 "));
    server.notify("textDocument/didSave", &doc);
    let symbols = server.call("textDocument/documentSymbol", &doc);
    assert_eq!(symbols.get("result").items()[0].get("name").text(), "f");
    let mut current = server.pushed(PUBLISH);
    // rustc can report the error of version 3 before the server reads the change to version 4. That change clears it.
    if current.get("version") == &Json::Number(3) {
        assert_eq!(current.get("diagnostics").items().len(), 1);
        let cleared = server.pushed(PUBLISH);
        assert_eq!(cleared.get("version"), &Json::Null);
        assert_eq!(cleared.get("diagnostics"), &Json::Array(vec![]));
        current = server.pushed(PUBLISH);
    }
    assert_eq!(current.get("version"), &Json::Number(4));
    assert_eq!(current.get("diagnostics"), &Json::Array(vec![]));
    server.notify("textDocument/didClose", &doc);
    server.close();
    // A trial stays a Cargo checkout.
    assert_eq!(root.0.join("subrosa.toml").try_exists().unwrap(), !trial);
    if trial {
        assert_eq!(fs::read_to_string(root.0.join("Cargo.toml")).unwrap(), manifest);
    }
}

/// One save gives the compiler result of each file of the check, and that result replaces the earlier one.
/// Catches an error in a file that is not open and stays hidden, a clean result for `lib.rs` while its build fails
/// in changed bytes of `other.rs`, an error that stays after the save that removes it, a first document that gets
/// no result when a second save follows, and a result for saved bytes that differ from the open version.
/// Catches the loss of the result of a second package with an open document after a save in the first package,
/// and a result that stays after the last document of the project closes. Catches a log of a hidden error that does not
/// name its crates.
/// Oracle: rustc gives E0308 at bytes 19..24 of the file that holds `false`, read by hand. The save checks `member` and
/// the package of the open `second`, each with its library and its test compile, and both hold `false`.
#[test]
fn a_save_replaces_the_compiler_result_of_each_file() {
    let root = Scratch(super::scratch::Scratch::new("lsp-save-files").unwrap());
    root.root(&["nested", "second"], "");
    root.write("nested/subrosa.toml", "[package]\nname='member'\nedition='2024'\n");
    root.write("second/subrosa.toml", "[package]\nname='second'\nedition='2024'\n");
    root.write("nested/src/lib.rs", "mod other;\n");
    let wrong = "pub fn g() -> u8 { false }\n";
    root.write("nested/src/other.rs", wrong);
    root.write("second/src/lib.rs", wrong);
    let second = uri(&root, "second/src/lib.rs");
    let other = uri(&root, "nested/src/other.rs");
    let uri = uri(&root, "nested/src/lib.rs");
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    let there = format!(r#"{{"textDocument":{{"uri":"{other}"}}}}"#);
    let text = |uri: &str, version: u8, text: &str| {
        let text = text.replace('\n', "\\n");
        format!(r#"{{"textDocument":{{"uri":"{uri}","version":{version}}},"contentChanges":[{{"text":"{text}"}}]}}"#)
    };
    let mismatch = |server: &mut Server, other: &str, version: Json| {
        let result = server.pushed(PUBLISH);
        assert_eq!(result.get("uri").text(), other);
        assert_eq!(result.get("version"), &version);
        let [error] = result.get("diagnostics").items() else {
            panic!("{result:?}")
        };
        assert_eq!(error.get("code").text(), "E0308");
        assert_eq!(error.get("data").get("start"), &Json::Number(19));
        assert_eq!(error.get("data").get("end"), &Json::Number(24));
    };
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    // The check of each later save includes the package of this open document. Its result stays.
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{second}","languageId":"rust","version":1,"text":"pub fn g() -> u8 {{ false }}\n"}}}}"#
        ),
    );
    server.notify(
        "textDocument/didSave",
        &format!(r#"{{"textDocument":{{"uri":"{second}"}}}}"#),
    );
    mismatch(&mut server, &second, Json::Number(1));
    server.checked();
    server.notify(
        "textDocument/didOpen",
        &format!(r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"mod other;\n"}}}}"#),
    );
    // The file with the error is not open. Its result has no version.
    server.notify("textDocument/didSave", &doc);
    mismatch(&mut server, &other, Json::Null);
    server.checked();
    // The document opens with the bytes of the result and keeps it. An edit clears it.
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{other}","languageId":"rust","version":1,"text":"pub fn g() -> u8 {{ false }}\n"}}}}"#
        ),
    );
    let symbols = server.call("textDocument/documentSymbol", &there);
    assert_eq!(symbols.get("result").items()[0].get("name").text(), "g");
    assert!(server.pushed.is_empty());
    server.notify(
        "textDocument/didChange",
        &text(&other, 2, "pub fn g() -> u8 { false } "),
    );
    assert_eq!(server.pushed(PUBLISH).get("diagnostics"), &Json::Array(vec![]));
    // The open bytes of `other.rs` differ from the saved file. No file can show its error, and `lib.rs` is not clean.
    server.notify("textDocument/didSave", &doc);
    let hidden = server.pushed("window/logMessage");
    // The log names the crates with errors as `sr check` does: the library and the test compile of each package.
    assert_eq!(
        hidden.get("message").text(),
        "SR5003: the build failed with an error that no current file shows\n  = note: build failed · 4 crates had errors \
         (member, member, second, second)"
    );
    // One write of both documents gives the result once, with the version of the open document.
    server.notify("textDocument/didChange", &text(&other, 3, wrong));
    server.notify("textDocument/didSave", &there);
    server.notify("textDocument/didSave", &doc);
    mismatch(&mut server, &other, Json::Number(3));
    server.checked();
    // The next save removes `other.rs` from the crate. Its error leaves with the new result.
    let moved = "pub fn h() -> u8 { false }\n";
    root.write("nested/src/lib.rs", moved);
    server.notify("textDocument/didChange", &text(&uri, 2, moved));
    server.notify("textDocument/didSave", &doc);
    let current = server.pushed(PUBLISH);
    assert_eq!(current.get("uri").text(), uri);
    assert_eq!(current.get("version"), &Json::Number(2));
    assert_eq!(current.get("diagnostics").items().len(), 1);
    let obsolete = server.pushed(PUBLISH);
    assert_eq!(obsolete.get("uri").text(), other);
    assert_eq!(obsolete.get("diagnostics"), &Json::Array(vec![]));
    server.notify("textDocument/didChange", &text(&uri, 3, "mod other; "));
    assert_eq!(server.pushed(PUBLISH).get("diagnostics"), &Json::Array(vec![]));
    server.notify("textDocument/didSave", &doc);
    let unsaved = server.pushed("window/logMessage");
    assert_eq!(
        unsaved.get("message").text(),
        "SR5038: the saved file differs from the open document"
    );
    let symbols = server.call("textDocument/documentSymbol", &doc);
    assert_eq!(symbols.get("result").items()[0].get("name").text(), "other");
    // The closed document shows its saved error at the next save. The last close of the project clears each result.
    let here = format!(r#"{{"textDocument":{{"uri":"{second}"}}}}"#);
    server.notify("textDocument/didClose", &doc);
    server.notify("textDocument/didSave", &here);
    let closed = server.pushed(PUBLISH);
    assert_eq!(closed.get("uri").text(), uri);
    assert_eq!(closed.get("version"), &Json::Null);
    assert_eq!(closed.get("diagnostics").items().len(), 1);
    server.checked();
    server.notify("textDocument/didClose", &here);
    let cleared = server.pushed(PUBLISH);
    assert_eq!(cleared.get("uri").text(), second);
    assert_eq!(cleared.get("diagnostics"), &Json::Array(vec![]));
    server.notify("textDocument/didClose", &there);
    let cleared = server.pushed(PUBLISH);
    assert_eq!(cleared.get("uri").text(), uri);
    assert_eq!(cleared.get("diagnostics"), &Json::Array(vec![]));
    server.close();
}

/// A save shows a compiler error when rustc reports it, and the result of the check still follows. The work progress
/// ends only with that result. Catches an error that waits for the end of the check, a check that gives no result
/// after its first list, and a check that repeats for each saved member. Each client feature gets one refresh.
/// Oracle: the gate holds one compiler of `held` until the test opens it, so the check cannot end before. rustc
/// gives E0308 at bytes 19..24 of `wrong/src/lib.rs` and `unused_mut` at bytes 27..28 of `held/src/lib.rs`, read by
/// hand. Its own machine covers the compiler at the gate.
#[test]
fn own_machine_a_save_shows_an_error_before_the_check_ends() {
    let root = Scratch(super::scratch::Scratch::new("lsp-save-early").unwrap());
    root.root(&["gate", "held", "wrong"], "");
    let mut gate = super::jobs::Gate::closed(&root);
    let manifest = "[package]\nname = \"gate\"\n\n[crates.gate]\nkind = \"proc-macro\"\n";
    root.write("gate/subrosa.toml", manifest);
    root.write("gate/src/lib.rs", &gate.pause(&root));
    let manifest = "[package]\nname='held'\nedition='2024'\n\n[deps]\ngate = true\n";
    root.write("held/subrosa.toml", manifest);
    root.write("wrong/subrosa.toml", "[package]\nname='wrong'\nedition='2024'\n");
    let texts = [
        (
            "held/src/lib.rs",
            "pub fn f() -> u8 { let mut x = 1; x }\ngate::pause!();\n",
        ),
        ("wrong/src/lib.rs", "pub fn g() -> u8 { false }\n"),
    ];
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    // The check of a save includes the package of each open document.
    let [held, wrong] = texts.map(|(file, text)| {
        root.write(file, text);
        let (uri, text) = (uri(&root, file), text.replace('\n', "\\n"));
        server.notify(
            "textDocument/didOpen",
            &format!(r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"{text}"}}}}"#),
        );
        uri
    });
    for file in [&wrong, &held] {
        server.notify(
            "textDocument/didSave",
            &format!(r#"{{"textDocument":{{"uri":"{file}"}}}}"#),
        );
    }
    gate.reached();
    let early = server.pushed(PUBLISH);
    assert_eq!(early.get("uri").text(), wrong);
    assert_eq!(early.get("version"), &Json::Number(1));
    let [error] = early.get("diagnostics").items() else {
        panic!("{early:?}")
    };
    assert_eq!(error.get("code").text(), "E0308");
    assert_eq!(error.get("data").get("start"), &Json::Number(19));
    assert_eq!(error.get("data").get("end"), &Json::Number(24));
    assert_eq!(server.works, (1, 0));
    // The result adds the warning of the other package.
    gate.open();
    let result = server.pushed(PUBLISH);
    assert_eq!(result.get("uri").text(), held);
    let [warning] = result.get("diagnostics").items() else {
        panic!("{result:?}")
    };
    assert_eq!(warning.get("code").text(), "unused_mut");
    assert_eq!(warning.get("data").get("start"), &Json::Number(27));
    assert_eq!(warning.get("data").get("end"), &Json::Number(28));
    server.checked();
    assert_eq!(server.works, (1, 1));
    // One refresh of the hints and one of the tests for the two saved members.
    assert_eq!(server.refreshes, Some(2));
    server.close();
}

/// A save of a project file, or a change of a file that the client watches, shows each manifest error at its exact
/// range, and the repair clears it. Catches a manifest error that only a log line names, a save or a watched change of
/// a manifest that starts no check, a clean result for the document while the project does not load, and an error
/// that stays after its repair.
/// Oracle: `absent` is at bytes 46..52 of the member manifest, on line 4. The root manifest lacks `]` at byte 10.
/// SR1006 and SR1001 are the codes of `sr check` for both files.
#[test]
fn a_save_shows_each_manifest_error_at_its_range() {
    let root = Scratch(super::scratch::Scratch::new("lsp-save-manifest").unwrap());
    root.root(&["nested"], "");
    let member = "[package]\nname='member'\nedition='2024'\n";
    root.write("nested/subrosa.toml", member);
    root.write("nested/src/lib.rs", "pub fn f() {}\n");
    let workspace = fs::read_to_string(root.0.join("subrosa.toml")).unwrap();
    let uri = uri(&root, "nested/src/lib.rs");
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify(
        "textDocument/didOpen",
        &format!(r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"pub fn f() {{}}\n"}}}}"#),
    );
    let clean = |server: &mut Server| {
        let result = server.pushed(PUBLISH);
        assert_eq!(result.get("uri").text(), uri);
        assert_eq!(result.get("version"), &Json::Number(1));
        assert_eq!(result.get("diagnostics"), &Json::Array(vec![]));
    };
    server.notify("textDocument/didSave", &doc);
    clean(&mut server);
    for (file, saved, broken, code, range, bytes) in [
        (
            "nested/subrosa.toml",
            member,
            format!("{member}[deps]\nabsent = true\n"),
            "SR1006",
            r#"{"start":{"line":4,"character":0},"end":{"line":4,"character":6}}"#,
            (46, 52),
        ),
        (
            "subrosa.toml",
            workspace.as_str(),
            workspace.replacen(']', "", 1),
            "SR1001",
            r#"{"start":{"line":0,"character":10},"end":{"line":1,"character":0}}"#,
            (10, 11),
        ),
    ] {
        let manifest = super::lsp::uri(&root, file);
        // The client saves the member manifest, and its watcher sees the change of the root manifest.
        let (method, saved_file) = match file {
            "subrosa.toml" => (
                "workspace/didChangeWatchedFiles",
                format!(r#"{{"changes":[{{"uri":"{manifest}","type":2}}]}}"#),
            ),
            _ => (
                "textDocument/didSave",
                format!(r#"{{"textDocument":{{"uri":"{manifest}"}}}}"#),
            ),
        };
        root.write(file, &broken);
        server.notify(method, &saved_file);
        let result = server.pushed(PUBLISH);
        assert_eq!(result.get("uri").text(), manifest);
        assert_eq!(result.get("version"), &Json::Null);
        let [error] = result.get("diagnostics").items() else {
            panic!("{result:?}")
        };
        assert_eq!(error.get("source").text(), "sr");
        assert_eq!(error.get("code").text(), code);
        assert_eq!(error.get("severity"), &Json::Number(1));
        assert_eq!(error.get("range"), &Json::parse(range));
        assert_eq!(error.get("data").get("start"), &Json::Number(bytes.0));
        assert_eq!(error.get("data").get("end"), &Json::Number(bytes.1));
        root.write(file, saved);
        server.notify(method, &saved_file);
        clean(&mut server);
        let repaired = server.pushed(PUBLISH);
        assert_eq!(repaired.get("uri").text(), manifest);
        assert_eq!(repaired.get("diagnostics"), &Json::Array(vec![]));
    }
    server.close();
}

/// Contract: a client that does not pull diagnostics gets one list for each open document. The list holds the compiler
/// diagnostics of the saved check, then the syntax diagnostics of the version. A client that watches files gets the
/// request for the project files after `initialized`.
/// Catches a client that gets no syntax diagnostics, a compiler list that drops them, a list that keeps the compiler
/// diagnostics of an older version, a closed document that keeps its list, and a request with no project file.
/// Oracle: `#[allow(dead_code)]` is at bytes 0..19 and `false` at bytes 41..46 of line 0, counted by hand. The rule of
/// `subrosa.rules` finds the attribute, and rustc gives E0308 for `false`. LSP 3.17 defines the request.
#[test]
fn a_client_that_does_not_pull_gets_one_list_for_each_document() {
    let root = Scratch(super::scratch::Scratch::new("lsp-push").unwrap());
    root.root(&["nested"], "");
    root.write("nested/subrosa.toml", "[package]\nname='member'\nedition='2024'\n");
    root.write(
        "subrosa.rules",
        "v1 workspace::handwritten_allow attribute allow => Explain the exception.\n",
    );
    let file = "nested/src/lib.rs";
    root.write(file, "#[allow(dead_code)] fn f() { let _: u8 = false; }\n");
    let uri = uri(&root, file);
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    let mut server = Server::new(&root);
    let watch =
        r#"{"workspace":{"didChangeWatchedFiles":{"dynamicRegistration":true}},"window":{"workDoneProgress":true}}"#;
    let reply = server.call(
        "initialize",
        &format!(r#"{{"processId":null,"rootUri":null,"capabilities":{watch}}}"#),
    );
    assert_eq!(
        reply.get("result").get("capabilities").get("positionEncoding").text(),
        "utf-16"
    );
    server.notify("initialized", "{}");
    assert_eq!(
        server.receive(),
        r#"{"jsonrpc":"2.0","id":"sr/watch","method":"client/registerCapability","params":{"registrations":[{"id":"sr/watch","method":"workspace/didChangeWatchedFiles","registerOptions":{"watchers":[{"globPattern":"**/{subrosa.toml,subrosa.lock,subrosa.rules,Cargo.toml,Cargo.lock}"}]}}]}}"#
    );
    // Each list: its version, then the code, the first character and the end of each diagnostic.
    let list = |server: &mut Server, version: Json, items: &[(&str, u64, u64)]| {
        let pushed = server.pushed(PUBLISH);
        assert_eq!(pushed.get("uri").text(), uri);
        assert_eq!(pushed.get("version"), &version, "{pushed:?}");
        let got: Vec<_> = (pushed.get("diagnostics").items().iter())
            .map(|item| {
                let range = item.get("range");
                let at = |end: &str| match range.get(end).get("character") {
                    Json::Number(n) => *n,
                    other => panic!("{other:?}"),
                };
                (item.get("code").text().to_owned(), at("start"), at("end"))
            })
            .collect();
        let want: Vec<_> = (items.iter())
            .map(|&(code, start, end)| (code.to_owned(), start, end))
            .collect();
        assert_eq!(got, want, "{pushed:?}");
    };
    let lint = ("workspace::handwritten_allow", 0, 19);
    server.notify(
        "textDocument/didOpen",
        &format!(
            r##"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"#[allow(dead_code)] fn f() {{ let _: u8 = false; }}\n"}}}}"##
        ),
    );
    list(&mut server, Json::Number(1), &[lint]);
    server.notify("textDocument/didSave", &doc);
    list(&mut server, Json::Number(1), &[("E0308", 41, 46), lint]);
    server.checked();
    root.write(file, "#[allow(dead_code)] fn f() { let _: u8 = 42_u8; }\n");
    server.notify(
        "textDocument/didChange",
        &format!(
            r#"{{"textDocument":{{"uri":"{uri}","version":2}},"contentChanges":[{{"range":{{"start":{{"line":0,"character":41}},"end":{{"line":0,"character":46}}}},"text":"42_u8"}}]}}"#
        ),
    );
    list(&mut server, Json::Null, &[]);
    list(&mut server, Json::Number(2), &[lint]);
    server.notify("textDocument/didClose", &doc);
    list(&mut server, Json::Null, &[]);
    server.close();
}

/// A saved document gets the checked edit of its compiler diagnostic, and only its version can take it.
/// Catches an edit with a wrong range, an edit without the version of its bytes, an edit for another range, and an
/// edit that a newer version of the document or a new lint policy still gives.
/// Oracle: a fresh `sr editor check` gives the rustc record. Its primary span is `x` at bytes 27..28 of line 0, and
/// its suggestion removes `mut ` at bytes 23..27. That removal gives `let x`, read by hand.
#[test]
fn a_saved_document_gets_the_checked_edit_of_its_version() {
    let root = Scratch(super::scratch::Scratch::new("lsp-save-edit").unwrap());
    root.root(&["nested"], "");
    root.write("nested/subrosa.toml", "[package]\nname='member'\nedition='2024'\n");
    root.write("nested/src/lib.rs", "pub fn f() -> u8 { let mut x = 1; x }\n");
    let uri = uri(&root, "nested/src/lib.rs");
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    let at = |start: u8, end: u8| {
        format!(
            r#"{{"textDocument":{{"uri":"{uri}"}},"range":{{"start":{{"line":0,"character":{start}}},"end":{{"line":0,"character":{end}}}}},"context":{{"diagnostics":[]}}}}"#
        )
    };
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"pub fn f() -> u8 {{ let mut x = 1; x }}\n"}}}}"#
        ),
    );
    server.notify("textDocument/didSave", &doc);
    let result = server.pushed(PUBLISH);
    let [warning] = result.get("diagnostics").items() else {
        panic!("{result:?}")
    };
    assert_eq!(warning.get("code").text(), "unused_mut");
    assert_eq!(warning.get("severity"), &Json::Number(2));
    assert_eq!(warning.get("data").get("start"), &Json::Number(27));
    assert_eq!(warning.get("data").get("end"), &Json::Number(28));
    let path = root.0.join("nested/src/lib.rs");
    let (status, fresh) = root.sr_in("fresh", &["editor", "check", path.to_str().unwrap()]);
    assert_eq!(status, Some(0), "{fresh}");
    let [record] = fresh
        .lines()
        .filter(|line| line.contains("unused_mut"))
        .collect::<Vec<_>>()[..]
    else {
        panic!("{fresh}")
    };
    let primary = r#""byte_start":27,"byte_end":28,"line_start":1,"line_end":1,"column_start":28,"column_end":29,"is_primary":true"#;
    assert!(record.contains(primary), "{record}");
    let removal = r#""byte_start":23,"byte_end":27,"line_start":1,"line_end":1,"column_start":24,"column_end":28,"is_primary":true"#;
    assert!(
        record.contains(removal) && record.contains(r#""suggested_replacement":"""#),
        "{record}"
    );
    let actions = server.call("textDocument/codeAction", &at(27, 27));
    assert_eq!(
        actions.get("result"),
        &Json::parse(&format!(
            r#"[{{"title":"variable does not need to be mutable","kind":"quickfix","edit":{{"documentChanges":[{{"textDocument":{{"uri":"{uri}","version":1}},"edits":[{{"range":{{"start":{{"line":0,"character":23}},"end":{{"line":0,"character":27}}}},"newText":""}}]}}]}}}}]"#
        ))
    );
    let elsewhere = server.call("textDocument/codeAction", &at(0, 3));
    assert_eq!(elsewhere.get("result"), &Json::Array(vec![]));
    // The lint policy can change without a new version of the document.
    let manifest = super::lsp::uri(&root, "subrosa.toml");
    root.root(&["nested"], "[lints]\nunused_mut = 'allow'\n");
    server.notify(
        "workspace/didChangeWatchedFiles",
        &format!(r#"{{"changes":[{{"uri":"{manifest}","type":2}}]}}"#),
    );
    let allowed = server.call("textDocument/codeAction", &at(27, 27));
    assert_eq!(allowed.get("result"), &Json::Array(vec![]));
    assert_eq!(server.pushed(PUBLISH).get("diagnostics"), &Json::Array(vec![]));
    root.root(&["nested"], "");
    server.notify(
        "textDocument/didSave",
        &format!(r#"{{"textDocument":{{"uri":"{manifest}"}}}}"#),
    );
    assert_eq!(server.pushed(PUBLISH), result);
    assert_eq!(server.call("textDocument/codeAction", &at(27, 27)), actions);
    // The edit applies to version 1 only. Version 2 has no checked edit before its own save.
    server.notify(
        "textDocument/didChange",
        &format!(
            r#"{{"textDocument":{{"uri":"{uri}","version":2}},"contentChanges":[{{"range":{{"start":{{"line":0,"character":23}},"end":{{"line":0,"character":27}}}},"text":""}}]}}"#
        ),
    );
    assert_eq!(server.pushed(PUBLISH).get("diagnostics"), &Json::Array(vec![]));
    let stale = server.call("textDocument/codeAction", &at(23, 24));
    assert_eq!(stale.get("result"), &Json::Array(vec![]));
    root.write("nested/src/lib.rs", "pub fn f() -> u8 { let x = 1; x }\n");
    server.notify("textDocument/didSave", &doc);
    let clean = server.pushed(PUBLISH);
    assert_eq!(clean.get("version"), &Json::Number(2));
    assert_eq!(clean.get("diagnostics"), &Json::Array(vec![]));
    server.close();
}

/// Contract: after a save, a crate whose compile did not reach its lints shows what rsc finds in it, as notes. The notes
/// repeat no lint that the compiler gave, they give no quick fix, and they leave when the compiler gives its lints.
/// Catches a type error that hides each lint of its crate, a lint that shows two times, an edit that only rsc proposes,
/// and a note for a crate that the compiler decides.
/// Oracle: the pinned Clippy gives `unreadable_literal` before type checking and `needless_return` after it. Each byte
/// range is counted by hand in the source.
#[test]
fn a_crate_with_a_type_error_shows_its_lints_as_notes() {
    let root = Scratch::new("lsp-notes");
    root.root(&["util", "app"], "\n[lints.clippy]\nunreadable_literal = \"warn\"\n");
    root.write("app/src/main.rs", "fn main() {\n    util::f();\n}\n");
    let text = |last: &str| {
        format!(
            "pub const LIMIT: i32 = 1000000;\n\npub fn f() -> i32 {{\n    return 1;\n}}\n\npub fn g() -> u8 {{\n    {last}\n}}\n"
        )
    };
    let (wrong, right) = (text("false"), text("0"));
    root.write("util/src/lib.rs", &wrong);
    let lib = uri(&root, "util/src/lib.rs");
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify("textDocument/didOpen", &opened(&lib, &wrong));
    // The last list of the document after a save.
    let saves = |server: &mut Server, expected: &[(&str, u64, &str, u64, u64)]| {
        let doc = format!(r#"{{"textDocument":{{"uri":"{lib}"}}}}"#);
        server.notify("textDocument/didSave", &doc);
        let mut last = server.pushed(PUBLISH);
        server.checked();
        while !server.pushed.is_empty() {
            last = server.pushed(PUBLISH);
        }
        let number = |value: &Json| match value {
            Json::Number(number) => *number,
            other => panic!("{other:?}"),
        };
        let items = last.get("diagnostics").items().iter().map(|item| {
            let (severity, data) = (number(item.get("severity")), item.get("data"));
            let (start, end) = (number(data.get("start")), number(data.get("end")));
            (item.get("source").text(), severity, item.get("code").text(), start, end)
        });
        let mut items: Vec<_> = items.collect();
        items.sort_unstable();
        assert_eq!(items, expected);
    };
    let literal = ("rustc", 2, "clippy::unreadable_literal", 23, 30);
    let note = ("rsc", 3, "clippy::needless_return", 57, 65);
    saves(&mut server, &[note, ("rustc", 1, "E0308", 93, 98), literal]);
    let fixes = actions(&mut server, &lib, (3, 4), "");
    assert_eq!(fixes.get("result"), &Json::Array(vec![]));

    root.write("util/src/lib.rs", &right);
    server.notify("textDocument/didChange", &changed(&lib, 2, &right));
    assert_eq!(server.pushed(PUBLISH).get("diagnostics"), &Json::Array(vec![]));
    saves(&mut server, &[("rustc", 2, "clippy::needless_return", 57, 65), literal]);
    server.close();
}

/// A saved syntax error appears one time. rsc shows it, and the saved check does not repeat it from rustc.
/// Catches the second copy of one syntax error, which rustc reports with no code.
/// Oracle: `;` follows `=` at byte 25, where an expression must start, read by hand.
#[test]
fn a_saved_syntax_error_appears_one_time() {
    let root = Scratch(super::scratch::Scratch::new("lsp-save-syntax").unwrap());
    root.root(&["nested", "second"], "");
    root.write("nested/subrosa.toml", "[package]\nname='member'\nedition='2024'\n");
    root.write("second/subrosa.toml", "[package]\nname='second'\nedition='2024'\n");
    root.write("nested/src/lib.rs", "pub fn f() { let _: u8 = ; }\n");
    root.write("second/src/lib.rs", "pub fn g() -> u8 { false }\n");
    let second = uri(&root, "second/src/lib.rs");
    let uri = uri(&root, "nested/src/lib.rs");
    let doc = format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#);
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{second}","languageId":"rust","version":1,"text":"pub fn g() -> u8 {{ false }}\n"}}}}"#
        ),
    );
    server.notify(
        "textDocument/didSave",
        &format!(r#"{{"textDocument":{{"uri":"{second}"}}}}"#),
    );
    let shown = server.pushed(PUBLISH);
    assert_eq!(shown.get("uri").text(), second);
    assert_eq!(shown.get("diagnostics").items().len(), 1);
    server.checked();
    server.notify(
        "textDocument/didOpen",
        &format!(
            r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"pub fn f() {{ let _: u8 = ; }}\n"}}}}"#
        ),
    );
    let syntax = server.call("textDocument/diagnostic", &doc);
    let [error] = syntax.get("result").get("items").items() else {
        panic!("{syntax:?}")
    };
    assert_eq!(error.get("code").text(), "syntax");
    assert_eq!(error.get("data").get("start"), &Json::Number(25));
    // Another program repairs the second package. Its cleared result is the first message of the next check.
    // A list of rustc for the rejected document comes before it.
    root.write("second/src/lib.rs", "pub fn g() -> u8 { 1 }\n");
    server.notify("textDocument/didSave", &doc);
    let cleared = server.pushed(PUBLISH);
    assert_eq!(cleared.get("uri").text(), second);
    assert_eq!(cleared.get("diagnostics"), &Json::Array(vec![]));
    let symbols = server.call("textDocument/documentSymbol", &doc);
    assert_eq!(symbols.get("result").items()[0].get("name").text(), "f");
    assert!(server.pushed.is_empty());
    server.close();
}

/// Sends `method` with `params`, and checks that the server declines it with `reason` (SR8302). The reply has an error
/// code below zero, which the JSON value of the tests does not hold.
fn refused(server: &mut Server, method: &str, params: String, reason: &str) {
    server.send(&format!(
        r#"{{"jsonrpc":"2.0","method":"{method}","id":"refused","params":{params}}}"#
    ));
    let body = loop {
        let body = server.receive();
        if body.contains(r#""id":"refused""#) {
            break body;
        }
    };
    let message = format!(r#""message":"SR8302: {reason}""#);
    assert!(body.contains(r#""code":-32803"#) && body.contains(&message), "{body}");
}

/// Contract: after a save, the editor answers definition, references, hover and workspace symbols from the compiler
/// facts of the saved check. `sr query code` gives the same answer with no compile, and a document with unsaved bytes
/// gets a declined answer with its reason. A place has the line and the column of the negotiated
/// encoding, also in a file with CRLF line ends and characters of two and four bytes. An unsaved edit inside one
/// function body keeps each answer outside that body, at its place in the edited bytes (D1). In the edited function,
/// rsc answers each local name with its type, a path name after the changed bytes keeps its saved answer, and the type
/// engine answers a field after them and a name in them (D1 step 2). Edits in several bodies and outside the bodies keep
/// each answer that they cannot change, at its edited place. The type engine also answers a name of a changed or a new
/// item, and each name after an edit of an attribute that adds impls (14a step 2). A document of another package declines
/// each name that such an edit or a glob import of its own can change, and gives the reason.
/// Catches a place in a wrong file or range, a column in the wrong encoding, a line or column that counts the bytes of rustc's
/// normalized text and not those on disk, a reference in another member or in a `use` item that the answer loses, a
/// `Self` that names no type, a field of a `Self` literal with no definition, a parameter of an `async fn` with no use, a hover with no signature, parent or documentation above a plain comment, a symbol that the lib and the
/// test compile give two times, an agent answer that differs from the editor answer, an answer that starts a compile, and an answer for bytes
/// that are not saved, a place that an edit of a body does not move, a local of the buffer or a new name with no answer
/// or a wrong one, and a hover with a type that the edit can change. Catches a document with edits in two bodies or a new
/// item that declines each name, a place that an edit before it does not move, and an answer after a new glob import of a
/// library with a new derive. Catches an empty definition, a saved type of a local and a saved method in a document while another open
/// document has an unsaved signature, and a decline of a name that this signature cannot change.
/// Oracle: the line and column of each name, counted by hand in the two sources, and the definition that each name
/// resolves to under the rules of the language.
#[test]
fn a_saved_check_answers_navigation_and_hover() {
    let root = Scratch::new("lsp-facts");
    let util =
        "pub struct Point {\n    pub x: u8,\n}\n\nimpl Point {\n    pub fn double(&self) -> u8 {\n        self.x * 2\n    }\n\n\
                \x20   pub fn next(&self) -> Self {\n        Self { x: self.x + 1 }\n    }\n}\n\n\
                /// Makes a point.\n// A plain comment.\npub fn make(x: u8) -> Point {\n    Point { x: x + 1 }\n}\n\
                /* é😀 */ pub fn wide() {}\npub async fn wait(n: u8) -> u8 {\n    n\n}\n"
            .replace('\n', "\r\n");
    let util = util.as_str();
    let app = "use util::make;\n\nfn main() {\n    let point = make(1);\n    println!(\"{}\", point.double());\n    util::wide();\n}\n";
    root.write("util/src/lib.rs", util);
    root.write("app/src/main.rs", app);
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let at = |uri: &str, line: u8, column: u8| {
        format!(r#"{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":{line},"character":{column}}}}}"#)
    };
    let named = |uri: &str, line: u8, column: u8, declaration: bool| {
        format!(
            r#"{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":{line},"character":{column}}},"context":{{"includeDeclaration":{declaration}}}}}"#
        )
    };
    let place = |uri: &str, line: u8, (start, end): (u8, u8)| {
        format!(
            r#"{{"uri":"{uri}","range":{{"start":{{"line":{line},"character":{start}}},"end":{{"line":{line},"character":{end}}}}}}}"#
        )
    };
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    for (uri, text) in [(&lib, util), (&main, app)] {
        let text = (text.replace('"', "\\\"")).replace('\n', "\\n").replace('\r', "\\r");
        server.notify(
            "textDocument/didOpen",
            &format!(r#"{{"textDocument":{{"uri":"{uri}","languageId":"rust","version":1,"text":"{text}"}}}}"#),
        );
    }
    server.notify(
        "textDocument/didSave",
        &format!(r#"{{"textDocument":{{"uri":"{main}"}}}}"#),
    );
    let clean = server.pushed(PUBLISH);
    assert_eq!(
        (clean.get("uri").text(), clean.get("diagnostics")),
        (main.as_str(), &Json::Array(vec![]))
    );
    server.checked();
    let made = server.call("textDocument/definition", &at(&main, 3, 17));
    // `/* é😀 */ pub fn ` has 20 bytes and 17 UTF-16 units.
    let wide = server.call("textDocument/definition", &at(&main, 5, 11));
    assert_eq!(
        wide.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 19, (17, 21))))
    );
    assert_eq!(
        made.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 16, (7, 11))))
    );
    let bound = server.call("textDocument/definition", &at(&main, 4, 21));
    assert_eq!(
        bound.get("result"),
        &Json::parse(&format!("[{}]", place(&main, 3, (8, 13))))
    );
    let calls = server.call("textDocument/references", &named(&lib, 16, 8, true));
    // The name of the `use` item is a reference too.
    let expected = [
        place(&main, 0, (10, 14)),
        place(&main, 3, (16, 20)),
        place(&lib, 16, (7, 11)),
    ]
    .join(",");
    assert_eq!(calls.get("result"), &Json::parse(&format!("[{expected}]")));
    // `Self` names the type of its impl.
    let named_self = server.call("textDocument/definition", &at(&lib, 9, 27));
    assert_eq!(
        named_self.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 0, (11, 16))))
    );
    let points = server.call("textDocument/references", &named(&lib, 0, 12, false));
    let expected = [(4, (5, 10)), (9, (26, 30)), (10, (8, 12)), (16, (22, 27)), (17, (4, 9))]
        .map(|(line, range)| place(&lib, line, range))
        .join(",");
    assert_eq!(points.get("result"), &Json::parse(&format!("[{expected}]")));
    for (line, column, value, range) in [
        (
            4,
            27,
            "```rust\nutil::Point\n```\n\n```rust\npub fn double(&self) -> u8\n```",
            (25, 31),
        ),
        (
            3,
            17,
            "```rust\nutil\n```\n\n```rust\npub fn make(x: u8) -> Point\n```\n\n---\n\nMakes a point.",
            (16, 20),
        ),
        (3, 10, "```rust\nlet point: Point\n```", (8, 13)),
    ] {
        let hover = server.call("textDocument/hover", &at(&main, line, column));
        assert_eq!(hover.get("result").get("contents").get("value").text(), value);
        let range = Json::parse(&place(&main, line, range));
        assert_eq!(hover.get("result").get("range"), range.get("range"));
    }
    // A struct shows its fields, with the line ends of Markdown.
    let point = server.call("textDocument/hover", &at(&lib, 16, 23));
    assert_eq!(
        point.get("result").get("contents").get("value").text(),
        "```rust\nutil\n```\n\n```rust\npub struct Point {\n    pub x: u8,\n}\n```"
    );
    let symbols = server.call("workspace/symbol", r#"{"query":"mak"}"#);
    let [symbol] = symbols.get("result").items() else {
        panic!("{symbols:?}")
    };
    assert_eq!(
        (symbol.get("name").text(), symbol.get("containerName").text()),
        ("make", "util")
    );
    assert_eq!(symbol.get("kind"), &Json::Number(12));
    assert_eq!(symbol.get("location"), &Json::parse(&place(&lib, 16, (7, 11))));
    // An agent gets the answer of the editor from the stored facts, with no compile.
    let trace = root.0.join("code.trace.json");
    let path = root.0.join("app/src/main.rs");
    let args = [
        "query",
        "code",
        "--operation",
        "definition",
        "--position",
        "3,17",
        path.to_str().unwrap(),
    ];
    let output = root.sr(&[&args[..], &["--trace", trace.to_str().unwrap()]].concat());
    assert_eq!(output.status.code(), Some(0));
    let agent = Json::parse(String::from_utf8(output.stdout).unwrap().trim_end());
    assert_eq!(
        (agent.get("result"), agent.get("coverage").text()),
        (made.get("result"), "partial")
    );
    let args = [&args[..4], &["--position", "5,11", "--encoding", "utf-8", args[6]]].concat();
    let output = root.sr(&args);
    assert_eq!(output.status.code(), Some(0));
    let agent = Json::parse(String::from_utf8(output.stdout).unwrap().trim_end());
    assert_eq!(
        agent.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 19, (20, 24))))
    );
    let trace = fs::read_to_string(&trace).unwrap();
    for compiler in ["rustc", "rustc.exe", "clippy-driver", "clippy-driver.exe"] {
        assert!(
            !trace.contains(&format!("\"name\":\"{compiler}\",\"cat\":\"process\"")),
            "query starts {compiler}"
        );
    }
    let text = |text: &str| (text.replace('"', "\\\"")).replace('\n', "\\n").replace('\r', "\\r");
    let change = |uri: &str, version: u8, text: &str| {
        format!(r#"{{"textDocument":{{"uri":"{uri}","version":{version}}},"contentChanges":[{{"text":"{text}"}}]}}"#)
    };
    // The field of a `Self` literal names its field.
    let field = server.call("textDocument/definition", &at(&lib, 10, 15));
    assert_eq!(
        field.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 1, (8, 9))))
    );
    // An `async fn` binds each parameter again in its body. The use names the parameter.
    let uses = server.call("textDocument/references", &named(&lib, 20, 18, true));
    let expected = format!("[{},{}]", place(&lib, 20, (18, 19)), place(&lib, 21, (4, 5)));
    assert_eq!(uses.get("result"), &Json::parse(&expected));
    // An edit inside the body of `double` adds one line. Each place after that body moves one line down, and rsc
    // resolves the locals of `double`: the new `y` and the parameter `self`, which the changed bytes name.
    let edited = util.replacen("self.x * 2", "let y = self.x;\r\n        y * 2", 1);
    server.notify("textDocument/didChange", &change(&lib, 2, &text(&edited)));
    let points = server.call("textDocument/references", &named(&lib, 0, 12, false));
    let expected = [
        (4, (5, 10)),
        (10, (26, 30)),
        (11, (8, 12)),
        (17, (22, 27)),
        (18, (4, 9)),
    ]
    .map(|(line, range)| place(&lib, line, range))
    .join(",");
    assert_eq!(points.get("result"), &Json::parse(&format!("[{expected}]")));
    let local = server.call("textDocument/definition", &at(&lib, 7, 8));
    assert_eq!(
        local.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 6, (12, 13))))
    );
    let uses = server.call("textDocument/references", &named(&lib, 6, 12, true));
    let expected = format!("[{},{}]", place(&lib, 6, (12, 13)), place(&lib, 7, (8, 9)));
    assert_eq!(uses.get("result"), &Json::parse(&expected));
    let parameter = server.call("textDocument/definition", &at(&lib, 6, 17));
    assert_eq!(
        parameter.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 5, (19, 23))))
    );
    let typed = server.call("textDocument/hover", &at(&lib, 7, 8));
    let shown = typed.get("result").get("contents").get("value").text();
    assert_eq!(shown, "```rust\nlet y: u8\n```");
    // `self.x` moved into the new `let`, and the type of its receiver can change after the first changed byte. So the type
    // engine gives its field.
    let moved = server.call("textDocument/definition", &at(&lib, 6, 21));
    assert_eq!(moved.get("result"), field.get("result"));
    // A new statement before the code of `next`: each name after it keeps its saved answer.
    let edited = util.replacen("        Self { x", "        let z = 1;\r\n        Self { x", 1);
    server.notify("textDocument/didChange", &change(&lib, 3, &text(&edited)));
    let named_type = server.call("textDocument/definition", &at(&lib, 11, 9));
    assert_eq!(
        named_type.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 0, (11, 16))))
    );
    let field = server.call("textDocument/definition", &at(&lib, 11, 15));
    assert_eq!(
        field.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 1, (8, 9))))
    );
    let parameter = server.call("textDocument/definition", &at(&lib, 11, 19));
    assert_eq!(
        parameter.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 9, (17, 21))))
    );
    let member = server.call("textDocument/definition", &at(&lib, 11, 23));
    assert_eq!(member.get("result"), field.get("result"));
    // Edits in the bodies of `double` and `make`: each name outside the changed bytes keeps its answer.
    let edited = (util.replacen("self.x * 2", "self.x * 3", 1)).replacen("x: x + 1 }", "x: x + 2 }", 1);
    server.notify("textDocument/didChange", &change(&lib, 4, &text(&edited)));
    let point = server.call("textDocument/definition", &at(&lib, 17, 4));
    assert_eq!(
        point.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 0, (11, 16))))
    );
    let parameter = server.call("textDocument/definition", &at(&lib, 17, 15));
    assert_eq!(
        parameter.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 16, (12, 13))))
    );
    // A new function after the last item. The type engine knows its names, and the other names keep their answers.
    let edited = format!("{util}pub fn triple(p: &Point) -> u8 {{\r\n    p.x * 3\r\n}}\r\n");
    server.notify("textDocument/didChange", &change(&lib, 5, &text(&edited)));
    let point = server.call("textDocument/definition", &at(&lib, 17, 4));
    assert_eq!(
        point.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 0, (11, 16))))
    );
    let parameter = server.call("textDocument/definition", &at(&lib, 17, 15));
    assert_eq!(
        parameter.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 16, (12, 13))))
    );
    let new = server.call("textDocument/definition", &at(&lib, 23, 8));
    assert_eq!(
        new.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 23, (7, 13))))
    );
    let new = server.call("textDocument/hover", &at(&lib, 23, 8));
    assert_eq!(
        new.get("result").get("contents").get("value").text(),
        "```rust\nutil\n```\n\n```rust\npub fn triple(p: &Point) -> u8\n```"
    );
    let member = server.call("textDocument/definition", &at(&lib, 6, 13));
    assert_eq!(member.get("result"), field.get("result"));
    // A method of the standard library in a statement that nobody saved.
    let edited = util.replacen("self.x * 2", "\"é😀\".to_owned().len() as u8", 1);
    server.notify("textDocument/didChange", &change(&lib, 6, &text(&edited)));
    let length = server.call("textDocument/hover", &at(&lib, 6, 25));
    assert_eq!(
        length
            .get("result")
            .get("contents")
            .get("value")
            .text()
            .split("\n\n---")
            .next(),
        Some("```rust\nalloc::string::String\n```\n\n```rust\npub const fn len(&self) -> usize\n```")
    );
    // An import before the first item and an edit in a body. Each place moves one line down, also the place that a
    // request from `main.rs` gets.
    let edited = format!("use std::fmt;\r\n{}", util.replacen("self.x * 2", "self.x * 4", 1));
    server.notify("textDocument/didChange", &change(&lib, 7, &text(&edited)));
    let point = server.call("textDocument/definition", &at(&lib, 18, 4));
    assert_eq!(
        point.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 1, (11, 16))))
    );
    let made = server.call("textDocument/definition", &at(&main, 3, 17));
    assert_eq!(
        made.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 17, (7, 11))))
    );
    // A changed signature: the type engine answers a name of `make`, and a name in another item keeps its answer.
    let edited = util.replacen("pub fn make(x: u8)", "pub fn make(x: u16)", 1);
    server.notify("textDocument/didChange", &change(&lib, 8, &text(&edited)));
    let point = server.call("textDocument/definition", &at(&lib, 17, 4));
    assert_eq!(
        point.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 0, (11, 16))))
    );
    let named_type = server.call("textDocument/definition", &at(&lib, 10, 9));
    assert_eq!(
        named_type.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 0, (11, 16))))
    );
    // The saved `main.rs` names `make`, whose unsaved signature gives `point` its type and `double` its receiver.
    // `wide` has no part of that signature.
    let other = ["util", "src", "lib.rs"].join(std::path::MAIN_SEPARATOR_STR);
    let reason = format!("an edit of {other} can change this name").replace('\\', "\\\\");
    for (method, line, column) in [
        ("textDocument/definition", 3, 17),
        ("textDocument/hover", 3, 10),
        ("textDocument/definition", 4, 27),
    ] {
        refused(&mut server, method, at(&main, line, column), &reason);
    }
    let wide = server.call("textDocument/definition", &at(&main, 5, 11));
    assert_eq!(
        wide.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 19, (17, 21))))
    );
    // A derive on an existing struct adds impls, so the type engine answers each name of the document.
    let edited = format!("#[derive(Clone)]\r\n{util}");
    server.notify("textDocument/didChange", &change(&lib, 9, &text(&edited)));
    let point = server.call("textDocument/definition", &at(&lib, 18, 4));
    assert_eq!(
        point.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 1, (11, 16))))
    );
    // A glob import can bring any name, and no check has the new impls of the library.
    let edited = app.replacen("use util::make;", "use util::*;", 1);
    server.notify("textDocument/didChange", &change(&main, 2, &text(&edited)));
    refused(
        &mut server,
        "textDocument/definition",
        at(&main, 3, 17),
        "an edit of a glob import can change each name of the document",
    );
    server.close();
}

/// Contract: a rename gives the client its edit only when the facts prove it, or when the compiler checked it in a copy
/// of the project. The edit has the new name at each place that names the target, also in a member that depends on its
/// package and has no open document, and each open document has its version. A rename declines with its reason when
/// a name gets another target, when the renamed code does not compile, when the new name is no identifier, when an
/// `extern` block declares the name, and when an open document has unsaved bytes. `textDocument/prepareRename` gives the
/// range of the name.
/// Catches an edit that misses the place in the member with no open document, an edit with no document version, a
/// rename that lets a `let` take the use of a parameter, a rename that gives two functions one name, a new name that no
/// linker finds, and an edit of bytes that are not saved. Also catches a rename that declines because one `use` brings
/// the target and an item that keeps its name.
/// Oracle: the line and the column of each name, counted by hand in the two sources. In `sum`, `second + second` names
/// the `let` two times under the scope rules of Rust, so the use of the parameter gets another target. rustc gives
/// E0428 at the second of two functions with one name, which is line 5.
#[test]
fn a_rename_gives_its_checked_edit_or_its_reason() {
    let root = Scratch::new("lsp-rename");
    let util = "pub fn area(side: u32) -> u32 {\n    side * side\n}\n\n\
                pub fn twice(side: u32) -> u32 {\n    area(side) + area(side)\n}\n\n\
                pub fn sum(first: u32) -> u32 {\n    let second = 1;\n    first + second\n}\n\n\
                unsafe extern \"C\" {\n    safe fn abs(value: i32) -> i32;\n}\n\n\
                pub fn size(value: i32) -> i32 {\n    abs(value)\n}\n\n\
                mod flush {\n    pub fn flush() -> u32 {\n        1\n    }\n}\npub use flush::flush;\n\n\
                pub mod end {\n    use crate::flush;\n\n    pub fn end() -> u32 {\n        flush()\n    }\n}\n";
    root.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", util::area(2));\n}\n",
    );
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = saved_util(&root, util);
    let prepared = server.call("textDocument/prepareRename", &format!("{{{}}}", at(&lib, 5, 5)));
    assert_eq!(prepared.get("result"), &Json::parse(&range(5, (4, 8))));
    // `app` has no open document, so only the rename checks it.
    let edits: &[Edit<'_>] = &[(0, (7, 11), "square"), (5, (4, 8), "square"), (5, (17, 21), "square")];
    server.renames(
        &at(&lib, 0, 8),
        "square",
        &[(&main, "null", &[(1, (25, 29), "square")]), (&lib, "1", edits)],
        &[],
    );
    // The `use` in `end` brings the function and its module, and the module keeps its name.
    let edits: &[Edit<'_>] = &[
        (22, (11, 16), "drain"),
        (26, (15, 20), "drain"),
        (29, (15, 20), "drain"),
        (32, (8, 13), "drain"),
    ];
    server.renames(&at(&lib, 22, 11), "drain", &[(&lib, "1", edits)], &[]);
    let capture = "the new name gives another meaning to a name of the crate `util`";
    server.declines(&at(&lib, 8, 12), "second", capture);
    let file = ["util", "src", "lib.rs"]
        .join(std::path::MAIN_SEPARATOR_STR)
        .replace('\\', "\\\\");
    let twice = format!("the renamed code does not compile: {file}:5: the name `twice` is defined multiple times");
    server.declines(&at(&lib, 0, 8), "twice", &twice);
    server.declines(&at(&lib, 0, 8), "fn", "the new name is no identifier");
    let symbol = "an `extern` block declares this name, and the linker finds it by its spelling";
    server.declines(&at(&lib, 18, 5), "absolute", symbol);
    server.notify(
        "textDocument/didChange",
        &format!(
            r#"{{"textDocument":{{"uri":"{lib}","version":2}},"contentChanges":[{{"range":{},"text":"\n"}}]}}"#,
            range(0, (0, 0))
        ),
    );
    server.declines(&at(&lib, 1, 8), "square", &format!("{file} has unsaved bytes"));
    server.close();
}

/// Contract: a field shorthand names its field and its value at one place, and a rename keeps the name that it does
/// not change. The field `x` becomes `across: x` in a struct expression and `across: ref x` in a struct
/// pattern. A value or a binding becomes `x: ref other` or `y: top`. The rename and the references of a field also hold a
/// struct pattern in a member with no open document. They hold each shorthand, and a shorthand goes to its value.
/// One token of a macro call that is a field and its binding takes the new name alone, because the macro takes no `:`.
/// Catches a rename that writes only the new name at a shorthand, so the renamed code does not compile and the rename
/// declines. Also catches an edit after the `ref` of a binding, and a reference list with no field of a pattern.
/// Oracle: the line and the columns of each name, counted by hand in the two sources. Rust reads `Point { x }` as
/// `Point { x: x }` in an expression and in a pattern, and `ref` belongs to the binding.
#[test]
fn a_rename_keeps_the_other_name_of_a_field_shorthand() {
    let root = Scratch::new("lsp-rename-shorthand");
    let util = "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n\n\
                pub fn point(x: u32, y: u32) -> Point {\n    Point { x, y }\n}\n\n\
                pub fn sum(point: &Point) -> u32 {\n    let Point { ref x, y } = *point;\n    \
                let base = { let other = 1; other };\n    *x + y + base\n}\n\n\
                macro_rules! total {\n    ($of:ident { $($field:ident),* }) => {\n        \
                pub fn total(of: &$of) -> u32 {\n            let $of { $($field),* } = of;\n            \
                0 $(+ *$field)*\n        }\n    };\n}\n\n\
                pub struct Pair {\n    pub left: u32,\n    pub right: u32,\n}\n\n\
                total!(Pair { left, right });\n\n\
                pub fn tail(start: usize, text: &str) -> &str {\n    &text[start..]\n}\n";
    root.write(
        "app/src/main.rs",
        "fn main() {\n    let util::Point { x: left, .. } = util::point(1, 2);\n    println!(\"{left}\");\n}\n",
    );
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = saved_util(&root, util);
    // The `x` of `Point { x, y }` is the parameter of `point`.
    let defined = server.call("textDocument/definition", &format!("{{{}}}", at(&lib, 6, 12)));
    let parameter = format!(r#"[{{"uri":"{lib}","range":{}}}]"#, range(5, (13, 14)));
    assert_eq!(defined.get("result"), &Json::parse(&parameter));
    // The field `x`, from its declaration. `app` has no open document.
    server.renames(
        &at(&lib, 1, 8),
        "across",
        &[
            (&main, "null", &[(1, (22, 23), "across")]),
            (
                &lib,
                "1",
                &[
                    (1, (8, 9), "across"),
                    (6, (12, 13), "across: x"),
                    (10, (16, 21), "across: ref x"),
                ],
            ),
        ],
        &[],
    );
    // The binding `x` of `sum`, from its use. The block before that use has an `other` too, whose scope ends there, so
    // only the compiler shows that this rename is right.
    server.renames(
        &at(&lib, 12, 5),
        "other",
        &[(&lib, "1", &[(10, (16, 21), "x: ref other"), (12, (5, 6), "other")])],
        &[],
    );
    // The parameter `y` of `point`, from its declaration.
    server.renames(
        &at(&lib, 5, 21),
        "top",
        &[(&lib, "1", &[(5, (21, 22), "top"), (6, (15, 16), "y: top")])],
        &[],
    );
    // One token of the macro call gives the field and the binding of its pattern.
    server.renames(
        &at(&lib, 25, 9),
        "first",
        &[(&lib, "1", &[(25, (8, 12), "first"), (29, (14, 18), "first")])],
        &[],
    );
    // A range is no shorthand, although rustc reads it as `RangeFrom { start: start }`.
    server.renames(
        &at(&lib, 31, 13),
        "begin",
        &[(&lib, "1", &[(31, (12, 17), "begin"), (32, (10, 15), "begin")])],
        &[],
    );
    let named = server.call(
        "textDocument/references",
        &format!(r#"{{{},"context":{{"includeDeclaration":true}}}}"#, at(&lib, 1, 8)),
    );
    let place =
        |uri: &str, line: u8, columns: (u8, u8)| format!(r#"{{"uri":"{uri}","range":{}}}"#, range(line, columns));
    // `app` has no open document, and the check of the first rename gave its result.
    let expected = format!(
        "[{},{},{},{}]",
        place(&main, 1, (22, 23)),
        place(&lib, 1, (8, 9)),
        place(&lib, 6, (12, 13)),
        place(&lib, 10, (20, 21))
    );
    assert_eq!(named.get("result"), &Json::parse(&expected));
    server.close();
}

/// Contract: the item of a trait and the item of each impl of it are one name for a rename, also from the impl and in a
/// member with no open document. The definition of the name in an impl is the item of the trait, and its
/// hover is the item of the impl.
/// Catches a rename that leaves the name in an impl, which rustc rejects with E0407, and a hover that shows the
/// documentation of the trait for the item of an impl.
/// Oracle: the line and the columns of each `area`, counted by hand in the two sources. A call through a trait names the
/// item of that trait.
#[test]
fn a_rename_of_a_trait_item_changes_each_impl() {
    let root = Scratch::new("lsp-rename-trait");
    let util = "pub trait Shape {\n    /// The area of the shape.\n    fn area(&self) -> u32;\n}\n\n\
                pub struct Square(pub u32);\n\n\
                impl Shape for Square {\n    /// The side times the side.\n    fn area(&self) -> u32 {\n        \
                self.0 * self.0\n    }\n}\n\n\
                pub fn twice(shape: &impl Shape) -> u32 {\n    shape.area() * 2\n}\n";
    root.write(
        "app/src/main.rs",
        "use util::Shape;\n\nstruct Unit;\n\nimpl Shape for Unit {\n    fn area(&self) -> u32 {\n        1\n    }\n}\n\n\
         fn main() {\n    println!(\"{}\", util::twice(&Unit) + util::Square(2).area());\n}\n",
    );
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = saved_util(&root, util);
    let defined = server.call("textDocument/definition", &format!("{{{}}}", at(&lib, 9, 7)));
    let item = format!(r#"[{{"uri":"{lib}","range":{}}}]"#, range(2, (7, 11)));
    assert_eq!(defined.get("result"), &Json::parse(&item));
    let hover = server.call("textDocument/hover", &format!("{{{}}}", at(&lib, 9, 7)));
    let text = hover.get("result").get("contents").get("value").text();
    assert!(
        text.ends_with("```rust\nfn area(&self) -> u32\n```\n\n---\n\nThe side times the side."),
        "{text}"
    );
    let app: &[Edit<'_>] = &[(5, (7, 11), "size"), (11, (56, 60), "size")];
    let edits: &[Edit<'_>] = &[(2, (7, 11), "size"), (9, (7, 11), "size"), (15, (10, 14), "size")];
    server.renames(
        &at(&lib, 9, 7),
        "size",
        &[(&main, "null", app), (&lib, "1", edits)],
        &[],
    );
    server.close();
}

/// Contract: the rename of a module also moves its file and the directory of its child modules, after the changes of the
/// documents. The file of a `#[path]` attribute keeps its name, and it has a path with no `..`.
/// A client that cannot move a file gets that reason with no compile.
/// Catches an edit that leaves the file at the old name, which rustc rejects with E0583, and an edit that moves the file
/// and leaves its child modules. Also catches a file that no document names, because rustc gives `src/../shared`, and a
/// compiler check of an edit that the client cannot take.
/// Oracle: the columns of each `shape`, counted by hand, and the two files that the Rust reference gives a module:
/// `form.rs`, with its child modules below `form/`. The compiler checks a copy in `target/candidates`.
#[test]
fn a_rename_of_a_module_moves_its_files() {
    let root = Scratch::new("lsp-rename-module");
    let util = "pub mod shape;\n#[path = \"../shared/part.rs\"]\npub mod part;\n\n\
                pub fn area() -> u32 {\n    shape::square::side() * part::portion()\n}\n";
    root.write("util/shared/part.rs", "pub fn portion() -> u32 {\n    2\n}\n");
    root.write("util/src/shape.rs", "pub mod square;\n");
    root.write("util/src/shape/square.rs", "pub fn side() -> u32 {\n    3\n}\n");
    root.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", util::area());\n}\n",
    );
    let lib = uri(&root, "util/src/lib.rs");
    // The function `area` has the new name, so the facts do not prove this rename.
    let mut server = saved_util_in(&root, util, (Server::new(&root), "utf-8"));
    let fixed = "this rename moves the file of a module, which this editor does not support";
    server.declines(&at(&lib, 0, 10), "area", fixed);
    server.close();
    assert!(!root.0.join("target/candidates").exists());
    let mut server = saved_util(&root, util);
    let moved = |from: &str, to: &str| {
        let (from, to) = (uri(&root, from), uri(&root, to));
        format!(r#"{{"kind":"rename","oldUri":"{from}","newUri":"{to}"}}"#)
    };
    server.renames(
        &at(&lib, 0, 10),
        "form",
        &[(&lib, "1", &[(0, (8, 13), "form"), (5, (4, 9), "form")])],
        &[
            &moved("util/src/shape.rs", "util/src/form.rs"),
            &moved("util/src/shape", "util/src/form"),
        ],
    );
    server.renames(
        &at(&lib, 2, 9),
        "piece",
        &[(&lib, "1", &[(2, (8, 12), "piece"), (5, (28, 32), "piece")])],
        &[],
    );
    let part = uri(&root, "util/shared/part.rs");
    server.renames(
        &at(&lib, 5, 36),
        "share",
        &[
            (&part, "null", &[(0, (7, 14), "share")]),
            (&lib, "1", &[(5, (34, 41), "share")]),
        ],
        &[],
    );
    server.close();
}

/// Contract: a rename follows a name into the macros that take it. `offset_of!` names a field, and a field of
/// that field. A macro can also make a longer name of it, such as `with_size`, which no token spells. The rename then needs
/// the compiler, which shows each use of that name.
/// Catches an edit that leaves a field in an `offset_of!`, an edit that gives it the name of the other field there, and
/// an edit that changes the name of a generated method and not its calls.
/// Oracle: the line and the columns of each name, counted by hand. rustc gives E0599 at line 28 for the method that the
/// macro no longer makes.
#[test]
fn a_rename_follows_a_name_into_a_macro() {
    let root = Scratch::new("lsp-rename-macro");
    let util = "#![feature(macro_metavar_expr_concat)]\n\n\
                pub struct Edge {\n    pub start: u64,\n    pub end: u32,\n}\n\n\
                pub struct Unit {\n    pub size: u32,\n    pub edge: Edge,\n}\n\n\
                pub const END: usize = std::mem::offset_of!(Unit, edge.end);\n\n\
                macro_rules! with {\n    ($of:ident, $name:ident) => {\n        impl $of {\n            \
                pub fn ${concat(with_, $name)}(self) -> u32 {\n                self.$name\n            }\n        \
                }\n    };\n}\n\n\
                with!(Unit, size);\n\n\
                pub fn made(unit: Unit) -> u32 {\n    let made = unit.with_size();\n    made * 2\n}\n";
    root.write("app/src/main.rs", "fn main() {\n    println!(\"{}\", util::END);\n}\n");
    let lib = uri(&root, "util/src/lib.rs");
    let mut server = saved_util(&root, util);
    let edits: &[Edit<'_>] = &[(4, (8, 11), "stop"), (12, (55, 58), "stop")];
    server.renames(&at(&lib, 4, 8), "stop", &[(&lib, "1", edits)], &[]);
    let edits: &[Edit<'_>] = &[(9, (8, 12), "side"), (12, (50, 54), "side")];
    server.renames(&at(&lib, 12, 51), "side", &[(&lib, "1", edits)], &[]);
    let file = ["util", "src", "lib.rs"]
        .join(std::path::MAIN_SEPARATOR_STR)
        .replace('\\', "\\\\");
    let made = "no method named `with_size` found for struct `Unit` in the current scope";
    server.declines(
        &at(&lib, 8, 8),
        "extent",
        &format!("the renamed code does not compile: {file}:28: {made}"),
    );
    server.close();
}

/// Contract: a rename that the facts prove starts no compile. The proof covers an item with its uses in
/// another member, a method whose new name only a parameter has, a binding of two alternatives with its use in a format
/// string, and a type with the name of its derive. A use behind a `cfg` that the check does not enable keeps the old
/// name. A name that an item has already, and a use that no compile resolved, still need the compiler: the input of
/// `stringify!`, the list of an attribute, and a macro with no call.
/// Catches a rename that declines with code for another host, and a compile for a rename that the facts prove. Also
/// catches an edit that gives two functions one name, one that leaves the inline argument of a format string, one that
/// leaves the second alternative of a pattern, and one that leaves a parameter in its attribute.
/// Oracle: the line and the columns of each name, counted by hand in the two sources. The compiler checks a copy in
/// `target/candidates`. rustc gives E0428 at line 14, and it compiles none of the three uses.
#[test]
fn a_rename_that_the_facts_prove_starts_no_compile() {
    let root = Scratch::new("lsp-rename-proof");
    let util = "pub struct Unit(pub u32);\n\nimpl Unit {\n    pub fn grow(&self) -> u32 {\n        self.0 + 1\n    }\n}\n\n\
                pub fn area(side: u32) -> u32 {\n    side * Unit(side).grow()\n}\n\n\
                /// The text of either value.\n\
                pub fn text(value: Result<u32, u32>) -> String {\n    match value {\n        \
                Ok(held) | Err(held) => format!(\"{held}\"),\n    }\n}\n\n\
                pub fn hidden() -> u32 {\n    1\n}\n\n\
                #[cfg(any())]\npub fn gated() -> Result<u32, u32> {\n    Ok(hidden())\n}\n\n\
                #[cfg_attr(any(), expect(dead_code, reason = \"hidden from view\"))]\n\
                pub fn label() -> &'static str {\n    stringify!(label)\n}\n\n\
                #[cfg_attr(any(), skip(count))]\npub fn kept(count: u32) -> u32 {\n    #[cfg(any())]\n    \
                assert_eq!(count, hidden());\n    count\n}\n\n\
                pub trait Shrink {\n    fn shrink(&self) -> u32;\n}\n\n\
                #[macro_export]\nmacro_rules! shrinks {\n    ($of:ty) => {\n        \
                impl $crate::Shrink for $of {\n            fn shrink(&self) -> u32 {\n                1\n            \
                }\n        }\n    };\n}\n\n\
                #[derive(std::fmt::Debug)]\npub struct Debug(pub u32);\n";
    root.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", util::area(2), util::hidden());\n}\n",
    );
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = saved_util(&root, util);
    server.renames(
        &at(&lib, 8, 8),
        "square",
        &[
            (&main, "null", &[(1, (28, 32), "square")]),
            (&lib, "1", &[(8, (7, 11), "square")]),
        ],
        &[],
    );
    server.renames(
        &at(&lib, 9, 25),
        "side",
        &[(&lib, "1", &[(3, (11, 15), "side"), (9, (22, 26), "side")])],
        &[],
    );
    let edits: &[Edit<'_>] = &[(15, (11, 15), "kept"), (15, (23, 27), "kept"), (15, (42, 46), "kept")];
    server.renames(&at(&lib, 15, 24), "kept", &[(&lib, "1", edits)], &[]);
    server.renames(
        &at(&lib, 56, 12),
        "Shown",
        &[(&lib, "1", &[(56, (11, 16), "Shown")])],
        &[],
    );
    server.renames(
        &at(&lib, 19, 8),
        "shown",
        &[
            (&main, "null", &[(1, (43, 49), "shown")]),
            (&lib, "1", &[(19, (7, 13), "shown")]),
        ],
        &[],
    );
    assert!(!root.0.join("target/candidates").exists());
    let twice = format!(
        "the renamed code does not compile: {}:14: the name `text` is defined multiple times",
        ["util", "src", "lib.rs"].join(std::path::MAIN_SEPARATOR_STR)
    );
    server.declines(&at(&lib, 8, 8), "text", &twice.replace('\\', "\\\\"));
    let [label, count, shrink]: [&[Edit<'_>]; 3] = [
        &[(29, (7, 12), "mark")],
        &[(34, (12, 17), "total"), (37, (4, 9), "total")],
        &[(41, (7, 13), "reduce")],
    ];
    for (line, column, new, edits) in [
        (29, 8, "mark", label),
        (34, 13, "total", count),
        (41, 8, "reduce", shrink),
    ] {
        server.renames(&at(&lib, line, column), new, &[(&lib, "1", edits)], &[]);
    }
    server.close();
}

/// Contract: the check of a rename runs the build-time code that the next save runs, and no process of it changes a
/// saved file. It takes each saved result and the compiler state of the saved workspace, and that save
/// takes the compiles of the check. A build script can read the `.git` of its checkout, and a Git that it starts goes on
/// without the lock of the index.
/// Catches a rename that declines for a build script on Linux or Windows, and a second run of a script that reads no
/// renamed file. Catches a write of a saved file in place, a new file, a removal, a rename from and to a saved name, a
/// write through a new hard link, and a write of a child process. Also catches a save that compiles the renamed code again,
/// and a second compiler state in the store.
/// Oracle: the names and the bytes of the saved files before the check, the log of the script of `app`, the end of each
/// compile of `sr check`, the one workspace of the test, and the columns of each name, counted by hand.
#[test]
fn a_rename_check_runs_the_code_of_the_next_save_and_writes_no_saved_file() {
    let root = Scratch::new("lsp-rename-check");
    let (kept, log) = (root.0.join("kept"), root.0.parent().unwrap().join("ran"));
    for name in ["written", "removed", "moved", "replaced", "linked", "child"] {
        root.write(&format!("kept/{name}"), "saved");
    }
    let saved = || {
        (fs::read_dir(&kept).unwrap().flatten())
            .map(|entry| (entry.file_name(), fs::read(entry.path()).unwrap()))
            .collect::<BTreeMap<_, _>>()
    };
    let before = saved();
    root.write(".git/HEAD", "ref: refs/heads/main\n");
    root.write(
        "app/build.rs",
        &format!(
            "use std::io::Write;\nfn main() {{\n    \
             let log = std::fs::File::options().append(true).create(true).open({log:?});\n    \
             writeln!(log.unwrap(), \"ran\").unwrap();\n}}\n"
        ),
    );
    // Each write ignores its error, so only the bytes and the names of the saved files show it.
    root.write(
        "util/build.rs",
        &format!(
            r#"use std::{{env, fs, path::Path, process::Command}};
fn main() {{
    fs::read("../.git/HEAD").unwrap();
    if fs::write("../.git/index.lock", "").is_ok() {{
        fs::remove_file("../.git/index.lock").unwrap();
    }}
    if !fs::read_to_string("src/lib.rs").unwrap().contains("taken") {{
        return;
    }}
    let (kept, out) = (Path::new({kept:?}), env::var("OUT_DIR").unwrap());
    let out = Path::new(&out);
    let _ = fs::write(kept.join("written"), "changed");
    let _ = fs::write(kept.join("new"), "changed");
    let _ = fs::remove_file(kept.join("removed"));
    let _ = fs::rename(kept.join("moved"), out.join("moved"));
    fs::write(out.join("made"), "changed").unwrap();
    let _ = fs::rename(out.join("made"), kept.join("replaced"));
    let _ = fs::hard_link(kept.join("linked"), out.join("linked"));
    let _ = fs::write(out.join("linked"), "changed");
    let [shell, option] = if cfg!(windows) {{ ["cmd", "/C"] }} else {{ ["sh", "-c"] }};
    let line = format!("echo changed> {{}}", kept.join("child").display());
    let _ = Command::new(shell).args([option, &line]).status();
}}
"#
        ),
    );
    let main = "fn main() {\n    println!(\"{}\", util::label());\n}\n";
    root.write("app/src/main.rs", main);
    let util = "pub fn label() -> &'static str {\n    stringify!(label)\n}\n";
    let mut server = saved_util(&root, util);
    let (lib, name) = (uri(&root, "util/src/lib.rs"), at(&uri(&root, "util/src/lib.rs"), 0, 8));
    let unknown = format!(
        "{}:2: the facts do not know this use of `label`. The compiler must check this rename, and the private check \
         could not write `{}`",
        ["util", "src", "lib.rs"].join(std::path::MAIN_SEPARATOR_STR),
        kept.join("written").display()
    );
    server.declines(&name, "taken", &unknown.replace('\\', "\\\\"));
    assert_eq!(saved(), before);
    let edits: &[Document<'_>] = &[
        (&uri(&root, "app/src/main.rs"), "null", &[(1, (25, 30), "mark")]),
        (&lib, "1", &[(0, (7, 12), "mark")]),
    ];
    server.renames(&name, "mark", edits, &[]);
    server.close();
    // One compiler state: the check continues from that of the saved workspace, and the next save from that of the check.
    assert_eq!(fs::read_dir(root.0.join("store/incr-v1")).unwrap().count(), 1);
    root.write("app/src/main.rs", &main.replace("label", "mark"));
    root.write("util/src/lib.rs", &util.replace("fn label", "fn mark"));
    let stdout = String::from_utf8(root.sr(&["check", "--format", "json"]).stdout).unwrap();
    for krate in ["util", "app"] {
        let reused = format!(r#""crate":"{krate}","reason":"reused""#);
        assert!(stdout.contains(&reused), "{stdout}");
    }
    assert_eq!(fs::read_to_string(log).unwrap(), "ran\n");
}

/// Contract: a project can hold its own `sr` in `target`, and the check of a rename leaves the facts of the saved
/// workspace to each later process. On Windows that `sr` links each build script. The copy holds no
/// `target`, so it links the script again, and the PDB of that link names the copy.
/// Catches a saved workspace that takes this second link, for which it has no run, and then answers no query (SR8302).
/// Oracle: no saved file changes, so the saved check still answers a query of the definition.
#[cfg(windows)]
#[test]
fn a_rename_check_keeps_the_facts_of_a_project_that_holds_its_sr() {
    let root = Scratch::new("lsp-rename-own-sr");
    root.root(&["util", "app"], "\n[profile.dev.host]\ndebug = \"full\"\n");
    // The short name of a temporary directory does not name the project, so the program takes its real path.
    let real = fs::canonicalize(&root.0).unwrap();
    let own = Path::new(real.to_str().unwrap().trim_start_matches(r"\\?\")).join(r"target\debug\sr.exe");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::copy(std::env::var_os("CARGO_BIN_EXE_sr").unwrap(), &own).unwrap();
    let command = |args: &[&str]| {
        let sr = root.command(args);
        let mut command = Command::new(&own);
        command.args(sr.get_args()).current_dir(&root.0).env_clear();
        command.envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
        command
    };
    root.write("util/build.rs", "fn main() {}\n");
    root.write("app/src/main.rs", "fn main() {}\n");
    let util = "pub fn label() -> &'static str {\n    stringify!(label)\n}\n";
    root.collects();
    let mut server = saved_util_in(&root, util, (Server::of(command(&["lsp"])), "utf-16"));
    let lib = uri(&root, "util/src/lib.rs");
    server.renames(&at(&lib, 0, 8), "mark", &[(&lib, "1", &[(0, (7, 12), "mark")])], &[]);
    server.close();
    let query = "query code --operation definition --position 0,8 util/src/lib.rs";
    let output = command(&query.split(' ').collect::<Vec<_>>()).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
}

/// Contract: definition, references and hover reach an item of a package of the store, and an agent gets the same
/// definition. rustc names each file of such a package `<name>-<version>/<path>`, which is no path.
/// Catches an answer that drops the place of the item, a place in the wrong file or line, and a hover with no parent,
/// signature or documentation. A missing or replaced source must never give a saved or draft location.
/// Oracle: the places of `value`, counted by hand in the two sources, and its `///` line.
#[test]
fn navigation_reaches_an_item_of_a_package_of_the_store() {
    let root = Scratch::new("lsp-store-package");
    let app = "fn main() {\n    println!(\"{}\", leaf::value());\n}\n";
    let (mut server, tree) = saved_with_leaf(&root, app);
    let (main, lib) = (uri(&root, "one/src/main.rs"), uri(&root, &format!("{tree}/src/lib.rs")));
    let place = |uri: &str, line: u8, (start, end): (u8, u8)| {
        format!(
            r#"{{"uri":"{uri}","range":{{"start":{{"line":{line},"character":{start}}},"end":{{"line":{line},"character":{end}}}}}}}"#
        )
    };
    let at = r#""position":{"line":1,"character":26}"#;
    let saved = format!(r#"{{"textDocument":{{"uri":"{main}"}},{at}}}"#);
    let defined = server.call("textDocument/definition", &saved);
    assert_eq!(
        defined.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 1, (7, 12))))
    );
    let named = server.call(
        "textDocument/references",
        &format!(r#"{{"textDocument":{{"uri":"{main}"}},{at},"context":{{"includeDeclaration":true}}}}"#),
    );
    let expected = format!("[{},{}]", place(&main, 1, (25, 30)), place(&lib, 1, (7, 12)));
    assert_eq!(named.get("result"), &Json::parse(&expected));
    let hover = server.call("textDocument/hover", &saved);
    assert_eq!(
        hover.get("result").get("contents").get("value").text(),
        "```rust\nleaf\n```\n\n```rust\npub fn value() -> u32\n```\n\n---\n\nThe value of the leaf."
    );
    // A sweep can remove a source while the editor still holds the saved files of the plan.
    let source = root.0.join(&tree).join("src/lib.rs");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(&source, text.replace("fn value(", "fn valued(")).unwrap();
    let replaced = server.call("textDocument/definition", &saved);
    assert_eq!(replaced.get("result"), &Json::Array(vec![]));
    fs::write(&source, &text).unwrap();
    let site = typed(
        &mut server,
        &main,
        2,
        (app, "println!", "let _ = leaf::inner::Thing::new"),
    );
    fs::remove_file(&source).unwrap();
    let missing = server.call("textDocument/definition", &site);
    assert_eq!(missing.get("result"), &Json::Array(vec![]));
    fs::write(source, text).unwrap();
    let restored = server.call("textDocument/definition", &site);
    assert_eq!(
        restored.get("result"),
        &Json::parse(&format!("[{}]", place(&lib, 14, (15, 18))))
    );
    server.close();
    let path = root.0.join("one/src/main.rs");
    let index = format!("index={}", root.0.join("registry").display());
    let args = [
        "--set",
        &index,
        "query",
        "code",
        "--operation",
        "definition",
        "--position",
        "1,26",
    ];
    let output = root.sr(&[&args[..], &[path.to_str().unwrap()]].concat());
    assert_eq!(output.status.code(), Some(0));
    let agent = Json::parse(String::from_utf8(output.stdout).unwrap().trim_end());
    assert_eq!(agent.get("result"), defined.get("result"));
}

/// Contract: after a save, a call hierarchy lists the callers of a function and what a function calls, from the compiler
/// facts, and `sr query code` gives an agent the same lists. Each entry has its whole item and the place of each call.
/// The callers come from each member that can name the function, also when only its own file is open. Code that uses the
/// function as a value is a caller. A constant is one too. The callers of a method of an impl are those of the method of
/// its trait, and what it calls comes from its own code. An unsaved edit moves each place. An item whose place holds
/// other text now, and a name that an edit can change, decline with their reason.
/// Catches a caller in another member that the list loses, an item in a file that no open document needs, a `use` item
/// or the own name of a method of an impl as a caller, a call that the lib and the test compile give two times, a use as
/// a value as a call, a call in a closure with no function, the calls of the trait method in place of those of the impl,
/// a place that an edit does not move, and the callers of another name after an edit.
/// Oracle: the line and column of each name and item, counted by hand in the two sources.
#[test]
fn a_call_hierarchy_lists_the_callers_and_the_calls() {
    type Point = (u8, u8);
    let root = Scratch::new("lsp-calls");
    let util = "pub trait Draw {\n    fn draw(&self) -> u32;\n}\n\npub struct Square(pub u32);\n\nimpl Draw for Square {\n    \
                fn draw(&self) -> u32 {\n        area(self.0)\n    }\n}\n\n/// The area.\npub const fn area(side: u32) -> u32 \
                {\n    side * side\n}\n\npub const UNIT: u32 = area(1);\n";
    let app = "use util::{Draw, Square, area};\n\nfn main() {\n    let square = Square(2);\n    let sized: fn(u32) -> u32 = \
               area;\n    let all = || area(square.draw());\n    println!(\"{} {}\", sized(1), all());\n}\n";
    root.write("util/src/lib.rs", util);
    root.write("app/src/main.rs", app);
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    // The check of `app` covers `util`, whose document is not open yet.
    server.saves(&main, app);
    let item = |uri: &str, (name, kind, detail): (&str, u8, &str), [first, last]: [Point; 2], line, columns| {
        format!(
            r#"{{"name":"{name}","kind":{kind},"detail":"{detail}","uri":"{uri}","range":{{"start":{{"line":{},"character":{}}},"end":{{"line":{},"character":{}}}}},"selectionRange":{}}}"#,
            first.0,
            first.1,
            last.0,
            last.1,
            range(line, columns)
        )
    };
    let calls = |key: &str, entries: &[(&str, &[(u8, Point)])]| {
        let entries: Vec<String> = (entries.iter())
            .map(|(item, places)| {
                let places: Vec<String> = places.iter().map(|&(line, columns)| range(line, columns)).collect();
                format!(r#"{{"{key}":{item},"fromRanges":[{}]}}"#, places.join(","))
            })
            .collect();
        Json::parse(&format!("[{}]", entries.join(",")))
    };
    let area = item(&lib, ("area", 12, "util"), [(12, 0), (15, 1)], 13, (13, 17));
    let drawn = ("draw", 6, "<util::Square as util::Draw>");
    let draw = item(&lib, drawn, [(7, 4), (9, 5)], 7, (7, 11));
    let unit = item(&lib, ("UNIT", 14, "util"), [(17, 0), (17, 30)], 17, (10, 14));
    let run = item(&main, ("main", 12, "app"), [(2, 0), (7, 1)], 2, (3, 7));
    let prepared = server.call(
        "textDocument/prepareCallHierarchy",
        &format!("{{{}}}", at(&main, 5, 17)),
    );
    assert_eq!(prepared.get("result"), &Json::parse(&format!("[{area}]")));
    let used = (run.as_str(), &[(4, (32, 36)), (5, (17, 21))][..]);
    let callers = server.call("callHierarchy/incomingCalls", &format!(r#"{{"item":{area}}}"#));
    let expected = calls("from", &[used, (&draw, &[(8, (8, 12))]), (&unit, &[(17, (22, 26))])]);
    assert_eq!(callers.get("result"), &expected);
    let own = server.call("callHierarchy/incomingCalls", &format!(r#"{{"item":{draw}}}"#));
    assert_eq!(own.get("result"), &calls("from", &[(&run, &[(5, (29, 33))])]));
    let own = server.call("callHierarchy/outgoingCalls", &format!(r#"{{"item":{draw}}}"#));
    assert_eq!(own.get("result"), &calls("to", &[(&area, &[(8, (8, 12))])]));
    let called = server.call("callHierarchy/outgoingCalls", &format!(r#"{{"item":{run}}}"#));
    let method = item(&lib, ("draw", 6, "util::Draw"), [(1, 4), (1, 26)], 1, (7, 11));
    let square = item(&lib, ("Square", 23, "util"), [(4, 0), (4, 27)], 4, (11, 17));
    let expected = [
        (method.as_str(), &[(5, (29, 33))][..]),
        (&square, &[(3, (17, 23))]),
        (&area, &[(5, (17, 21))]),
    ];
    assert_eq!(called.get("result"), &calls("to", &expected));
    let app = "app/src/main.rs";
    for (operation, position, file, answer) in [
        ("callers", "5,17", app, &callers),
        ("callers", "13,14", "util/src/lib.rs", &callers),
        ("callees", "2,3", app, &called),
    ] {
        // A relative path starts at the real directory, and the server keeps a link, such as `/tmp` on macOS.
        let path = root.0.join(file);
        let args = ["query", "code", "--operation", operation, "--position", position];
        let output = root.sr(&[&args[..], &[path.to_str().unwrap()]].concat());
        assert_eq!(output.status.code(), Some(0));
        let agent = Json::parse(String::from_utf8(output.stdout).unwrap().trim_end());
        assert_eq!(agent.get("result"), answer.get("result"));
    }
    let mut alone = Server::new(&root);
    alone.initialize("utf-16");
    alone.notify("textDocument/didOpen", &opened(&lib, util));
    for (method, item, answer) in [("incomingCalls", &area, &callers), ("outgoingCalls", &run, &called)] {
        let found = alone.call(&format!("callHierarchy/{method}"), &format!(r#"{{"item":{item}}}"#));
        assert_eq!(found.get("result"), answer.get("result"));
    }
    alone.close();
    // One more line in the body of `draw` moves each later place of the file. The item of the earlier reply is then at a
    // place with other text.
    let edited = util.replacen("area(self.0)", "let _side = self.0;\n        area(self.0)", 1);
    server.notify("textDocument/didOpen", &opened(&lib, util));
    server.notify("textDocument/didChange", &changed(&lib, 2, &edited));
    let reason = "an edit moved this item of the call hierarchy";
    refused(
        &mut server,
        "callHierarchy/incomingCalls",
        format!(r#"{{"item":{area}}}"#),
        reason,
    );
    let area = item(&lib, ("area", 12, "util"), [(13, 0), (16, 1)], 14, (13, 17));
    let draw = item(&lib, drawn, [(7, 4), (10, 5)], 7, (7, 11));
    let unit = item(&lib, ("UNIT", 14, "util"), [(18, 0), (18, 30)], 18, (10, 14));
    let prepared = server.call("textDocument/prepareCallHierarchy", &format!("{{{}}}", at(&lib, 9, 9)));
    assert_eq!(prepared.get("result"), &Json::parse(&format!("[{area}]")));
    let callers = server.call("callHierarchy/incomingCalls", &format!(r#"{{"item":{area}}}"#));
    let expected = calls("from", &[used, (&draw, &[(9, (8, 12))]), (&unit, &[(18, (22, 26))])]);
    assert_eq!(callers.get("result"), &expected);
    // A changed signature can change what the name means.
    let edited = util.replacen("(side: u32)", "(side: u64)", 1);
    server.notify("textDocument/didChange", &changed(&lib, 3, &edited));
    refused(
        &mut server,
        "textDocument/prepareCallHierarchy",
        format!("{{{}}}", at(&lib, 13, 13)),
        "the edit can change what this name means",
    );
    server.close();
}

/// Implementation lookup includes generated impls of a project trait. An argument names the
/// self type directly. An invented name points to its invocation and gives no editable token.
#[test]
fn generated_implementations_lead_to_their_project_source() {
    let root = Scratch::new("impl-expansion");
    root.root(&["util", "generate"], "");
    root.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[deps]\ngenerate = true\n",
    );
    root.write(
        "generate/subrosa.toml",
        "[package]\nname = \"generate\"\n[crates.generate]\nkind = \"proc-macro\"\n",
    );
    root.write(
        "generate/src/lib.rs",
        r#"extern crate proc_macro;
use proc_macro::TokenStream;
#[proc_macro_derive(Marked)]
pub fn marked(_: TokenStream) -> TokenStream { "impl Shape for Derived {}".parse().unwrap() }
#[proc_macro]
pub fn make(_: TokenStream) -> TokenStream { "impl Shape for Generated {}".parse().unwrap() }
"#,
    );
    let util = "pub trait Shape {}\npub struct Written;\nimpl Shape for Written {}\npub struct Local;\n\
                macro_rules! make_shape { ($t:ty) => { impl Shape for $t {} } }\nmake_shape!(Local);\n\
                #[derive(generate::Marked)]\npub struct Derived;\npub struct Generated;\ngenerate::make!();\n";
    let mut server = saved_util(&root, util);
    let lib = uri(&root, "util/src/lib.rs");
    let places = [(2, (15, 22)), (5, (12, 17)), (6, (9, 25)), (9, (0, 17))];
    for (line, expected) in [
        (0, &places[..]),
        (3, &places[1..2]),
        (7, &places[2..3]),
        (8, &places[3..]),
    ] {
        let found = server.call("textDocument/implementation", &format!("{{{}}}", at(&lib, line, 11)));
        let locations: Vec<_> = expected
            .iter()
            .map(|&(row, columns)| format!(r#"{{"uri":"{lib}","range":{}}}"#, range(row, columns)))
            .collect();
        assert_eq!(
            found.get("result"),
            &Json::parse(&format!("[{}]", locations.join(","))),
            "{line}"
        );
    }
    server.close();
}

/// Contract: after a check, the implementations of a trait are its impls in each member that can name it, also in a
/// member with no open document. Those of a type are its impls, also behind a reference, and those of an item of a trait
/// are the items of its impls. The place of an impl is the name of its self type, or the first token of a type with no
/// name. Another name has none. An unsaved edit moves each place, and `sr query code` gives an agent the same places.
/// Catches an impl in another member that the list loses, an impl that names the trait in a bound or the type in a generic
/// argument, an impl that the lib and the test compile give two times, and a place that an edit does not move.
/// Oracle: the line and the columns of each name, counted by hand in the two sources.
#[test]
fn the_implementations_of_a_name_are_its_impls() {
    let root = Scratch::new("lsp-impls");
    let util = "pub trait Shape {\n    fn area(&self) -> u32;\n}\n\npub struct Square(pub u32);\n\nimpl Square {\n    \
                pub fn new() -> Self {\n        Self(1)\n    }\n}\n\nimpl Shape for Square {\n    fn area(&self) -> u32 {\n        \
                self.0\n    }\n}\n\nimpl<T: Shape> Shape for Vec<T> {\n    fn area(&self) -> u32 {\n        \
                self.iter().map(Shape::area).sum()\n    }\n}\n\nimpl From<Square> for u32 {\n    \
                fn from(square: Square) -> Self {\n        square.0\n    }\n}\n\nimpl Shape for &Square {\n    \
                fn area(&self) -> u32 {\n        (**self).area()\n    }\n}\n\nimpl Shape for (Square, Square) {\n    \
                fn area(&self) -> u32 {\n        self.0.area() + self.1.area()\n    }\n}\n";
    let app = "use util::{Shape, Square};\n\nstruct Unit;\n\nimpl Shape for Unit {\n    fn area(&self) -> u32 {\n        1\n    }\n}\n\n\
               fn main() {\n    println!(\"{}\", Unit.area() + Square::new().area());\n}\n";
    root.write("util/src/lib.rs", util);
    root.write("app/src/main.rs", app);
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    // The check of `app` covers `util`. Only the document of `util` is open after it.
    server.saves(&main, app);
    server.notify(
        "textDocument/didClose",
        &format!(r#"{{"textDocument":{{"uri":"{main}"}}}}"#),
    );
    server.notify("textDocument/didOpen", &opened(&lib, util));
    let places = |app: Option<(u8, (u8, u8))>, own: &[(u8, (u8, u8))]| {
        let place = |uri: &str, &(line, columns): &(u8, (u8, u8))| {
            format!(r#"{{"uri":"{uri}","range":{}}}"#, range(line, columns))
        };
        let app = app.iter().map(|at| place(&main, at));
        let all: Vec<String> = app.chain(own.iter().map(|at| place(&lib, at))).collect();
        Json::parse(&format!("[{}]", all.join(",")))
    };
    let of_shape = |line: u8| {
        let own = [(12, (15, 21)), (18, (25, 28)), (30, (16, 22)), (36, (15, 16))];
        places(Some((4, (15, 19))), &own.map(|(at, columns)| (at + line, columns)))
    };
    let of_area = [13, 19, 31, 37].map(|line| (line, (7, 11)));
    for (line, column, expected) in [
        (0, 11, of_shape(0)),
        (4, 12, places(None, &[(6, (5, 11)), (12, (15, 21)), (30, (16, 22))])),
        (1, 8, places(Some((5, (7, 11))), &of_area)),
        (38, 16, places(Some((5, (7, 11))), &of_area)),
        (7, 12, places(None, &[])),
    ] {
        let found = server.call(
            "textDocument/implementation",
            &format!("{{{}}}", at(&lib, line, column)),
        );
        assert_eq!(found.get("result"), &expected, "{line}:{column}");
    }
    let path = root.0.join("util/src/lib.rs");
    let args = ["query", "code", "--operation", "implementations", "--position", "0,11"];
    let output = root.sr(&[&args[..], &[path.to_str().unwrap()]].concat());
    assert_eq!(output.status.code(), Some(0));
    let agent = Json::parse(String::from_utf8(output.stdout).unwrap().trim_end());
    assert_eq!(agent.get("result"), &of_shape(0));
    let edited = util.replacen("Self(1)", "let side = 1;\n        Self(side)", 1);
    server.notify("textDocument/didChange", &changed(&lib, 2, &edited));
    let found = server.call("textDocument/implementation", &format!("{{{}}}", at(&lib, 0, 11)));
    assert_eq!(found.get("result"), &of_shape(1));
    server.close();
}

/// Contract: after a check, the type definition of a name is the declaration of each type and trait that its type names,
/// the outer one first: of a local, of a field, of a constant, of an alias, of a variant, and of the value that a function
/// returns. A name whose type names none, such as `u32`, has none. A type parameter in the type of a field or of a call
/// is the argument of its receiver, and a value of type `S: Shape` gives the trait. An edit gives each name the type of the
/// open text. `sr query code` gives the same places.
/// Catches an argument of `Option` that the answer loses, the allocator of a `Vec` and the marker `Sized` that no source
/// states, a `T` with no type, a local with no type after an edit, and a place that an edit does not move.
/// Oracle: the declaration of each name in the fixture, and the file of the standard library that declares the type.
#[test]
fn the_type_definition_of_a_name_is_what_its_type_names() {
    let root = Scratch::new("lsp-types");
    let util = "pub fn kind<S: Shape>(shape: &S, holder: Holder<Square>) -> Kind {\n    let first = holder.held();\n    \
                let list = Squares::new();\n    let side = shape.side();\n    \
                let _ = (first, list, side, &holder.value, NONE);\n    Kind::Flat(holder.shape)\n}\n\n\
                pub trait Shape {\n    fn side(&self) -> u32;\n}\n\npub struct Square(pub u32);\n\n\
                pub enum Kind {\n    Flat(Square),\n}\n\npub struct Holder<T> {\n    pub value: Option<T>,\n    \
                pub shape: Square,\n}\n\nimpl<T> Holder<T> {\n    pub fn held(&self) -> Option<&T> {\n        \
                self.value.as_ref()\n    }\n}\n\npub type Squares = Vec<Square>;\n\n\
                pub const NONE: Option<Square> = None;\n";
    let mut server = saved_util(&root, util);
    let lib = uri(&root, "util/src/lib.rs");
    // The line and the column at the end of the first `typed` in `text`.
    let after = |text: &str, typed: &str| -> (u8, u8) {
        let before = text.split_at(text.find(typed).unwrap() + typed.len()).0;
        let line = before.matches('\n').count().try_into().unwrap();
        (line, before.rsplit('\n').next().unwrap().len().try_into().unwrap())
    };
    // The line of each place in `text` up to its name, which is in `«»`, or the file of a place outside the project.
    let declared = |text: &str, places: &Json| -> Vec<String> {
        let places = places.items().iter().map(|place| {
            let point = |end: &str, key: &str| match place.get("range").get(end).get(key) {
                Json::Number(number) => usize::try_from(*number).unwrap(),
                other => panic!("{other:?}"),
            };
            let file = place.get("uri").text();
            if file != lib {
                return file.rsplit('/').next().unwrap().to_owned();
            }
            let line = text.lines().nth(point("start", "line")).unwrap();
            let (before, name) = line.split_at(point("start", "character"));
            let name = name.split_at(point("end", "character") - before.len()).0;
            format!("{before}«{name}»")
        });
        places.collect()
    };
    let (shape, square, kind) = ("pub trait «Shape»", "pub struct «Square»", "pub enum «Kind»");
    let (option, vec) = ("option.rs", "mod.rs");
    for (typed, expected) in [
        ("let fir", &[option, square][..]),
        ("let li", &[vec, square]),
        ("let si", &[]),
        ("(sha", &[shape]),
        ("holder.he", &[option, square]),
        ("holder.val", &[option, square]),
        ("holder.sha", &[square]),
        (", NO", &[option, square]),
        ("= Squa", &[vec, square]),
        ("Kind::Fl", &[kind]),
        ("fn ki", &[kind]),
        ("fn si", &[]),
        ("struct Squ", &[square]),
    ] {
        let (line, column) = after(util, typed);
        let place = format!("{{{}}}", at(&lib, line, column));
        let found = server.call("textDocument/typeDefinition", &place);
        assert_eq!(declared(util, found.get("result")), expected, "{typed}");
    }
    let (line, column) = after(util, "let fir");
    let (position, path) = (format!("{line},{column}"), root.0.join("util/src/lib.rs"));
    let args = [
        "query",
        "code",
        "--operation",
        "type-definition",
        "--position",
        &position,
    ];
    let output = root.sr(&[&args[..], &[path.to_str().unwrap()]].concat());
    assert_eq!(output.status.code(), Some(0));
    let agent = Json::parse(String::from_utf8(output.stdout).unwrap().trim_end());
    assert_eq!(declared(util, agent.get("result")), [option, square]);
    let edited = util.replacen(
        "let li",
        "let made = Square(1);\n    let size = made.0 + 1;\n    let li",
        1,
    );
    server.notify("textDocument/didChange", &changed(&lib, 2, &edited));
    for (typed, expected) in [
        ("let ma", &[square][..]),
        ("let si", &[]),
        ("let fir", &[option, square]),
        ("(sha", &[shape]),
    ] {
        let (line, column) = after(&edited, typed);
        let place = format!("{{{}}}", at(&lib, line, column));
        let found = server.call("textDocument/typeDefinition", &place);
        assert_eq!(declared(&edited, found.get("result")), expected, "{typed}");
    }
    server.close();
}

/// Contract: after a check, the highlights of a name are its places in its document, each one time. A place of a local or
/// of a field is a write where it gets its value, which is the declaration of a local, else a read. A place of another
/// name is neither. After an edit of its function, a local has the places of the open text. A name with no answer gives
/// `null` and no error, so the editor marks the equal words.
/// Catches the places of another local with the same name, a comparison as a write, a compound assignment as a read, a
/// place that an edit does not move, and an error at each move of the cursor in an item with an edit.
/// Oracle: the line and the column of each name, counted by hand.
#[test]
fn the_highlights_of_a_name_are_its_places_in_its_document() {
    let root = Scratch::new("lsp-highlights");
    let util = "pub struct Count {\n    pub all: u32,\n}\n\npub fn add(count: &mut Count, by: u32) -> u32 {\n    \
                let mut sum = by;\n    if sum == 1 {\n        sum += by;\n        count.all = sum;\n    }\n    \
                count.all <<= 1;\n    let sum = count.all + sum;\n    sum\n}\n";
    let mut server = saved_util(&root, util);
    let lib = uri(&root, "util/src/lib.rs");
    let (name, read, write) = (None, Some(2), Some(3));
    let highlights = |server: &mut Server, (line, column): (u8, u8), expected: &Json| {
        let place = format!("{{{}}}", at(&lib, line, column));
        let reply = server.call("textDocument/documentHighlight", &place);
        assert_eq!(reply.get("result"), expected, "{line}:{column}");
    };
    // Each place of a name with `length` letters: its line, its first column and its kind.
    let marks = |length: u8, places: &[(u8, u8, Option<u8>)]| {
        let mark = |&(line, column, kind): &(u8, u8, Option<u8>)| {
            let kind = kind.map_or(String::new(), |kind| format!(r#","kind":{kind}"#));
            format!(r#"{{"range":{}{kind}}}"#, range(line, (column, column + length)))
        };
        Json::parse(&format!("[{}]", places.iter().map(mark).collect::<Vec<_>>().join(",")))
    };
    let sum = [
        (5, 12, write),
        (6, 7, read),
        (7, 8, write),
        (8, 20, read),
        (11, 26, read),
    ];
    for (at, expected) in [
        ((7, 9), marks(3, &sum)),
        ((12, 4), marks(3, &[(11, 8, write), (12, 4, read)])),
        (
            (1, 8),
            marks(3, &[(1, 8, name), (8, 14, write), (10, 10, write), (11, 20, read)]),
        ),
        ((7, 15), marks(2, &[(4, 30, write), (5, 18, read), (7, 15, read)])),
        ((0, 11), marks(5, &[(0, 11, name), (4, 23, name)])),
        ((6, 5), Json::Null),
    ] {
        highlights(&mut server, at, &expected);
    }
    let edited = util.replacen("if sum", "sum -= 1;\n    if sum", 1);
    server.notify("textDocument/didChange", &changed(&lib, 2, &edited));
    let moved = sum.map(|(line, column, kind)| (line + u8::from(line > 5), column, kind));
    let mut expected = vec![(6, 4, write)];
    expected.extend(moved);
    expected.sort_unstable();
    highlights(&mut server, (5, 12), &marks(3, &expected));
    let edited = util.replacen("by: u32", "by: u64", 1);
    server.notify("textDocument/didChange", &changed(&lib, 3, &edited));
    highlights(&mut server, (4, 8), &Json::Null);
    server.close();
}

/// Contract: after a check, a document has a code lens at each test of its crate, at each module that holds a test or
/// tests in more than one of its modules, and at the `main` of a binary or an example. The arguments of a lens run
/// exactly that with `sr`. A lens moves with an edit, and the lens of a changed name goes. With no facts, the answer is
/// `null`, so the client keeps the lenses that it shows.
/// Catches a test that a macro writes and that gets no lens, a name in a macro whose lens runs one of its tests, a helper
/// function with a lens, the name of a test in another form than its harness gives it, a run of the tests of another
/// crate, and lenses that go away while a check runs.
/// Oracle: the names and the columns of the source, counted by hand, and the number of the tests that `sr test` runs.
#[test]
fn a_code_lens_runs_a_test_a_module_or_a_program() {
    let root = Scratch::new("lsp-runs");
    let util = "pub fn one() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod more;\n#[cfg(test)]\nmod tests {\n    \
                macro_rules! checks {\n        ($($name:ident)*; $($held:ident)*) => { $(#[test] fn $name() {})* \
                $(mod $held { #[test] fn same() {} })* };\n    }\n    checks!(first second; third fourth);\n\n    #[test]\n    fn adds() {\n        helper();\n    }\n\n    \
                fn helper() {}\n}\n";
    let app = "fn main() {\n    assert_eq!(util::one(), 1);\n}\n";
    root.write("util/src/lib.rs", util);
    root.write("util/src/more.rs", "// More.\n#[test]\nfn deep() {}\n");
    root.write("util/tests/main.rs", "#[test]\nfn works() {}\n");
    root.write("util/examples/show.rs", "fn main() {}\n");
    root.write("app/src/main.rs", app);
    let [lib, more, suite, show, main] = [
        "util/src/lib.rs",
        "util/src/more.rs",
        "util/tests/main.rs",
        "util/examples/show.rs",
        "app/src/main.rs",
    ]
    .map(|file| uri(&root, file));
    let cwd = root.0.to_str().unwrap().replace('\\', "\\\\");
    let lenses = |server: &mut Server, document: &str, expected: &Json| {
        let params = format!(r#"{{"textDocument":{{"uri":"{document}"}}}}"#);
        let reply = server.call("textDocument/codeLens", &params);
        assert_eq!(reply.get("result"), expected, "{document}");
    };
    // Each lens: its line, its columns, its title and its arguments.
    let expected = |lenses: &[(u8, (u8, u8), &str, &str)]| {
        let lens = |&(line, columns, title, args): &(u8, (u8, u8), &str, &str)| {
            let args = args.replace(' ', "\",\"");
            format!(
                r#"{{"range":{},"command":{{"title":"{title}","command":"subrosa.run","arguments":[{{"cwd":"{cwd}","args":["{args}"]}}]}}}}"#,
                range(line, columns)
            )
        };
        Json::parse(&format!("[{}]", lenses.iter().map(lens).collect::<Vec<_>>().join(",")))
    };
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.notify("textDocument/didOpen", &opened(&lib, util));
    lenses(&mut server, &lib, &Json::Null);
    server.saves(&main, app);
    while server.refreshes < Some(2) {
        server.message(5);
    }
    let (test, tests) = ("Run test", "Run tests");
    let all = [
        (0, (0, 0), tests, "test -p util kind:lib"),
        (5, (4, 8), tests, "test -p util kind:lib test:more::*"),
        (7, (4, 9), tests, "test -p util kind:lib test:tests::*"),
        (11, (12, 17), test, "test -p util kind:lib test:tests::first"),
        (11, (18, 24), test, "test -p util kind:lib test:tests::second"),
        (11, (26, 31), tests, "test -p util kind:lib test:tests::third::*"),
        (11, (32, 38), tests, "test -p util kind:lib test:tests::fourth::*"),
        (14, (7, 11), test, "test -p util kind:lib test:tests::adds"),
    ];
    lenses(&mut server, &lib, &expected(&all));
    let program = [(0, (3, 7), "Run", "run -p app --bin app")];
    lenses(&mut server, &main, &expected(&program));
    for (document, text, found) in [
        (
            &more,
            "// More.\n#[test]\nfn deep() {}\n",
            vec![
                (0, (0, 0), tests, "test -p util kind:lib test:more::*"),
                (2, (3, 7), test, "test -p util kind:lib test:more::deep"),
            ],
        ),
        (
            &suite,
            "#[test]\nfn works() {}\n",
            vec![
                (0, (0, 0), tests, "test -p util kind:test crate:util"),
                (1, (3, 8), test, "test -p util kind:test crate:util test:works"),
            ],
        ),
        (
            &show,
            "fn main() {}\n",
            vec![(0, (3, 7), "Run", "run -p util --example show")],
        ),
    ] {
        server.notify("textDocument/didOpen", &opened(document, text));
        lenses(&mut server, document, &expected(&found));
    }
    // The first lens of the file does not move.
    let moved = all.map(|(line, columns, title, args)| (line + u8::from(line > 0), columns, title, args));
    let edited = format!("\n{}", util.replace("fn adds", "fn sums"));
    server.notify("textDocument/didChange", &changed(&lib, 2, &edited));
    let (_, kept) = moved.split_last().unwrap();
    lenses(&mut server, &lib, &expected(kept));
    let edited = util.replace("$name()", "$name() -> ()");
    server.notify("textDocument/didChange", &changed(&lib, 3, &edited));
    lenses(&mut server, &lib, &Json::Null);
    server.close();
    for (args, ran) in [
        (all[2].3, [" 5 tests passed", " 1 filtered"]),
        (all[3].3, [" 1 test passed", " 5 filtered"]),
    ] {
        let output = root.sr(&args.split(' ').collect::<Vec<_>>());
        let shown = String::from_utf8_lossy(&output.stderr);
        assert!(ran.iter().all(|part| shown.contains(part)), "{args}");
    }
    assert!(root.sr(&program[0].3.split(' ').collect::<Vec<_>>()).status.success());
}

/// Contract: while the arguments of a call are typed, signature help gives the signature of the function, the method, the
/// tuple struct or the tuple variant that it calls, with the place of each parameter, the number of the present argument
/// and the documentation. The text is that of the current file, also for an item that no save knows. A method call has no
/// parameter for its receiver. A closure, a group, an argument of several lines and a name that names nothing have no
/// signature.
/// Catches the signature of an outer call, the comma of a nested group as an argument, a comment or a visibility in the
/// text, an offset in bytes, an old signature after an edit, the method of the old type of a local, and an item or an
/// import with no save that gives nothing.
/// Oracle: the declarations of the fixture, with the UTF-16 offsets of each parameter counted by hand.
#[test]
fn signature_help_shows_the_parameters_of_a_call() {
    let root = Scratch::new("lsp-signature");
    let util = "mod inner {\n    pub fn deep(a: u8) -> u8 {\n        a\n    }\n}\n\n/// A square.\npub struct Square(pub u32);\n\n\
                impl Square {\n    /// Scales it.\n    pub fn scale(&self, by: u32, round: bool) -> Square {\n        let _ = \
                (round, inner::deep(1), Shape::Circle(1, 2));\n        Square(self.0 * by)\n    }\n}\n\npub enum Shape {\n    \
                #[allow(unused)]\n    Circle(#[allow(unused)] u32, u32),\n    \
                Empty,\n}\n\npub fn area(\n    // The first side.\n    side: u32,\n    höhe: u32,\n) -> u32 {\n    side * höhe\n}\n\n\
                pub fn run(square: Square) -> u32 {\n    let grow = |by: u32| by + 1;\n    let scaled = square.scale(2, true);\n    \
                area(scaled.0, grow(3))\n}\n";
    let lib = uri(&root, "util/src/lib.rs");
    let mut server = saved_util(&root, util);
    // A variant of a document with no edit.
    let column = (util.lines().nth(12))
        .and_then(|line| u8::try_from(line.find("Circle")?).ok())
        .unwrap();
    let signature = server.call(
        "textDocument/signatureHelp",
        &format!("{{{}}}", at(&lib, 12, column + 7)),
    );
    let label = signature.get("result").get("signatures").items()[0].get("label");
    assert_eq!(label.text(), "enum Shape::Circle(u32, u32)");
    let hover = server.call("textDocument/hover", &format!("{{{}}}", at(&lib, 12, column)));
    assert_eq!(
        hover.get("result").get("contents").get("value").text(),
        "```rust\nutil::Shape\n```\n\n```rust\nCircle(u32, u32)\n```"
    );
    let area = "fn area(side: u32, höhe: u32) -> u32";
    let scale = "fn scale(&self, by: u32, round: bool) -> Square";
    let grown = "    pub fn grow(&self, by: u64) {}\n\n    /// Scales it.";
    // The text that an edit replaces with another one, the typed call, and its signature: the text, the parameters, the
    // number of the argument and the documentation. No signature gives `null`.
    type Shown<'a> = (&'a str, &'a [(u64, u64)], u64, &'a str);
    type Case<'a> = ((&'a str, &'a str), &'a str, Option<Shown<'a>>);
    let cases: &[Case<'_>] = &[
        (("", ""), "area(1, ", Some((area, &[(8, 17), (19, 28)], 1, ""))),
        (
            ("", ""),
            "square.scale(",
            Some((scale, &[(16, 23), (25, 36)], 0, "Scales it.")),
        ),
        (
            ("", ""),
            "Square::scale(&square, 1, ",
            Some((scale, &[(9, 14), (16, 23), (25, 36)], 2, "Scales it.")),
        ),
        (
            ("", ""),
            "Square(",
            Some(("struct Square(u32)", &[(14, 17)], 0, "A square.")),
        ),
        (
            ("", ""),
            "Shape::Circle(1, ",
            Some(("enum Shape::Circle(u32, u32)", &[(19, 22), (24, 27)], 1, "")),
        ),
        (
            ("", ""),
            "area(square.scale(1, ",
            Some((scale, &[(16, 23), (25, 36)], 1, "Scales it.")),
        ),
        (("", ""), "area((1, 2).0, ", Some((area, &[(8, 17), (19, 28)], 1, ""))),
        (("", ""), "grow(", None),
        (("", ""), "(1, ", None),
        (("", ""), "area({ let one = 1;", None),
        (
            ("pub enum", "fn fresh(one: u8) {}\n\npub enum"),
            "fresh(",
            Some(("fn fresh(one: u8)", &[(9, 16)], 0, "")),
        ),
        (
            ("    /// Scales it.", grown),
            "square.grow(",
            Some(("fn grow(&self, by: u64)", &[(15, 22)], 0, "")),
        ),
        (
            ("    /// Scales it.", grown),
            "Square::grow(",
            Some(("fn grow(&self, by: u64)", &[(8, 13), (15, 22)], 0, "")),
        ),
        (
            ("mod inner", "use inner::deep;\n\nmod inner"),
            "deep(",
            Some(("fn deep(a: u8) -> u8", &[(8, 13)], 0, "")),
        ),
        (
            ("side: u32", "side: u64"),
            "area(",
            Some(("fn area(side: u64, höhe: u32) -> u32", &[(8, 17), (19, 28)], 0, "")),
        ),
        (
            ("round: bool", "round: u8"),
            "square.scale(",
            Some((
                "fn scale(&self, by: u32, round: u8) -> Square",
                &[(16, 23), (25, 34)],
                0,
                "Scales it.",
            )),
        ),
        (("", ""), "missing(", None),
        (("square.scale(2, true)", "Shape::Empty"), "scaled.scale(", None),
    ];
    let method = "textDocument/signatureHelp";
    let mut version = 1;
    let mut ask = |server: &mut Server, (old, new): (&str, &str), call: &str| {
        version += 1;
        let text = util.replacen(old, new, 1);
        typed(server, &lib, version, (&text, "area(scaled.0", call))
    };
    for &(edit, call, expected) in cases {
        let shown = |(label, parameters, active, docs): Shown<'_>| {
            let parameters: Vec<_> = (parameters.iter())
                .map(|(start, end)| format!(r#"{{"label":[{start},{end}]}}"#))
                .collect();
            let docs = match docs {
                "" => String::new(),
                docs => format!(r#""documentation":{{"kind":"markdown","value":"{docs}"}},"#),
            };
            format!(
                r#"{{"signatures":[{{"label":"{label}",{docs}"parameters":[{}]}}],"activeSignature":0,"activeParameter":{active}}}"#,
                parameters.join(",")
            )
        };
        let expected = expected.map_or_else(|| "null".to_owned(), shown);
        let place = ask(&mut server, edit, call);
        let shown = server.call(method, &place);
        assert_eq!(shown.get("result"), &Json::parse(&expected), "{call}");
    }
    server.close();
    // A client that takes no offsets gets the text of each parameter.
    let mut server = Server::new(&root);
    server.initialize("utf-8");
    server.notify("textDocument/didOpen", &opened(&lib, util));
    let place = typed(&mut server, &lib, 2, (util, "area(scaled.0", "area("));
    let shown = server.call(method, &place);
    let signatures = shown.get("result").get("signatures").items();
    let parameters = r#"[{"label":"side: u32"},{"label":"höhe: u32"}]"#;
    assert_eq!(signatures[0].get("parameters"), &Json::parse(parameters));
    server.close();
}

/// `text` without the hints that it shows in `«»`.
fn bare(text: &str) -> String {
    let parts = text.split('«');
    parts
        .map(|part| part.split_once('»').map_or(part, |(_, rest)| rest))
        .collect()
}

/// `text` with the label of each hint of `hints` in `«»` at its place, which counts UTF-16 units.
fn hinted(text: &str, hints: &Json) -> String {
    let mut lines: Vec<Vec<u16>> = text.split('\n').map(|line| line.encode_utf16().collect()).collect();
    for hint in hints.items().iter().rev() {
        let [line, column] = ["line", "character"].map(|key| match hint.get("position").get(key) {
            Json::Number(number) => usize::try_from(*number).unwrap(),
            other => panic!("{other:?}"),
        });
        let label = format!("«{}»", hint.get("label").text());
        lines[line].splice(column..column, label.encode_utf16());
    }
    let lines: Vec<String> = lines.iter().map(|line| String::from_utf16(line).unwrap()).collect();
    lines.join("\n")
}

/// The hints of the document `uri` from the start of the line `start` to the start of the line `end`.
fn hints(server: &mut Server, uri: &str, (start, end): (usize, usize)) -> Json {
    let range = format!(r#"{{"start":{{"line":{start},"character":0}},"end":{{"line":{end},"character":0}}}}"#);
    let params = format!(r#"{{"textDocument":{{"uri":"{uri}"}},"range":{range}}}"#);
    let Json::Object(members) = server.call("textDocument/inlayHint", &params) else {
        panic!("a reply is an object");
    };
    members.into_iter().find(|(key, _)| key == "result").unwrap().1
}

/// Contract: the inlay hints of a range show the type of each local that states none, also inside a pattern with a
/// stated type, the name of the parameter before each argument that does not tell it, and what a closing brace ends
/// when its block has 25 lines or more. A long type shows a part, with one `…` for each cut list, and its tooltip shows
/// the whole type. After an edit without a save, each local has the type of the open text, and a new or changed statement
/// keeps the names of the other calls, except those of a method. After an edit of a signature in a document of another
/// crate, no type shows and no call of that function has names. A document that no save knows shows the ends of its blocks. After each check of
/// a save, a client that supports it gets the request to read the hints again.
/// Catches a hint of a stated type, a hint in the bytes of a UTF-8 text, an old type or an old name after an edit, all
/// hints lost after a new line of code, a name that repeats its argument, the arm of a `match` with the hint of that
/// `match`, and old hints that stay after a save.
/// Oracle: the fixture, which shows each hint in `«»` where rust-analyzer has it. The type of a closure has none, and the
/// names of a new call come with the save.
#[test]
fn inlay_hints_show_what_the_code_does_not_state() {
    let root = Scratch::new("lsp-hints");
    let util = "pub struct Square(pub u32);\n\nimpl Square {\n    pub fn scale(&self, by: u32, round: bool) -> Square {\n        \
                Square(self.0 * by + u32::from(round))\n    }\n}\n\npub fn area(side: u32, höhe: u32) -> u32 {\n    side * höhe\n}\n\n\
                pub fn show(value: u32) -> u32 {\n    value\n}\n";
    let app = r#"use std::collections::BTreeMap;

use util::{Square, area, show};

fn run(square: Square, höhe: u32, by_two: u32) -> u32 {
    let plain«: Square» = square.scale(«by:»2, «round:»true);
    let twice«: Square» = square.scale(by_two, «round:»false);
    let (one«: u32», two«: u8»): (u32, u8) = (höhe, 1);
    let stated: u32 = 3;
    let grow = |by«: u32»| by + stated;
    let count«: i32» = 1;
    let map«: BTreeMap<u32, (u8, Vec<(i32, …)>)>» = BTreeMap::from([(one, (two, vec![(count, "", two)]))]);
    for (key«: &u32», found«: &(u8, Vec<(i32, &str, u8)>)») in &map {
        show(u32::from(found.0) + key);
    }
    if let Some((first«: &u32», _)) = map.first_key_value() {
        area(«side:»höhe + first, «höhe:»1);
    }
    let Some(half«: u32») = stated.checked_div(2) else {
        return 0;
    };
    let mut sum«: u32» = half;
    sum += 1;
    let scaled = |square: &Square| square.scale(«by:»1, «round:»true).0;
    match scaled(«square:»&plain) {
        0 => grow(«by:»sum),
        other«: u32» => area(«side:»other, höhe) + twice.0,
    }
}«fn run»

fn main() {
    run(Square(2), «höhe:»1, «by_two:»2);
}
"#;
    root.write("util/src/lib.rs", util);
    root.write("app/src/main.rs", &bare(app));
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.saves(&main, &bare(app));
    while server.refreshes == Some(0) {
        server.message(5);
    }
    server.notify("textDocument/didOpen", &opened(&lib, util));
    let all = hints(&mut server, &main, (0, 99));
    assert_eq!(hinted(&bare(app), &all), app);
    let first = r#"[{"position":{"line":5,"character":13},"label":": Square","kind":1},
        {"position":{"line":5,"character":29},"label":"by:","kind":2,"paddingRight":true},
        {"position":{"line":5,"character":32},"label":"round:","kind":2,"paddingRight":true}]"#;
    assert_eq!(hints(&mut server, &main, (5, 6)), Json::parse(first));
    let map = r#"[{"position":{"line":11,"character":11},"label":": BTreeMap<u32, (u8, Vec<(i32, …)>)>","kind":1,
        "tooltip":"BTreeMap<u32, (u8, Vec<(i32, &str, u8)>)>"}]"#;
    assert_eq!(hints(&mut server, &main, (11, 12)), Json::parse(map));
    let end = r#"[{"position":{"line":28,"character":1},"label":"fn run","paddingLeft":true}]"#;
    assert_eq!(hints(&mut server, &main, (28, 29)), Json::parse(end));
    // The text after each edit, with the hints that stay.
    let edited = |edits: &[(&str, &str)]| {
        edits.iter().fold(app.to_owned(), |text, (old, new)| {
            assert_eq!(text.matches(old).count(), 1, "{old}");
            text.replace(old, new)
        })
    };
    let untyped = |text: &str| {
        let mut parts = text.split("«: ");
        let first = parts.next().unwrap().to_owned();
        parts.fold(first, |text, part| text + part.split_once('»').unwrap().1)
    };
    // The type of a receiver can change with the edit, so the call of its method has no names. A closure is syntax.
    let nameless = |text: &str| {
        text.replace("«by:»2", "2")
            .replace("«by:»1", "1")
            .replace("«round:»", "")
    };
    let stated = "    let stated: u32 = 3;\n";
    let used = "    let _: u8 = count;\n";
    let plain = "square.scale(«by:»2, «round:»true)";
    let texts = [
        edited(&[(stated, &format!("    let extra«: u32» = area(1, 2);\n{stated}"))]),
        edited(&[(stated, &format!("    area(1, 2)\n{stated}"))]),
        edited(&[
            (
                "    let map«: BTreeMap<u32, (u8, Vec<(i32, …)>)>»",
                &format!("{used}    let map«: BTreeMap<u32, (u8, Vec<(u8, …)>)>»"),
            ),
            ("count«: i32»", "count«: u8»"),
            (
                "found«: &(u8, Vec<(i32, &str, u8)>)»",
                "found«: &(u8, Vec<(u8, &str, u8)>)»",
            ),
        ]),
        nameless(&edited(&[(plain, "square.0"), ("plain«: Square»", "plain«: u32»")])),
        app.to_owned(),
    ];
    for (version, text) in (2..).zip(&texts) {
        server.notify("textDocument/didChange", &changed(&main, version, &bare(text)));
        assert_eq!(&hinted(&bare(text), &hints(&mut server, &main, (0, 99))), text);
    }
    let renamed = nameless(&untyped(app))
        .replace("«side:»", "")
        .replace("«höhe:»1);\n    }", "1);\n    }");
    let texts = [
        (util.replace("side * höhe", "side + höhe"), app),
        (util.replace("side", "width"), &renamed),
    ];
    for (version, (text, shown)) in (2..).zip(&texts) {
        server.notify("textDocument/didChange", &changed(&lib, version, text));
        assert_eq!(&hinted(&bare(app), &hints(&mut server, &main, (0, 99))), shown);
    }
    // Each block has 25 lines except that of `short`. The `}` before `else` does not end its line.
    let blocks = [
        ("async unsafe fn a<T>(one: T) {", "}«async unsafe fn a»"),
        (
            "impl<T: Copy> core::fmt::Debug for Long<T> where T: Eq {",
            "}«impl Debug for Long<T>»",
        ),
        ("impl Long<u8> {", "}«impl Long<u8>»"),
        ("pub trait Shape {", "}«trait Shape»"),
        ("mod inner {", "}«mod inner»"),
        ("const B: u8 = {", "};«const B»"),
        ("static C: u8 = {", "};«static C»"),
        ("thread_local! {", "}«thread_local!»"),
        ("fn outer(side: u32) {\n    while side < 3 {", "}«while side < 3»"),
        ("for (key, value) in &map {", "}«for (key, value) in &map»"),
        ("loop {", "}«loop»"),
        ("'outer: loop {", "}«'outer»"),
        ("if side > 3 {", "} else {"),
        ("", "}«else»"),
        ("if side > 3 && first == other {", "}«if side > 3 && first ==…»"),
        ("let Some(one) = two else {", "};«let Some(one) = two else»"),
        ("match side {\n0 => {", "}\n}«match side»\n}«fn outer»"),
    ];
    let gap = "\n".repeat(24);
    let blocks = blocks.map(|(open, close)| [open, &gap, close, "\n"].concat());
    let draft = format!("fn short() {{{}}}\n{}", "\n".repeat(23), blocks.concat());
    let new = uri(&root, "app/src/draft.rs");
    server.notify("textDocument/didOpen", &opened(&new, &bare(&draft)));
    assert_eq!(hinted(&bare(&draft), &hints(&mut server, &new, (0, 9999))), draft);
    server.close();
}

/// Contract: an unsaved edit that only adds whole statements, imports or items keeps the answers of the code around it,
/// also when the new statement has no `;` yet. After a changed statement, a new local that takes the name of a later
/// receiver, or a new method that a saved call can mean, a call has the method that the open text gives it. In another
/// package, each such call declines. A hover shows the documentation of the open text.
/// Catches a method or the type of a local that declines after each new line of its function, after a new import or after
/// a new function, in its own document and in another one. Also catches the old target of a call whose receiver names a
/// new local, and of a call that a new method can take, and the saved documentation in a hover.
/// A glob import in the consumer can change references there. It cannot change the method in the library.
/// Oracle: the line and column of `Square::area`, counted by hand, and the scope rules of Rust.
#[test]
fn an_edit_that_only_adds_code_keeps_the_answers() {
    let root = Scratch::new("lsp-additions");
    let util = "pub struct Square(pub u32);\n\nimpl Square {\n    pub fn area(&self) -> u32 {\n        self.0 * self.0\n    \
                }\n}\n\npub fn total(count: u32) -> u32 {\n    let square = Square(count);\n    let first = square.area();\n    \
                let made = || {\n        Square(count).area();\n    };\n    made();\n    first + square.area()\n}\n";
    let app =
        "fn main() {\n    let square = util::Square(2);\n    println!(\"{}\", square.area() + util::total(1));\n}\n";
    root.write("util/src/lib.rs", util);
    root.write("app/src/main.rs", app);
    let (lib, main) = (uri(&root, "util/src/lib.rs"), uri(&root, "app/src/main.rs"));
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.saves(&main, app);
    server.notify("textDocument/didOpen", &opened(&lib, util));
    let name = |uri: &str, line: u8, column: u8| format!("{{{}}}", at(uri, line, column));
    let area = |line: u8| Json::parse(&format!(r#"[{{"uri":"{lib}","range":{}}}]"#, range(line, (11, 15))));
    let consumer = format!("use util::*;\n{app}");
    server.notify("textDocument/didChange", &changed(&main, 2, &consumer));
    let method = name(&lib, 15, 20);
    let found = server.call("textDocument/definition", &method);
    assert_eq!(found.get("result"), &area(3), "{found:?}");
    let shown = server.call("textDocument/hover", &method);
    assert_eq!(
        shown.get("result").get("contents").get("value").text(),
        "```rust\nutil::Square\n```\n\n```rust\npub fn area(&self) -> u32\n```"
    );
    let path = ["app", "src", "main.rs"].join(std::path::MAIN_SEPARATOR_STR);
    refused(
        &mut server,
        "textDocument/references",
        format!(r#"{{{},"context":{{"includeDeclaration":false}}}}"#, at(&lib, 15, 20)),
        &format!("an edit of {path} can change this name").replace('\\', "\\\\"),
    );
    server.notify("textDocument/didChange", &changed(&main, 3, app));
    let before = |code: &str, new: &str| util.replacen(code, &format!("{new}\n    {code}"), 1);
    let after = |new: &str| format!("{util}{new}");
    // The text of each edit, then the line of the last `area` in it, and the line of the method that it names.
    let kept = [
        (before("let first", "let extra = count + 1;\n    let _ = extra;"), 17, 3),
        (before("let first", "count.max(1)"), 16, 3),
        (after("pub fn area() -> u32 {\n    1\n}\n"), 15, 3),
        (
            format!("use std::fmt;\n{}", after("pub fn area() -> u32 {\n    1\n}\n")),
            16,
            4,
        ),
        (after("pub fn twice(side: u32) -> u32 {\n    side * 2\n}\n"), 15, 3),
    ];
    for (version, (text, line, target)) in (2..).zip(&kept) {
        server.notify("textDocument/didChange", &changed(&lib, version, text));
        let found = server.call("textDocument/definition", &name(&lib, *line, 20));
        assert_eq!(found.get("result"), &area(*target), "{text}");
    }
    // The new function `twice` changes no type in the other document.
    let found = server.call("textDocument/definition", &name(&main, 2, 27));
    assert_eq!(found.get("result"), &area(3));
    let typed = server.call("textDocument/hover", &name(&main, 1, 9));
    let shown = typed.get("result").get("contents").get("value").text();
    assert_eq!(shown, "```rust\nlet square: Square\n```");
    let documented = util.replacen("    pub fn area", "    /// The area.\n    pub fn area", 1);
    server.notify("textDocument/didChange", &changed(&lib, 7, &documented));
    for place in [name(&lib, 16, 20), name(&main, 2, 27)] {
        let shown = server.call("textDocument/hover", &place);
        assert_eq!(
            shown.get("result").get("contents").get("value").text(),
            "```rust\nutil::Square\n```\n\n```rust\npub fn area(&self) -> u32\n```\n\n---\n\nThe area."
        );
    }
    // Edits that can change the receiver or the method of the last `area`.
    let circle = "pub struct Circle;\n\nimpl Circle {\n    pub fn area(&self) -> u32 {\n        3\n    }\n}\n";
    let changing = [
        (before("first + ", "let square = Square(1);"), 16, 3),
        (util.replacen("(count)", "(count + 1)", 1), 15, 3),
        (before("};", "    first"), 16, 3),
        (before("first + ", "let square = Circle;") + circle, 16, 21),
        (after(circle), 15, 3),
    ];
    for (version, (text, line, target)) in (8..).zip(&changing) {
        server.notify("textDocument/didChange", &changed(&lib, version, text));
        let found = server.call("textDocument/definition", &name(&lib, *line, 20));
        assert_eq!(found.get("result"), &area(*target), "{text}");
    }
    // A new method `area` can take each call of a method with its name in the other document.
    let other = ["util", "src", "lib.rs"].join(std::path::MAIN_SEPARATOR_STR);
    let reason = format!("an edit of {other} can change this name").replace('\\', "\\\\");
    for (method, line, column) in [("textDocument/definition", 2, 27), ("textDocument/hover", 1, 9)] {
        refused(&mut server, method, name(&main, line, column), &reason);
    }
    server.close();
}

/// A server whose saved check covers `one/src/main.rs` with the text `app`, in a package `app` that depends on the
/// packages `leaf` and `oak-tree` of a local index, whose trees the store already holds. The lock domain of `app` names
/// its profile. Also gives the tree of `leaf`, relative to `root`.
fn saved_with_leaf(root: &Scratch, app: &str) -> (Server, String) {
    root.root(
        &["one"],
        "\n[domains.own]\nmembers = [\"one\"]\nprofile = \"release\"\n",
    );
    root.write(
        "one/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nleaf = \"1\"\noak-tree = \"1\"\n",
    );
    root.write("one/src/main.rs", app);
    root.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    root.write("registry/le/af/leaf", &registry_line("leaf", "", '7'));
    let tree = registry_tree("leaf", '7');
    root.write(
        &format!("{tree}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    root.write(
        &format!("{tree}/src/lib.rs"),
        "/// The value of the leaf.\npub fn value() -> u32 {\n    7\n}\n\n\
         pub mod inner {\n    pub enum Shape {\n        Round,\n        Square,\n    }\n\n\
         \x20   pub struct Thing;\n\n    impl Thing {\n        pub fn new() -> Self {\n            Thing\n        }\n\n\
         \x20       #[allow(dead_code)]\n        fn private(&self) {}\n    }\n}\n\n\
         #[doc(hidden)]\npub fn hidden() {}\n\n#[allow(dead_code)]\nfn private() {}\n",
    );
    root.write("registry/oa/k-/oak-tree", &registry_line("oak-tree", "", '8'));
    let oak = registry_tree("oak-tree", '8');
    root.write(
        &format!("{oak}/Cargo.toml"),
        "[package]\nname = \"oak-tree\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    root.write(
        &format!("{oak}/src/lib.rs"),
        "pub fn rings() -> u32 {\n    8\n}\n\n#[macro_export]\nmacro_rules! grown {\n    ($name:ident) => {\n        \
         pub struct $name;\n\n        impl $name {\n            pub fn rings(&self) -> u32 {\n                \
         $crate::rings()\n            }\n        }\n    };\n}\n",
    );
    let index = format!("index={}", root.0.join("registry").display());
    let mut server = Server::with(root, &["--set", &index]);
    server.initialize("utf-16");
    let main = uri(root, "one/src/main.rs");
    let text = app.replace('"', "\\\"").replace('\n', "\\n");
    server.notify(
        "textDocument/didOpen",
        &format!(r#"{{"textDocument":{{"uri":"{main}","languageId":"rust","version":1,"text":"{text}"}}}}"#),
    );
    server.notify(
        "textDocument/didSave",
        &format!(r#"{{"textDocument":{{"uri":"{main}"}}}}"#),
    );
    let clean = server.pushed(PUBLISH);
    assert_eq!(clean.get("diagnostics"), &Json::Array(vec![]));
    server.checked();
    (server, tree)
}

/// The parameters of a request at the end of `typed`, which goes on a new line before `anchor` of `app` with the indent of
/// that line. The saved check never saw that line.
fn typed(server: &mut Server, uri: &str, version: u8, (app, anchor, typed): (&str, &str, &str)) -> String {
    let (before, after) = app.split_at(app.find(anchor).unwrap());
    let indent = before.rsplit('\n').next().unwrap();
    let text = format!("{before}{typed}\n{indent}{after}");
    server.notify("textDocument/didChange", &changed(uri, version, &text));
    let (line, column) = (before.matches('\n').count(), indent.len() + typed.len());
    format!(r#"{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":{line},"character":{column}}}}}"#)
}

/// The texts and the kinds of the completion list after `place` ([`typed`]), and whether the list misses names.
fn completed(server: &mut Server, uri: &str, version: u8, place: (&str, &str, &str)) -> (Vec<(String, u64)>, bool) {
    let place = typed(server, uri, version, place);
    let listed = server.call("textDocument/completion", &place);
    let result = listed.get("result");
    let names = (result.get("items").items().iter()).map(|item| match (item.get("insertText"), item.get("kind")) {
        (Json::Text(text), Json::Number(kind)) => (text.clone(), *kind),
        (_, Json::Number(kind)) => (item.get("label").text().to_owned(), *kind),
        (_, kind) => panic!("{kind:?}"),
    });
    (names.collect(), *result.get("isIncomplete") == Json::Bool(true))
}

/// Contract: after a saved check, completion after a path lists the public names of a crate of the store, a module, an
/// enum and a type of it, a module of the standard library, the inherent methods of a type that the saved file imports,
/// and each name that the root module of the crate binds after `crate::`, also its private import.
/// After a type, the list has its variants and functions and those of the traits in scope that it
/// implements, then its methods. In each group, the name that the text used last before the cursor comes first, then the
/// one that the crate uses most, then the first one in the alphabet. Catches a missing crate, also one with a dash in
/// its name, a private or `#[doc(hidden)]` name of another crate, a name of another holder, a wrong kind or order, and
/// a path whose first name the saved file resolves to nothing.
/// Oracle: the items that the sources of the fixture declare, `HashMap::with_capacity` of the standard library, and
/// the rule of the Rust reference that each module of a crate can name a private import of its root.
#[test]
fn completion_lists_the_public_names_of_a_path() {
    let root = Scratch::new("lsp-complete");
    let app = "use std::collections::HashMap;\n\nfn main() {\n    let map: HashMap<u8, u8> = HashMap::new();\n    \
               println!(\"{} {}\", leaf::value(), map.len());\n    helper();\n}\n\nfn helper() {}\n";
    let (mut server, _) = saved_with_leaf(&root, app);
    let main = uri(&root, "one/src/main.rs");
    for (version, typed, expected) in [
        (2, "leaf::", &[("value", 3), ("inner", 9)][..]),
        (3, "leaf::inner::", &[("Shape", 13), ("Thing", 22)]),
        (
            4,
            "leaf::inner::Shape::",
            &[
                ("Round", 20),
                ("Square", 20),
                ("from", 2),
                ("try_from", 2),
                ("into", 2),
                ("try_into", 2),
            ],
        ),
        (
            5,
            "leaf::inner::Thing::",
            &[("new", 2), ("from", 2), ("try_from", 2), ("into", 2), ("try_into", 2)],
        ),
        (6, "std::coll", &[("collections", 9)]),
        (
            7,
            "HashMap::with_capacity",
            &[("with_capacity", 2), ("with_capacity_and_hasher", 2)],
        ),
        (8, "crate::", &[("HashMap", 22), ("main", 3), ("helper", 3)]),
        (9, "oak_tree::", &[("grown!", 3), ("rings", 3)]),
    ] {
        let listed = completed(&mut server, &main, version, (app, "println!", typed));
        let expected: Vec<_> = (expected.iter()).map(|&(name, kind)| (name.to_owned(), kind)).collect();
        assert_eq!(listed, (expected, false), "{typed}");
    }
    server.close();
}

/// Completion ranks current uses. A body edit or a removed module could leave the old call to `beta` in the counts.
/// Closing the edited file restores the saved call. Removing the module restores alphabetical order.
#[test]
fn completion_forgets_the_uses_of_a_removed_module() {
    let root = Scratch::new("lsp-forget");
    root.write("util/src/other.rs", "pub fn run() { crate::choice::beta(); }\n");
    let text = "pub fn run() {\n    let _ = ();\n}\n\npub mod choice { pub fn alpha() {} pub fn beta() {} }\n";
    let both = format!("pub mod other;\n{text}");
    let mut server = saved_util(&root, &both);
    let file = uri(&root, "util/src/lib.rs");
    let alpha = ("alpha".to_owned(), 3);
    let beta = ("beta".to_owned(), 3);
    let other = uri(&root, "util/src/other.rs");
    let names = |server: &mut Server, version, source| completed(server, &file, version, (source, "let _", "choice::"));
    let saved = (vec![beta.clone(), alpha.clone()], false);
    let edited = (vec![alpha, beta], false);
    assert_eq!(names(&mut server, 2, &both), saved);
    server.notify(
        "textDocument/didOpen",
        &opened(&other, "pub fn run() { crate::choice::alpha(); }\n"),
    );
    assert_eq!(names(&mut server, 3, &both), edited);
    server.notify(
        "textDocument/didClose",
        &format!(r#"{{"textDocument":{{"uri":"{other}"}}}}"#),
    );
    assert_eq!(names(&mut server, 4, &both), saved);
    assert_eq!(names(&mut server, 5, text), edited);
    server.close();
}

/// Two servers share the compiler's names of the sysroot. A draft can name a dependency item that no saved file names.
/// A pending sysroot compile must not delay the verdict of this save or the next one.
/// Catches a blocked verdict, a compile per dependency, a lost definition after a function body and a second sysroot compile.
/// The fixture defines `new` at UTF-16 columns 15 to 18 on line 14. Only the sysroot needs a metadata read.
#[test]
fn servers_share_the_sysroot_and_find_draft_names_in_library_sources() {
    let root = Scratch::new("lsp-names");
    let app = "fn main() {\n    println!(\"{}\", leaf::value());\n}\n";
    let (server, tree) = saved_with_leaf(&root, app);
    server.close();
    let lib = uri(&root, &format!("{tree}/src/lib.rs"));
    let mut drivers = fs::read_dir(root.0.join("store/toolchains-v1/drivers")).unwrap();
    let names = drivers.find_map(|dir| Some(dir.unwrap().path().join("api")).filter(|names| names.is_dir()));
    let names = names.unwrap();
    fs::remove_dir_all(&names).unwrap();
    fs::create_dir(&names).unwrap();
    let peer = fs::File::create(names.join("sysroot.lock")).unwrap();
    peer.try_lock().unwrap();

    let index = format!("index={}", root.0.join("registry").display());
    let main = uri(&root, "one/src/main.rs");
    let traces = ["left", "right"].map(|name| root.0.join(format!("{name}.trace")));
    let mut servers = traces.each_ref().map(|trace| {
        let mut server = Server::with(&root, &["--set", &index, "--trace", trace.to_str().unwrap()]);
        server.initialize("utf-16");
        server.notify("textDocument/didOpen", &opened(&main, app));
        server
    });
    let saved = format!(r#"{{"textDocument":{{"uri":"{main}"}}}}"#);
    // A peer holds the names while both clients save the same bytes again.
    for version in [1, 2] {
        for server in &mut servers {
            if version == 2 {
                server.notify("textDocument/didChange", &changed(&main, version, app));
            }
            server.notify("textDocument/didSave", &saved);
        }
        let clean = format!(r#"{{"uri":"{main}","version":{version},"diagnostics":[]}}"#);
        for server in &mut servers {
            assert_eq!(server.pushed(PUBLISH), Json::parse(&clean));
        }
    }
    drop(peer);
    for mut server in servers {
        server.ended(1);
        let listed = completed(&mut server, &main, 3, (app, "println!", "std::coll"));
        assert_eq!(listed, (vec![("collections".to_owned(), 9)], false));
        let site = typed(
            &mut server,
            &main,
            4,
            (app, "println!", "let _ = leaf::inner::Thing::new"),
        );
        let defined = server.call("textDocument/definition", &site);
        let expected = format!(r#"[{{"uri":"{lib}","range":{}}}]"#, range(14, (15, 18)));
        assert_eq!(defined.get("result"), &Json::parse(&expected));
        server.close();
    }
    let compile = format!(r#""name":"rustc{}","cat":"process""#, std::env::consts::EXE_SUFFIX);
    let compiles = traces.map(|trace| fs::read_to_string(trace).unwrap().matches(&compile).count());
    assert_eq!(compiles[0] + compiles[1], 1, "{compiles:?}");
}

/// Contract: after a saved check, completion of a name with no path lists the names in scope at the cursor: the locals,
/// the generic parameters, `Self` in an `impl`, the names that its module binds and the macros of its ancestors, the
/// crates of the extern prelude, the prelude of the edition with the macros of `std`, the primitive types and the
/// keywords. A name that matches the typed letters better comes first, then a name that the place
/// takes, then a keyword. The start of an item lists keywords and macros. A comment and a new name list nothing. A
/// member after `.` lists the members of its receiver. An item or an import that only the open text has completes
/// before its save, also in a function body, and a path through such an import lists the names of its target.
/// Catches a missing local, generic parameter, `Self`, private import, glob import, local macro, extern crate, prelude name,
/// `std` macro, primitive type or keyword, a name of another module, a name that two results list twice, a wrong
/// kind or order, a list in a comment or for a new name, and names in scope after `.`. Catches an unsaved import, glob
/// import, alias or item with no name or with a wrong kind, and a path after an unsaved import with no names.
/// Oracle: the scope rules of the Rust reference (names, preludes, `macro_rules!` scope) applied by hand to the
/// fixture, `Vec` and `vec!` of the 2024 prelude, and the first names of each list by the typed letters.
/// `std::collections::BTreeSet` is a struct with the function `new`, which lists with the kind of a method, as each
/// function of a type does.
#[test]
fn completion_lists_the_names_in_scope() {
    let root = Scratch::new("lsp-scope");
    let app = "use std::collections::HashMap;\n\nmacro_rules! twice {\n    ($value:expr) => {\n        $value + $value\n    \
               };\n}\n\nmod shapes {\n    use super::*;\n\n    pub fn area<T>(side: T) -> T {\n        helper(side)\n    \
               }\n}\n\nfn main() {\n    let total = twice!(leaf::value());\n    let map: HashMap<u32, u8> = \
               HashMap::new();\n    Unit::make();\n    println!(\"{} {} {}\", total, map.len(), shapes::area(2));\n}\n\n\
               fn helper<T>(value: T) -> T {\n    value\n}\n\nstruct Unit;\n\nimpl Unit {\n    fn make() -> Self {\n        \
               Unit\n    }\n}\n";
    let (mut server, _) = saved_with_leaf(&root, app);
    let main = uri(&root, "one/src/main.rs");
    let body = "println!";
    let area = "helper(side)";
    let item = "fn helper";
    let held = "Unit\n    }";
    // The text before which a name goes, the name, and the first names of its list with their kinds. An empty list
    // asks for the whole list.
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, u64)]);
    let cases: &[Case<'_>] = &[
        (body, "tot", &[("total", 6)]),
        (body, "HashM", &[("HashMap", 22)]),
        (body, "hel", &[("helper", 3)]),
        (body, "tw", &[("twice!", 3)]),
        (body, "sh", &[("shapes", 9)]),
        (body, "le", &[("leaf", 9), ("let", 14)]),
        (body, "Ve", &[("Vec", 22), ("vec!", 3)]),
        (body, "u3", &[("u32", 22)]),
        (body, "wh", &[("while", 14)]),
        (area, "T", &[("T", 25)]),
        (area, "si", &[("side", 6)]),
        (area, "hel", &[("helper", 3)]),
        (area, "tw", &[("twice!", 3)]),
        (item, "pu", &[("pub", 14)]),
        (item, "tw", &[("twice!", 3)]),
        (held, "Se", &[("Self", 14), ("Send", 8)]),
        (body, "// hel", &[]),
        (body, "map.le", &[("len", 2)]),
        (body, "let to", &[]),
        (item, "fn he", &[]),
        (body, "use std::collections::BTreeSet; BTreeS", &[("BTreeSet", 22)]),
        (body, "use std::collections::*; BTreeS", &[("BTreeSet", 22)]),
        (body, "use std::collections::BTreeSet; BTreeSet::new", &[("new", 2)]),
        (item, "fn fresh() {} const C: u8 = fres", &[("fresh", 3)]),
        (
            item,
            "use leaf as twig; const C: u8 = twi",
            &[("twig", 9), ("twice!", 3)],
        ),
    ];
    for (version, &(anchor, typed, expected)) in (2..).zip(cases) {
        let (mut names, missing) = completed(&mut server, &main, version, (app, anchor, typed));
        names.truncate(if expected.is_empty() {
            names.len()
        } else {
            expected.len()
        });
        let expected: Vec<_> = (expected.iter()).map(|&(name, kind)| (name.to_owned(), kind)).collect();
        assert_eq!(names, expected, "{typed}");
        // A name with an import can need three letters, so the client asks again until the third one.
        let letters = typed
            .rsplit(|letter: char| !letter.is_alphanumeric() && letter != '_')
            .next()
            .unwrap();
        assert_eq!(missing, letters.len() < 3 && !expected.is_empty(), "{typed}");
    }
    server.close();
}

/// Contract: each library that the unit of a file links completes as a crate name, and a path below it lists its names, also
/// for a member crate that no item of the file names yet. Catches a member crate that only a saved
/// reference makes known.
/// Oracle: the dependency that the manifest of `app` declares, and the function that `util` declares.
#[test]
fn completion_knows_a_member_crate_that_no_item_names() {
    let root = Scratch::new("lsp-member-crate");
    let app = "fn main() {\n    println!();\n}\n";
    root.write("app/src/main.rs", app);
    let main = uri(&root, "app/src/main.rs");
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.saves(&main, app);
    for (version, typed, expected) in [(2, "uti", ("util", 9)), (3, "util::", ("greet", 3))] {
        let (mut names, missing) = completed(&mut server, &main, version, (app, "println!", typed));
        names.truncate(1);
        assert_eq!(
            (names, missing),
            (vec![(expected.0.to_owned(), expected.1)], false),
            "{typed}"
        );
    }
    server.close();
}

/// The text after the insertions `edits` of an answer. The documents of the tests hold ASCII only.
fn inserted(text: &str, edits: &Json) -> String {
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    let mut edits: Vec<_> = (edits.items().iter())
        .map(|edit| {
            let place = |end: &str| {
                ["line", "character"].map(|key| match edit.get("range").get(end).get(key) {
                    Json::Number(value) => usize::try_from(*value).unwrap(),
                    value => panic!("{value:?}"),
                })
            };
            assert_eq!(place("start"), place("end"), "an import replaces no text");
            (place("start"), edit.get("newText").text())
        })
        .collect();
    assert!(edits.is_sorted_by_key(|edit| edit.0));
    // The last insertion first, so that each place holds.
    while let Some(([line, column], added)) = edits.pop() {
        lines[line].insert_str(column, added);
    }
    lines.join("\n")
}

/// Contract: a name that is not in scope completes with the `use` item that imports it. The list has
/// the items of the crate, of the member crates that it links and of the standard library, by the best path that the
/// file can name: no path through a module `prelude`, then the shortest one. An item that the visibility of its module or
/// of itself hides is not in the list. The import joins the `use` items of the file or of the inline module in their
/// granularity, their groups and their order, and no edit replaces text. An item in scope needs no import, and a `use`
/// item, an attribute and a new name take none.
/// Catches a private item, an item that only a longer path or no path reaches, an item that more modules import than one
/// search can read, a path through a `prelude`, an import of an item in scope, a constant whose capitals match typed
/// lower-case letters after a capital, a second `use` item of one crate, an import in the wrong group or module, before the
/// license or between an item and its comment, and a changed line end.
/// Oracle: the visibility rules of the Rust reference applied by hand to the fixture, and the import rules of
/// rust-analyzer (`insert_use.rs`: crate granularity with a guess from the file, groups, order) applied by hand.
#[test]
fn completion_adds_the_import_of_a_name() {
    let root = Scratch::new("lsp-import");
    root.write(
        "util/src/lib.rs",
        "#![allow(dead_code)]\n\npub mod shapes {\n    pub struct Circle;\n    pub const CIRCLE_MAX: u8 = 1;\n    \
         struct Hexagon;\n    pub(crate) struct Octagon;\n\n    \
         pub mod prelude {\n        pub use super::Circle;\n    }\n\n    pub mod deep {\n        pub struct Cuboid;\n    }\n\n    \
         pub use self::deep::Cuboid as Block;\n\n    pub const fn circumference() {}\n\n    \
         pub trait Area {\n        fn surface(&self) {}\n    }\n\n    impl Area for Circle {}\n}\n\nmod inner {\n    pub struct \
         Secret;\n    pub struct Shown;\n}\n\npub use inner::Shown;\n",
    );
    root.write(
        "app/src/tools.rs",
        "pub struct Hammer;\nstruct Rusty;\npub(super) fn swing() {}\n\n#[macro_export]\nmacro_rules! hammered {\n    () => {};\n}\n",
    );
    let modules =
        (0..70).map(|at| format!("mod m{at} {{\n    #[expect(unused_imports)]\n    use crate::tools::Hammer;\n}}\n"));
    root.write("app/src/crowd.rs", &modules.collect::<String>());
    let body = "mod crowd;\nmod tools;\n\nfn main() {\n    let circle = util::shapes::Circle;\n    done();\n    drop(circle);\n}\n\nfn done() {}\n\nmod held {\n    fn held() {}\n}\n";
    let allowed = "#![allow(dead_code)]\n\n";
    let app = [allowed, body].concat();
    root.write("app/src/main.rs", &app);
    let main = uri(&root, "app/src/main.rs");
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.saves(&main, &app);
    let mut version = 1;
    // The item that completes `typed` in `header` and the body before `anchor` with an import, and the text with it.
    let mut listed = |header: &str, anchor: &str, typed: &str| {
        version += 1;
        let text = [header, body].concat();
        let place = self::typed(&mut server, &main, version, (&text, anchor, typed));
        let listed = server.call("textDocument/completion", &place);
        let (before, after) = text.split_at(text.find(anchor).unwrap());
        let indent = before.rsplit('\n').next().unwrap();
        let text = format!("{before}{typed}\n{indent}{after}");
        let items = listed.get("result").get("items").items().iter();
        let imports: Vec<_> = (items)
            .filter(|item| *item.get("additionalTextEdits") != Json::Null)
            .map(|item| {
                let path = item.get("detail").text().strip_prefix("use ").unwrap().to_owned();
                assert_eq!(item.get("labelDetails").get("detail").text(), format!(" (use {path})"));
                (path, inserted(&text, item.get("additionalTextEdits")))
            })
            .collect();
        (imports, text)
    };
    // The paths of the imports that a name lists, the best one first.
    for (typed, paths) in [
        ("Hamm", &["crate::tools::Hammer"][..]),
        ("swin", &["crate::tools::swing"]),
        ("Rusty", &[]),
        ("Circl", &["util::shapes::Circle"]),
        ("circle_m", &["util::shapes::CIRCLE_MAX"]),
        ("circumf", &["util::shapes::circumference"]),
        ("Hexag", &[]),
        ("Octag", &[]),
        ("Secre", &[]),
        ("Shown", &["util::Shown"]),
        ("Bloc", &["util::shapes::Block"]),
        ("Cubo", &["util::shapes::deep::Cuboid"]),
        ("HashMa", &["std::collections::HashMap"]),
        ("btma", &["std::collections::BTreeMap"]),
        ("circle.surf", &["util::shapes::Area"]),
        ("std::io::empty().read_to_s", &["std::io::Read"]),
        ("addr_of_m", &["std::ptr::addr_of_mut"]),
        ("let Hamm", &[]),
        ("use Hamm", &[]),
        ("#[derive(Hamm", &[]),
    ] {
        let (imports, _) = listed(allowed, "done();", typed);
        // The standard library can have more items that match.
        let all: Vec<_> = imports.iter().map(|(path, _)| path.as_str()).collect();
        let (known, more) = all.split_at(paths.len().min(all.len()));
        assert_eq!(known, paths, "{typed}: {all:?}");
        let more = more
            .iter()
            .filter(|path| !path.starts_with("std::") || paths.is_empty());
        assert_eq!(more.count(), 0, "{typed}: {all:?}");
    }
    // The text before the body, the name, and the text before the body with its import.
    for (header, typed, expected) in [
        ("", "HashMap", "use std::collections::HashMap;\n\n"),
        (
            allowed,
            "HashMap",
            "#![allow(dead_code)]\n\nuse std::collections::HashMap;\n\n",
        ),
        (
            "// License\n\n// About `tools`\n",
            "HashMap",
            "// License\n\nuse std::collections::HashMap;\n\n// About `tools`\n",
        ),
        ("use std::collections::HashMap;\n", "HashMap", ""),
        ("use std::fmt;\n", "HashMap", "use std::{collections::HashMap, fmt};\n"),
        (
            "use std::io;\n",
            "std::io::empty().read_to_string",
            "use std::io::{self, Read};\n",
        ),
        ("use std::io::Read as _;\n", "std::io::empty().read_to_string", ""),
        ("use std::io::*;\n", "std::io::empty().read_to_string", ""),
        (
            "use std::collections;\n",
            "HashMap",
            "use std::collections::{self, HashMap};\n",
        ),
        (
            "use std::{collections::BTreeMap as Map, fmt};\n",
            "HashMap",
            "use std::{collections::{BTreeMap as Map, HashMap}, fmt};\n",
        ),
        (
            "use std::collections::{BTreeMap, VecDeque};\n",
            "HashMap",
            "use std::collections::{BTreeMap, HashMap, VecDeque};\n",
        ),
        (
            "use std::collections::{\n    BTreeMap,\n};\n",
            "HashMap",
            "use std::collections::{\n    BTreeMap, HashMap,\n};\n",
        ),
        (
            "use std::collections::BTreeMap;\nuse std::collections::VecDeque; // A queue\n",
            "HashMap",
            "use std::collections::BTreeMap;\nuse std::collections::HashMap;\nuse std::collections::VecDeque; // A queue\n",
        ),
        (
            "use std::collections::{BTreeMap, VecDeque};\nuse std::io::Read; // A trait\n",
            "HashSet",
            "use std::collections::{BTreeMap, HashSet, VecDeque};\nuse std::io::Read; // A trait\n",
        ),
        (
            "use util::Shown;\n",
            "HashMap",
            "use std::collections::HashMap;\n\nuse util::Shown;\n",
        ),
        (
            "use util::Shown;\n",
            "Hammer",
            "use util::Shown;\n\nuse crate::tools::Hammer;\n",
        ),
        (
            "use {std::collections::BTreeMap, util::Shown};\nuse crate::tools::swing;\n",
            "Hammer",
            "use {std::collections::BTreeMap, util::Shown};\nuse crate::tools::{Hammer, swing};\n",
        ),
        (
            "pub use std::collections::BTreeMap;\n",
            "HashMap",
            "pub use std::collections::BTreeMap;\nuse std::collections::HashMap;\n",
        ),
        (
            "use std::collections::*;\r\nuse std::fmt;\r\n",
            "Hammer",
            "use std::collections::*;\r\nuse std::fmt;\r\n\r\nuse crate::tools::Hammer;\r\n",
        ),
    ] {
        let (imports, text) = listed(header, "done();", typed);
        let rest = text.strip_prefix(header).unwrap();
        let given = imports
            .first()
            .map_or("", |(_, given)| given.strip_suffix(rest).unwrap());
        assert_eq!(given, expected, "{header:?}");
    }
    // An inline module has its own imports. The root module holds each exported macro, and another module imports it.
    let (imports, _) = listed("use std::fmt;\n", "fn held()", "const FIRST: Hammer");
    let held = "mod held {\n    use crate::tools::Hammer;\n\n    const FIRST: Hammer\n    fn held() {}\n}\n";
    assert!(imports[0].1.ends_with(held), "{}", imports[0].1);
    let (imports, _) = listed("", "fn held()", "hammere");
    assert_eq!(imports[0].0, "crate::hammered");
    server.close();
}

/// The code actions at the place `(line, column)` of `uri`, for a client that sends `only` in the context.
fn actions(server: &mut Server, uri: &str, (line, column): (usize, usize), only: &str) -> Json {
    let place = format!(r#"{{"line":{line},"character":{column}}}"#);
    let range = format!(r#"{{"start":{place},"end":{place}}}"#);
    server.call(
        "textDocument/codeAction",
        &format!(r#"{{"textDocument":{{"uri":"{uri}"}},"range":{range},"context":{{"diagnostics":[]{only}}}}}"#),
    )
}

/// Contract: the quick fixes of a name with no definition import it: one for each item with that name
/// that fits its place, those of the crate first, then those of the members, the standard library and the other
/// libraries. The first name of a path takes a module or a type that holds the next name. A name in scope, a new name, a
/// field, a method and a client that asks for another kind of action get none.
/// Catches an import of a name that has a definition, a function for a type path, a module that lacks the next name, an item
/// for a macro call, and a fix that names an old version of the document.
/// Oracle: the names that the fixture and the standard library declare, and the namespaces of the Rust reference.
#[test]
fn a_quick_fix_imports_a_name() {
    let root = Scratch::new("lsp-import-fix");
    root.write(
        "util/src/lib.rs",
        "pub mod text {\n    pub struct Display;\n    pub fn write() {}\n\n    pub trait Show {\n        fn shown(&self) {}\n    }\n\n    \
         impl Show for String {}\n}\n\npub mod fmt {\n    pub struct Page;\n}\n",
    );
    let app = "mod own {\n    pub struct Display;\n}\n\nfn main() {\n    let _ = own::Display;\n}\n";
    root.write("app/src/main.rs", app);
    let main = uri(&root, "app/src/main.rs");
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.saves(&main, app);
    let mut offered = |version: u8, line: &str, name: &str, only: &str| {
        let text = app.replace("    let _ = own::Display;\n", &format!("    {line}\n"));
        server.notify("textDocument/didChange", &changed(&main, version, &text));
        let column = 4 + line.find(name).unwrap();
        let actions = actions(&mut server, &main, (5, column), only);
        let actions = actions.get("result").items().iter();
        let fixes = actions.map(|action| {
            let [change] = action.get("edit").get("documentChanges").items() else {
                panic!("{action:?}")
            };
            assert_eq!(change.get("textDocument").get("version"), &Json::Number(version.into()));
            (
                action.get("title").text().to_owned(),
                inserted(&text, change.get("edits")),
            )
        });
        fixes.collect::<Vec<_>>()
    };
    let quick = r#","only":["quickfix"]"#;
    let mut version = 1;
    for (line, name, only, titles) in [
        (
            "let _: Display;",
            "Display",
            "",
            &[
                "crate::own::Display",
                "util::text::Display",
                "std::fmt::Display",
                "std::path::Display",
            ][..],
        ),
        (
            "write();",
            "write",
            quick,
            &[
                "util::text::write",
                "std::fmt::write",
                "std::fs::write",
                "std::ptr::write",
            ],
        ),
        ("fmt::Page;", "fmt", "", &["util::fmt"]),
        ("let _: &dyn fmt::Debug;", "Debug", "", &["std::fmt"]),
        (
            "let _ = HashMap::<u8, u8>::new();",
            "HashMap",
            "",
            &["std::collections::HashMap"],
        ),
        (
            "assert!(HashSet::<u8>::new().is_empty());",
            "HashSet",
            "",
            &["std::collections::HashSet"],
        ),
        ("let _ = io::Error::other(1);", "io", "", &["std::io"]),
        (
            "thread_local! { static HELD: Cell<u8> = const { Cell::new(1) }; }",
            "Cell",
            "",
            &["std::cell::Cell"],
        ),
        ("ready!(1);", "ready", "", &["std::task::ready"]),
        ("ready();", "ready", "", &["std::future::ready"]),
        (
            "String::new().shown();",
            "shown",
            "",
            &["util::text::Show", "util::text::Show as _"],
        ),
        ("String::new().len();", "len", "", &[]),
        ("let _: Display;", "Display", r#","only":["source.fixAll"]"#, &[]),
        ("let _: String;", "String", "", &[]),
        // A pattern names a struct, and a trait is none.
        (
            "let Display = 1;",
            "Display",
            "",
            &["crate::own::Display", "util::text::Display", "std::path::Display"],
        ),
        ("let write = 1;", "write", "", &[]),
        ("main.fmt;", "fmt", "", &[]),
        ("::fmt::Debug;", "fmt", "", &[]),
    ] {
        version += 1;
        let fixes = offered(version, line, name, only);
        let titles: Vec<_> = titles.iter().map(|path| format!("Import `{path}`")).collect();
        // The standard library can have more items with the name.
        let mut found: Vec<_> = fixes.iter().map(|(title, _)| title.as_str()).collect();
        assert!(!titles.is_empty() || found.is_empty(), "{line}: {found:?}");
        found.retain(|title| !title.contains("`std::") || titles.iter().any(|known| known == title));
        assert_eq!(found, titles, "{line}");
        if let Some((_, text)) = fixes.first() {
            let added = titles[0].trim_start_matches("Import `").trim_end_matches('`');
            assert!(text.starts_with(&format!("use {added};\n\nmod own")), "{text}");
        }
    }
    server.close();
}

/// Contract: the scope of a name is that of the open text, not that of the saved file. An item or
/// an import that an edit removes gives its name no more, also one of another open document. A name that lost its
/// import gets that import again, and a trait gives its methods while an import of the open text names it: by its name,
/// with `as _`, by a glob or in a block.
/// Catches a removed name that completes, that a quick fix imports or that still counts as imported, a second import of
/// an item that the saved or the open text imports, the methods of a trait that the open text no longer imports, a lost
/// type after such a method, and the name `_` of an import in a list.
/// Oracle: the scope rules of the Rust reference applied by hand to each text.
#[test]
fn a_name_has_the_scope_of_the_open_text() {
    let root = Scratch::new("lsp-open-scope");
    let util = "pub mod shapes {\n    pub struct Circle;\n    pub struct Square;\n\n    pub trait Area {\n        fn surface(&self) -> \
                u32 {\n            1\n        }\n    }\n\n    pub trait Edge {\n        fn edges(&self) {}\n    }\n\n    \
                impl Area for Circle {}\n\n    impl Edge for Circle {}\n}\n";
    root.write("util/src/lib.rs", util);
    let body = "    let circle = Circle;\n    circle.edges();\n    drop((circle.surface(), HashMap::<u8, u8>::new(), Local));\n}\n";
    let text = |header: &str| format!("{header}{body}");
    let map = "use std::collections::HashMap;\n";
    let edge = "use util::shapes::Edge as _;\n";
    let area = "use util::shapes::{Area, Circle};\n";
    let main = "\nstruct Local;\n\nfn main() {\n";
    let saved = [map, edge, area, main].concat();
    root.write("app/src/main.rs", &text(&saved));
    let uri = uri(&root, "app/src/main.rs");
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    server.saves(&uri, &text(&saved));
    let with = |area: &str| [map, edge, area, main].concat();
    let block = [&with("use util::shapes::Circle;\n"), "    use util::shapes::Area;\n"].concat();
    // The text before the body, the typed letters, a name of the list, and the import of each entry with that name. An
    // entry with no import has the text `in scope`.
    let mut version = 1;
    for (header, typed, name, imports) in [
        (&*saved, "HashMa", "HashMap", &["in scope"][..]),
        (&saved, "", "_", &[]),
        (&saved, "self::", "_", &[]),
        (&saved, "Loca", "Local", &["in scope"]),
        (&saved, "circle.surf", "surface", &["in scope"]),
        (&saved, "circle.edg", "edges", &["in scope"]),
        (
            &[edge, area, main].concat(),
            "HashMa",
            "HashMap",
            &["use std::collections::HashMap"],
        ),
        (&[edge, area, main].concat(), "HashMap::ne", "new", &[]),
        (&saved.replace("struct Local;\n", ""), "Loca", "Local", &[]),
        (&saved.replace("Local", "Fresh"), "Loca", "Local", &[]),
        (&saved.replace("Local", "Fresh"), "Fres", "Fresh", &["in scope"]),
        (
            &[map, area, main].concat(),
            "circle.edg",
            "edges",
            &["use util::shapes::Edge"],
        ),
        (
            &with("use util::shapes::Circle;\n"),
            "circle.surf",
            "surface",
            &["use util::shapes::Area"],
        ),
        (
            &with("use util::shapes::{Area as _, Circle};\n"),
            "circle.surf",
            "surface",
            &["in scope"],
        ),
        (
            &with("use util::shapes::{Area as _, Circle};\n"),
            "circle.surface().po",
            "pow",
            &["in scope"],
        ),
        (
            &with("use util::shapes::{Area as _, Circle};\n"),
            "let _: Are",
            "Area",
            &["use util::shapes::Area"],
        ),
        (&with("use util::shapes::*;\n"), "circle.surf", "surface", &["in scope"]),
        (&with("use util::shapes::*;\n"), "Squa", "Square", &["in scope"]),
        (&block, "circle.surf", "surface", &["in scope"]),
        (&block, "circle.surface().po", "pow", &["in scope"]),
    ] {
        version += 1;
        let place = self::typed(&mut server, &uri, version, (&text(header), "drop((", typed));
        let listed = server.call("textDocument/completion", &place);
        let items = listed.get("result").get("items").items().iter();
        let found: Vec<_> = (items.filter(|item| item.get("label").text() == name))
            .map(|item| match item.get("additionalTextEdits") {
                Json::Null => "in scope",
                _ => item.get("detail").text(),
            })
            .collect();
        assert_eq!(found, imports, "{header}{typed}");
    }
    // The quick fixes at a name of the last line of the body.
    for (header, name, titles) in [
        (&*saved, "HashMap", &[][..]),
        (
            &[edge, area, main].concat(),
            "HashMap",
            &["Import `std::collections::HashMap`"],
        ),
        (
            &with("use util::shapes::Circle;\n"),
            "surface",
            &["Import `util::shapes::Area`", "Import `util::shapes::Area as _`"],
        ),
        (&with("use util::shapes::*;\n"), "surface", &[]),
        (&block, "surface", &[]),
    ] {
        version += 1;
        let text = text(header);
        server.notify("textDocument/didChange", &changed(&uri, version, &text));
        let line = text.lines().position(|line| line.contains("drop((")).unwrap();
        let column = text.lines().nth(line).unwrap().find(name).unwrap();
        let actions = actions(&mut server, &uri, (line, column), "");
        let actions = actions.get("result").items().iter();
        let found: Vec<_> = actions.map(|action| action.get("title").text()).collect();
        assert_eq!(found, titles, "{header}{name}");
    }
    // An edit of another open document removes an item, so no list and no quick fix imports it.
    let app = text(&saved);
    let line = app.lines().position(|line| line.contains("drop((")).unwrap();
    let imports = |server: &mut Server, version: u8| {
        let place = self::typed(server, &uri, version, (&app, "drop((", "Square"));
        let listed = server.call("textDocument/completion", &place);
        let items = listed.get("result").get("items").items().iter();
        let items = items.filter(|item| item.get("label").text() == "Square");
        let fixes = actions(server, &uri, (line, 4), "");
        let fixes = fixes.get("result").items().iter().map(|fix| fix.get("title").text());
        let all = items.map(|item| item.get("detail").text()).chain(fixes);
        all.map(str::to_owned).collect::<Vec<_>>()
    };
    let known = ["use util::shapes::Square", "Import `util::shapes::Square`"];
    assert_eq!(imports(&mut server, version + 1), known);
    let edited = util.replace("    pub struct Square;\n", "");
    let other = self::uri(&root, "util/src/lib.rs");
    server.notify("textDocument/didOpen", &opened(&other, &edited));
    assert_eq!(imports(&mut server, version + 2), [""; 0]);
    // The client can reopen a path with the same version number and different text.
    server.notify(
        "textDocument/didClose",
        &format!(r#"{{"textDocument":{{"uri":"{other}"}}}}"#),
    );
    server.notify("textDocument/didOpen", &opened(&other, util));
    assert_eq!(imports(&mut server, version + 3), known);
    server.notify("textDocument/didChange", &changed(&other, 2, &edited));
    assert_eq!(imports(&mut server, version + 4), [""; 0]);
    server.close();
}

/// Contract: after a saved check, completion after one `.` lists the members of the receiver: the fields that the
/// module of the cursor can see, then the methods of the type and of each trait in scope that it implements, through
/// each `Deref` step. In each group, the name that the text used last before the cursor comes first, then the one that
/// the crate uses most. The type of the receiver is that of the open text. A receiver with no type lists nothing and
/// asks again, and a `.` in a comment lists nothing. After a `.`, the client asks again until the third letter, because
/// a method of a trait without an import can need it. A receiver in parentheses has the type of the receiver in them,
/// or `bool` for a comparison. A path after `Self::`, `self::` and `super::` lists the names of the self type of the
/// `impl`, of the module of the cursor and of its parent, and a path after a primitive type lists its constants and
/// functions. A member that fits the place comes first: its name equals the struct field or the `let` that it fills, or
/// its type is the `bool` that `if` or `||` after an operand expects. The `||` of a closure expects no `bool`. After an
/// edit that gives a local another value, that local and each local that takes its value have the new type. Each other
/// local keeps its type, also after a second edit, and each place keeps its module. The text of a field with the name
/// of a keyword has `r#`.
/// Catches a private field or method of another module or crate, a missing trait method or `Deref` step, a wrong type
/// after a call or a field, no type after a call that returns an `impl Trait` or a future with the lifetime of an
/// argument, a type that a macro of another crate writes with no name or no method, a missing method of a primitive
/// type or of a literal, a wrong group order, a new local with no type, the saved type of a local with another value, a
/// lost type after an edit in another place, the module of that edit in place of the module of the cursor, a method
/// that no client asks for after its first list, a list in a comment, a receiver after `:` or in parentheses with no
/// type, a path head `Self`, `self`, `super` or a primitive type that names nothing, a private function of another
/// module after a type, and a check of the fixture that ends with an internal error of rustc: with no diagnostic, the
/// forced trimmed print of a binding of a variant or a method item asks for the trimmed paths.
/// Oracle: the visibility and method rules of the Rust reference applied by hand to the fixture, and the methods that
/// the documentation of the standard library gives to `Vec`, `[T]`, `slice::Iter`, `String`, `str` and `u32`.
#[test]
fn completion_lists_the_members_of_a_receiver() {
    let root = Scratch::new("lsp-members");
    let app = "mod shapes {\n    pub struct Square {\n        pub side: u32,\n        hidden: u32,\n    }\n\n    \
               impl Square {\n        pub fn new(side: u32) -> Self {\n            Square { side, hidden: side }\n        \
               }\n\n        pub fn area(&self) -> u32 {\n            self.side * self.secret()\n        }\n\n        \
               fn secret(&self) -> u32 {\n            self.hidden\n        }\n    }\n}\n\noak_tree::grown!(Elm);\n\n\
               include!(concat!(env!(\"OUT_DIR\"), \"/fern.rs\"));\n\ntrait Describe {\n    \
               fn describe(&self) -> String;\n}\n\nimpl Describe for shapes::Square {\n    fn describe(&self) -> String \
               {\n        format!(\"{}\", self.area())\n    }\n}\n\nstruct Pair {\n    left: shapes::Square,\n    \
               names: Vec<String>,\n    r#type: u8,\n}\n\nimpl Pair {\n    fn total(&self) -> u32 {\n        self.left.area() + \
               self.names.len() as u32\n    }\n\n    fn ready(&self) -> bool {\n        self.names.is_empty()\n    \
               }\n\n    fn views(&self) -> impl Iterator<Item = &String> {\n        self.names.iter()\n    }\n\n    \
               async fn titled(&self, other: &str) -> String {\n        other.to_owned()\n    \
               }\n}\n\nfn main() {\n    let pair = Pair {\n        left: \
               shapes::Square::new(2),\n        names: vec![String::from(\"a\")],\n        r#type: 1,\n    };\n    let text = \
               String::from(\"x\");\n    let view = &text;\n    let wrap = Some;\n    let make = shapes::Square::new;\n    \
               drop(pair.titled(\"b\"));\n    \
               println!(\"{} {} {} {:?} {} {} {} {} {}\", pair.total(), pair.left.describe(), view.len(), wrap(1), \
               make(3).area(), pair.ready(), pair.views().count(), pair.r#type, Elm.rings());\n}\n";
    root.write(
        "one/build.rs",
        "fn main() {\n    let code = \"pub struct Fern; impl Fern { pub fn fronds(&self) -> u32 { 3 } }\";\n    \
         std::fs::write(std::env::var(\"OUT_DIR\").unwrap() + \"/fern.rs\", code).unwrap();\n}\n",
    );
    let (mut server, _) = saved_with_leaf(&root, app);
    let main = uri(&root, "one/src/main.rs");
    let body = "println!";
    let total = "self.left.area() +";
    let area = "self.side * self.secret()";
    // The text before which a receiver goes, the receiver and the typed letters, the first names of its list with
    // their kinds, and whether the list misses names. An empty list asks for the whole list.
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, u64)], bool);
    let cases: &[Case<'_>] = &[
        (body, "pair.left.", &[("side", 5), ("area", 2), ("describe", 2)], true),
        (
            total,
            "self.",
            &[("names", 5), ("left", 5), ("r#type", 5), ("total", 2)],
            true,
        ),
        (body, "pair.names.it", &[("iter", 2), ("iter_mut", 2)], true),
        (
            body,
            "pair.names.iter().ma",
            &[("map", 2), ("map_while", 2), ("max", 2)],
            true,
        ),
        (body, "text.pu", &[("push", 2), ("push_str", 2)], true),
        (
            body,
            "pair.views().ma",
            &[("map", 2), ("map_while", 2), ("max", 2)],
            true,
        ),
        (
            body,
            "pair.titled(\"b\").await.pu",
            &[("push", 2), ("push_str", 2)],
            true,
        ),
        (body, "text.trim().to_up", &[("to_uppercase", 2)], false),
        (body, "\"abc\".char", &[("char_indices", 2), ("chars", 2)], false),
        (body, "pair.total().pow", &[("pow", 2)], false),
        (body, "Elm.", &[("rings", 2)], true),
        (body, "Fern.", &[("fronds", 2)], true),
        (body, "let fresh = String::new(); fresh.ca", &[("capacity", 2)], true),
        (body, "leaf::inner::Thing::new().", &[("into", 2)], true),
        (area, "Self::", &[("new", 2), ("from", 2), ("try_from", 2)], false),
        (
            area,
            "super::",
            &[
                ("shapes", 9),
                ("Describe", 8),
                ("Elm", 22),
                ("Fern", 22),
                ("Pair", 22),
                ("main", 3),
            ],
            false,
        ),
        (
            body,
            "self::",
            &[("shapes", 9), ("Pair", 22), ("main", 3), ("Describe", 8)],
            false,
        ),
        (body, "u32::MA", &[("MAX", 21)], false),
        (body, "String::fr", &[("from", 2)], false),
        (body, "shapes::Square::", &[("new", 2), ("from", 2)], false),
        (body, "(pair.left).", &[("side", 5), ("area", 2), ("describe", 2)], true),
        (body, "(pair.total() > 1).th", &[("then", 2), ("then_some", 2)], true),
        (body, "let copy = Pair { left: pair.le", &[("left", 5)], true),
        (body, "if pair.", &[("ready", 2)], true),
        (body, "let copy = Pair { names: pair.", &[("names", 5)], true),
        (body, "let flag = (pair.total() > 1) || pair.", &[("ready", 2)], true),
        (body, "let total = || pair.", &[("names", 5)], true),
        (body, "let area = shapes::Square::", &[("area", 2)], false),
        (
            body,
            "let fresh = &pair.names; fresh.it",
            &[("iter", 2), ("iter_mut", 2)],
            true,
        ),
        (
            body,
            "let fresh = Pair { names: Vec::new(), ..pair }; fresh.re",
            &[("ready", 2)],
            true,
        ),
        (body, "missing.", &[], true),
        (body, "// pair.", &[], false),
    ];
    for (version, &(anchor, typed, expected, incomplete)) in (2..).zip(cases) {
        let (mut names, missing) = completed(&mut server, &main, version, (app, anchor, typed));
        names.truncate(if expected.is_empty() {
            names.len()
        } else {
            expected.len()
        });
        let expected: Vec<_> = (expected.iter()).map(|&(name, kind)| (name.to_owned(), kind)).collect();
        assert_eq!((names, missing), (expected, incomplete), "{typed}");
    }
    // Another edit above the receiver: a new import, and a value of another type.
    for (version, old, new, anchor, typed, expected) in [
        (
            100,
            "mod shapes",
            "use std::fmt;\n\nmod shapes",
            total,
            "self.re",
            ("ready", 2),
        ),
        (
            101,
            "String::from(\"x\")",
            "&pair.names",
            body,
            "text.iter_m",
            ("iter_mut", 2),
        ),
        (
            102,
            "String::from(\"x\")",
            "&pair.names",
            body,
            "view.iter_m",
            ("iter_mut", 2),
        ),
        (
            103,
            "mod shapes",
            "use std::fmt;\n\nmod shapes",
            area,
            "self::",
            ("Square", 22),
        ),
    ] {
        let app = app.replacen(old, new, 1);
        let (names, _) = completed(&mut server, &main, version, (&app, anchor, typed));
        let expected = (expected.0.to_owned(), expected.1);
        assert_eq!(names.first(), Some(&expected), "{typed}");
    }
    server.close();
}

/// Contract: an editor with two checkouts of one project lists the members of a type from the checkout of the document,
/// also in a file whose `mod` item a macro call of the crate writes, as `tokio` does for most of its files. A file
/// whose `mod` item and that of the module around it are behind a false `cfg`, such as one for Windows on Linux, has
/// the same answers, and no other file gets the names of its modules.
/// Catches an answer for the second checkout from the files of the first one, because the crates of both have the same
/// name, place and libraries, an empty list in a file that no check has, and a hidden module in the list of another
/// file.
/// Oracle: the field that each checkout declares, and the modules that the `cfg` of the root leaves.
#[test]
fn completion_reads_the_checkout_of_the_document() {
    let root = Scratch::new("lsp-checkouts");
    fs::remove_file(root.0.join("subrosa.toml")).unwrap();
    let manifest = format!(
        "[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    let main = "macro_rules! modules {\n    ($($item:item)*) => {\n        $($item)*\n    };\n}\n\nmodules! {\n    mod \
                held;\n}\n\n#[cfg(any())]\nmod gone;\n\nfn main() {\n    held::run();\n}\n";
    let deep = "use super::Kept;\n\npub fn run(kept: &Kept) {\n    drop(kept);\n}\n";
    let mut server = Server::new(&root);
    server.initialize("utf-16");
    for (checkout, field) in [("one", "left"), ("two", "right")] {
        let held = format!(
            "struct Pair {{\n    {field}: String,\n}}\n\npub fn run() {{\n    let pair = Pair {{ {field}: String::new() \
             }};\n    drop(pair.{field});\n}}\n"
        );
        root.write(&format!("{checkout}/subrosa.toml"), &manifest);
        root.write(&format!("{checkout}/src/main.rs"), main);
        root.write(&format!("{checkout}/src/held.rs"), &held);
        let file = uri(&root, &format!("{checkout}/src/held.rs"));
        server.saves(&file, &held);
        let (names, _) = completed(&mut server, &file, 2, (&held, "drop(", "pair."));
        assert_eq!(names.first(), Some(&(field.to_owned(), 5)), "{checkout}");
        let gone = format!("#[cfg(any())]\nmod deep;\n\npub struct Kept {{\n    pub {field}: String,\n}}\n");
        root.write(&format!("{checkout}/src/gone.rs"), &gone);
        root.write(&format!("{checkout}/src/gone/deep.rs"), deep);
        let gone = uri(&root, &format!("{checkout}/src/gone/deep.rs"));
        server.notify("textDocument/didOpen", &opened(&gone, deep));
        let (names, _) = completed(&mut server, &gone, 2, (deep, "drop(", "kept."));
        assert_eq!(names.first(), Some(&(field.to_owned(), 5)), "{checkout}");
        let (names, _) = completed(&mut server, &file, 3, (&held, "drop(", "crate::"));
        assert_eq!(names, [("held".to_owned(), 9), ("main".to_owned(), 3)], "{checkout}");
    }
    server.close();
}

/// Contract: a check loads the fact collector that the store holds, and builds none. The first `sr query code` for a
/// toolchain builds it, says so in one line, checks the project again and answers, also for a crate with an error and
/// when two queries start at one time. The next check compiles nothing, with the collector and without it.
/// Catches a check that pays for facts that nobody asked for, and an agent that needs a manual step or correct code.
/// Also two builds that write the same objects, and a result without facts that takes the place of one with them.
/// Oracle: the crates of the fixture, and the place of the name `greet` in `util/src/lib.rs`, counted by hand.
#[test]
fn the_first_query_builds_the_fact_collector() {
    let root = Scratch::new("lsp-collector");
    let path = root.0.join("app/src/main.rs");
    let app = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{app}\nfn broken() -> u8 {{\n    \"text\"\n}}\n")).unwrap();
    assert_eq!(root.sr(&["check"]).status.code(), Some(1));
    let drivers = root.0.join("store/toolchains-v1/drivers");
    assert!(!drivers.exists());
    let args = [
        "query",
        "code",
        "--operation",
        "definition",
        "--position",
        "1,25",
        path.to_str().unwrap(),
    ];
    let queries = [(); 2].map(|()| {
        let mut command = root.command(&args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    });
    let lib = uri(&root, "util/src/lib.rs");
    let place = format!(
        r#"[{{"uri":"{lib}","range":{{"start":{{"line":0,"character":7}},"end":{{"line":0,"character":12}}}}}}]"#
    );
    let mut errors = String::new();
    for query in queries {
        let output = query.wait_with_output().unwrap();
        errors.push_str(&String::from_utf8(output.stderr).unwrap());
        assert_eq!(output.status.code(), Some(0), "{errors}");
        let agent = Json::parse(String::from_utf8(output.stdout).unwrap().trim_end());
        assert_eq!(agent.get("result"), &Json::parse(&place));
    }
    assert!(errors.starts_with("Building the fact collector of Rust 1."), "{errors}");
    let check = || summary(&root.sr(&["check", "-p", "util"]));
    assert_eq!(check(), "profile=dev · 0 compiled, 1 reused\n");
    fs::remove_dir_all(drivers).unwrap();
    assert_eq!(check(), "profile=dev · 0 compiled, 1 reused\n");
}

/// Contract: the facts of a package come from the compiler of its lock domain. A compiler before Rust 1.100 gives none,
/// and the answer names it. Catches an answer about the compiler of the project. Oracle: the release of the old compiler.
#[test]
fn a_package_of_an_old_compiler_names_it() {
    let (release, old) = super::old_rustc();
    let root = Scratch::new("lsp-two-compilers");
    root.collects();
    let domain = format!("\n[domains.gen]\nmembers = [\"gen\"]\ntoolchain = \"{release}\"\n");
    root.root(&["util", "gen"], &domain);
    root.write("gen/subrosa.toml", "[package]\nname = \"gen\"\nedition = \"2021\"\n");
    root.write("gen/src/main.rs", "fn main() {}\n");
    let key = format!("toolchains.{release}={old}");
    let sr = |args: &[&str]| root.sr(&[&["--set", &key][..], args].concat());
    assert_eq!(sr(&["check"]).status.code(), Some(0));
    let output = sr(&[
        "query",
        "code",
        "--operation",
        "hover",
        "--position",
        "1,4",
        "gen/src/main.rs",
    ]);
    let answer = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    let reason = format!("compiler facts need rustc 1.100 or later, and this package uses {release}");
    assert!(output.status.code() == Some(1) && answer.contains(&reason), "{answer}");
}

/// Contract: an answer of `sr query code` names the packages and the units that it reads, each unit with its producer,
/// inputs and coverage. A symbol search is complete only when it reads each package of the project and each of their
/// units has its facts, so it then proves that no such item exists.
/// Catches a search that claims complete coverage while a unit has no current result or while a package that no
/// dependency reaches holds the item, and a unit, a producer or inputs that differ from those of `sr query evidence`.
/// Oracle: the crates of the fixture, each with its code and its tests, and the evidence record of a unit.
#[test]
fn a_symbol_search_names_the_units_that_it_lacks() {
    let root = Scratch::new("lsp-coverage");
    let app = fs::read_to_string(root.0.join("app/src/main.rs")).unwrap();
    let main = uri(&root, "app/src/main.rs");
    let save = || {
        let mut server = Server::new(&root);
        server.initialize("utf-16");
        server.saves(&main, &app);
        server.close();
    };
    save();
    let search = || {
        let path = root.0.join("app/src/main.rs");
        let args = ["query", "code", "--operation", "symbols", "--query", "greet"];
        let output = root.sr(&[&args[..], &[path.to_str().unwrap()]].concat());
        assert_eq!(output.status.code(), Some(0));
        Json::parse(String::from_utf8(output.stdout).unwrap().trim_end())
    };
    // The crate, the coverage and what is missing of each unit.
    let units = |answer: &Json| {
        let unit = |unit: &Json| {
            let [krate, coverage] = ["crate", "coverage"].map(|key| unit.get(key).text());
            format!("{krate} {coverage} {:?}", unit.get("missing"))
        };
        let mut units: Vec<_> = answer.get("units").items().iter().map(unit).collect();
        units.sort();
        units
    };
    let known = search();
    assert_eq!(known.get("coverage").text(), "complete");
    let [app_known, util] = ["app complete Null", "util complete Null"];
    assert_eq!(units(&known), [app_known, app_known, util, util]);
    let args = ["--format", "json", "query", "evidence", "--fact", "items", "-p", "util"];
    let evidence = root.sr(&args);
    let evidence = Json::parse(String::from_utf8(evidence.stdout).unwrap().trim_end());
    let unit = (known.get("units").items().iter()).find(|unit| unit.get("unit") == evidence.get("unit"));
    let unit = unit.unwrap();
    assert_eq!(unit.get("producer"), evidence.get("producer").get("action"));
    assert_eq!(unit.get("inputs"), evidence.get("producer").get("inputs"));

    root.root(&["util", "app", "other"], "");
    root.write("other/subrosa.toml", "[package]\nname = \"other\"\n");
    root.write("other/src/lib.rs", "pub fn greeted() {}\n");
    save();
    let narrow = search();
    assert_eq!(narrow.get("result"), known.get("result"));
    assert_eq!(narrow.get("coverage").text(), "partial");
    assert_eq!(narrow.get("packages"), &Json::parse(r#"["app","util"]"#));
    assert_eq!(units(&narrow), [app_known, app_known, util, util]);

    root.write("app/src/main.rs", &format!("{app}\nfn greeting() {{}}\n"));
    let lacking = search();
    assert_eq!(lacking.get("result"), known.get("result"));
    assert_eq!(lacking.get("coverage").text(), "partial");
    let missing = r#"app missing Text("producer")"#;
    assert_eq!(units(&lacking), [missing, missing, util, util]);
}

/// Contract: a check that fails with a source error keeps the facts that type checking gives. Agents and the editor
/// then answer the other names of that crate, and the items of a symbol search are partial. A crate
/// that needs the failed crate has no check, and its decline names that cause. Before the first check, a request
/// declines and asks for a save.
/// A damaged file of these facts gives none, and the next check writes it again.
/// Catches a failed check that keeps no facts, a collector that stops the compiler or writes nothing after an error, a
/// failed result that claims complete items, a decline that asks for a save of a saved file, and a fact of a damaged file.
/// Oracle: the place and signature of each name, counted by hand in the source.
#[test]
fn a_failed_check_keeps_the_facts_of_its_other_names() {
    failed_check_keeps_facts(Scratch::new("lsp-failed"), "\"text\"");
}

/// Contract: as `a_failed_check_keeps_the_facts_of_its_other_names`, when the lints of the project name Clippy, so
/// `clippy-driver` checks each member. A check that fails only on a denied Clippy lint keeps its facts too. Its failure
/// is a published result, which a build replays, and it proves no lint coverage. Catches a failed check of Clippy that
/// keeps no facts, a reader that refuses the published failure, and a lint fact of a compile that stopped.
#[test]
fn a_failed_check_of_clippy_keeps_the_facts_of_its_other_names() {
    let cases = [
        ("lsp-failed-clippy", "", "\"text\""),
        ("lsp-denied-clippy", "needless_return = \"deny\"\n", "return 1;"),
    ];
    for (name, lints, body) in cases {
        let root = Scratch::new(name);
        let manifest = fs::read_to_string(root.0.join("subrosa.toml")).unwrap();
        root.write("subrosa.toml", &format!("{manifest}\n[lints.clippy]\n{lints}"));
        failed_check_keeps_facts(root, body);
    }
}

/// `body` is the statement that fails the check of `util`.
fn failed_check_keeps_facts(root: Scratch, body: &str) {
    let util = "pub struct Point {\n    pub x: u8,\n}\n\npub fn make(x: u8) -> Point {\n    Point { x }\n}\n\n\
                pub fn broken() -> u8 {\n";
    root.write("util/src/lib.rs", &format!("{util}    {body}\n}}\n"));
    root.write("app/src/main.rs", "fn main() {\n    util::make(1);\n}\n");
    root.collects();
    let (lib, main) = (root.0.join("util/src/lib.rs"), root.0.join("app/src/main.rs"));
    let query = |path: &std::path::Path, args: &[&str]| {
        let output = root.sr(&[&["query", "code"][..], args, &[path.to_str().unwrap()]].concat());
        let stderr = String::from_utf8(output.stderr).unwrap();
        (output.status.code(), String::from_utf8(output.stdout).unwrap(), stderr)
    };
    let definition = ["--operation", "definition", "--position"];
    let (code, _, errors) = query(&lib, &[&definition[..], &["5,4"]].concat());
    assert_ne!(code, Some(0));
    assert!(
        errors.contains("SR8302") && errors.contains("no current check result holds this file"),
        "{errors}"
    );
    assert_ne!(root.sr(&["check"]).status.code(), Some(0));
    let evidence = root.sr(&["--format", "json", "query", "evidence", "-p", "util"]);
    let evidence = Json::parse(String::from_utf8(evidence.stdout).unwrap().trim_end());
    let lints = evidence.get("facts").items().iter();
    let coverage: Vec<_> = lints.map(|fact| fact.get("coverage").text()).collect();
    assert_eq!(coverage, ["missing"; 6]);
    let (code, out, _) = query(&lib, &[&definition[..], &["5,4"]].concat());
    assert_eq!(code, Some(0));
    let agent = Json::parse(out.trim_end());
    let place = format!(
        r#"[{{"uri":"{}","range":{{"start":{{"line":0,"character":11}},"end":{{"line":0,"character":16}}}}}}]"#,
        uri(&root, "util/src/lib.rs")
    );
    assert_eq!(agent.get("result"), &Json::parse(&place));
    let (code, out, _) = query(&lib, &["--operation", "hover", "--position", "4,7"]);
    assert_eq!(code, Some(0));
    let hover = Json::parse(out.trim_end());
    assert_eq!(
        hover.get("result").get("contents").get("value").text(),
        "```rust\nutil\n```\n\n```rust\npub fn make(x: u8) -> Point\n```"
    );
    let (code, out, _) = query(&lib, &["--operation", "symbols", "--query", "mak"]);
    assert_eq!(code, Some(0));
    let symbols = Json::parse(out.trim_end());
    assert_eq!(symbols.get("coverage").text(), "partial");
    let [symbol] = symbols.get("result").items() else {
        panic!("{symbols:?}")
    };
    assert_eq!(symbol.get("name").text(), "make");
    let (code, _, errors) = query(&main, &[&definition[..], &["1,10"]].concat());
    assert_ne!(code, Some(0));
    let reason = "a crate that this file needs has errors, so no check covers this file";
    assert!(errors.contains("SR8302") && errors.contains(reason), "{errors}");
    root.damage_facts("util::make");
    let (code, _, errors) = query(&lib, &["--operation", "hover", "--position", "4,7"]);
    assert_ne!(code, Some(0));
    assert!(errors.contains("no current check result holds this file"), "{errors}");
    assert_ne!(root.sr(&["check"]).status.code(), Some(0));
    let (code, out, _) = query(&lib, &["--operation", "hover", "--position", "4,7"]);
    assert_eq!((code, Json::parse(out.trim_end())), (Some(0), hover));
}
