use std::{fs, path::Path};

use super::{Error, Event, Reader, Writer};
use crate::digest::Sha256;

/// Text events from `archive`, read in `size`-byte chunks. Entries use `kind mode size path target`. Bodies use the
/// first 16 hexadecimal SHA-256 digits.
fn events(archive: &[u8], size: usize) -> Result<Vec<String>, Error> {
    let (mut reader, mut events, mut body) = (Reader::default(), Vec::new(), None::<Vec<u8>>);
    let flush = |events: &mut Vec<String>, body: &mut Option<Vec<u8>>| {
        if let Some(bytes) = body.take() {
            events.push(Sha256::of(&bytes).hex().digits(16).to_owned());
        }
    };
    for piece in archive.chunks(size) {
        reader.read(piece, &mut |event| match event {
            Event::Entry(entry) => {
                flush(&mut events, &mut body);
                events.push(format!(
                    "{:?} {:o} {} {} {}",
                    entry.kind,
                    entry.mode,
                    entry.size,
                    String::from_utf8_lossy(entry.path),
                    String::from_utf8_lossy(entry.target)
                ));
                body = (entry.size > 0).then(Vec::new);
            }
            Event::Data(bytes) => body.get_or_insert_with(Vec::new).extend_from_slice(bytes),
            Event::End => {
                flush(&mut events, &mut body);
                events.push("end".to_owned());
            }
        })?;
    }
    reader.finish()?;
    flush(&mut events, &mut body);
    Ok(events)
}

/// Contract (POSIX.1-2001 pax/ustar and GNU tar): entries retain kind, permissions, size, path, and link target,
/// followed by their bodies. Reads whole inputs and chunks of 1 or 100 bytes. A path longer than 100 bytes comes from
/// a pax `path` record, a GNU `L` entry, or the ustar prefix field. Catches split headers, long names, or bodies,
/// padding treated as data, and GNU fields treated as path prefixes. Also catches lost link targets and bodies
/// assigned to other entries. Oracle: `tar -tvf` and `tar -xf` of bsdtar 3.5.3 on the same archives
/// (`tests/fixtures/tar/SOURCE.md`), and Cargo, which wrote the archive of cfg-if.
#[test]
fn each_format_reads_to_its_entries_and_bodies() {
    let long = format!("d/long/{}.txt", "n".repeat(120));
    let d = vec![
        "Directory 755 0 d/ ".to_owned(),
        "File 755 6 d/hard ".to_owned(),
        "5891b5b522d5df08".to_owned(),
        "Directory 755 0 d/long/ ".to_owned(),
        "Symlink 755 0 d/link a.txt".to_owned(),
        "Hardlink 755 0 d/a.txt d/hard".to_owned(),
        format!("File 644 10 {long} "),
        "9c4ff28bbad38da2".to_owned(),
        "end".to_owned(),
    ];
    let prefix = "p".repeat(90);
    let ustar = vec![
        format!("Directory 755 0 {prefix}/ "),
        format!("File 644 1 {prefix}/{}.rs ", "q".repeat(30)),
        "2d711642b726b044".to_owned(),
        "end".to_owned(),
    ];
    let files = [
        (".cargo_vcs_info.json", 94, "65840ba044457862"),
        (".github/dependabot.yml", 284, "828e3ecefdc555a5"),
        (".github/workflows/main.yaml", 1186, "6612a51b1f1479ea"),
        (".github/workflows/publish.yaml", 620, "1417805078704eec"),
        (".gitignore", 18, "f9b1ca6ae27d1c18"),
        ("CHANGELOG.md", 1140, "08ba7340057565b3"),
        ("Cargo.lock", 556, "26922b9384045e5a"),
        ("Cargo.toml", 1239, "281d508beb1fe392"),
        ("Cargo.toml.orig", 580, "5a17ee17da78f517"),
        ("LICENSE-APACHE", 10847, "a60eea8175145316"),
        ("LICENSE-MIT", 1057, "378f5840b258e277"),
        ("README.md", 1436, "cd565d563a2c70d1"),
        ("src/lib.rs", 6368, "c09723e0890d1581"),
        ("tests/xcrate.rs", 296, "bcec148e69db81b1"),
    ];
    let mut crate_events = Vec::new();
    for (path, size, digest) in files {
        crate_events.push(format!("File 644 {size} cfg-if-1.0.4/{path} "));
        crate_events.push(digest.to_owned());
    }
    crate_events.push("end".to_owned());
    let cases: [(&[u8], &[String]); 4] = [
        (include_bytes!("../../../tests/fixtures/tar/pax.tar"), &d),
        (include_bytes!("../../../tests/fixtures/tar/gnu.tar"), &d),
        (include_bytes!("../../../tests/fixtures/tar/ustar.tar"), &ustar),
        (
            include_bytes!("../../../tests/fixtures/tar/cfg-if-1.0.4.tar"),
            &crate_events,
        ),
    ];
    for (archive, expected) in cases {
        for size in [1, 100, archive.len()] {
            assert_eq!(&events(archive, size).unwrap(), expected, "pieces of {size}");
        }
    }
}

/// A ustar header for `path` and `kind`, with raw size field `size`. POSIX checksums sum header bytes with spaces in
/// the checksum field. The field contains six octal digits, NUL, and a space.
fn header(path: &[u8], kind: u8, size: &[u8]) -> Vec<u8> {
    let mut block = vec![0; 512];
    block[..path.len()].copy_from_slice(path);
    block[100..107].copy_from_slice(b"0000644");
    block[124..124 + size.len()].copy_from_slice(size);
    block[156] = kind;
    block[257..265].copy_from_slice(b"ustar\x0000");
    block[148..156].fill(b' ');
    let sum: u32 = block.iter().map(|&byte| u32::from(byte)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    block
}

/// `bytes` padded with zeros to a whole block.
fn padded(bytes: &[u8]) -> Vec<u8> {
    let mut block = bytes.to_vec();
    block.resize(bytes.len().div_ceil(512) * 512, 0);
    block
}

/// Contract (POSIX.1-2001 and GNU base-256 numbers): the reader rejects wrong checksums, nonnumeric sizes, devices,
/// FIFOs, nonzero trailing bytes, entries after one zero block, malformed pax records, extended headers above 1 MiB,
/// and truncated entries, and keeps its error for its finish. It reads an extended header of 1 MiB, an archive that
/// ends at a header, pax `size` and `linkpath`, a GNU `K` target, base-256 sizes, GNU headers with no prefix, and
/// signed-byte checksums. A pax global header and a GNU volume label give no entry and no byte of a file. Catches
/// omitted checks, reads beyond pax sizes, lost pax or GNU targets, base-256 sizes read as octal, GNU timestamps read
/// as paths, and a finish that names another rule after a failure. Oracle: each archive by hand from POSIX.1-2001 and
/// GNU tar, and bsdtar 3.5.3, which extracts the archive with global headers to `a` of `abc` and `b` of `d`.
#[test]
fn each_broken_archive_fails_with_its_rule() {
    let end = [0; 1024];
    let file = [header(b"a", b'0', b"00000000003\0"), padded(b"abc"), end.to_vec()].concat();
    assert_eq!(
        events(&file, 512).unwrap()[..2],
        ["File 644 3 a ".to_owned(), "ba7816bf8f01cfea".to_owned()]
    );
    let mut wrong = file.clone();
    wrong[0] = b'b';
    let rule = "a header checksum does not match the header";
    let (mut reader, failed) = (Reader::default(), Err(Error { rule }));
    assert_eq!(reader.read(&wrong, &mut |_| {}), failed);
    assert_eq!((reader.read(&end, &mut |_| {}), reader.finish()), (failed, failed));
    let broken = |rule| Err(Error { rule });
    let cases: [(Vec<u8>, &str); 7] = [
        (
            [header(b"a", b'0', b"0000000000x\0"), end.to_vec()].concat(),
            "a header size is not a number",
        ),
        (
            [header(b"tty", b'3', b"0\0"), end.to_vec()].concat(),
            "an entry is a device, a FIFO, or of an unknown type",
        ),
        (
            [&file[..], b"x"].concat(),
            "bytes other than zeros follow the end of the archive",
        ),
        (
            [vec![0; 512], header(b"a", b'0', b"0\0")].concat(),
            "an entry follows a single zero block",
        ),
        (
            [header(b"././@PaxHeader", b'x', b"00000000007\0"), padded(b"7 path\n")].concat(),
            "a pax record is not `<length> <key>=<value>`",
        ),
        (
            [header(b"././@LongLink", b'L', b"00004000001\0")].concat(),
            "an extended header is larger than 1 MiB",
        ),
        (file[..512 + 2].to_vec(), "the archive ends inside an entry"),
    ];
    for (archive, rule) in cases {
        assert_eq!(events(&archive, 512), broken(rule), "{rule}");
    }
    // A GNU long name of 1 MiB, the bound. The archive ends at the header after it, with no zero blocks.
    let mut name = b"long".to_vec();
    name.resize(1 << 20, 0);
    let bound = [
        header(b"././@LongLink", b'L', b"00004000000\0"),
        name,
        header(b"a", b'0', b"0\0"),
    ]
    .concat();
    assert_eq!(events(&bound, 512), Ok(vec!["File 644 0 long ".to_owned()]));
    // A pax size of 3 over a header size of 0, then a size of 3 in base 256.
    let record = b"9 size=3\n12 path=big\n";
    let pax = [
        header(b"././@PaxHeader", b'x', format!("{:011o}\0", record.len()).as_bytes()),
        padded(record),
    ]
    .concat();
    let sized = [pax, header(b"small", b'0', b"0\0"), padded(b"abc"), end.to_vec()].concat();
    assert_eq!(events(&sized, 7).unwrap()[0], "File 644 3 big ");
    let base256 = [0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3];
    let big = [header(b"b", b'0', &base256), padded(b"abc"), end.to_vec()].concat();
    assert_eq!(events(&big, 512).unwrap()[0], "File 644 3 b ");
    // A GNU header keeps times where ustar keeps its prefix, so its path is its name alone.
    let mut gnu = header(b"a", b'0', b"0\0");
    gnu[257..265].copy_from_slice(b"ustar  \0");
    gnu[345..357].copy_from_slice(b"14000000000\0");
    gnu[148..156].fill(b' ');
    let sum: u32 = gnu.iter().map(|&byte| u32::from(byte)).sum();
    gnu[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    assert_eq!(events(&[gnu, end.to_vec()].concat(), 512).unwrap()[0], "File 644 0 a ");
    // A pax `linkpath` gives the target of a link that its header cannot hold. A GNU `K` entry ends it with a NUL.
    let target = "t".repeat(150);
    let record = format!("164 linkpath={target}\n");
    assert_eq!(record.len(), 164);
    let pax = [
        header(b"././@PaxHeader", b'x', format!("{:011o}\0", record.len()).as_bytes()),
        padded(record.as_bytes()),
    ];
    let long = [
        header(
            b"././@LongLink",
            b'K',
            format!("{:011o}\0", target.len() + 1).as_bytes(),
        ),
        padded(format!("{target}\0").as_bytes()),
    ];
    for extended in [pax, long] {
        let linked = [extended.concat(), header(b"l", b'2', b"0\0"), end.to_vec()].concat();
        assert_eq!(events(&linked, 512).unwrap()[0], format!("Symlink 644 0 l {target}"));
    }
    // A writer that sums signed bytes: a name byte of 0xe9 counts as -23.
    let mut signed = header(&[0xe9], b'0', b"0\0");
    signed[148..156].fill(b' ');
    let sum: i64 = signed.iter().map(|&byte| i64::from(byte.cast_signed())).sum();
    signed[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    assert_eq!(events(&[signed, end.to_vec()].concat(), 512).unwrap().len(), 2);
    // A global header as `git archive` writes it, before the first entry and after a file. Then a volume label.
    let record = b"52 comment=0123456789012345678901234567890123456789\n";
    let global = [header(b"pax_global_header", b'g', b"00000000064\0"), padded(record)].concat();
    let label = header(b"volume", b'V', b"0\0");
    let skipped = [
        global.clone(),
        file[..1024].to_vec(),
        global,
        label,
        header(b"b", b'0', b"00000000001\0"),
        padded(b"d"),
        end.to_vec(),
    ]
    .concat();
    let expected = [
        "File 644 3 a ",
        "ba7816bf8f01cfea",
        "File 644 1 b ",
        "18ac3e7343f01689",
        "end",
    ];
    for size in [7, skipped.len()] {
        assert_eq!(events(&skipped, size).unwrap(), expected, "pieces of {size}");
    }
}

/// Contract: [`Writer`] writes each file in the form of the archives of Cargo, into memory and to any output
/// (`Writer::to`, `Writer::copy`), with the same bytes. A path of more than 100 bytes takes a GNU `L` entry first, and
/// each body pads to a whole block. The design sets the values of the fields: the time 1153704088, mode 0o644 or 0o755,
/// user and group 0 with no names, and the order of the files. Cargo sets their form. Catches a header checksum that a
/// reader refuses, a long path with no `L` entry, a mode or a time of the host, a field in a form other than that of
/// Cargo, and a body with no padding. Oracle: GNU tar 1.35 lists and extracts `sr.tar`
/// (`tests/fixtures/tar/SOURCE.md`), and the writer gives the bytes of `cfg-if-1.0.4.tar` of Cargo again, but for the
/// headers of the files that Cargo makes. `SUBROSA_BLESS=1` writes `sr.tar` again.
#[test]
fn a_written_tar_reads_back_entry_for_entry() {
    // Paths of 99, 100, 101, 255, and 300 bytes under `p-0.1.0/`. An empty file, and bodies of 513, 1, and 512 bytes.
    let files = [
        (format!("src/{}.rs", "a".repeat(84)), false, Vec::new()),
        (format!("src/{}.rs", "b".repeat(85)), true, vec![b'b'; 513]),
        (format!("src/{}.rs", "c".repeat(86)), false, b"c".to_vec()),
        (format!("src/d/{}.rs", "d".repeat(238)), false, vec![b'd'; 512]),
        (
            format!("tests/{}/{}.rs", "e".repeat(140), "f".repeat(142)),
            true,
            b"fn main() {}\n".to_vec(),
        ),
    ];
    let mut writer = Writer::new("p-0.1.0");
    let mut copied = Writer::to("p-0.1.0", Vec::new());
    let mut expected = Vec::new();
    for (path, executable, body) in &files {
        writer.file(path, *executable, body).unwrap();
        copied
            .copy(path, *executable, (body.len() as u64, &mut &body[..]))
            .unwrap();
        let mode = if *executable { 755 } else { 644 };
        expected.push(format!("File {mode} {} p-0.1.0/{path} ", body.len()));
        if !body.is_empty() {
            expected.push(Sha256::of(body).hex().digits(16).to_owned());
        }
    }
    expected.push("end".to_owned());
    let archive = writer.finish();
    assert!(copied.end().unwrap() == archive, "the copied archive differs");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tar/sr.tar");
    if std::env::var_os("SUBROSA_BLESS").is_some() {
        fs::write(&fixture, &archive).unwrap();
    }
    assert!(
        archive == fs::read(&fixture).unwrap(),
        "the archive differs from `sr.tar`"
    );
    assert_eq!(events(&archive, archive.len()).unwrap(), expected);
    let cargo = include_bytes!("../../../tests/fixtures/tar/cfg-if-1.0.4.tar");
    let mut files: Vec<(String, u32, Vec<u8>)> = Vec::new();
    let mut take = |event: Event<'_>| match event {
        Event::Entry(entry) => files.push((String::from_utf8_lossy(entry.path).into_owned(), entry.mode, Vec::new())),
        Event::Data(bytes) => files.last_mut().unwrap().2.extend_from_slice(bytes),
        Event::End => {}
    };
    Reader::default().read(cargo, &mut take).unwrap();
    let mut writer = Writer::new("cfg-if-1.0.4");
    for (path, mode, body) in &files {
        let path = path.strip_prefix("cfg-if-1.0.4/").unwrap();
        writer.file(path, mode & 0o111 != 0, body).unwrap();
    }
    // Cargo writes the files that it makes with the time 1, and with no user, group, or device numbers: the headers
    // of `.cargo_vcs_info.json`, `Cargo.lock`, and `Cargo.toml`, blocks 0, 17, and 20. Each other block is equal.
    let again = writer.finish();
    let differ: Vec<usize> = (0..cargo.len().max(again.len()).div_ceil(512))
        .filter(|&block| again.chunks(512).nth(block) != cargo.chunks(512).nth(block))
        .collect();
    assert_eq!(differ, [0, 17, 20], "the blocks that differ from the archive of Cargo");
}

/// Contract: [`Writer`] refuses each path that the unpack of an archive refuses,
/// and each path out of byte order, so a package never fails its own unpack. Catches a writer that skips the
/// rules of a component, the kind of each directory above a file, or the order. Oracle: the rules of source trees, as
/// `source::archive` states them, and byte order.
#[test]
fn a_tar_writer_refuses_what_its_unpack_refuses() {
    let mut writer = Writer::new("p-0.1.0");
    writer.file("LICENSE", false, b"").unwrap();
    writer.file("src/B.rs", false, b"").unwrap();
    let order = "does not follow the path before it in byte order";
    let cases = [
        ("src/A.rs", order),
        ("src/B.rs", order),
        (
            "src/b.rs/c.rs",
            "has the path of another kind of entry, or differs from it only in case",
        ),
        ("src/c/../d.rs", "has an empty, `.`, or `..` component"),
        ("src/con.rs", "has a component that is a device name on Windows"),
        ("src/d:e.rs", "has a character that Windows reserves"),
        (
            "src/e.",
            "has a component that ends with a dot or a space, which Windows drops",
        ),
    ];
    for (path, rule) in cases {
        assert_eq!(writer.file(path, false, b""), Err(Error { rule }), "{path}");
    }
}
