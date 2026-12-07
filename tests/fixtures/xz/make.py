# Writes the xz fixtures of subrosa with the `xz` of xz-utils: each file, with the length and the SHA-256 of the
# bytes that `xz -dc` decompresses from it.
import hashlib, os, random, struct, subprocess, sys, zlib
out = sys.argv[1]
os.makedirs(out, exist_ok=True)
rng = random.Random(1952)
words = b"the inflate of a crate archive reads each block of the deflate stream and copies from its window ".split()
text = b" ".join(rng.choice(words) for _ in range(7000))[:40000]
inputs = {
    "text": text,
    "random": bytes(rng.getrandbits(8) for _ in range(20000)),
    "zeros": bytes(3 << 20),
    "empty": b"",
    "short": b"a",
    "bomb": bytes(64 << 20),
}
# The text, then a period of 3 bytes for 277 bytes: a match of the longest length, 273, at a new distance of 3, and one
# byte more of that distance. Zeros follow, and a last match of 273 that ends the input after the first 64 KiB.
first = (bytes([1, 2, 3]) * 93)[:277] + b"\x04"
last = bytes([5, 6, 7]) * 92
inputs["repeats"] = text + first + bytes(65636 - len(text) - len(first) - len(last)) + last
# Each file: its input and the options of `xz`, after `-c -T1` unless the options name the threads.
cases = {
    "text-crc32.xz": ("text", ["-6", "-C", "crc32"]),
    "text-none.xz": ("text", ["-6", "-C", "none"]),
    "text-sha256.xz": ("text", ["-6", "-C", "sha256"]),
    "text-crc64.xz": ("text", ["-6", "-C", "crc64"]),
    "text-threads.xz": ("text", ["-6", "-C", "crc32", "-T2", "--block-size=8KiB"]),
    "text-dict4k.xz": ("text", ["-C", "crc32", "--lzma2=preset=6,dict=4KiB"]),
    "text-lp4.xz": ("text", ["-C", "crc32", "--lzma2=preset=6,lc=0,lp=4,pb=4"]),
    "text-lc4.xz": ("text", ["-C", "crc32", "--lzma2=preset=6,lc=4,lp=0,pb=0"]),
    "text-x86.xz": ("text", ["-C", "crc32", "--x86", "--lzma2=preset=6"]),
    "text-repeats.xz": ("repeats", ["-6", "-C", "crc32"]),
    "random-6.xz": ("random", ["-6", "-C", "crc32"]),
    "zeros-6.xz": ("zeros", ["-6", "-C", "crc32"]),
    "empty-6.xz": ("empty", ["-6", "-C", "crc32"]),
    "short-6.xz": ("short", ["-6", "-C", "crc32"]),
    "bomb-6.xz": ("bomb", ["-6", "-C", "none"]),
}
files = {}
for name, (source, options) in cases.items():
    threads = [] if any(option.startswith("-T") for option in options) else ["-T1"]
    files[name] = subprocess.run(["xz", "-c", *threads, *options], input=inputs[source], capture_output=True,
                                 check=True).stdout


def number(value):
    """A number of the xz format: 7 bits in each byte, with the high bit set on each byte but the last."""
    out = b""
    while value >= 0x80:
        out += bytes([value & 0x7F | 0x80])
        value >>= 7
    return out + bytes([value])


def stream(lzma2, plain):
    """One stream of one block of `lzma2`, with the dictionary of preset 6 and a CRC-32 check."""
    flags = bytes([0, 1])
    head = b"\xfd7zXZ\x00" + flags + struct.pack("<I", zlib.crc32(flags))
    block = bytes([2, 0, 0x21, 1, 0x16, 0, 0, 0])
    block += struct.pack("<I", zlib.crc32(block))
    data = lzma2 + bytes(-len(lzma2) % 4) + struct.pack("<I", zlib.crc32(plain))
    index = b"\x00" + number(1) + number(len(block) + len(lzma2) + 4) + number(len(plain))
    index += bytes(-len(index) % 4)
    index += struct.pack("<I", zlib.crc32(index))
    backward = struct.pack("<I", len(index) // 4 - 1) + flags
    return head + block + data + index + struct.pack("<I", zlib.crc32(backward)) + backward + b"YZ"


def stored(control, data):
    return bytes([control]) + struct.pack(">H", len(data) - 1) + data


# `chunks.xz`: each kind of chunk in one block, from the one chunk of `text-crc32.xz` (control 0xe0: a dictionary reset,
# properties, and a state reset). That chunk refers to no byte before it, so it decodes the same after other bytes
# when its position is a multiple of 4 (pb = 2) and the byte before it is below 32 (lc = 3).
first = files["text-crc32.xz"][24:]
chunk = first[:6 + (first[3] << 8 | first[4]) + 1]
assert chunk[0] == 0xE0
properties = bytes([0xC0]) + chunk[1:]
state = bytes([0xA0]) + chunk[1:5] + chunk[6:]
lzma2 = stored(1, b"stored.\n") + properties + stored(2, b"more\n") + state + chunk + b"\x00"
files["chunks.xz"] = stream(lzma2, b"stored.\n" + text + b"more\n" + text + text)
# The reader refuses these: `cases.txt` lists the others.
refused = {"text-crc64.xz", "text-x86.xz"}
lines = []
for name in sorted(files):
    open(os.path.join(out, name), "wb").write(files[name])
    plain = subprocess.run(["xz", "-dc"], input=files[name], capture_output=True, check=True).stdout
    if name not in refused:
        lines.append(f"{name} {len(plain)} {hashlib.sha256(plain).hexdigest()}")
open(os.path.join(out, "cases.txt"), "w").write("\n".join(lines) + "\n")
print("\n".join(lines))
