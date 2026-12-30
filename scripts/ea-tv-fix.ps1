# ea-tv manual update / cleanup v1 (after the 0.8.0 -> 0.8.1 self-update incident).
# What it does:
#   1. Shows all ea-tv-server.exe processes and the currently running version.
#   2. Downloads the newest ea-tv-server.exe from GitHub Releases and verifies
#      size + SHA256 BEFORE touching anything (a failed download changes nothing).
#   3. Stops ALL ea-tv-server.exe processes (including zombie leftovers).
#   4. Backs up the current exe as ea-tv-server.old.exe, installs the new one,
#      removes stale markers (.rejected.exe, updates\applied|attempts|rejected)
#      and the stale cached server exe (the server re-downloads it by itself).
#   5. Starts the server (hidden window) and verifies /api/version.
# Run: right-click -> "Run with PowerShell". UAC prompt appears - click Yes.
# Report: ea-tv-fix-<date>.txt next to this script. Send it back.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try { [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 } catch {}

# --- self-elevate -------------------------------------------------------------
$identity0 = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal0 = New-Object Security.Principal.WindowsPrincipal($identity0)
if (-not $principal0.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host "Administrator rights needed - relaunching with UAC. Click 'Yes'."
    $scriptPath = $PSCommandPath
    if (-not $scriptPath) { $scriptPath = $MyInvocation.MyCommand.Path }
    Start-Process powershell.exe -Verb RunAs -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$scriptPath`""
    exit
}

# --- output collection ---------------------------------------------------------
$scriptDir = $PSScriptRoot
if (-not $scriptDir) { $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $scriptDir) { $scriptDir = (Get-Location).Path }
$outFile = Join-Path $scriptDir ("ea-tv-fix-" + (Get-Date -Format "yyyy-MM-dd_HH-mm-ss") + ".txt")
$lines = New-Object System.Collections.ArrayList
function Log { param([string]$Text = "") [void]$lines.Add([string]$Text); Write-Host $Text }
function Finish {
    Set-Content -Path $outFile -Value $lines -Encoding UTF8
    Write-Host ""
    Write-Host "=== Report written to: $outFile ==="
}

Log "=== ea-tv manual update: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') ==="
Log "User: $([Security.Principal.WindowsIdentity]::GetCurrent().Name)"
Log ""

try {

# --- PART 2: find install dir, show current state ------------------------------
$installDir = $null
$procs = @(Get-Process -Name "ea-tv-server" -ErrorAction SilentlyContinue)
Log "Running ea-tv-server processes: $($procs.Count)"
$paths = @()
foreach ($p in $procs) {
    $exe = "?"
    $started = "?"
    try { if ($p.Path) { $exe = $p.Path; $paths += $exe } } catch {}
    try { $started = $p.StartTime.ToString("yyyy-MM-dd HH:mm:ss") } catch {}
    Log ("  PID {0}  started {1}  exe {2}" -f $p.Id, $started, $exe)
}
$paths = @($paths | Select-Object -Unique)
if ($paths.Count -eq 1) { $installDir = Split-Path -Parent $paths[0] }
if (-not $installDir) {
    Log "Cannot take the dir from processes - searching Desktop folders of all users..."
    $found = @()
    foreach ($u in @(Get-ChildItem "C:\Users" -Directory -ErrorAction SilentlyContinue)) {
        $cand = Join-Path $u.FullName "ea-tv-server.exe"
        if (Test-Path $cand) { $found += $cand }
    }
    if ($found.Count -eq 1) {
        $installDir = Split-Path -Parent $found[0]
        Log "Found exe: $($found[0])"
    } elseif ($found.Count -gt 1) {
        Log "FATAL: several ea-tv-server.exe found, cannot pick one:"
        foreach ($f in $found) { Log "  $f" }
        Finish
        exit 1
    }
}
if (-not $installDir) {
    Log "FATAL: no running server and no ea-tv-server.exe on any Desktop - aborting."
    Finish
    exit 1
}
Log ""
Log "Install directory: $installDir"
$exePath = Join-Path $installDir "ea-tv-server.exe"
$dataDir = Join-Path $installDir "data"
$updatesDir = Join-Path $dataDir "updates"
if (-not (Test-Path $exePath)) {
    Log "FATAL: exe not found: $exePath"
    Finish
    exit 1
}
$m = Get-Item $exePath
$curHash = (Get-FileHash -Path $exePath -Algorithm SHA256).Hash.ToLower()
Log ("Current exe: {0} bytes, mtime {1}" -f $m.Length, $m.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss"))
Log ("Current SHA256: $curHash")
$oldVersion = "?"
try {
    $v = Invoke-RestMethod -Uri "http://127.0.0.1:8080/api/version" -TimeoutSec 5 -UseBasicParsing
    $oldVersion = $v.version
} catch {
    Log "Could not query the running server version: $_"
}
Log "Version reported by the running server: $oldVersion"

# --- PART 3: download newest release, verify BEFORE touching anything ----------
Log ""
$tmp = Join-Path $env:TEMP ("ea-tv-fix-" + (Get-Date -Format "yyyyMMdd-HHmmss") + "-" + $PID)
New-Item -ItemType Directory -Path $tmp -Force | Out-Null
$rel = $null
try {
    $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/gavriloff-ui/ea-tv/releases/latest" -TimeoutSec 30 -UseBasicParsing
} catch {
    Log "FATAL: GitHub API unreachable: $_"
    Finish
    exit 1
}
$tag = [string]$rel.tag_name
$ver = $tag.TrimStart("v")
Log ("Latest release: $tag")
$asset = $null
$sumsAsset = $null
foreach ($a in @($rel.assets)) {
    if ($a.name -eq "ea-tv-server.exe") { $asset = $a }
    if ($a.name -eq "SHA256SUMS.txt") { $sumsAsset = $a }
}
if (-not $asset) {
    Log "FATAL: release $tag has no ea-tv-server.exe asset - aborting (nothing changed)."
    Finish
    exit 1
}
$exeTmp = Join-Path $tmp "ea-tv-server.exe"
try {
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $exeTmp -TimeoutSec 300 -UseBasicParsing
} catch {
    Log "FATAL: download failed: $_ (nothing changed)"
    Finish
    exit 1
}
$dl = Get-Item $exeTmp
Log ("Downloaded ea-tv-server.exe: {0} bytes (release says {1})" -f $dl.Length, $asset.size)
if ($dl.Length -ne [long]$asset.size) {
    Log "FATAL: downloaded size does not match the release - aborting (nothing changed)."
    Finish
    exit 1
}
$expectedHash = $null
if ($sumsAsset) {
    $sumsPath = Join-Path $tmp "SHA256SUMS.txt"
    try {
        Invoke-WebRequest -Uri $sumsAsset.browser_download_url -OutFile $sumsPath -TimeoutSec 60 -UseBasicParsing
    } catch {
        Log "FATAL: could not download SHA256SUMS.txt: $_ (nothing changed)"
        Finish
        exit 1
    }
    foreach ($line in @(Get-Content $sumsPath)) {
        if ($line -match '^([0-9a-fA-F]{64})\s+\*?ea-tv-server\.exe\s*$') { $expectedHash = $Matches[1].ToLower() }
    }
    if (-not $expectedHash) {
        Log "FATAL: SHA256SUMS.txt has no entry for ea-tv-server.exe - aborting (nothing changed)."
        Finish
        exit 1
    }
    $actualHash = (Get-FileHash -Path $exeTmp -Algorithm SHA256).Hash.ToLower()
    Log "SHA256 expected: $expectedHash"
    Log "SHA256 actual  : $actualHash"
    if ($actualHash -ne $expectedHash) {
        Log "FATAL: hash mismatch - download corrupted, aborting (nothing changed)."
        Finish
        exit 1
    }
    Log "Hash check: OK"
} else {
    Log "WARNING: release has no SHA256SUMS.txt - skipping hash check (size check only)."
}

# --- PART 4: stop all processes, swap exe, clean markers/cache -----------------
Log ""
Log "Stopping ea-tv-server processes..."
$procs = @(Get-Process -Name "ea-tv-server" -ErrorAction SilentlyContinue)
foreach ($p in $procs) {
    Log ("  stopping PID {0}" -f $p.Id)
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
}
$waitedMs = 0
while ((@(Get-Process -Name "ea-tv-server" -ErrorAction SilentlyContinue)).Count -gt 0 -and $waitedMs -lt 15000) {
    Start-Sleep -Milliseconds 500
    $waitedMs += 500
}
$left = @(Get-Process -Name "ea-tv-server" -ErrorAction SilentlyContinue)
if ($left.Count -gt 0) {
    Log "FATAL: some processes refuse to stop: $(($left | ForEach-Object { $_.Id }) -join ', ')"
    Log "The exe is still in use - aborting before any file changes."
    Finish
    exit 1
}
Log "All processes stopped."

$oldExe = Join-Path $installDir "ea-tv-server.old.exe"
$rejExe = Join-Path $installDir "ea-tv-server.rejected.exe"
if (Test-Path $rejExe) {
    Remove-Item $rejExe -Force
    Log "Removed leftover: ea-tv-server.rejected.exe"
}
if (Test-Path $oldExe) { Remove-Item $oldExe -Force }
try {
    Rename-Item -Path $exePath -NewName "ea-tv-server.old.exe" -ErrorAction Stop
    Log "Current exe backed up as ea-tv-server.old.exe"
} catch {
    Log "FATAL: could not back up the current exe: $_"
    Finish
    exit 1
}
$installed = $false
foreach ($delayMs in @(0, 300, 600, 1200, 2400)) {
    if ($delayMs -gt 0) { Start-Sleep -Milliseconds $delayMs }
    try {
        Copy-Item -Path $exeTmp -Destination $exePath -ErrorAction Stop
        $installed = $true
        break
    } catch {
        Log "copy attempt failed: $_"
    }
}
if (-not $installed) {
    Log "FATAL: could not install the new exe - restoring the backup."
    Rename-Item -Path $oldExe -NewName "ea-tv-server.exe" -ErrorAction SilentlyContinue
    Finish
    exit 1
}
$ni = Get-Item $exePath
Log ("Installed: {0} bytes, mtime {1}" -f $ni.Length, $ni.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss"))
$newHash = (Get-FileHash -Path $exePath -Algorithm SHA256).Hash.ToLower()
if ($expectedHash -and ($newHash -ne $expectedHash)) {
    Log "FATAL: installed exe hash does not match the release!"
    Finish
    exit 1
}
if ($expectedHash) { Log "Installed hash: OK ($newHash)" }

Log ""
Log "Cleaning update markers and stale cache in: $updatesDir"
if (Test-Path $updatesDir) {
    foreach ($name in @("applied", "attempts", "rejected")) {
        $f = Join-Path $updatesDir $name
        if (Test-Path $f) {
            Remove-Item $f -Force
            Log "  removed marker: $name"
        }
    }
    foreach ($f in @(Get-ChildItem $updatesDir -Filter "*.part" -ErrorAction SilentlyContinue)) {
        Remove-Item $f.FullName -Force
        Log ("  removed partial download: {0}" -f $f.Name)
    }
    # Stale cached server exe from the incident: the server re-downloads it
    # on its first update check (fresh cache = no risk of a wrong binary).
    foreach ($name in @("ea-tv-server.exe", "ea-tv-server.exe.version")) {
        $f = Join-Path $updatesDir $name
        if (Test-Path $f) {
            Remove-Item $f -Force
            Log "  removed stale cache file: updates\$name"
        }
    }
} else {
    Log "  (no updates directory - nothing to clean)"
}

# --- PART 5: start the server, verify the version ------------------------------
Log ""
Log "Starting the server (hidden window, account: $([Security.Principal.WindowsIdentity]::GetCurrent().Name))..."
Start-Process -FilePath $exePath -WorkingDirectory $installDir -WindowStyle Hidden
$newVersion = "?"
$ok = $false
for ($i = 0; $i -lt 40; $i++) {
    Start-Sleep -Milliseconds 500
    try {
        $v = Invoke-RestMethod -Uri "http://127.0.0.1:8080/api/version" -TimeoutSec 3 -UseBasicParsing
        $newVersion = [string]$v.version
        if ($newVersion -eq $ver) { $ok = $true; break }
    } catch {}
}
if ($ok) {
    Log "Server is up: version $newVersion (expected $ver) - SUCCESS"
} else {
    Log "WARNING: server did not report the expected version (got '$newVersion', expected '$ver')."
    Log "Look at server.log.* files in: $dataDir\logs - and send this report back."
}
Log ""
Log "Processes after start:"
foreach ($p in @(Get-Process -Name "ea-tv-server" -ErrorAction SilentlyContinue)) {
    $exe = "?"
    try { if ($p.Path) { $exe = $p.Path } } catch {}
    Log ("  PID {0}  exe {1}" -f $p.Id, $exe)
}
Log ""
Log "Summary: version $oldVersion -> $newVersion"
if ($ok) { Log "RESULT: SUCCESS - the machine is fixed." } else { Log "RESULT: NEEDS ATTENTION - send the report." }
Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue

} catch {
    Log ""
    Log "FATAL (unexpected): $_"
    Log $_.ScriptStackTrace
}

Finish
