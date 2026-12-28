//! Writing an accepted trace record in the tracer's format must preserve every event when the reader parses it again.

#![no_main]

use std::net::SocketAddr;

use subrosa::format::trace::{self, Contact, Event, FileQuery, Joined, Made, Record, Start, parse};

fn run(data: &[u8]) {
    let backend = std::path::Path::new("/backend");
    let _ = trace::loader::dyld(data, backend, 1);
    let _ = trace::loader::glibc(data, backend, 1);
    let Some(record) = parse(data) else {
        return;
    };
    let written = write(&record);
    assert_eq!(
        parse(&written).as_ref(),
        Some(&record),
        "{data:?} writes as {written:?}"
    );
}

/// `record` in the form of the tracer: its header, then a frame for each event. An event is a tag byte, then each field
/// with a NUL byte after it, or the fixed fields of a socket event, each number little-endian. The patterns name each
/// field, so that a new field of the format does not compile until this function writes it.
fn write(record: &Record<'_>) -> Vec<u8> {
    let Record {
        program,
        events: read,
        process,
        missed,
        unverified,
        refusal,
        unsampled,
        clock,
        entropy,
        environ,
        loaded,
        unattributed,
        place,
    } = record;
    let text = |tag: u8, fields: &[&[u8]]| {
        let mut event = vec![tag];
        for field in fields {
            event.extend_from_slice(field);
            event.push(0);
        }
        event
    };
    let mut events = vec![text(b'H', &[b"0", program])];
    if let Some((query, path)) = refusal {
        let FileQuery {
            api,
            class,
            status,
            capacity,
            flags,
        } = query;
        let mut event = vec![b'g', *api as u8];
        event.extend(
            [class, status, capacity, flags]
                .into_iter()
                .flat_map(|word| word.to_le_bytes()),
        );
        event.extend_from_slice(path);
        event.push(0);
        events.push(event);
    }
    for each in read {
        events.push(match each {
            Event::Read(None, path) => text(b'R', &[path]),
            Event::Mapped(path) => text(b'i', &[path]),
            Event::Listed(None, path) => text(b'L', &[path]),
            Event::Read(Some(held), path) | Event::Listed(Some(held), path) | Event::Updated(held, path) => [
                match each {
                    Event::Read(..) => &b"o"[..],
                    Event::Listed(..) => b"l",
                    _ => b"u",
                },
                &held.index.to_le_bytes(),
                &held.size.to_le_bytes(),
                &held.changed.to_le_bytes(),
                &held.at.to_le_bytes(),
                path,
                b"\0",
            ]
            .concat(),
            Event::Examined(path) => text(b'S', &[path]),
            Event::Metadata(call, validation, later, value, path) => {
                let operation = *call as u8 | if *later { trace::LATER } else { 0 };
                let wide = u32::try_from(value.len()).unwrap().to_le_bytes();
                let len = match call {
                    trace::Call::Directory64 | trace::Call::Named64 => &wide[..],
                    _ => &wide[..1],
                };
                [&[*validation as u8, operation][..], len, value, path, b"\0"].concat()
            }
            Event::Projected {
                volume,
                id,
                changed,
                path,
            } => [
                &b"r"[..],
                &volume.to_le_bytes(),
                id,
                &changed.to_le_bytes(),
                path.as_bytes(),
                b"\0",
            ]
            .concat(),
            Event::Absent(path) => text(b'A', &[path]),
            Event::Denied(path) => text(b'D', &[path]),
            Event::Refused(path) => text(b'U', &[path]),
            Event::Written(path, made) => {
                let tag = match made {
                    None => b'W',
                    Some(Made::Directory) => b'w',
                    Some(Made::Link) => b'y',
                };
                text(tag, &[path])
            }
            Event::RefusedWrite(path) => text(b'V', &[path]),
            Event::Linked(path) => text(b'K', &[path]),
            Event::Variable(name, late) => text(if *late { b'e' } else { b'E' }, &[name]),
            Event::Socket(address) => text(b'N', &[address]),
            Event::Opened(socket) => [&b"I"[..], &socket.to_le_bytes()].concat(),
            Event::Listened(socket) => [&b"Y"[..], &socket.to_le_bytes()].concat(),
            Event::Joined(Joined {
                contact,
                socket,
                time,
                local,
                remote,
            }) => {
                let tag = match contact {
                    Contact::Connect => b"J",
                    Contact::Accept => b"T",
                    Contact::Bind => b"n",
                    Contact::Send => b"s",
                    Contact::Receive => b"t",
                };
                let (local, remote) = (address(local), address(remote));
                [&tag[..], &socket.to_le_bytes(), &time.to_le_bytes(), &local, &remote].concat()
            }
            Event::Closed(socket, time) => [&b"B"[..], &socket.to_le_bytes(), &time.to_le_bytes()].concat(),
            Event::Peer(process, start) => [&b"M"[..], &process.to_le_bytes(), &start.to_le_bytes()].concat(),
            Event::Searched(name) => text(b'Q', &[name]),
            Event::Start(Start {
                token,
                dir,
                program,
                args,
                interpreter,
                replaced,
            }) => {
                let count = args.len().to_string();
                let mut fields = vec![*token, dir, program, count.as_bytes()];
                fields.extend(args);
                fields.extend(interpreter);
                text(if *replaced { b'X' } else { b'P' }, &fields)
            }
            Event::Failed(token) => text(b'F', &[token]),
            Event::Took(name) => text(b'C', &[name]),
            Event::Foreign(prefix) => text(b'G', &[prefix]),
            Event::Observed(prefix) => text(b'O', &[prefix]),
            Event::MetadataLibrary(path) => text(b'j', &[path]),
            Event::End => text(b'Z', &[]),
        });
    }
    let frames: Vec<u8> = (events.iter())
        .flat_map(|event| trace::frame(event).expect("each event of a record fits a frame"))
        .collect();
    let flags = [
        (missed, trace::GAP),
        (unverified, trace::UNVERIFIED),
        (unsampled, trace::UNSAMPLED),
        (clock, trace::CLOCK),
        (entropy, trace::ENTROPY),
        (environ, trace::ENVIRON),
        (loaded, trace::LOADED),
        (unattributed, trace::UNATTRIBUTED),
        (place, trace::PLACE),
    ]
    .into_iter()
    .filter(|&(&set, _)| set)
    .fold(0, |flags, (_, flag)| flags | flag);
    let header = trace::header(trace::HEADER + frames.len(), flags, *process);
    [&header[..], &frames].concat()
}

/// `address` in the form of a socket event: its family, its port, its IP address in the order of the network, and the
/// scope of family 6.
fn address(address: &SocketAddr) -> Vec<u8> {
    let port = address.port().to_le_bytes();
    match address {
        SocketAddr::V4(v4) => [&[4][..], &port, &v4.ip().octets()].concat(),
        SocketAddr::V6(v6) => [&[6][..], &port, &v6.ip().octets(), &v6.scope_id().to_le_bytes()].concat(),
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
