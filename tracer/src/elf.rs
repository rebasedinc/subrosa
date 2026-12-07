//! The rule by which a program of the host loads no tracer, from the bytes of its ELF image (Linux). An image with no
//! interpreter loads no library, and an image with a note of Go calls the kernel itself. subrosa supervises such a
//! program, unless it gains privileges at its start. The tracer applies the rule to each program that a traced process
//! starts, and subrosa, which includes this file, to the first process of a traced run. Each side reads the file, and
//! this file decides with no call.

#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = 62;
#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = 183;
/// Another architecture has no machine that an image can name (`EM_NONE`), so the rule routes no image there.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const MACHINE: u16 = 0;
const SET_ID: u64 = 0o6000;
const PT_INTERP: u32 = 3;
const PT_NOTE: u32 = 4;
/// The bytes of one program header of a 64-bit image.
pub(crate) const HEADER: usize = 56;
/// The bytes of the program headers and of the notes of a program that the rule reads at most, half each.
pub(crate) const BYTES: usize = 8192;

pub(crate) fn word(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..at + 4)
        .map_or(0, |bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub(crate) fn long(bytes: &[u8], at: usize) -> u64 {
    u64::from(word(bytes, at)) | u64::from(word(bytes, at + 4)) << 32
}

/// Whether the host 64-bit ELF image that `read` reads bypasses syscall hooks. Images without interpreters load no
/// libraries. Go-note images issue direct syscalls. `read` fills the bytes that it takes from an offset of the file,
/// and gives `false` when fewer come. `buffer` holds [`BYTES`] bytes.
pub(crate) fn unhooked(mut read: impl FnMut(&mut [u8], u64) -> bool, buffer: &mut [u8]) -> bool {
    let (headers, notes) = buffer.split_at_mut(BYTES / 2);
    if !read(&mut headers[..64], 0) || headers[..6] != *b"\x7fELF\x02\x01" {
        return false;
    }
    let machine = u16::from_le_bytes([headers[18], headers[19]]);
    let (at, size, count) = (
        long(headers, 32),
        usize::from(u16::from_le_bytes([headers[54], headers[55]])),
        usize::from(u16::from_le_bytes([headers[56], headers[57]])),
    );
    let len = size * count;
    if machine != MACHINE || size != HEADER || len > headers.len() || !read(&mut headers[..len], at) {
        return false;
    }
    let mut interpreted = false;
    for header in headers[..len].as_chunks::<HEADER>().0 {
        match word(header, 0) {
            PT_INTERP => interpreted = true,
            PT_NOTE if go(&mut read, header, notes) => return true,
            _ => {}
        }
    }
    !interpreted
}

/// Whether the notes that the program header `header` names hold a note whose owner is Go.
fn go(read: &mut impl FnMut(&mut [u8], u64) -> bool, header: &[u8], notes: &mut [u8]) -> bool {
    let len = usize::try_from(long(header, 32)).map_or(notes.len(), |len| len.min(notes.len()));
    if !read(&mut notes[..len], long(header, 8)) {
        return false;
    }
    let align = if long(header, 48) == 8 { 8 } else { 4 };
    let mut at = 0;
    while at + 12 <= len {
        let (name, desc) = (word(notes, at) as usize, word(notes, at + 4) as usize);
        if matches!(notes.get(at + 12..at + 12 + name), Some(b"Go\0" | b"Go\0\0")) {
            return true;
        }
        at += 12 + name.next_multiple_of(align) + desc.next_multiple_of(align);
    }
    false
}

/// Whether an image gains privileges at its start: its mode `mode` has a set-user-ID or set-group-ID bit, or it has
/// file capabilities (`capabilities`).
pub(crate) const fn privileged(mode: u64, capabilities: bool) -> bool {
    mode & SET_ID != 0 || capabilities
}
