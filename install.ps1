$ErrorActionPreference = 'Stop'

$Repo = if ($env:SHEPHERD_REPO) { $env:SHEPHERD_REPO } else { 'mcilvena/shepherd' }
$Version = if ($env:SHEPHERD_VERSION) { $env:SHEPHERD_VERSION } else { 'latest' }
$InstallDir = if ($env:SHEPHERD_INSTALL_DIR) {
    $env:SHEPHERD_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA 'Programs\shepherd\bin'
}

if ([Environment]::Is64BitOperatingSystem -eq $false) {
    throw 'Prebuilt shepherd binaries require 64-bit Windows (x86_64).'
}

if ($Version -eq 'latest') {
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest"
    $Version = $release.tag_name
    if (-not $Version) {
        throw "Could not resolve latest release tag for $Repo."
    }
}

$Target = 'x86_64-pc-windows-msvc'
$ArchiveName = "shepherd-$Version-$Target.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("shepherd-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $TempDir | Out-Null

try {
    $ArchivePath = Join-Path $TempDir $ArchiveName
    $SumsPath = Join-Path $TempDir "$ArchiveName.sha256"

    Write-Host "Downloading shepherd $Version ($Target)..."
    Invoke-WebRequest -Uri "$BaseUrl/$ArchiveName" -OutFile $ArchivePath
    Invoke-WebRequest -Uri "$BaseUrl/$ArchiveName.sha256" -OutFile $SumsPath

    $ExpectedHash = ((Get-Content -Path $SumsPath -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
    $ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "Checksum mismatch for ${ArchiveName}: expected $ExpectedHash, got $ActualHash"
    }

    $ExtractDir = Join-Path $TempDir 'extract'
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $DestExe = Join-Path $InstallDir 'shepherd.exe'
    Copy-Item -Path (Join-Path $ExtractDir 'shepherd.exe') -Destination $DestExe -Force

    Write-Host "Installed shepherd to $DestExe"

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $PathEntries = if ($UserPath) { $UserPath -split ';' } else { @() }
    if ($PathEntries -notcontains $InstallDir) {
        $NewPath = if ($UserPath) { "$UserPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
        Write-Host "Added $InstallDir to your User PATH. Restart your terminal to use 'shepherd'."
    }
}
finally {
    Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
}
