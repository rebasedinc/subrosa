# xz fixtures

`make.py` wrote each file on 2026-10-22 with xz-utils 5.8.4 (`xz (XZ Utils) 5.8.4`, `liblzma 5.8.4`):
`python3 -I make.py .`. Each `xz` command is `xz -c` with these options, and `-T1` where no option names the threads:

| File | Input | Options |
| --- | --- | --- |
| `text-crc32.xz` | a text of 37,623 bytes | `-6 -C crc32` |
| `text-none.xz` | the text | `-6 -C none` |
| `text-sha256.xz` | the text | `-6 -C sha256` |
| `text-crc64.xz` | the text | `-6 -C crc64` |
| `text-threads.xz` | the text | `-6 -C crc32 -T2 --block-size=8KiB`: 5 blocks, with their sizes in each header |
| `text-dict4k.xz` | the text | `-C crc32 --lzma2=preset=6,dict=4KiB`: the window wraps |
| `text-lp4.xz` | the text | `-C crc32 --lzma2=preset=6,lc=0,lp=4,pb=4` |
| `text-lc4.xz` | the text | `-C crc32 --lzma2=preset=6,lc=4,lp=0,pb=0` |
| `text-x86.xz` | the text | `-C crc32 --x86 --lzma2=preset=6`: the BCJ filter of x86 before LZMA2 |
| `text-repeats.xz` | the text, two periods of 3 bytes, and zeros: 65,636 bytes | `-6 -C crc32`: see below |
| `random-6.xz` | 20,000 random bytes | `-6 -C crc32`: one stored chunk |
| `zeros-6.xz` | 3 MiB of zeros | `-6 -C crc32`: a chunk that resets nothing |
| `empty-6.xz` | no bytes | `-6 -C crc32`: no block |
| `short-6.xz` | one byte | `-6 -C crc32` |
| `bomb-6.xz` | 64 MiB of zeros | `-6 -C none`: 9,888 bytes |

`chunks.xz` is one block that `make.py` assembles from the one chunk of `text-crc32.xz`. It holds each kind of
chunk: stored with a dictionary reset (control 0x01), properties with a state reset (0xc0), stored (0x02), a state
reset (0xa0), and a dictionary reset (0xe0). `xz -dc` decompresses it and checks its CRC-32.

`text-repeats.xz` is one chunk. After the text, a match of 273 bytes copies a period of 3 bytes over itself, and a
short rep follows it in state 7. Its last symbol is a match of 273 bytes that passes the end of the first window of
64 KiB. A decoder that traces the symbols shows each of these.

`cases.txt` holds the length and the SHA-256 of the bytes that `xz -dc` decompresses from each file that the reader
reads. The reader refuses `text-crc64.xz` and `text-x86.xz`.
