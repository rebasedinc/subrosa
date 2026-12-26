//! JSON error offsets must lie within the input. Each string must match an independent RFC 8259 decoder.
//! A second parse must preserve the document's events. The target also parses credential provider messages.

#![no_main]

use subrosa::format::{
    credential,
    json::{Event, Reader, Writer},
};

fn run(data: &[u8]) {
    let _ = (credential::hello(data), credential::response(data));
    let mut input = data;
    if let Ok(Some(body)) = subrosa::format::json::frame(&mut input, data.len()) {
        assert!(data[..data.len() - input.len()].ends_with(&body));
        assert!(input.len() < data.len());
    }
    let Some(events) = read(data) else { return };
    for event in &events {
        if let Event::Key(text) | Event::Str(text) = event {
            assert_eq!(text.decode(), rfc8259_decode(text.raw()), "decoding {:?}", text.raw());
        }
    }
    let rewritten = write(&events);
    let again = read(rewritten.as_bytes()).expect("the writer's output must parse");
    assert_eq!(render(&events), render(&again), "round trip changed the document");
}

fn read(data: &[u8]) -> Option<Vec<Event<'_>>> {
    let mut reader = match Reader::new(data) {
        Ok(reader) => reader,
        Err(error) => {
            assert!(error.offset() <= data.len(), "{error:?} is outside the input");
            return None;
        }
    };
    let mut events = Vec::new();
    loop {
        match reader.next_event() {
            Ok(Some(event)) => events.push(event),
            Ok(None) => return Some(events),
            Err(error) => {
                assert!(error.offset() <= data.len(), "{error:?} is outside the input");
                return None;
            }
        }
    }
}

/// Decodes string escapes independently under RFC 8259 section 7.
/// The writer omits `\/` and uses `\u` only for control characters, so a round trip misses some decoding errors.
fn rfc8259_decode(raw: &str) -> String {
    let mut out = String::new();
    let mut units: Vec<u16> = Vec::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            push_units(&mut units, &mut out);
            out.push(c);
            continue;
        }
        let escape = chars.next().expect("the reader accepted a string ending in `\\`");
        if escape == 'u' {
            let hex: String = chars.by_ref().take(4).collect();
            assert!(
                hex.len() == 4 && hex.chars().all(|digit| digit.is_ascii_hexdigit()),
                "the reader accepted `\\u{hex}`"
            );
            units.push(u16::from_str_radix(&hex, 16).expect("four hex digits"));
            continue;
        }
        push_units(&mut units, &mut out);
        out.push(match escape {
            '"' => '"',
            '\\' => '\\',
            '/' => '/',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            other => panic!("the reader accepted the escape `\\{other}`"),
        });
    }
    push_units(&mut units, &mut out);
    out
}

fn push_units(units: &mut Vec<u16>, out: &mut String) {
    for decoded in char::decode_utf16(units.drain(..)) {
        out.push(decoded.expect("the reader accepted a lone surrogate"));
    }
}

fn write(events: &[Event<'_>]) -> String {
    let mut writer = Writer::new();
    for event in events {
        match *event {
            Event::ObjectStart => writer.object_start(),
            Event::ObjectEnd => writer.object_end(),
            Event::ArrayStart => writer.array_start(),
            Event::ArrayEnd => writer.array_end(),
            Event::Key(key) => writer.key(&key.decode()),
            Event::Str(text) => writer.string(&text.decode()),
            Event::Number(number) => writer.number(number),
            Event::Bool(value) => writer.bool(value),
            Event::Null => writer.null(),
        }
    }
    writer.finish()
}

/// Events compared by decoded value, not by escape spelling.
fn render(events: &[Event<'_>]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            Event::Key(key) => format!("key {}", key.decode()),
            Event::Str(text) => format!("str {}", text.decode()),
            other => format!("{other:?}"),
        })
        .collect()
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
