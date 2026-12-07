# Writes the gzip fixtures of subrosa: each file, with the length and the SHA-256 that zlib inflates from it.
# Usage: python3 -I make.py <out> <cfg-if-1.0.4.crate> <the member of compress for text>
import hashlib, os, random, struct, sys, zlib
out = sys.argv[1]
os.makedirs(out, exist_ok=True)
rng = random.Random(1952)
words = b"the inflate of a crate archive reads each block of the deflate stream and copies from its window ".split()
text = b" ".join(rng.choice(words) for _ in range(7000))[:40000]
inputs = {
    "text": text,
    "random": bytes(rng.getrandbits(8) for _ in range(20000)),
    "zeros": bytes(1 << 20),
    "empty": b"",
    "short": b"a",
    "bomb": bytes(16 << 20),
}
def gzip(data, level=6, strategy=zlib.Z_DEFAULT_STRATEGY):
    c = zlib.compressobj(level, zlib.DEFLATED, 31, 9, strategy)
    return c.compress(data) + c.flush()
cases = {}
for name in ["text", "random", "zeros", "empty", "short", "bomb"]:
    cases[f"{name}-6.gz"] = gzip(inputs[name])
for level in [0, 1, 9]:
    cases[f"text-{level}.gz"] = gzip(text, level)
for label, strategy in [("huffman", zlib.Z_HUFFMAN_ONLY), ("rle", zlib.Z_RLE), ("fixed", zlib.Z_FIXED)]:
    cases[f"text-{label}.gz"] = gzip(text, 6, strategy)
# A header with each optional field: FEXTRA, FNAME, FCOMMENT, and FHCRC.
raw = zlib.compressobj(6, zlib.DEFLATED, -15)
body = raw.compress(text) + raw.flush()
head = b"\x1f\x8b\x08" + bytes([0x04 | 0x08 | 0x10 | 0x02]) + struct.pack("<I", 0) + b"\x00\x03"
head += struct.pack("<H", 4) + b"ab\x00\x01" + b"text.txt\x00" + b"a comment\x00"
head += struct.pack("<H", zlib.crc32(head) & 0xffff)
cases["text-fields.gz"] = head + body + struct.pack("<II", zlib.crc32(text), len(text) & 0xffffffff)
# `codes.gz`: a member that this script writes symbol by symbol (RFC 1951), because zlib writes none of its parts.
LENGTHS = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195,
           227, 258]
DISTANCES = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073,
             4097, 6145, 8193, 12289, 16385, 24577]
ORDER = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]


class Bits:
    def __init__(self):
        self.value, self.count = 0, 0

    def put(self, value, count):
        """`count` bits of `value`, least significant first, as each field of a header and each extra field."""
        self.value |= value << self.count
        self.count += count

    def code(self, codes, symbol):
        """The Huffman code of `symbol`, most significant bit first."""
        code, length = codes[symbol]
        self.put(int(f"{code:0{length}b}"[::-1], 2), length)

    def bytes(self):
        return self.value.to_bytes((self.count + 7) // 8, "little")


def canonical(lengths):
    """The canonical code of each symbol with a length (RFC 1951, Section 3.2.2)."""
    codes, code = {}, 0
    for length in range(1, 16):
        for symbol, size in enumerate(lengths):
            if size == length:
                codes[symbol] = (code, length)
                code += 1
        code <<= 1
    return codes


def base(table, value):
    """The symbol of `value` in `table` of bases, and its extra bits and their value."""
    symbol = max(at for at, start in enumerate(table) if start <= value)
    top = table[symbol + 1] if symbol + 1 < len(table) else (259 if table is LENGTHS else 32769)
    extra = 0 if table is LENGTHS and symbol == 28 else (top - table[symbol] - 1).bit_length()
    return symbol, extra, value - table[symbol]


def symbols(bits, literals, distances, items):
    """Each item: a byte, or a copy `(length, distance)`, then the end of the block."""
    for item in items:
        if isinstance(item, int):
            bits.code(literals, item)
            continue
        for table, codes, offset, value in [(LENGTHS, literals, 257, item[0]), (DISTANCES, distances, 0, item[1])]:
            symbol, extra, rest = base(table, value)
            bits.code(codes, symbol + offset)
            bits.put(rest, extra)
    bits.code(literals, 256)


def dynamic(bits, lengths, dist, items):
    """A last dynamic block with the code lengths `lengths` and `dist`. A run of 11 or more zeros takes the code 18."""
    sequence, at, every = [], 0, lengths + dist
    while at < len(every):
        run = next((n for n in range(min(138, len(every) - at), 10, -1) if every[at:at + n] == [0] * n), 0)
        sequence.append((18, run - 11) if run else (every[at], None))
        at += run or 1
    used = sorted({symbol for symbol, _ in sequence})
    # A complete code of up to 16 symbols: each of the first `16 - n` takes 3 bits, and each other one 4 bits.
    sizes = [0] * 19
    for at, symbol in enumerate(used):
        sizes[symbol] = 3 if at < 16 - len(used) else 4
    count = max(ORDER.index(symbol) for symbol in used) + 1
    bits.put(1, 1)
    bits.put(2, 2)
    bits.put(len(lengths) - 257, 5)
    bits.put(len(dist) - 1, 5)
    bits.put(count - 4, 4)
    for symbol in ORDER[:count]:
        bits.put(sizes[symbol], 3)
    lengths_code = canonical(sizes)
    for symbol, extra in sequence:
        bits.code(lengths_code, symbol)
        if extra is not None:
            bits.put(extra, 7)
    symbols(bits, canonical(lengths), canonical(dist), items)


# A fixed block: `abc`, a copy from the first byte, and copies of 258 bytes over their own source, to 528,906 bytes.
bits = Bits()
bits.put(0, 1)
bits.put(1, 2)
fixed = canonical([8] * 144 + [9] * 112 + [7] * 24 + [8] * 8)
symbols(bits, fixed, canonical([5] * 30), [97, 98, 99, (3, 3)] + [(258, 3)] * 2050)
# A last dynamic block whose literals `d` and `e` and whose distance 3 take codes of 12 bits, more than the fast table.
lengths = [0] * 286
for symbol, length in [*zip(range(9), range(3, 12)), (100, 12), (101, 12), (256, 1), (285, 2)]:
    lengths[symbol] = length
dynamic(bits, lengths, [1, 2, 12, 12, 3, 4, 5, 6, 7, 8, 9, 10, 11], [100, (258, 3), 101])
plain = b"abc" * 176302 + b"d" + b"bcd" * 86 + b"e"
# The header has only `FEXTRA`, with 300 bytes: the high byte of its length is 1, and no field follows it.
head = b"\x1f\x8b\x08\x04" + struct.pack("<I", 0) + b"\x00\x03" + struct.pack("<H", 300) + b"\xff" * 300
cases["codes.gz"] = head + bits.bytes() + struct.pack("<II", zlib.crc32(plain), len(plain))
# `literals-6.gz`: 16,000 bytes that hold no 3 bytes twice, so each byte is a literal. 13 values take the counts 1, 2,
# 3, 5, and on (Fibonacci) to 377, and 64 other values share the rest. With the end of the block, a Huffman code of the
# literals takes 17 bits, and an encoder must cut it to 15.
counts = [1, 2]
while len(counts) < 13:
    counts.append(counts[-1] + counts[-2])
noise = 16000 - sum(counts)
counts += [noise // 64 + (value < noise % 64) for value in range(64)]
draw = random.Random(1951)
literals, seen = [], set()
while len(literals) < 16000:
    # Of 1,000 draws by the counts that are left, the first value that makes 3 new bytes with the 2 before it.
    draws = (draw.choices(range(len(counts)), weights=counts)[0] for _ in range(1000))
    value = next(value for value in draws if tuple(literals[-2:]) + (value,) not in seen)
    counts[value] -= 1
    seen.add(tuple(literals[-2:]) + (value,))
    literals.append(value)
cases["literals-6.gz"] = gzip(bytes(literals))
crate = sys.argv[2]
cases[os.path.basename(crate)] = open(crate, "rb").read()
# `sr-text.gz`: the member that `format::gzip::compress` gives for `text`. zlib inflates it to `text`, and no byte
# follows it.
ours = open(sys.argv[3], "rb").read()
d = zlib.decompressobj(31)
inflated = d.decompress(ours) + d.flush()
assert inflated == text and d.eof and not d.unused_data, "zlib does not inflate sr-text.gz to text"
cases["sr-text.gz"] = ours
# The test of a sink that stops reads `bomb-6.gz`: `cases.txt` lists the others.
lines = []
for name in sorted(cases):
    data = cases[name]
    open(os.path.join(out, name), "wb").write(data)
    if name == "bomb-6.gz":
        continue
    d = zlib.decompressobj(31)
    plain = d.decompress(data) + d.flush()
    lines.append(f"{name} {len(plain)} {hashlib.sha256(plain).hexdigest()}")
open(os.path.join(out, "cases.txt"), "w").write("\n".join(lines) + "\n")
print("\n".join(lines))
