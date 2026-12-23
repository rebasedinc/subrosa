//! JSON-RPC envelopes. Keep only the parameters of a pending call. IDs are signed 32-bit integers or strings.

use super::text::Encoding;
use crate::{
    format::{
        json::{self, Event, Reader, Writer},
        percent_decoded, percent_encoded,
    },
    sys::fs::normal,
};
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

pub(super) fn fields<'a, const N: usize>(reader: &mut Reader<'a>, names: [&str; N]) -> Option<[Option<&'a str>; N]> {
    let mut values = [None; N];
    while let Some(key) = reader.next_key()? {
        let start = reader.offset();
        reader.skip_value().ok()?;
        if let Some(i) = names.iter().position(|&name| name == key) {
            let raw = reader
                .input()
                .get(start..reader.offset())?
                .trim_ascii()
                .strip_prefix(':')?
                .trim_ascii();
            if values[i].replace(raw).is_some() {
                return None;
            }
        }
    }
    Some(values)
}

pub(super) fn object<'a, const N: usize>(value: &'a str, names: [&str; N]) -> Option<[Option<&'a str>; N]> {
    let mut reader = json::object(value.as_bytes())?;
    let fields = fields(&mut reader, names)?;
    reader.next_event().ok()?.is_none().then_some(fields)
}

pub(super) fn string(value: &str) -> Option<Cow<'_, str>> {
    Reader::new(value.as_bytes()).ok()?.next_string()
}

#[derive(Clone, Eq, PartialEq)]
pub(super) enum Id {
    Integer(i32),
    Text(String),
}

impl Id {
    fn parse(text: &str) -> Option<Self> {
        if text.len() > 4096 {
            return None;
        }
        if let Ok(n) = text.parse() {
            Some(Self::Integer(n))
        } else {
            Some(Self::Text(string(text)?.into_owned()))
        }
    }
}

pub(super) struct Call {
    pub(super) deadline: std::time::Instant,
    pub(super) method: String,
    pub(super) params: String,
    pub(super) id: Option<Id>,
}

impl Call {
    pub(super) fn read(bytes: &[u8]) -> Result<Self, Fault> {
        let now = std::time::Instant::now();
        let mut reader = Reader::new(bytes).map_err(|_| Fault::PARSE)?;
        reader.skip_value().map_err(|_| Fault::PARSE)?;
        if reader.next_event().is_err() {
            return Err(Fault::PARSE);
        }
        let [rpc, method, id, params, result, error] =
            object(reader.input(), ["jsonrpc", "method", "id", "params", "result", "error"]).ok_or(Fault::REQUEST)?;
        if rpc.and_then(string).as_deref() != Some("2.0") {
            return Err(Fault::REQUEST);
        }
        // The reply of the client to a request of the server has an ID, a result or an error, and no method. The
        // server reads none of its content, so the reply goes the way of an unknown notification.
        if matches!((method, id, result.or(error)), (None, Some(_), Some(_))) {
            return Ok(Self {
                deadline: now + super::LIMIT,
                method: String::new(),
                params: "null".to_owned(),
                id: None,
            });
        }
        let method = method
            .and_then(string)
            .filter(|name| name.len() <= 256)
            .ok_or(Fault::REQUEST)?;
        let id = match id {
            Some(value) => Some(Id::parse(value).ok_or(Fault::REQUEST)?),
            None => None,
        };
        // A rename waits for the compiler check of its edit.
        let limit = match &*method {
            "textDocument/rename" => crate::sys::rt::coordinator::LIMIT,
            _ => super::LIMIT,
        };
        Ok(Self {
            deadline: now + limit,
            method: method.into_owned(),
            params: params.unwrap_or("null").to_owned(),
            id,
        })
    }

    pub(super) fn canceled(&self) -> Option<Id> {
        let [id] = object(&self.params, ["id"])?;
        Id::parse(id?)
    }

    /// The document of the parameters, or the item of a call hierarchy, which has the URI of its document.
    pub(super) fn document(&self) -> Option<&str> {
        let [document, item] = object(&self.params, ["textDocument", "item"])?;
        document.or(item)
    }

    pub(super) fn uri(&self) -> Option<Cow<'_, str>> {
        string(object(self.document()?, ["uri"])?[0]?)
    }

    /// The URI of a saved file: the document of a save, or the first file of a change that the client watched.
    pub(super) fn saved(&self) -> Option<Cow<'_, str>> {
        if self.method != "workspace/didChangeWatchedFiles" {
            return self.uri();
        }
        let mut reader = Reader::new(object(&self.params, ["changes"])?[0]?.as_bytes()).ok()?;
        for start in [Event::ArrayStart, Event::ObjectStart] {
            (reader.next_event().ok()?? == start).then_some(())?;
        }
        string(fields(&mut reader, ["uri"])?[0]?)
    }

    /// The raw value of the client capability at `path` in the parameters of `initialize`.
    pub(super) fn capability(&self, path: &[&str]) -> Option<&str> {
        let mut value = object(&self.params, ["capabilities"])?[0]?;
        for name in path {
            value = object(value, [*name])?[0]?;
        }
        Some(value).filter(|value| *value != "null")
    }

    /// The pull of the syntax diagnostics of the document `uri` that the server makes for a client that does not pull.
    pub(super) fn diagnostic(uri: &str) -> Self {
        let mut params = Writer::new();
        params.object_start();
        params.key("textDocument");
        params.object_start();
        params.key("uri");
        params.string(uri);
        params.object_end();
        params.object_end();
        Self {
            deadline: std::time::Instant::now() + super::LIMIT,
            method: "textDocument/diagnostic".to_owned(),
            params: params.finish(),
            id: None,
        }
    }

    pub(super) fn encoding(&self) -> Option<Encoding> {
        let caps = object(&self.params, ["capabilities"])?[0]?;
        let Some(general) = object(caps, ["general"])?[0] else {
            return Some(Encoding::Utf16);
        };
        let Some(list) = object(general, ["positionEncodings"])?[0] else {
            return Some(Encoding::Utf16);
        };
        let mut reader = Reader::new(list.as_bytes()).ok()?;
        if reader.next_event().ok()?? != Event::ArrayStart {
            return None;
        }
        let mut selected = None;
        for _ in 0..64 {
            match reader.next_event().ok()?? {
                Event::Str(name) if selected.is_none() && name.is("utf-8") => selected = Some(Encoding::Utf8),
                Event::Str(name) if selected.is_none() && name.is("utf-16") => selected = Some(Encoding::Utf16),
                Event::Str(_) => {}
                Event::ArrayEnd => return Some(selected.unwrap_or_default()),
                _ => return None,
            }
        }
        None
    }
}

/// Only absolute local file URIs refer to Rust source.
pub(super) fn path(uri: &str) -> Option<PathBuf> {
    file(uri).filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
}

/// The absolute local file of a URI. Decode each percent sequence exactly once.
pub(super) fn file(uri: &str) -> Option<PathBuf> {
    if uri.len() > 12288 || uri.contains(['?', '#']) {
        return None;
    }
    let raw = uri.strip_prefix("file://")?;
    let raw = raw.strip_prefix("localhost").unwrap_or(raw);
    if !raw.starts_with('/') || raw.starts_with("//") {
        return None;
    }
    let decoded = String::from_utf8(percent_decoded(raw)?).ok()?;
    let name = if cfg!(windows) {
        decoded.strip_prefix('/')?
    } else {
        &decoded
    };
    if name.contains('\0') || name.starts_with("//") || cfg!(windows) && name.starts_with('\\') {
        return None;
    }
    Some(normal(Path::new(name))).filter(|path| path.is_absolute())
}

/// The file URI of an absolute path. Each name is one RFC 3986 segment. A drive keeps its colon, as editors write it.
pub(super) fn uri(path: &Path) -> Option<String> {
    let mut out = "file://".to_owned();
    for part in path.components() {
        let name = part.as_os_str().to_str()?;
        let name = match part {
            Component::RootDir => continue,
            Component::Normal(_) => percent_encoded(name, false),
            Component::Prefix(_) => name.to_owned(),
            Component::CurDir | Component::ParentDir => return None,
        };
        out.push('/');
        out.push_str(&name);
    }
    Some(out)
}

pub(super) struct Fault(pub(super) i32, pub(super) Cow<'static, str>);

impl Fault {
    pub(super) const PARSE: Self = Self(-32700, Cow::Borrowed("Parse error"));
    pub(super) const REQUEST: Self = Self(-32600, Cow::Borrowed("Invalid Request"));
    pub(super) const PARAMS: Self = Self(-32602, Cow::Borrowed("Invalid params"));
    pub(super) const CANCELED: Self = Self(-32800, Cow::Borrowed("Request cancelled"));
    pub(super) const STALE: Self = Self(-32801, Cow::Borrowed("Content modified"));
    pub(super) fn failed(reason: impl Into<String>) -> Self {
        Self(-32803, Cow::Owned(reason.into()))
    }
}

/// A message that the server starts. The client sends no reply.
pub(super) fn notification(method: &str, params: impl FnOnce(&mut Writer)) -> String {
    started(None, method, params)
}

/// A request that the server starts, with the ID `id`. The server reads no reply.
pub(super) fn request(id: &str, method: &str, params: impl FnOnce(&mut Writer)) -> String {
    started(Some(id), method, params)
}

fn started(id: Option<&str>, method: &str, params: impl FnOnce(&mut Writer)) -> String {
    let mut out = Writer::new();
    out.object_start();
    out.key("jsonrpc");
    out.string("2.0");
    if let Some(id) = id {
        out.key("id");
        out.string(id);
    }
    out.key("method");
    out.string(method);
    out.key("params");
    out.object_start();
    params(&mut out);
    out.object_end();
    out.object_end();
    out.finish()
}

pub(super) fn response(id: Option<&Id>, result: Result<String, Fault>) -> String {
    let mut out = Writer::new();
    out.object_start();
    out.key("jsonrpc");
    out.string("2.0");
    out.key("id");
    match id {
        Some(Id::Integer(n)) => out.i64(i64::from(*n)),
        Some(Id::Text(s)) => out.string(s),
        None => out.null(),
    }
    match result {
        Ok(text) => {
            out.key("result");
            out.raw(&text);
        }
        Err(Fault(code, reason)) => {
            out.key("error");
            out.object_start();
            out.key("code");
            out.i64(i64::from(code));
            out.key("message");
            out.string(&reason);
            out.object_end();
        }
    }
    out.object_end();
    out.finish()
}
