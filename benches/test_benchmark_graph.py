"""Earlier exports of Tokio 1.54.2 combined three libc conditions. Dropping any condition must still fail."""

from pathlib import Path
from unittest import TestCase

from benchmark import graph


def tokio(targets, dev="cfg(unix)"):
    kinds = [{"kind": None, "target": target} for target in targets]
    kinds.append({"kind": "dev", "target": dev})
    edge = {"name": "libc", "pkg": "libc@0.2.191", "dep_kinds": kinds}
    node = {"id": "tokio@1.54.2", "features": ["full"], "deps": [edge]}
    return graph({"resolve": {"nodes": [node]}}, Path.cwd())


check = TestCase()
original = tokio(
    [
        'cfg(all(tokio_unstable, target_os = "linux"))',
        "cfg(unix)",
        'cfg(target_os = "wasi")',
    ]
)
union = 'cfg(any(all(tokio_unstable, target_os = "linux"), unix, target_os = "wasi"))'
check.assertEqual(original, tokio([union]))
check.assertNotEqual(
    original, tokio(['cfg(any(all(tokio_unstable, target_os = "linux"), unix))'])
)
check.assertNotEqual(original, tokio([union], dev=None))
