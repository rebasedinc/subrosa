# Install the latest release of sr, or the release of the version in the first argument. Each release download has a 120-second deadline.
# A second argument gives the full Git revision that the release must state. The installer writes sr.exe only after each check passes.
#   irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1))) 0.1.0
param([string]$Version = '', [string]$Revision = '')
# A scope of its own, so `iex` leaves the preferences of the session as they are.
& {
    param([string]$Version, [string]$Revision)
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    if ($Version -notmatch '\A[0-9A-Za-z.+-]*\z') { throw 'Expected a version, such as 0.1.0' }
    if ([Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITECTURE', 'Machine') -ne 'AMD64') { throw 'This host has no release of sr' }
    $keygen = (Get-Command ssh-keygen.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (-not $keygen) {
        foreach ($registry in 'HKCU:\SOFTWARE\GitForWindows','HKLM:\SOFTWARE\GitForWindows') {
            $git = (Get-ItemProperty -LiteralPath $registry -Name InstallPath -ErrorAction SilentlyContinue).InstallPath
            if ($git) {
                $path = [IO.Path]::Combine($git, 'usr\bin\ssh-keygen.exe')
                if ([IO.File]::Exists($path)) { $keygen = $path; break }
            }
        }
    }
    if (-not $keygen) { throw 'Install the OpenSSH client or Git for Windows to verify the release signature' }
    $target = 'x86_64-pc-windows-msvc'
    $name = "subrosa-$target.zip"
    $bin = if ($env:SUBROSA_INSTALL) { $env:SUBROSA_INSTALL } else { Join-Path $env:USERPROFILE '.local\bin' }
    $releases = if ($env:SUBROSA_RELEASES) { $env:SUBROSA_RELEASES } else { 'https://github.com/rebasedinc/subrosa/releases' }
    $work = (New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid()))).FullName
    try {
        $archive = Join-Path $work $name
        if ($releases -like 'https://*') {
            # GitHub serves the files of the latest release, or of the tag of a version, below these paths.
            $from = if ($Version) { "$releases/download/subrosa-v$Version" } else { "$releases/latest/download" }
            # Windows PowerShell 5.1 uses TLS 1.2 only when the session asks for it.
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
            $client = New-Object Net.WebClient
            try {
                foreach ($file in $name, "$name.sha256.sig") {
                    $uri = [Uri]"$from/$file"
                    $download = $client.DownloadFileTaskAsync($uri, (Join-Path $work $file))
                    if (-not $download.Wait(120000)) {
                        $client.CancelAsync()
                        throw "Download of $uri exceeded 120 seconds"
                    }
                }
            } finally {
                $client.Dispose()
            }
        } else {
            [IO.File]::Copy([IO.Path]::Combine($releases, $name), $archive)
            [IO.File]::Copy([IO.Path]::Combine($releases, "$name.sha256.sig"), "$archive.sha256.sig")
        }
        $signers = Join-Path $work 'signers'
        [IO.File]::WriteAllText($signers, "loadingalias ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBTKsMmaEC5lI60gBO1YhukiNOVX1DSBS3F6ryas5qhf`n")
        $digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
        # ssh-keygen reads the message from a file, which holds its exact bytes. Windows PowerShell first writes the
        # preamble of the console input encoding to a redirected standard input. Under code page 65001, which the GitHub
        # runner sets, that preamble is a byte order mark, and the signature does not verify.
        [IO.File]::WriteAllBytes((Join-Path $work 'message'), [Text.Encoding]::ASCII.GetBytes("$digest  $name`n"))
        $info = New-Object Diagnostics.ProcessStartInfo
        $info.FileName = Join-Path $env:SystemRoot 'System32\cmd.exe'
        $info.Arguments = "/d /v:off /s /c `"`"$keygen`" -Y verify -f signers -I loadingalias -n loadingalias/subrosa:cargo-xtask-dist-build -s $name.sha256.sig < message`""
        $info.WorkingDirectory = $work
        $info.UseShellExecute = $false
        $verify = [Diagnostics.Process]::Start($info)
        try {
            if (-not $verify.WaitForExit(15000)) {
                # The tree ends: cmd, and ssh-keygen, which holds `message` open in the work directory. taskkill writes
                # to standard error for a process that ended first. Under 'Stop', Windows PowerShell makes that text a
                # terminating error in place of the timeout, so taskkill runs in its own scope under 'Continue'.
                & {
                    $ErrorActionPreference = 'Continue'
                    & (Join-Path $env:SystemRoot 'System32\taskkill.exe') /T /F /PID $verify.Id 2>&1 | Out-Null
                }
                $null = $verify.WaitForExit(5000)
                throw 'Receipt verification timed out'
            }
            if ($verify.ExitCode -ne 0) { throw 'Release receipt verification failed' }
        } finally {
            $verify.Dispose()
        }
        # The tar of Windows. The first `tar` on PATH can be GNU tar, as in Git Bash, which reads `C:` as a host name.
        & (Join-Path $env:SystemRoot 'System32\tar.exe') -xf $archive -C $work "subrosa-$target/sr.exe" "subrosa-$target/RELEASE"
        if ($LASTEXITCODE) { throw 'Archive extraction failed' }
        # The signed archive states its version and its revision on one line.
        $stated = [IO.File]::ReadAllText((Join-Path $work "subrosa-$target/RELEASE"))
        if ($stated -cnotmatch '\A([0-9A-Za-z.+-]+) ([0-9a-f]+)\n\z') { throw 'The release does not state its version and its revision' }
        $stated, $built = $Matches[1], $Matches[2]
        if ($Version -and $stated -cne $Version) { throw "The release holds version $stated, not version $Version" }
        if ($Revision -and $built -cne $Revision) { throw "The release is built from $built, not from $Revision" }
        "$digest  $name"
        New-Item -ItemType Directory -Force -Path $bin | Out-Null
        $sr = Join-Path $bin 'sr.exe'
        $stage = Join-Path $bin ".sr-install-$([guid]::NewGuid()).exe"
        try {
            [IO.File]::Copy((Join-Path $work "subrosa-$target/sr.exe"), $stage)
            if ([IO.File]::Exists($sr)) {
                # The new sr replaces the installed one, which need not start, and keeps it as sr-previous.
                & $stage --set "releases=$work" self update $stated
                if ($LASTEXITCODE) { throw 'Update failed' }
            } else {
                [IO.File]::Move($stage, $sr)
                "Installed sr $stated ($built) as $sr"
            }
        } finally {
            [IO.File]::Delete($stage)
        }
        # A new session runs this sr only when its directory comes first in the Path of the user.
        if (($env:Path -split ';') -notcontains $bin) {
            "$bin is not in Path. Add it for each new session:"
            "  [Environment]::SetEnvironmentVariable('Path', `"$bin;`" + [Environment]::GetEnvironmentVariable('Path', 'User'), 'User')"
        } else {
            $first = (Get-Command sr.exe -CommandType Application | Select-Object -First 1).Source
            if ($first -ne $sr) { Write-Warning "$first comes before $sr in Path" }
        }
    } finally {
        # A removal that fails warns, so the error of the install stays the error that the user sees.
        try { Remove-Item -Recurse -Force -LiteralPath $work -ErrorAction Stop } catch { Write-Warning "Cannot remove ${work}: $_" }
    }
} $Version $Revision
