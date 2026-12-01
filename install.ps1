param(
  [string]$Version = $env:ICS_VERSION,
  [string]$InstallDir = $env:ICS_INSTALL_DIR,
  [string]$DownloadBase = $env:ICS_DOWNLOAD_BASE,
  [switch]$NoModifyPath,
  [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$Repo = "RainVice/iconscan"
$AssetSuffix = "windows-x86_64"

if (-not $InstallDir -or [string]::IsNullOrWhiteSpace($InstallDir)) {
  if ($env:LOCALAPPDATA) {
    $InstallDir = Join-Path $env:LOCALAPPDATA "ics"
  } elseif ($env:USERPROFILE) {
    $InstallDir = Join-Path $env:USERPROFILE ".ics"
  } else {
    throw "Cannot determine default install directory; pass -InstallDir or set ICS_INSTALL_DIR."
  }
}

$BinDir = Join-Path $InstallDir "bin"
$ExePath = Join-Path $BinDir "ics.exe"

function Normalize-PathEntry([string]$Entry) {
  return $Entry.Trim().TrimEnd('\', '/').ToLowerInvariant()
}

function Add-ToUserPath([string]$Dir) {
  $current = [Environment]::GetEnvironmentVariable("Path", "User")
  $entries = @()
  if ($current) {
    $entries = $current -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
  }
  $targetKey = Normalize-PathEntry $Dir
  $exists = $false
  foreach ($item in $entries) {
    if ((Normalize-PathEntry $item) -eq $targetKey) {
      $exists = $true
      break
    }
  }
  if (-not $exists) {
    $updated = if ($entries.Count -gt 0) { ($entries + $Dir) -join ';' } else { $Dir }
    [Environment]::SetEnvironmentVariable("Path", $updated, "User")
    Write-Host "Added to User PATH: $Dir"
  }

  # Sync current session PATH so `ics` is immediately callable.
  $sessionEntries = ($env:Path -split ';') | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
  $sessionExists = $false
  foreach ($item in $sessionEntries) {
    if ((Normalize-PathEntry $item) -eq $targetKey) {
      $sessionExists = $true
      break
    }
  }
  if (-not $sessionExists) {
    $env:Path = "$Dir;$env:Path"
  }
}

function Remove-FromUserPath([string]$Dir) {
  $current = [Environment]::GetEnvironmentVariable("Path", "User")
  if (-not $current) { return }
  $targetKey = Normalize-PathEntry $Dir
  $kept = @()
  $removed = $false
  foreach ($item in ($current -split ';')) {
    if ([string]::IsNullOrWhiteSpace($item)) { continue }
    if ((Normalize-PathEntry $item) -eq $targetKey) {
      $removed = $true
      continue
    }
    $kept += $item
  }
  if ($removed) {
    [Environment]::SetEnvironmentVariable("Path", ($kept -join ';'), "User")
    Write-Host "Removed from User PATH: $Dir"
  }
}

$doUninstall = $Uninstall.IsPresent -or ($env:ICS_UNINSTALL -in @("1", "true", "TRUE", "yes", "YES"))
if ($doUninstall) {
  if (-not $NoModifyPath) {
    Remove-FromUserPath $BinDir
  }
  if (Test-Path $InstallDir) {
    Remove-Item -Recurse -Force $InstallDir
    Write-Host "Removed install directory: $InstallDir"
  } else {
    Write-Host "Install directory not found: $InstallDir"
  }
  $tempCache = Join-Path ([System.IO.Path]::GetTempPath()) "ics-cache"
  if (Test-Path $tempCache) {
    Remove-Item -Recurse -Force $tempCache
    Write-Host "Removed temporary cache: $tempCache"
  }
  Write-Host "iconscan (ics) uninstalled."
  return
}

# Verify x86_64 Windows
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
if (-not [Environment]::Is64BitOperatingSystem -or $arch -ne "AMD64") {
  throw "Unsupported Windows architecture '$arch'. Only x86_64 (AMD64) prebuilt binaries are provided."
}

# Ensure TLS 1.2 for Windows PowerShell 5.1
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$headers = @{ "User-Agent" = "iconscan-installer" }

if (-not $Version -or [string]::IsNullOrWhiteSpace($Version)) {
  Write-Host "Fetching latest release version from GitHub ($Repo)..."
  $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers $headers
  $Version = $release.tag_name
  if (-not $Version) {
    throw "Failed to resolve latest release tag from GitHub."
  }
} elseif (-not $Version.StartsWith("v")) {
  $Version = "v$Version"
}

if (-not $DownloadBase -or [string]::IsNullOrWhiteSpace($DownloadBase)) {
  $DownloadBase = "https://github.com/$Repo/releases/download"
}
$DownloadBase = $DownloadBase.TrimEnd('/')

$archiveName = "ics-$Version-$AssetSuffix.zip"
$archiveUrl = "$DownloadBase/$Version/$archiveName"
$sumsUrl = "$DownloadBase/$Version/SHA256SUMS.txt"

$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("ics-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

try {
  $archivePath = Join-Path $tmpDir $archiveName
  $sumsPath = Join-Path $tmpDir "SHA256SUMS.txt"

  Write-Host "Downloading $archiveUrl..."
  Invoke-WebRequest -Uri $archiveUrl -OutFile $archivePath -Headers $headers -UseBasicParsing

  Write-Host "Verifying SHA-256 checksum..."
  Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath -Headers $headers -UseBasicParsing
  $expectedHash = $null
  foreach ($line in (Get-Content $sumsPath)) {
    if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
      if ($Matches[2] -eq $archiveName) {
        $expectedHash = $Matches[1].ToLowerInvariant()
        break
      }
    }
  }
  if (-not $expectedHash) {
    throw "Checksum entry for '$archiveName' not found in SHA256SUMS.txt."
  }
  $actualHash = (Get-FileHash -Path $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actualHash -ne $expectedHash) {
    throw "SHA-256 checksum mismatch for $archiveName (expected $expectedHash, got $actualHash)."
  }

  $extractDir = Join-Path $tmpDir "extract"
  Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force

  $extractedExe = Join-Path $extractDir "ics.exe"
  if (-not (Test-Path $extractedExe)) {
    throw "Archive did not contain ics.exe."
  }

  New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
  Copy-Item -Path $extractedExe -Destination $ExePath -Force

  $extractedReadme = Join-Path $extractDir "README.md"
  if (Test-Path $extractedReadme) {
    Copy-Item -Path $extractedReadme -Destination (Join-Path $InstallDir "README.md") -Force
  }
  $extractedSkill = Join-Path $extractDir "skill\image-similarity-search\SKILL.md"
  if (Test-Path $extractedSkill) {
    $skillDstDir = Join-Path $InstallDir "skill\image-similarity-search"
    New-Item -ItemType Directory -Force -Path $skillDstDir | Out-Null
    Copy-Item -Path $extractedSkill -Destination (Join-Path $skillDstDir "SKILL.md") -Force
  }

  if (-not $NoModifyPath) {
    Add-ToUserPath $BinDir
  }

  $installedVer = (& $ExePath --version).Trim()
  Write-Host ""
  Write-Host "Installed $installedVer successfully!"
  Write-Host "  Binary: $ExePath"
  Write-Host "  Skill:  $(Join-Path $InstallDir 'skill\image-similarity-search\SKILL.md')"
  Write-Host "  Cache:  $(Join-Path ([System.IO.Path]::GetTempPath()) 'ics-cache') (default, override with ICS_CACHE_DIR or --cache-dir)"
  Write-Host ""
  Write-Host "Run 'ics --help' to get started (open a new terminal if other windows do not see PATH yet)."
} finally {
  if (Test-Path $tmpDir) {
    Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
  }
}
