"""Acquire crates.io observations for the Rust checksum log writer."""

import argparse
import csv
import datetime
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tarfile
import time
import urllib.parse
import urllib.request


def number(value):
    text = str(value)
    if not re.fullmatch(r"[1-9][0-9]{0,19}", text) or int(text) >= 1 << 64:
        raise ValueError("invalid upstream ID")
    return text


def checksum(value):
    value = value.removeprefix("\\x")
    if not re.fullmatch(r"[0-9a-f]{64}", value):
        raise ValueError("invalid upstream SHA-256")
    return value


def published(value):
    stamp = datetime.datetime.fromisoformat(value)
    # PostgreSQL exports UTC timestamps without an offset. API timestamps have an offset.
    return int((stamp if stamp.tzinfo else stamp.replace(tzinfo=datetime.timezone.utc)).timestamp())


def publisher(account, build=None):
    result = "pub-v1 " + (number(account) if account is not None and account != "" else "-")
    if build is None:
        return result
    provider = build["provider"]
    if provider == "github":
        repo, run = build["repository"], build["run_id"]
    elif provider == "gitlab":
        repo, run = build["project_path"], build["job_id"]
    else:
        raise ValueError(f"unknown trusted publishing provider {provider!r}")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+", repo) or len(repo) > 255 or any(
        part in (".", "..") for part in repo.split("/")
    ):
        raise ValueError("invalid upstream repository path")
    commit = build["sha"]
    if not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", commit):
        raise ValueError("invalid upstream commit")
    return f"{result} {provider} {repo} {number(run)} {commit}"


def revision(value):
    if not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", value):
        raise ValueError("use a full index commit ID")
    return value


def field(value, pattern):
    if not re.fullmatch(pattern, value):
        raise ValueError(f"invalid package field {value!r}")
    return value


NAME = r"[A-Za-z0-9_-]{1,64}"
VERSION = r"[0-9A-Za-z.+-]{1,255}"


def observe(db, name, version, digest, stamp, who):
    field(name, NAME)
    field(version, VERSION)
    old = db.execute("SELECT checksum FROM entries WHERE name=? AND version=?", (name, version)).fetchone()
    if old:
        if old[0] != digest:
            raise ValueError(f"{name} {version}: first checksum {old[0]}, upstream checksum {digest}")
        return
    db.execute("INSERT INTO entries(name,version,checksum,stamp,publisher) VALUES(?,?,?,?,?)",
               (name, version, digest, stamp, who))


def backfill(db, archive, base):
    revision(base)
    db.execute("CREATE TEMP TABLE crates(id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
    db.execute("CREATE TEMP TABLE versions(id INTEGER PRIMARY KEY, crate INTEGER, version TEXT, digest TEXT, stamp INTEGER, who TEXT)")
    seen = set()
    csv.field_size_limit(16 << 20)
    with tarfile.open(archive, "r|gz") as tar:
        for member in tar:
            table = "/".join(Path(member.name).parts[-2:])
            if table not in {"data/crates.csv", "data/versions.csv"}:
                continue
            if table in seen or not member.isfile() or member.size > 128 << 30:
                raise ValueError(f"unexpected dump member {member.name!r}")
            seen.add(table)
            with tar.extractfile(member) as source:
                def lines():
                    while line := source.readline((32 << 20) + 1):
                        if len(line) > 32 << 20:
                            raise ValueError("oversize physical line in the database dump")
                        yield line.decode("utf-8")
                rows = csv.DictReader(lines())
                if table == "data/crates.csv":
                    db.executemany("INSERT INTO crates VALUES(?,?)", ((r["id"], field(r["name"], NAME)) for r in rows))
                else:
                    db.executemany("INSERT INTO versions VALUES(?,?,?,?,?,?)", (
                        (r["id"], r["crate_id"], field(r["num"], VERSION), checksum(r["tar_sha256"]), published(r["created_at"]),
                         publisher(r["published_by"])) for r in rows
                    ))
    if len(seen) != 2:
        raise ValueError("the dump must contain both crates.csv and versions.csv")
    missing = db.execute("SELECT v.crate FROM versions v LEFT JOIN crates c ON c.id=v.crate WHERE c.id IS NULL LIMIT 1").fetchone()
    if missing:
        raise ValueError(f"the dump has no record for crate {missing[0]}")
    joined = " FROM versions v JOIN crates c ON c.id=v.crate LEFT JOIN entries e ON e.name=c.name AND e.version=v.version"
    conflict = db.execute("SELECT c.name,v.version,e.checksum,v.digest" + joined + " WHERE e.checksum!=v.digest LIMIT 1").fetchone()
    if conflict:
        name, version, first, new = conflict
        raise ValueError(f"{name} {version}: first checksum {first}, upstream checksum {new}")
    db.execute("INSERT INTO entries(name,version,checksum,stamp,publisher) SELECT c.name,v.version,v.digest,v.stamp,v.who"
               + joined + " WHERE e.seq IS NULL ORDER BY v.id")
    db.execute("INSERT OR IGNORE INTO state VALUES('index',?)", (base,))


def git(index, *args):
    return subprocess.check_output(["git", "-C", index, *args], timeout=60)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def follow(db, index, head, api, agent):
    head = revision(head)
    cursor = db.execute("SELECT value FROM state WHERE name='index'").fetchone()
    if not cursor:
        raise ValueError("backfill a dump with its preceding index commit first")
    base = revision(cursor[0])
    git(index, "merge-base", "--is-ancestor", base, head)
    client = urllib.request.build_opener(NoRedirect)
    commits = git(index, "rev-list", "--first-parent", "--max-count=100001", "--reverse", f"{base}..{head}").decode().splitlines()
    if len(commits) > 100000:
        raise ValueError("the index range exceeds 100000 commits; follow an intermediate commit first")
    for commit in commits:
        paths = git(index, "diff", "--diff-filter=AM", "--name-only", "-z", commit + "^", commit, "--")
        for raw in paths.split(b"\0"):
            path = os.fsdecode(raw)
            name = path.rsplit("/", 1)[-1]
            if not re.fullmatch(r"[a-z0-9_-]{1,64}", name):
                continue
            prefix = str(len(name)) if len(name) <= 2 else "3/" + name[0] if len(name) == 3 else name[:2] + "/" + name[2:4]
            if path != f"{prefix}/{name}":
                continue
            blob = f"{commit}:{path}"
            if int(git(index, "cat-file", "-s", blob)) > 64 << 20:
                raise ValueError(f"oversize index file {path}")
            for row in git(index, "show", blob).splitlines():
                entry = json.loads(row)
                crate, version, expected = entry["name"], entry["vers"], checksum(entry["cksum"])
                if crate.lower() != name:
                    raise ValueError(f"index path and package disagree at {path}")
                old = db.execute("SELECT checksum FROM entries WHERE name=? AND version=?", (crate, version)).fetchone()
                if old:
                    if old[0] != expected:
                        raise ValueError(f"{crate} {version}: first checksum {old[0]}, index checksum {expected}")
                    continue
                wait = db.execute("SELECT value FROM state WHERE name='next_request'").fetchone()
                delay = 0
                if wait:
                    # Zero marks an interrupted request. Its arrival time is unknown.
                    deadline = float(wait[0])
                    delay = deadline - time.time() if deadline else 1
                if delay > 2:
                    raise ValueError("the system clock moved backward")
                if delay > 0:
                    time.sleep(delay)
                with db:
                    db.execute("INSERT OR REPLACE INTO state VALUES('next_request',0)")
                url = f"{api.rstrip('/')}/api/v1/crates/{urllib.parse.quote(crate, safe='')}/{urllib.parse.quote(version, safe='')}"
                request = urllib.request.Request(url, headers={"User-Agent": agent})
                with client.open(request, timeout=30) as response:
                    # The server has received the request when it sends the headers.
                    deadline = time.time() + 1
                    body = response.read((2 << 20) + 1)
                if len(body) > 2 << 20:
                    raise ValueError("oversize crates.io version response")
                v = json.loads(body)["version"]
                if (v["crate"], v["num"], checksum(v["checksum"])) != (crate, version, expected):
                    raise ValueError(f"the API and index disagree for {crate} {version}")
                account = v["published_by"]
                who = publisher(account["id"] if account is not None else None, v.get("trustpub_data"))
                with db:
                    observe(db, crate, version, expected, published(v["created_at"]), who)
                    db.execute("UPDATE state SET value=? WHERE name='next_request'", (deadline,))
        with db:
            db.execute("UPDATE state SET value=? WHERE name='index'", (commit,))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    fill = commands.add_parser("backfill", help="read a daily .tar.gz dump")
    fill.add_argument("dump")
    fill.add_argument("index_base", help="index commit from before the dump")
    live = commands.add_parser("follow", help="observe releases through a local crates.io-index commit")
    live.add_argument("index")
    live.add_argument("index_head")
    live.add_argument("--api", default="https://crates.io")
    live.add_argument("--user-agent", required=True, help="identify the operator and provide contact information")
    commands.add_parser("export", help="write first observations in append order to stdout")
    args = parser.parse_args()
    with sqlite3.connect(str(args.database) + ".lock", timeout=0) as lock, sqlite3.connect(args.database) as db:
        if args.command != "export":
            lock.execute("BEGIN EXCLUSIVE")
        db.execute("PRAGMA temp_store=FILE")
        db.executescript("""
            CREATE TABLE IF NOT EXISTS entries(seq INTEGER PRIMARY KEY, name TEXT NOT NULL, version TEXT NOT NULL,
                checksum TEXT NOT NULL, stamp INTEGER NOT NULL, publisher TEXT NOT NULL, UNIQUE(name,version));
            CREATE TABLE IF NOT EXISTS state(name TEXT PRIMARY KEY, value TEXT NOT NULL);
        """)
        if args.command == "backfill":
            backfill(db, args.dump, args.index_base)
        elif args.command == "follow":
            follow(db, args.index, args.index_head, args.api, args.user_agent)
        else:
            for row in db.execute("SELECT name,version,checksum,stamp,publisher FROM entries ORDER BY seq"):
                print(*row)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, sqlite3.Error, csv.Error, tarfile.TarError, subprocess.SubprocessError) as error:
        sys.exit(f"registry ingestion: {error}")
