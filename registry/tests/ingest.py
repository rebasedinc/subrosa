"""Exercise the production observer against a dump, index, and loopback crates.io API."""

import csv
import gzip
import io
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import threading
import time

SCRIPT = Path(__file__).resolve().parents[1] / "ingest.py"
STAMP = "2023-11-14 22:13:20"
SUMS = ["a" * 64, "b" * 64, "c" * 64]
SHA = "0123456789abcdef" * 2 + "01234567"


def dump(path, digest):
    tables = [
        ("versions", [["id", "crate_id", "num", "tar_sha256", "created_at", "published_by"],
                      ["10", "1", "1.0.0", "\\x" + digest, STAMP, "42"]]),
        ("crates", [["id", "name", "description"], ["1", "demo", 'comma, quote " and\nnewline']]),
    ]
    with tarfile.open(path, "w:gz") as tar:
        for table, rows in tables:
            data = io.StringIO(newline="")
            csv.writer(data).writerows(rows)
            body = data.getvalue().encode()
            entry = tarfile.TarInfo(f"2026-01-01/data/{table}.csv")
            entry.size = len(body)
            tar.addfile(entry, io.BytesIO(body))


def check(root):
    db, archive, index = root / "state.sqlite", root / "dump.tar.gz", root / "index"
    index.mkdir()
    def git(*args):
        return subprocess.check_output(["git", "-C", index, "-c", "user.name=fixture",
                                        "-c", "user.email=fixture@localhost", *args], timeout=15).decode().strip()
    def run(database, *args, success=True):
        result = subprocess.run([sys.executable, SCRIPT, database, *args], capture_output=True, text=True, timeout=20)
        assert result.returncode == int(not success), (result.stdout, result.stderr)
        return result.stdout if success else result.stderr
    def commit(message):
        git("add", ".")
        git("commit", "--allow-empty", "-qm", message)
        return git("rev-parse", "HEAD")
    git("init", "-q")
    base = commit("baseline")
    dump(archive, SUMS[0])
    # The download ends inside the second CSV member, after the observer reads the version table.
    interrupted = root / "interrupted.tar.gz"
    interrupted.write_bytes(gzip.compress(gzip.decompress(archive.read_bytes())[:1540]))
    assert "unexpected end" in run(db, "backfill", interrupted, base, success=False)
    assert run(db, "export") == ""
    run(db, "backfill", archive, base)
    baseline = f"demo 1.0.0 {SUMS[0]} 1700000000 pub-v1 42\n"
    assert run(db, "export") == baseline
    dump(archive, SUMS[2])
    assert "first checksum" in run(db, "backfill", archive, base, success=False)
    assert run(db, "export") == baseline
    dump(archive, SUMS[0])
    blob = index / "de/mo/demo"
    blob.parent.mkdir(parents=True)
    blob.write_text("".join(json.dumps({"name": "demo", "vers": f"1.0.{i}", "cksum": digest}) + "\n"
                            for i, digest in enumerate(SUMS)))
    head = commit("publish two versions")
    calls = []
    class Origin(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            calls.append((self.path, time.monotonic(), self.headers["User-Agent"]))
            if len(calls) == 2:
                self.send_error(503)
                return
            i = int(self.path[-1])
            row = {"crate": "demo", "num": f"1.0.{i}", "checksum": SUMS[i], "created_at": STAMP,
                   "published_by": None, "trustpub_data": {"provider": "github", "repository": "org/demo",
                                                          "run_id": "123", "sha": SHA}}
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps({"version": row}).encode())
    with HTTPServer(("127.0.0.1", 0), Origin) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        words = ("follow", index, head, "--api", f"http://127.0.0.1:{server.server_port}", "--user-agent", "fixture/1")
        try:
            assert "503" in run(db, *words, success=False)
            row = lambda i: f"demo 1.0.{i} {SUMS[i]} 1700000000 pub-v1 - github org/demo 123 {SHA}\n"
            assert run(db, "export") == baseline + row(1)
            run(db, *words)
            run(db, *words)
            assert [p for p, _, _ in calls] == [f"/api/v1/crates/demo/1.0.{i}" for i in [1, 2, 2]]
            assert all(b[1] - a[1] > 0.95 for a, b in zip(calls, calls[1:]))
            assert all(agent == "fixture/1" for _, _, agent in calls)
            expected = baseline + row(1) + row(2)
            assert run(db, "export") == expected
            clean = root / "clean.sqlite"
            run(clean, "backfill", archive, base)
            run(clean, *words)
            logs = []
            for state in (db, clean):
                entries = root / (state.stem + ".entries")
                entries.write_text(run(state, "export"))
                assert entries.read_text() == expected
                log = root / (state.stem + "-log")
                subprocess.run([sys.argv[1], "log", log, "example.com/log", entries],
                               input=b"01" * 32, capture_output=True, check=True, timeout=10)
                logs.append({f.relative_to(log): f.read_bytes() for f in log.rglob("*") if f.is_file()})
            assert Path("checkpoint") in logs[0] and logs[0] == logs[1]
        finally:
            server.shutdown()
            worker.join(timeout=2)
    print("interrupted dump and API follow reproduce the complete signed history")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        check(Path(folder))
