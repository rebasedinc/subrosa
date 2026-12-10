#!/bin/sh
# Install the latest release of sr, or the release of the version in the first argument. Each release download has a 120-second deadline.
# A second argument gives the full Git revision that the release must state. The installer writes sr only after each check passes.
#   curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh
#   curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh -s -- 0.1.0
set -eu
# sh reads the whole block before it runs a line of it, so a download that stops early runs nothing.
{
    fail() { printf '%s\n' "$*" >&2; exit 1; }
    version=${1:-} revision=${2:-}
    case $version in *[!0-9A-Za-z.+-]*) fail 'expected a version, such as 0.1.0' ;; esac
    command -v ssh-keygen >/dev/null 2>&1 || fail 'install OpenSSH to verify the release signature'
    case "$(uname -s) $(uname -m)" in
        'Darwin arm64') target=aarch64-apple-darwin ;;
        'Linux x86_64'|'Linux aarch64')
            abi=musl
            libc=$(getconf GNU_LIBC_VERSION 2>/dev/null) || libc=
            case $libc in
                'glibc 2.'*) minor=${libc#glibc 2.}; [ "${minor%%.*}" -lt 17 ] || abi=gnu ;;
                'glibc '[3-9].*) abi=gnu ;;
            esac
            target="$(uname -m)-unknown-linux-$abi" ;;
        *) fail 'this host has no release of sr' ;;
    esac
    name=subrosa-$target.tar.gz
    bin=${SUBROSA_INSTALL:-"$HOME/.local/bin"}
    case $bin in /*) ;; *) bin="$PWD/$bin" ;; esac
    releases=${SUBROSA_RELEASES:-https://github.com/rebasedinc/subrosa/releases}
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    case $releases in
        https://*)
            # GitHub serves the files of the latest release, or of the tag of a version, below these paths.
            if [ -n "$version" ]; then from=$releases/download/subrosa-v$version; else from=$releases/latest/download; fi
            for file in "$name" "$name.sha256.sig"; do
                curl -fsSL --max-time 120 --proto '=https' --proto-redir '=https' --tlsv1.2 -o "$work/$file" "$from/$file" ||
                    fail "cannot download $from/$file"
            done
            ;;
        *) cp "$releases/$name" "$releases/$name.sha256.sig" "$work/" ;;
    esac
    cd "$work"
    printf '%s\n' 'loadingalias ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBTKsMmaEC5lI60gBO1YhukiNOVX1DSBS3F6ryas5qhf' > signers
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$name" > checksum; else shasum -a 256 "$name" > checksum; fi
    ssh-keygen -Y verify -f signers -I loadingalias -n loadingalias/subrosa:cargo-xtask-dist-build -s "$name.sha256.sig" < checksum
    # The signed archive states its version and its revision on one line.
    stated=$(tar -xOzf "$name" "subrosa-$target/RELEASE")
    case $stated in *' '*) ;; *) fail 'the release does not state its version and its revision' ;; esac
    built=${stated#* } stated=${stated%% *}
    [ -z "$version" ] || [ "$stated" = "$version" ] || fail "the release holds version $stated, not version $version"
    [ -z "$revision" ] || [ "$built" = "$revision" ] || fail "the release is built from $built, not from $revision"
    cat checksum
    mkdir -p "$bin"
    stage=$(mktemp "$bin/.sr-install.XXXXXXXX")
    trap 'rm -f "$stage"; rm -rf "$work"' EXIT
    tar -xOzf "$name" "subrosa-$target/sr" > "$stage"
    chmod 755 "$stage"
    if [ -e "$bin/sr" ]; then
        # The new sr replaces the installed one, which need not start, and keeps it as sr-previous.
        SUBROSA_RELEASES=$work "$stage" self update "$stated"
    else
        ln "$stage" "$bin/sr"
        printf 'Installed sr %s (%s) as %s/sr\n' "$stated" "$built" "$bin"
    fi
    # A new shell runs this sr only when its directory comes first in PATH.
    case ":$PATH:" in
        *":$bin:"*)
            first=$(command -v sr)
            [ "$first" = "$bin/sr" ] || printf 'warning: %s comes before %s/sr in PATH\n' "$first" "$bin" >&2
            ;;
        *)
            # shellcheck disable=SC2016 # The line that the user adds expands PATH in the shell of the user.
            printf '%s is not in PATH. Add this line to the startup file of your shell:\n  export PATH="%s:$PATH"\n' "$bin" "$bin"
            ;;
    esac
}
