"""A copied store must retain its internal debug links. A separate file with the same bytes must stay separate."""

import tempfile
from pathlib import Path
from unittest import TestCase

from benchmark import snapshot

with tempfile.TemporaryDirectory() as directory:
    home = Path(directory) / "home"
    saved = Path(directory) / "saved"
    pin = Path("slot/debug/unit.dwo")
    link = Path("split/unit.dwo")
    (home / pin.parent).mkdir(parents=True)
    (home / link.parent).mkdir()
    (home / pin).write_bytes(b"first")
    (home / link).hardlink_to(home / pin)
    (home / "other").write_bytes(b"first")
    snapshot(home, saved)

    check = TestCase()
    check.assertTrue((saved / link).samefile(saved / pin))
    (saved / pin).write_bytes(b"second")
    check.assertEqual((saved / link).read_bytes(), b"second")
    check.assertEqual((saved / "other").read_bytes(), b"first")
    check.assertEqual((home / pin).read_bytes(), b"first")
