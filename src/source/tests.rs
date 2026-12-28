use std::{fs, path::PathBuf};

use super::{Decoder, Location, Persist, Writer, log};
use crate::{
    digest::Crc32,
    store::Store,
    sys::{
        net::client::{Class, Config, Method, Net},
        rt::{self, Runtime},
    },
};

/// Saved registry locations retain their directory or URL kind and exact text.
/// Catches a directory tag that is rejected or decoded as a URL.
/// Oracle: the tag and counted UTF-8 text in each literal state record.
#[test]
fn saved_registry_locations_keep_their_kind() {
    for (bytes, expected) in [
        (&b"\x00\x08registry"[..], Some(Location::Dir(PathBuf::from("registry")))),
        (&b"\x01\x09https://a"[..], Some(Location::Url("https://a".to_owned()))),
        (&b"\x02\x08registry"[..], None),
    ] {
        if let Some(location) = &expected {
            let mut writer = Writer::into(Vec::new());
            location.encode(&mut writer);
            assert_eq!(writer.finish(), bytes);
        }
        assert_eq!(Location::decode(&mut Decoder::new(bytes)), expected);
    }
}

/// Contract: the index files that wait for a CPU token share the first one that comes. Catches a token for each file:
/// beside a command that holds the machine, each file of an import then waits for its own turn.
/// Oracle: by hand. The test holds each token. A file, then another request, then a second file wait. One token comes
/// free, and both files are read when it gets to the other request.
#[test]
fn index_files_that_wait_share_one_token() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    Runtime::new().unwrap().run(async |context| {
        let tokens = context.tokens();
        let mut held = Vec::new();
        for _ in 0..tokens.count() {
            held.push(tokens.acquire().await.unwrap());
        }
        let (waiting, files) = (Arc::default(), Arc::new(AtomicUsize::new(0)));
        let file = || {
            let files = Arc::clone(&files);
            super::admitted(context, &waiting, move || files.fetch_add(1, Ordering::Relaxed))
        };
        let other = async {
            let _token = tokens.acquire().await.unwrap();
            files.load(Ordering::Relaxed)
        };
        // The first poll of each one queues it, in this order.
        let last = rt::both(file(), async { drop(held.pop()) });
        let (first, (read, (last, ()))) = rt::both(file(), rt::both(other, last)).await;
        assert_eq!((first.unwrap(), last.unwrap(), read), (0, 1, 2));
    });
}

/// A loopback origin that writes the bytes of the answer of the path of each request, or a 404, then closes the
/// connection.
pub(super) fn raw(answers: Vec<(String, Vec<u8>)>) -> u16 {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answers = std::sync::Arc::new(answers);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let answers = std::sync::Arc::clone(&answers);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                drop(reader.read_line(&mut line));
                while !matches!(reader.read_line(&mut String::new()), Ok(0 | 2) | Err(_)) {}
                let path = line.split_whitespace().nth(1).unwrap_or_default();
                let absent = b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let answer = answers.iter().find(|(at, _)| at == path);
                drop(stream.write_all(answer.map_or(&absent[..], |(_, answer)| answer)));
                drop(stream.shutdown(std::net::Shutdown::Write));
                drop(std::io::copy(&mut reader, &mut std::io::sink()));
            });
        }
    });
    port
}

/// A response of status 200 with `body`.
pub(super) fn ok(body: &[u8]) -> Vec<u8> {
    let mut answer = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend_from_slice(body);
    answer
}

/// A gzip member of stored blocks (RFC 1951, Section 3.2.4) that holds `bytes`.
pub(super) fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut member = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let blocks: Vec<&[u8]> = bytes.chunks(65_535).collect();
    for (at, block) in blocks.iter().enumerate() {
        member.push(u8::from(at + 1 == blocks.len()));
        let length = u16::try_from(block.len()).unwrap();
        member.extend(length.to_le_bytes());
        member.extend((!length).to_le_bytes());
        member.extend(*block);
    }
    let mut crc = Crc32::default();
    crc.update(bytes);
    member.extend(crc.value().to_le_bytes());
    member.extend(u32::try_from(bytes.len()).unwrap().to_le_bytes());
    member
}

/// Contract: an index response holds at most 64 MiB, as it arrives and once it inflates. A body of exactly
/// 64 MiB reads, plain or inflated. Catches a bound of one byte less, an inflate that stops at the bound, and a bound
/// that only an exact length meets. Oracle: the bound that `LARGEST` states, and bodies written by hand, which
/// stored blocks of gzip hold.
#[test]
fn an_index_response_holds_at_most_64_mib() {
    let full = vec![b'a'; 64 << 20];
    let over = [&full[..], b"a"].concat();
    let inflated = |body: &[u8]| {
        let member = gzip(body);
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-encoding: gzip\r\nconnection: close\r\n\r\n",
            member.len()
        );
        [head.as_bytes(), &member].concat()
    };
    let port = raw(vec![
        ("/full".to_owned(), ok(&full)),
        ("/over".to_owned(), ok(&over)),
        ("/full.gz".to_owned(), inflated(&full)),
        ("/over.gz".to_owned(), inflated(&over)),
    ]);
    drop((full, over));
    let net = Net::new(Config::default());
    let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
    Runtime::new().unwrap().run(async |_| {
        for path in ["/full", "/full.gz"] {
            let (status, _, body) = super::send(&net, (Method::Get, &url(path), None), Class::Wait, Vec::new())
                .await
                .unwrap();
            assert_eq!((status, body.len()), (200, 64 << 20), "{path}");
        }
        for path in ["/over", "/over.gz"] {
            let refused = super::send(&net, (Method::Get, &url(path), None), Class::Wait, Vec::new())
                .await
                .unwrap_err();
            let message = format!(
                "cannot fetch `{}`: the response holds more than 67108864 bytes",
                url(path)
            );
            assert_eq!((refused.code, refused.message.clone()), ("SR7004", message));
        }
    });
}

/// The verifier key of the logs of `tests/fixtures/log` but `witness/`, from the seed of 32 bytes of 1 (`SOURCE.md`).
const LOG: &str = "example.com/log+9be5d3c6+AYqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";

/// The verifier key of `tests/fixtures/log/witness`, from the seed of 32 bytes of 2.
const WITNESS: &str = "witness.example+749679f8+AYE5dw6ofRdfVqNUZsNMfszLjYqRtO43ol32D1uPybOU";

/// The file `path` of `tests/fixtures/log`.
fn logged(path: &str) -> Vec<u8> {
    fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/log")
            .join(path),
    )
    .unwrap()
}

/// The leaf `leaf` of `tests/fixtures/log/<log>.entries`, with the line of its entry.
fn entry(log: &str, leaf: u64) -> (u64, String) {
    let text = String::from_utf8(logged(&format!("{log}.entries"))).unwrap();
    let line = text.lines().nth(usize::try_from(leaf).unwrap()).unwrap();
    (leaf, line.to_owned())
}

/// Contract: a lookup and a checkpoint hold at most 1 MiB. A lookup of exactly 1 MiB reads. Catches a
/// bound of one byte less, and a checkpoint read past its bound. Oracle: the bound of the checksum log, and bodies of
/// 1 MiB written by hand.
#[test]
fn a_lookup_and_a_checkpoint_hold_at_most_1_mib() {
    let full = "a".repeat(1 << 20);
    let over = format!("{full}a");
    let port = raw(vec![
        ("/log/full".to_owned(), ok(full.as_bytes())),
        ("/log/over".to_owned(), ok(over.as_bytes())),
        ("/log/checkpoint".to_owned(), ok(over.as_bytes())),
    ]);
    let url = format!("http://127.0.0.1:{port}/log");
    let at = log::Log::parse(&format!("{url} {LOG}")).unwrap();
    let net = Net::new(Config::default());
    let larger = |path: &str, what: &str| {
        format!("the checksum log at `{url}/{path}` fails a check: a {what} is larger than 1 MiB")
    };
    Runtime::new().unwrap().run(async |context| {
        let lookup = async |path: &str| {
            let read = log::lookup(context, &net, None, (&at, path), Class::Wait).await;
            read.map_err(|error| error.message.clone())
        };
        assert_eq!(lookup("full").await, Ok(Some(full.clone())));
        assert_eq!(lookup("over").await, Err(larger("over", "lookup")));
        let proved = log::prove(context, &net, None, &at, vec![entry("base", 0)]).await;
        assert_eq!(
            proved.map_err(|error| error.message.clone()),
            Err(larger("checkpoint", "checkpoint"))
        );
    });
}

/// Contract: a proof that lacks a partial tile reads the full tile of its place, because a log
/// can delete a partial tile once the full tile exists. A log with neither tile is SR7004, which names the full tile.
/// Catches a missing partial tile that fails the proof, and an error that names no tile. Oracle: the tile of 6 leaves
/// of `tests/fixtures/log/base`, which starts its full tile, and the tile paths of C2SP tlog-tiles.
#[test]
fn a_proof_reads_the_full_tile_when_the_partial_tile_is_gone() {
    let checkpoint = logged("base/checkpoint");
    let mut full = logged("base/tile/0/000.p/6");
    full.resize(256 * 32, 0);
    let port = raw(vec![
        ("/full/checkpoint".to_owned(), ok(&checkpoint)),
        ("/full/tile/0/000".to_owned(), ok(&full)),
        ("/none/checkpoint".to_owned(), ok(&checkpoint)),
    ]);
    let at = |name: &str| log::Log::parse(&format!("http://127.0.0.1:{port}/{name} {LOG}")).unwrap();
    let net = Net::new(Config::default());
    Runtime::new().unwrap().run(async |context| {
        let prove = async |name: &str| {
            let proved = log::prove(context, &net, None, &at(name), vec![entry("base", 0)]).await;
            proved.map_err(|error| (error.code, error.message.clone()))
        };
        assert_eq!(prove("full").await, Ok(()));
        let absent = format!("cannot fetch `http://127.0.0.1:{port}/none/tile/0/000`: 127.0.0.1:{port} answered 404");
        assert_eq!(prove("none").await, Err(("SR7004", absent)));
    });
}

/// Contract: the store keeps the latest checkpoint of each log under the key of the log. A checkpoint
/// whose tree does not hold the kept tree is a fork, also at the same size. An older checkpoint proves with the kept
/// tree, and the checkpoint of another log changes nothing. Catches two logs that share one kept checkpoint, a fork
/// reported as an absent entry, and an older checkpoint that takes the place of the kept tree. Oracle: `base`,
/// `fork6`, and `fork` of `tests/fixtures/log`, three histories of one log, and `witness`, the log of another key.
#[test]
fn each_log_keeps_one_history_of_checkpoints() {
    let tile = |log: &str, width: u8| logged(&format!("{log}/tile/0/000.p/{width}"));
    let mut answers = Vec::new();
    for (log, width) in [("base", 6), ("fork6", 6), ("fork", 7), ("witness", 6)] {
        answers.push((format!("/{log}/checkpoint"), ok(&logged(&format!("{log}/checkpoint")))));
        answers.push((format!("/{log}/tile/0/000.p/{width}"), ok(&tile(log, width))));
    }
    // A stale copy of the log: the checkpoint of `base` beside the tile of `fork`.
    answers.push(("/stale/checkpoint".to_owned(), ok(&logged("base/checkpoint"))));
    answers.push(("/stale/tile/0/000.p/7".to_owned(), ok(&tile("fork", 7))));
    answers.push(("/fork6/tile/0/000.p/7".to_owned(), ok(&tile("fork", 7))));
    let port = raw(answers);
    let url = |log: &str| format!("http://127.0.0.1:{port}/{log}");
    let at = |log: &str| {
        let key = if log == "witness" { WITNESS } else { LOG };
        log::Log::parse(&format!("{} {key}", url(log))).unwrap()
    };
    let forked = |log: &str, large: u64, small: u64| {
        let url = url(log);
        format!(
            "the checksum log at `{url}` forked: its tree of {large} entries does not hold its tree of {small} entries"
        )
    };
    let dir = crate::scratch::Scratch::new("source-history").unwrap();
    drop(fs::remove_dir_all(&dir));
    let (one, two) = (Store::new(dir.join("one")), Store::new(dir.join("two")));
    let net = Net::new(Config::default());
    Runtime::new().unwrap().run(async |context| {
        let prove = async |store: &Store, log: &str, entry: (u64, String)| {
            let proved = log::prove(context, &net, Some(store), &at(log), vec![entry]).await;
            proved.map_err(|error| error.message.clone())
        };
        // Two cold verifiers see conflicting signed trees. Only the first accepted history can survive.
        let shared = Store::new(dir.join("shared"));
        let (base, other) = crate::sys::rt::both(
            prove(&shared, "base", entry("base", 1)),
            prove(&shared, "fork6", entry("fork6", 2)),
        )
        .await;
        match (base, other) {
            (Ok(()), other) => assert_eq!(other, Err(forked("fork6", 6, 6))),
            (base, Ok(())) => assert_eq!(base, Err(forked("base", 6, 6))),
            rejected => panic!("neither signed history was accepted: {rejected:?}"),
        }
        assert_eq!(prove(&one, "base", entry("base", 1)).await, Ok(()));
        assert_eq!(prove(&one, "fork6", entry("base", 2)).await, Err(forked("fork6", 6, 6)));
        assert_eq!(prove(&one, "witness", entry("base", 1)).await, Ok(()));
        assert_eq!(prove(&one, "fork", entry("fork", 6)).await, Err(forked("fork", 7, 6)));
        let both = crate::sys::rt::both(
            prove(&two, "fork", entry("fork", 6)),
            prove(&two, "fork6", entry("fork6", 1)),
        )
        .await;
        assert_eq!(both, (Ok(()), Ok(())));
        let key = format!("checkpoint {}", at("fork").key);
        assert_eq!(two.checkpoint(&key, 1 << 20).unwrap(), Some(logged("fork/checkpoint")));
        assert_eq!(prove(&two, "stale", entry("base", 2)).await, Err(forked("stale", 7, 6)));
        let name = crate::digest::B3::of(key.as_bytes()).hex();
        fs::write(
            two.root().join("logs-v1").join(name.digits(32)),
            b"incomplete checkpoint",
        )
        .unwrap();
        let result = log::prove(context, &net, Some(&two), &at("fork"), vec![entry("fork", 6)]).await;
        assert_eq!(result.unwrap_err().code, "SR7006");
    });
}
