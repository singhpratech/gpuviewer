# gpuviewer one-line installer — Windows (x86_64 and ARM64).
#
#   irm https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.ps1 | iex
#
# What it does, in order: resolve the latest GitHub release (or -Version /
# $env:GPUVIEWER_VERSION) -> download the zip AND its SHA256SUMS file -> verify the
# checksum -> extract gpuviewer.exe (plus gpuviewer-gui.exe and gpuviewer-tray.exe from
# 0.3 on) into %LOCALAPPDATA%\Programs\gpuviewer -> add that directory to the USER Path
# (idempotent; never touches the machine Path) -> create a per-user Start-menu shortcut
# "gpuviewer" for the window app (skip with -NoShortcut). No admin rights required,
# nothing else is changed.
#
# SmartScreen note: the exe is not code-signed. Running it from a terminal does not
# trip SmartScreen the way double-clicking does; if Windows still flags it, choose
# "More info -> Run anyway". Integrity is covered the verifiable way instead: the
# SHA256 check below, plus GitHub build provenance on every artifact
# (gh attestation verify <file> -R singhpratech/gpuviewer).

[CmdletBinding()]
param(
    # Install this tag (e.g. v0.1.0) instead of the latest release.
    [string]$Version = $env:GPUVIEWER_VERSION,
    # Install directory (default: %LOCALAPPDATA%\Programs\gpuviewer).
    [string]$BinDir = $env:GPUVIEWER_BIN_DIR,
    # Do not create the Start-menu shortcut for gpuviewer-gui.exe.
    [switch]$NoShortcut,
    # Fetch the zip and SHA256SUMS from this URL instead of the GitHub release (a mirror,
    # or http://127.0.0.1:<port> - how release.yml runs this script against the assets it
    # just built). Needs -Version; the checksum is still verified.
    [string]$BaseUrl = $env:GPUVIEWER_BASE_URL
)

$ErrorActionPreference = 'Stop'
$Repo   = 'singhpratech/gpuviewer'
$Target = $null  # set from the machine's architecture below

# Windows PowerShell 5.1 defaults to TLS 1.0 on older boxes; GitHub requires 1.2+.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

# The MACHINE's architecture, not this PowerShell process's: an x64 PowerShell running
# under emulation on an ARM64 PC reports PROCESSOR_ARCHITECTURE=AMD64, and a 32-bit one on
# x64 reports 'x86' (with the true arch in PROCESSOR_ARCHITEW6432). OSArchitecture (.NET
# 4.7.1+, present on supported Windows) answers for the OS; the variables are the fallback.
$arch = $null
try { $arch = [string][System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture } catch { }
if (-not $arch) {
    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
}
switch -Regex ($arch) {
    '^(X64|AMD64)$' { $Target = 'x86_64-pc-windows-msvc' }
    '^(Arm64|ARM64)$' { $Target = 'aarch64-pc-windows-msvc' }
    default { throw "no prebuilt Windows $arch binary (x86_64 and ARM64 only) - build from source: cargo install --locked --git https://github.com/$Repo gpuviewer-tui" }
}

# --- resolve version -----------------------------------------------------------------
$buildHint = "Build from source instead: cargo install --locked --git https://github.com/$Repo gpuviewer-tui"
if ($BaseUrl -and -not $Version) {
    throw "-BaseUrl / GPUVIEWER_BASE_URL needs -Version (there is no 'latest' to ask a mirror for)"
}
if (-not $Version) {
    try {
        $Version = (Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest").tag_name
    } catch {
        # Tell 404 (no release yet) apart from 403 (rate limit) and transport failure, so a
        # rate-limited or offline user isn't told to build from source. PS 5.1 and 7 expose
        # the status differently; probe both.
        $code = $null
        if ($_.Exception.Response) {
            try { $code = [int]$_.Exception.Response.StatusCode } catch { $code = $null }
        }
        switch ($code) {
            404 { throw "no published release found yet - gpuviewer binaries appear with the first tagged release. $buildHint" }
            403 { throw "GitHub API rate limit hit (HTTP 403). Wait a bit and retry, or pin a known tag: irm ... | iex; or .\install.ps1 -Version v0.1.0" }
            default {
                if ($code) { throw "unexpected GitHub API response (HTTP $code). $buildHint" }
                else { throw "could not reach the GitHub API ($($_.Exception.Message)). Check connectivity, or pin a tag with -Version." }
            }
        }
    }
}
$plain = $Version -replace '^v', ''
Write-Host "installing gpuviewer $Version ($Target)"

# --- download + verify ----------------------------------------------------------------
$asset = "gpuviewer-$plain-$Target.zip"
$sums  = "SHA256SUMS-$Target"
$base  = if ($BaseUrl) { $BaseUrl.TrimEnd('/') } else { "https://github.com/$Repo/releases/download/$Version" }
$work  = Join-Path ([IO.Path]::GetTempPath()) "gpuviewer-install-$PID"
New-Item -ItemType Directory -Force -Path $work | Out-Null

try {
    Write-Host "downloading $asset ..."
    try {
        Invoke-WebRequest "$base/$asset" -OutFile (Join-Path $work $asset)
        Invoke-WebRequest "$base/$sums"  -OutFile (Join-Path $work $sums)
    } catch {
        throw "download failed from $base ($($_.Exception.Message)) - is $Version a real release tag? $buildHint"
    }

    Write-Host "verifying checksum ..."
    $expected = (Get-Content (Join-Path $work $sums)) |
        Where-Object { $_ -match [regex]::Escape($asset) } |
        ForEach-Object { ($_ -split '\s+')[0].ToLower() } |
        Select-Object -First 1
    if (-not $expected) { throw "checksum file does not list $asset - refusing to install" }
    $actual = (Get-FileHash (Join-Path $work $asset) -Algorithm SHA256).Hash.ToLower()
    if ($actual -ne $expected) {
        throw "SHA256 verification FAILED (expected $expected, got $actual) - refusing to install"
    }

    # --- install ----------------------------------------------------------------------
    if (-not $BinDir) {
        # LOCALAPPDATA is normally always set, but SYSTEM/service accounts and some CI hosts
        # leave it empty — Join-Path would then throw an opaque null-binding error.
        if (-not $env:LOCALAPPDATA) {
            throw "LOCALAPPDATA is not set; cannot pick a default install dir. Pass one with -BinDir or `$env:GPUVIEWER_BIN_DIR."
        }
        $BinDir = Join-Path $env:LOCALAPPDATA 'Programs\gpuviewer'
    }
    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    Expand-Archive -Path (Join-Path $work $asset) -DestinationPath $work -Force
    if (-not (Test-Path (Join-Path $work 'gpuviewer.exe'))) {
        throw "archive did not contain the expected binary (gpuviewer.exe)"
    }
    # gpuviewer.exe is mandatory; the window app and the tray ship from 0.3 on, so a
    # pinned older -Version simply has fewer files. Keep them together: the tray runs
    # gpuviewer.exe from its own folder.
    $installed = @()
    foreach ($name in 'gpuviewer.exe', 'gpuviewer-gui.exe', 'gpuviewer-tray.exe', 'README-windows.txt', 'THIRD-PARTY-NOTICES.txt', 'OFL.txt') {
        $from = Join-Path $work $name
        if (Test-Path $from) {
            Copy-Item $from (Join-Path $BinDir $name) -Force
            $installed += $name
            Write-Host "installed: $(Join-Path $BinDir $name)"
        }
    }

    # --- Start-menu shortcut (per-user, idempotent) -------------------------------------
    # %APPDATA%\Microsoft\Windows\Start Menu\Programs is the current user's Start-menu
    # folder: no admin, and Start-menu search finds "gpuviewer" from then on.
    $gui = Join-Path $BinDir 'gpuviewer-gui.exe'
    if (-not $NoShortcut -and ($installed -contains 'gpuviewer-gui.exe') -and $env:APPDATA) {
        $programs = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
        New-Item -ItemType Directory -Force -Path $programs | Out-Null
        $lnk = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $programs 'gpuviewer.lnk'))
        $lnk.TargetPath = $gui
        $lnk.WorkingDirectory = $BinDir
        $lnk.Description = 'gpuviewer - the GPU task manager that remembers'
        $lnk.Save()
        Write-Host "Start menu: added 'gpuviewer' (the window app)"
    }

    # --- user PATH (idempotent, user scope only) ---------------------------------------
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($userPath -split ';') -notcontains $BinDir) {
        # On a fresh account the user Path can be empty; avoid writing a leading ';'.
        $newPath = if ($userPath) { "$userPath;$BinDir" } else { $BinDir }
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        $env:Path = "$env:Path;$BinDir"   # current session too
        Write-Host "added $BinDir to your user Path (new terminals pick it up automatically)"
    }

    Write-Host ''
    Write-Host 'run: gpuviewer            (live TUI - already recording)'
    Write-Host '     gpuviewer demo       (8h simulated incident, opens at the throttle onset)'
    if ($installed -contains 'gpuviewer-gui.exe') {
        Write-Host '     gpuviewer-gui        (the desktop window app - also in the Start menu)'
        Write-Host '     gpuviewer-tray       (background recorder in the notification area)'
    }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
