"""Interrupt setup when only Kache still needs a timed build."""

import json
import sys
import tempfile
from pathlib import Path
from unittest import TestCase

from benchmark import Host, Project, pending

plan = json.loads(sys.argv[1])["hosts"][0]
scope = plan["projects"][0]
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    host = Host(None, root, 0)  # Expire before any command can start.
    host.jobs = plan["jobs"]
    project = Project(host, scope, root)
    project.cargo = Path("cargo")
    project.ready = {"build"}
    folder = project.out / "build"
    group = root / "scratch"
    prep = pending(scope["steps"], project.ready)["build"]
    retry = pending(scope["steps"], set())["build"]
    check = TestCase()
    for arm, step, file in (
        ("cargo", prep, "measurement.json"),
        ("clean", retry, "0.stdout"),
    ):
        sample = folder / arm / file
        sample.parent.mkdir(parents=True)
        sample.write_bytes(b'{"wall_ns":37}')
        for name in ("home", "0"):
            (group / arm / name).mkdir(parents=True)
        with check.assertRaisesRegex(TimeoutError, "Host deadline reached"):
            project.run_arm(arm, step, folder, group, {"nonce": 1})
        check.assertEqual(sample.read_bytes(), b'{"wall_ns":37}')
