# Bootstrap installer for `cdlvsm` on Windows, from GitHub Releases.
#
#   powershell -ExecutionPolicy Bypass -c "irm https://raw.githubusercontent.com/codelovesme/cdlvsm/main/install.ps1 | iex"
#
# The Windows counterpart of install.sh: it installs the `cdlvsm` binary,
# which then installs everything else (`cdlvsm install code`, etc.).
#
# Env vars:
#   CDLVSM_CLI_VERSION  pin the cdlvsm build to install (e.g. v0.13.0) instead
#                       of latest.
#   PREFIX              install root (default: %LOCALAPPDATA%\cdlvsm); the
#                       binary goes in $PREFIX\bin, which is added to the
#                       user's PATH.
#   CDLVSM_ARCHIVE      install this local cdlvsm-*.tar.gz instead of
#                       downloading one (how a build is tried before release)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Repo = 'codelovesme/cdlvsm'
$Prefix = if ($env:PREFIX) { $env:PREFIX } else { Join-Path $env:LOCALAPPDATA 'cdlvsm' }
$BinDir = Join-Path $Prefix 'bin'

# --- Platform -------------------------------------------------------------
# The same `<arch>-<os>` names cdlvsm uses for every package. Under x64
# emulation on an ARM machine PROCESSOR_ARCHITEW6432 holds the real one.
$cpu = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
switch ($cpu) {
    'AMD64' { $arch = 'x86_64' }
    'ARM64' { $arch = 'aarch64' }
    default {
        Write-Error "cdlvsm has no prebuilt binary for a $cpu processor. Build from source instead - see https://github.com/$Repo#building-from-source"
    }
}
$platform = "$arch-windows"

# Windows 10 and later ship tar; use that one, not another tar on PATH.
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
if (-not (Test-Path $tar)) {
    Write-Error "tar.exe was not found in System32 (it ships with Windows 10 1803 and later)."
}

# --- Resolve version ------------------------------------------------------
if ($env:CDLVSM_ARCHIVE) {
    $tag = 'local'
} elseif ($env:CDLVSM_CLI_VERSION) {
    $tag = $env:CDLVSM_CLI_VERSION
} else {
    Write-Host 'Fetching latest release info...'
    try {
        $tag = (Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest").tag_name
    } catch {
        # The API allows 60 requests an hour per address; the web page, which
        # redirects to .../releases/tag/<tag>, has no such limit.
        $page = Invoke-WebRequest "https://github.com/$Repo/releases/latest" -UseBasicParsing
        $final = if ($page.BaseResponse.RequestMessage) { $page.BaseResponse.RequestMessage.RequestUri } else { $page.BaseResponse.ResponseUri }
        $tag = ($final.AbsoluteUri -split '/releases/tag/')[1]
    }
    if (-not $tag) { Write-Error 'could not determine the latest release version.' }
}

# --- Download + extract ---------------------------------------------------
$asset = "cdlvsm-$tag-$platform.tar.gz"
$url = "https://github.com/$Repo/releases/download/$tag/$asset"
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("cdlvsm-" + [System.Guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    if ($env:CDLVSM_ARCHIVE) {
        Copy-Item $env:CDLVSM_ARCHIVE (Join-Path $tmp $asset)
    } else {
        Write-Host "Downloading $url..."
        try {
            Invoke-WebRequest -Uri $url -OutFile (Join-Path $tmp $asset) -UseBasicParsing
        } catch {
            Write-Error "cdlvsm $tag is not built for $platform (no $asset in the release)."
        }
    }
    & $tar -xzf (Join-Path $tmp $asset) -C $tmp
    if ($LASTEXITCODE -ne 0) { Write-Error "could not extract $asset" }
    $stage = Get-ChildItem -Path $tmp -Directory -Filter 'cdlvsm-*' | Select-Object -First 1
    if (-not $stage) { Write-Error 'unexpected archive layout - no cdlvsm-* directory found.' }

    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    $exe = Join-Path $BinDir 'cdlvsm.exe'
    # A running cdlvsm.exe cannot be overwritten, but it can be moved aside.
    if (Test-Path $exe) {
        $old = Join-Path $BinDir '.cdlvsm-old.exe'
        Remove-Item -Force -ErrorAction SilentlyContinue $old
        Move-Item -Force $exe $old
    }
    Copy-Item (Join-Path $stage.FullName 'cdlvsm.exe') $exe
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
}

Write-Host ''
Write-Host "Installed to ${BinDir}:"
& $exe --version

# --- PATH -----------------------------------------------------------------
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$entries = if ($userPath) { $userPath -split ';' } else { @() }
if ($entries -notcontains $BinDir) {
    $newPath = if ($userPath) { "$BinDir;$userPath" } else { $BinDir }
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
    Write-Host ''
    Write-Host "Added $BinDir to your PATH; open a new terminal for it to take effect."
}
$env:Path = "$BinDir;$env:Path"

Write-Host ''
Write-Host 'Next: cdlvsm install code'
