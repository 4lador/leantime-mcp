$ErrorActionPreference = "Stop"

# Old Windows PowerShell 5.1 stacks may still negotiate TLS 1.0/1.1 and fail
# against GitHub ("the underlying connection was closed"). Forcing TLS 1.2 is
# a no-op on pwsh 7+.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch { }

$Repo = "4lador/leantime-mcp"
$BinaryName = "leantmcp"
$InstallDir = Join-Path $env:USERPROFILE ".local\bin"

function Write-Info($msg)  { Write-Host -ForegroundColor Green "-> $msg" }
function Write-Warn($msg)  { Write-Host -ForegroundColor Yellow "! $msg" }
function Write-Err($msg)   { Write-Host -ForegroundColor Red "X $msg"; exit 1 }

function Get-Arch {
    # $env:PROCESSOR_ARCHITECTURE is set by the OS for every process and works
    # identically on Windows PowerShell 5.1 and pwsh 7+. The previous choice,
    # [Runtime.InteropServices.RuntimeInformation]::OSArchitecture, does not
    # resolve on .NET Framework < 4.7.1 and crashed the README one-liner under
    # PS 5.1 with "You cannot call a method on a null-valued expression"
    # (reproduced 2026-12-11, SPEC-017).
    $arch = $env:PROCESSOR_ARCHITECTURE
    if ($arch -eq "x86" -and $env:PROCESSOR_ARCHITEW6432) {
        # 32-bit PowerShell on a 64-bit OS: WOW64 carries the real arch.
        $arch = $env:PROCESSOR_ARCHITEW6432
    }
    switch ($arch) {
        "AMD64" { return "x86_64" }
        "ARM64" {
            Write-Err "Windows ARM64 build not published yet — open an issue if you need it: https://github.com/4lador/leantime-mcp/issues"
        }
        default { Write-Err "Unsupported architecture: $arch" }
    }
}

function Get-LatestVersion {
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "leantmcp-installer" }
    return $release.tag_name
}

function Test-UserPathHas([string]$dir) {
    # True when the user PATH already contains $dir — checked both raw
    # (unexpanded registry value, may hold %VAR% entries) and expanded.
    # Best effort: on any failure (non-Windows, exotic registry state) return
    # $false and let the caller fall back to printing the manual command.
    try {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $false)
        if ($key) {
            try {
                $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                if (($raw -split ';') -contains $dir) { return $true }
            } finally { $key.Close() }
        }
        $expanded = [string][System.Environment]::GetEnvironmentVariable('Path', 'User')
        return (($expanded -split ';') -contains $dir)
    } catch {
        return $false
    }
}

function Set-UserPathEntry([string]$dir) {
    # Append $dir to the user PATH through the registry API, NOT through
    # [Environment]::SetEnvironmentVariable — the latter rewrites the value as
    # REG_SZ and silently breaks %VAR% entries (REG_EXPAND_SZ semantics lost).
    # The existing value kind is preserved. Returns $true when the entry is
    # present after the call (added or already there), $false on any failure.
    try {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
        if (-not $key) { return $false }
        try {
            $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString
            if ($key.GetValueNames() -contains 'Path') {
                $kind = $key.GetValueKind('Path')
            }
            $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $entries = @($raw -split ';' | Where-Object { $_.Trim() -ne '' })
            if ($entries -contains $dir) { return $true }
            $trimmed = $raw.Trim()
            if ($trimmed -eq '') { $new = $dir } else { $new = $trimmed.TrimEnd(';') + ';' + $dir }
            $key.SetValue('Path', $new, $kind)
            return $true
        } finally { $key.Close() }
    } catch {
        return $false
    }
}

function Broadcast-EnvironmentChange {
    # Explorer only learns about registry environment changes through
    # WM_SETTINGCHANGE; without the broadcast, terminals launched from the
    # taskbar/Start menu inherit Explorer's stale environment and miss the new
    # PATH until sign-out — the exact trap that left users with "leantmcp is
    # not recognized" in a brand-new window (SPEC-017). Best effort: any
    # failure here is non-fatal.
    try {
        if (-not ('Win32.NativeMethods' -as [Type])) {
            Add-Type -Namespace Win32 -Name NativeMethods -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Auto)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
'@ | Out-Null
        }
        $result = [UIntPtr]::Zero
        [Win32.NativeMethods]::SendMessageTimeout([IntPtr]0xFFFF, 0x001A, [UIntPtr]::Zero, 'Environment', 0x0002, 2000, [ref]$result) | Out-Null
    } catch { }
}

$arch = Get-Arch

Write-Info "Detecting latest version..."
$version = Get-LatestVersion
if (-not $version) { Write-Err "Could not determine latest version" }
Write-Info "Latest version: $version"

$artifactName = "$BinaryName-windows-$arch.exe"
$url = "https://github.com/$Repo/releases/download/$version/$artifactName"
$dest = Join-Path $InstallDir "$BinaryName.exe"

Write-Info "Downloading $url..."
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
# Download to a temp file first: writing directly over a running executable
# fails on Windows (the file is locked while the MCP server is running).
$tmpDest = "$dest.tmp"
try {
    Invoke-WebRequest -Uri $url -OutFile $tmpDest
} catch {
    if (Test-Path $tmpDest) { Remove-Item -Force $tmpDest }
    Write-Err "Download failed: $_"
}

# Integrity: verify the published SHA-256 before installing anything.
$tmpSha = "$dest.sha256.tmp"
try {
    Invoke-WebRequest -Uri "$url.sha256" -OutFile $tmpSha
} catch {
    if (Test-Path $tmpDest) { Remove-Item -Force $tmpDest }
    if (Test-Path $tmpSha) { Remove-Item -Force $tmpSha }
    Write-Err "Could not download the checksum ($url.sha256)"
}
$expected = (Get-Content $tmpSha | Select-Object -First 1) -split '\s+' | Select-Object -First 1
Remove-Item -Force $tmpSha
if (-not $expected) {
    if (Test-Path $tmpDest) { Remove-Item -Force $tmpDest }
    Write-Err "Checksum file is empty"
}
$actual = (Get-FileHash -Algorithm SHA256 $tmpDest).Hash.ToLower()
if ($actual -ne $expected.ToLower()) {
    Remove-Item -Force $tmpDest
    Write-Err "Checksum mismatch (expected $expected, got $actual) - download corrupted, aborted"
}

try {
    Move-Item -Force -Path $tmpDest -Destination $dest
} catch {
    if (Test-Path $tmpDest) { Remove-Item -Force $tmpDest }
    Write-Err "Install failed: $_"
}

Write-Info "Installed $BinaryName $version to $dest"

# PATH: actually persist the install dir instead of printing a suggestion —
# the printed variant left users with "leantmcp is not recognized" right
# after a "successful" install, and copying the command did not help the
# current session either (a running shell never re-reads the User PATH;
# SPEC-017, reproduced 2026-12-11).
if (Test-UserPathHas $InstallDir) {
    Write-Info "PATH ok: $InstallDir already on your user PATH"
} else {
    if (Set-UserPathEntry $InstallDir) {
        Broadcast-EnvironmentChange
        Write-Info "PATH updated: $InstallDir added to your user PATH"
    } else {
        Write-Warn "Could not update your user PATH automatically. Add it manually:"
        Write-Host ""
        Write-Host "  [System.Environment]::SetEnvironmentVariable('Path', [System.Environment]::GetEnvironmentVariable('Path', 'User') + ';$InstallDir', 'User')"
        Write-Host ""
    }
}

# Make the current session work immediately: irm | iex runs inside the
# user's shell, so 'leantmcp setup' right after must just work.
if (($env:Path -split ';') -notcontains $InstallDir) {
    $env:Path = "$env:Path;$InstallDir"
}

Write-Info "Run '$BinaryName setup' to configure for opencode (default harness)"
Write-Info "Other harnesses: '$BinaryName setup --help' — claude-code, claude-desktop, cursor, codex, hermes"
