"""Check the offline problem report of one native release archive."""
import ctypes
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time
from urllib.parse import parse_qs, urlsplit


def verify(binary, target, revision):
    binary = Path(binary).resolve(strict=True)
    system = platform.system()

    def read(*args):
        return subprocess.check_output(args, text=True, timeout=15).strip()

    glibc = None
    write_rule = True
    if system == "Linux":
        version = platform.release()
        cpus = int(read("nproc"))
        memory = os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE") >> 20
        if target.endswith("-gnu"):
            glibc = read("getconf", "GNU_LIBC_VERSION").split()[1]
        # Both release architectures assign syscall 444 to landlock_create_ruleset.
        write_rule = ctypes.CDLL(None).syscall(444, None, 0, 1) >= 2
    elif system == "Darwin":
        version = read("sw_vers", "-productVersion")
        cpus = int(read("sysctl", "-n", "hw.logicalcpu"))
        memory = int(read("sysctl", "-n", "hw.memsize")) >> 20
    else:
        assert system == "Windows"
        cpus = os.cpu_count()
        powershell = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command"]
        version, kib = read(*powershell, "$os=Get-CimInstance Win32_OperatingSystem; $os.Version; $os.TotalVisibleMemorySize").splitlines()
        memory = int(kib) >> 10
        os.environ.update(REPORT_EXE=str(binary), REPORT_RULE=f"subrosa-report-{os.getpid()}")
        read(*powershell, "$ErrorActionPreference='Stop'; "
             "foreach ($p in Get-NetConnectionProfile) { $name=$p.NetworkCategory -replace 'DomainAuthenticated','Domain'; "
             "if (!(Get-NetFirewallProfile -Name $name -PolicyStore ActiveStore).Enabled) { throw 'Active firewall profile is off' } }; "
             "New-NetFirewallRule -Name $env:REPORT_RULE -DisplayName $env:REPORT_RULE -Program $env:REPORT_EXE "
             "-Direction Outbound -Action Block -Profile Any | Out-Null")
    try:
        with tempfile.TemporaryDirectory() as empty:
            def report(*args):
                start = time.monotonic()
                result = subprocess.run([binary, *args], cwd=empty, text=True, capture_output=True, timeout=1)
                elapsed = time.monotonic() - start
                assert elapsed < 1, (args, elapsed)
                return result

            human = report("report")
            human.check_returncode()
            link = urlsplit(human.stderr.splitlines()[-1])
            assert (link.scheme, link.netloc, link.path) == ("https", "github.com", "/rebasedinc/subrosa/issues/new")
            assert parse_qs(link.query) == {"template": ["problem.yml"], "report": [human.stdout]}
            result = report("--format", "json", "report", "sr5076")
            result.check_returncode()
            record = json.loads(result.stdout)
            expected = dict(revision=revision, target=target, os_version=version, cpus=cpus, memory_mib=memory,
                            glibc=glibc, write_rule=write_rule, code="SR5076")
            for key, value in expected.items():
                assert record[key] == value, (key, record[key], value)
            invalid = report("report", "SR12")
            assert invalid.returncode == 2 and "SR0007" in invalid.stderr, invalid
            print(json.dumps(record))
    finally:
        if system == "Windows":
            read(*powershell, "Remove-NetFirewallRule -Name $env:REPORT_RULE -ErrorAction Stop")


if __name__ == "__main__":
    verify(*sys.argv[1:])
