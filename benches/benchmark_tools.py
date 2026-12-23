"""Local compiler caches. Each cold root owns its files, configuration and services."""

import json
import os
import shutil
import socket
import subprocess

from benchmark_checks import require


def identify(host, names):
    tools = {}
    for name in names:
        path = shutil.which(name)
        if not path:
            raise RuntimeError(f"Missing local comparison tool {name}")
        tools[name] = dict(
            path=path,
            version=host.run([path, "--version"]).strip(),
            sha256=host.digest(path)[0],
        )
    return tools


def start(host, arm, home, env, cleanup):
    """Start only private services. Shut them down even after the host deadline."""
    binary = host.tools[arm]["path"]
    cache = home / "cache"
    config = home / "config.toml"
    config.touch(exist_ok=True)
    runtime = home.parent / "run"
    runtime.mkdir(exist_ok=True)
    settings = dict(XDG_CONFIG_HOME=str(home), XDG_CACHE_HOME=str(cache))
    if arm == "mbx":
        return settings | dict(
            MBX_CACHE_DIR=str(cache),
            MBX_SCHED_DIR=str(runtime),
            MBX_REMOTE_URL="",
            MBX_DISPLAY="plain",
        )
    if arm == "mitts":
        return settings | dict(
            MITTS_CACHE_DIR=str(cache), MITTS_SHARE_WORKSPACE_CRATES="1"
        )
    settings["RUSTC_WRAPPER"] = binary
    if arm == "sccache":
        settings.update(
            SCCACHE_CONF=str(config),
            SCCACHE_DIR=str(cache),
            SCCACHE_ALLOW_INCREMENTAL="cache",
        )
        if os.name == "nt":
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                settings["SCCACHE_SERVER_PORT"] = str(listener.getsockname()[1])
        else:
            settings["SCCACHE_SERVER_UDS"] = str(runtime / "server")
        up, down = ["--start-server"], ["--stop-server"]
    else:
        settings.update(
            KACHE_CONFIG=str(config),
            KACHE_CACHE_DIR=str(cache),
            KACHE_RUNTIME_DIR=str(runtime),
            KACHE_CACHE_EXECUTABLES="1",
        )
        up, down = ["daemon", "start"], ["daemon", "stop"]
    service = env | settings
    host.run([binary, *up], home, extra=service, seconds=30)
    cleanup.callback(
        subprocess.run,
        [binary, *down],
        cwd=home,
        env=host.env | service,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        timeout=20,
        check=True,
    )
    return settings


def evidence(host, arm, home, env):
    require((home / "cache").is_dir(), f"{arm} did not use its private cache")
    if arm not in ("sccache", "kache"):
        return None
    args = (
        ["--show-stats", "--stats-format", "json"]
        if arm == "sccache"
        else ["--json", "stats"]
    )
    return json.loads(
        host.run([host.tools[arm]["path"], *args], home, extra=env, seconds=20)
    )
