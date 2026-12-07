# Writes the conformance cases of the reader of `.gitmodules` (src/vcs/modules.rs): each `<case>.gitmodules`, and the
# output of the oracle, `git config --file <case>.gitmodules --null --list`, as `<case>.list`. A case that git refuses
# gets an empty `<case>.error` in place of its list.
# Usage: python3 -I make.py [git]   (run in this directory; no configuration of the user: the oracle reads one file)
import os
import subprocess
import sys

CASES = {
    "basic": b'[submodule "a"]\n\tpath = a\n\turl = https://example.com/a.git\n',
    "case": b'[Submodule \t "Mixed Case"]\n\tPATH = lib/Mixed\n\tUrl = ../mixed.git\n',
    "escaped-name": b'[submodule "a \\"q\\" \\\\ b"]\n\tpath = q\n\turl = u\n',
    "values": b'[submodule "v"]\n\tpath = "  two  spaces  "\n\turl = a\\tb\\\\c\\"d\\be\n\tupdate = none\n',
    "comments": b'# a comment\n; another\n[submodule "c"] # after the header\n\tpath = c ; trailing\n'
                b'\turl = "x#y" # quoted hash\n',
    "continued": b'[submodule "l"]\n\tpath = one\\\n  two\n\turl =   lead and   inner\t tab  \n',
    "old-form": b'[submodule.Old]\n\tpath = old\n\turl = o\n',
    "repeated": b'[submodule "r"]\n\tpath = first\n\tpath = second\n\turl = u\n[submodule "r"]\n\turl = later\n',
    "crlf": b'[submodule "w"]\r\n\tpath = w\r\n\turl = w.git\r\n',
    "bom": b'\xef\xbb\xbf[submodule "b"]\n\tpath = b\n\turl = b\n',
    "no-newline": b'[submodule "n"]\n\tpath = n\n\turl = n.git',
    "other-sections": b'[core]\n\tbare = true\n[submodule "s"]\n\tpath = s\n\tbranch = main\n\turl = s.git\n'
                      b'[other "s"]\n\tpath = no\n',
    "no-value": b'[submodule "flag"]\n\tpath\n\turl = f\n',
    "two": b'[submodule "one"]\n\tpath = a/one\n\turl = ../one\n[submodule "two"]\n\tpath = b/two\n\turl = ./two\n'
           b'\tupdate = checkout\n',
    "bad-escape": b'[submodule "x"]\n\tpath = x\n\turl = a\\qb\n',
    "open-quote": b'[submodule "x"]\n\tpath = "open\n',
    "open-header": b'[submodule "x"\n\tpath = x\n',
    "no-equals": b'[submodule "x"]\n\tpath x\n',
    "digit-key": b'[submodule "x"]\n\tpath = x\n\t1url = u\n',
    "bad-section": b'[sub_module "x"]\n\tpath = x\n',
}

git = sys.argv[1] if len(sys.argv) > 1 else "git"
env = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, HOME=os.getcwd())
for name, text in CASES.items():
    path = f"{name}.gitmodules"
    with open(path, "wb") as out:
        out.write(text)
    for stale in (f"{name}.list", f"{name}.error"):
        if os.path.exists(stale):
            os.remove(stale)
    done = subprocess.run([git, "config", "--file", path, "--null", "--list"], env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL)
    if done.returncode == 0:
        with open(f"{name}.list", "wb") as out:
            out.write(done.stdout)
    else:
        open(f"{name}.error", "wb").close()
print(subprocess.run([git, "--version"], stdout=subprocess.PIPE, text=True).stdout.strip(), len(CASES), "cases")
