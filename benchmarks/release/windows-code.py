"""Count distinct executable ranges referenced by MSVC EH3 unwind maps."""
import collections
import hashlib
import json
import struct
import sys
from pathlib import Path


def measure(path):
    data = path.read_bytes()
    def unpack(fmt, at):
        return struct.unpack_from('<' + fmt, data, at)
    pe, = unpack('I', 60)
    assert data[pe:pe + 4] == b'PE\0\0'
    machine, count = unpack('HH', pe + 4)
    assert machine == 0x8664
    optional_size, = unpack('H', pe + 20)
    opt = pe + 24
    assert unpack('H', opt)[0] == 0x20b
    sections = {}
    for index in range(count):
        header = opt + optional_size + 40 * index
        name = data[header:header + 8].rstrip(b'\0').decode()
        sections[name] = unpack('4I', header + 8)
    def offset(rva, length):
        for _, start, size, raw in sections.values():
            if start <= rva and rva + length <= start + size:
                return raw + rva - start
        raise ValueError(f'Unmapped range at {rva:#x} of length {length}')
    directory, length = unpack('II', opt + 112 + 3 * 8)
    assert length % 12 == 0
    runtime = [unpack('III', offset(directory + i, 12)) for i in range(0, length, 12)]
    funcs = {start: end - start for start, end, _ in runtime}
    assert len(funcs) == len(runtime) and all(size > 0 for size in funcs.values())
    assert all(a[1] <= b[0] for a, b in zip(runtime, runtime[1:]))
    virtual, text, raw, _ = sections['.text']
    assert all(text <= start < end <= text + virtual for start, end, _ in runtime)
    actions = set()
    parents = set()
    maps = set()
    other_handlers = collections.Counter()
    for start, end, unwind in runtime:
        version_flags, _, codes, _ = unpack('4B', offset(unwind, 4))
        if not (version_flags >> 3) & 3:
            continue
        assert version_flags & 7 == 1
        after_codes = unwind + 4 + 4 * ((codes + 1) // 2)
        handler, info = unpack('II', offset(after_codes, 8))
        try:
            info_offset = offset(info, 12)
        except ValueError:
            other_handlers[handler] += 1
            continue
        magic, states, table = unpack('III', info_offset)
        if magic != 0x19930522:
            other_handlers[handler] += 1
            continue
        parents.add(start)
        if not states:
            continue
        maps.add((states, table))
    for states, table in maps:
        at = offset(table, 8 * states)
        for i in range(states):
            _, action = unpack('iI', at + 8 * i)
            if action:
                actions.add(action)
    # Each named entry must map to a complete, disjoint interval in .text.
    missing = actions - funcs.keys()
    assert not missing, (path, sorted(missing)[:8])
    cleanup_size = sum(funcs[start] for start in actions)
    # The remaining runtime entries also have unwind data for the platform ABI.
    assert parents.isdisjoint(actions)
    owners = parents
    others = funcs.keys() - actions - owners
    owner_bytes = sum(funcs[start] for start in owners)
    other_bytes = sum(funcs[start] for start in others)
    outside_bytes = raw - sum(funcs.values())
    return dict(eh3_owner_bytes=owner_bytes, other_runtime_bytes=other_bytes,
                outside_runtime_bytes=outside_bytes, binary=path.name, sha256=hashlib.sha256(data).hexdigest(),
                file_bytes=len(data), text_bytes=raw, runtime_ranges=len(runtime),
                eh3_parent_ranges=len(parents), cleanup_ranges=len(actions),
                cleanup_bytes=cleanup_size, remaining_text_bytes=raw - cleanup_size,
                other_handler_ranges=sum(other_handlers.values()))

if __name__ == '__main__':
    print(json.dumps([measure(Path(name)) for name in sys.argv[1:]], indent=2))
