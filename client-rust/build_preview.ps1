#requires -Version 7.2
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputDir,[switch]$InternalTools)
$ErrorActionPreference = 'Stop'
$OutputDir = [IO.Path]::GetFullPath($OutputDir, $PWD.Path)
Push-Location $PSScriptRoot
try {
    function Read-GitValue {
        $value = git @args
        if ($LASTEXITCODE) { throw 'Git check failed' }
        return $value
    }
    $head = Read-GitValue rev-parse HEAD
    foreach ($ref in 'main','gitlab/main') {
        if ($head -ne (Read-GitValue rev-parse $ref)) { throw "HEAD differs from $ref" }
    }
    if ((Read-GitValue status --porcelain) -or (Read-GitValue -C ../scanner status --porcelain) -or
        (Read-GitValue -C ../scanner rev-parse HEAD) -ne (Read-GitValue rev-parse HEAD:scanner)) {
        throw 'Use a clean synchronized worktree'
    }
    $target = 'x86_64-pc-windows-gnu'
    $packages = @{}
    foreach ($file in 'Cargo.toml','desktop/Cargo.toml') {
        $base = @('--locked','--manifest-path',$file,'--no-default-features')
        if ($InternalTools -and $file -eq 'desktop/Cargo.toml') { $base += @('--features','internal-tools') }
        $meta = cargo metadata @base --filter-platform $target --format-version 1 | ConvertFrom-Json
        if ($LASTEXITCODE -or !$meta.packages) { throw 'Dependency resolution failed' }
        foreach ($pkg in $meta.packages) {
            if ($pkg.name -match 'python|pyo3|windivert') { throw 'Unexpected runtime dependency' }
            if ($pkg.source) { $packages["$($pkg.name) $($pkg.version)"] = $pkg }
            if ($pkg.name -eq 'classicworld-desktop') { $version = 'v' + $pkg.version }
        }
        cargo build @base --target $target --release --bins
        if ($LASTEXITCODE) { throw 'Rust build failed' }
    }
    if (!$version -or $packages.Count -lt 1) { throw 'Missing version or dependency list' }
    if ($InternalTools) { $OutputDir = Join-Path $OutputDir 'internal' }
    $root = "OneBanana-$version"
    $dir = Join-Path $OutputDir $root
    $zip = Join-Path $OutputDir "OneBanana-windows-x64-$version.zip"
    if ((Test-Path -LiteralPath $dir) -or (Test-Path -LiteralPath $zip) -or (Test-Path -LiteralPath "$OutputDir/SHA256SUMS-$version.txt")) { throw 'Output exists' }
    $null = New-Item -ItemType Directory -Path $dir
    if ($InternalTools) { Copy-Item -LiteralPath "target/$target/release/classicworld-transport.exe" -Destination "$dir/OneBananaProbe.exe" }
    Copy-Item -LiteralPath "desktop/target/$target/release/classicworld-desktop.exe" -Destination "$dir/OneBanana.exe"
    cargo run --locked --manifest-path desktop/Cargo.toml --release --target $target --example embed_icon -- "$dir/OneBanana.exe"
    if ($LASTEXITCODE) { throw 'Embedding the Windows application icon failed' }
    Copy-Item -LiteralPath 'desktop/README.md','../COPYING.MapleLib','../THIRD_PARTY_NOTICES.md' -Destination $dir
    Add-Content -LiteralPath "$dir/THIRD_PARTY_NOTICES.md" -Value (Get-Content -LiteralPath 'desktop/COPYING.Frontend' -Raw) -Encoding utf8NoBOM
    Copy-Item -LiteralPath '../assets/app-icon.ico' -Destination "$OutputDir/OneBanana.ico"
    # Keep the existing updater allowlist while including scanner attribution.
    Add-Content -LiteralPath "$dir/THIRD_PARTY_NOTICES.md" -Value "`n## Scanner source notices`n" -Encoding utf8NoBOM
    Add-Content -LiteralPath "$dir/THIRD_PARTY_NOTICES.md" -Value (Get-Content -LiteralPath '../scanner/THIRD_PARTY_NOTICES.md' -Raw) -Encoding utf8NoBOM
    Copy-Item -LiteralPath '../msnet_reference/LICENSE' -Destination "$dir/COPYING.msnet"
    Set-Content -LiteralPath "$dir/version.txt" -Value $version -Encoding utf8NoBOM
    $notices = [Text.StringBuilder]::new()
    $null = $notices.AppendLine("OneBanana $version | https://gitlab.com/realruitao/classicworld-market/-/tree/$head")
    foreach ($key in ($packages.Keys | Sort-Object)) {
        $pkg = $packages[$key]
        $files = @(Get-ChildItem -LiteralPath (Split-Path $pkg.manifest_path) -File |
            Where-Object Name -Match '^(LICEN[CS]E|COPYING|UNLICENSE|NOTICE)' | Sort-Object Name)
        if ($pkg.name -in @('webview2-com','webview2-com-macros','webview2-com-sys')) {
            $files = @(Get-Item -LiteralPath 'desktop/COPYING.WebView2')
        }
        if (!$files.Count) { throw "Missing license for $key" }
        $null = $notices.AppendLine("`n== $key | $($pkg.license) | $($pkg.repository) ==")
        foreach ($f in $files) {
            $null = $notices.AppendLine($f.Name).AppendLine([IO.File]::ReadAllText($f.FullName))
        }
    }
    [IO.File]::WriteAllText("$dir/COPYING.Rust",$notices.ToString())
    $expected = if ($InternalTools) { 'internal' } else { 'public' }
    $channel = & "$dir/OneBanana.exe" --build-channel | Out-String
    if ($LASTEXITCODE -or $channel.Trim() -ne $expected) { throw 'Executable channel mismatch' }
    $ver = & "$dir/OneBanana.exe" --version | Out-String
    if ($LASTEXITCODE -or "v$($ver.Trim())" -ne $version) { throw 'Executable version mismatch' }
    & "$dir/OneBanana.exe" --self-test | Out-Host
    if ($LASTEXITCODE) { throw 'UI smoke test failed' }
    if (Read-GitValue status --porcelain) { throw 'Dirty build' }
    $archive = [IO.Compression.ZipFile]::Open($zip,'Create')
    try {
        foreach ($f in (Get-ChildItem -LiteralPath $dir -File | Sort-Object Name)) {
            $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$f.FullName,"$root/$($f.Name)",'Optimal')
        }
    } finally { $archive.Dispose() }
    if ((Get-Item -LiteralPath $zip).Length -ge 80MB -or
        (Get-ChildItem -LiteralPath $dir -File | Measure-Object Length -Sum).Sum -ge 300MB) {
        throw 'Update size limit exceeded'
    }
    $hash = Get-FileHash -Algorithm SHA256 -LiteralPath $zip
    "$($hash.Hash.ToLowerInvariant())  $([IO.Path]::GetFileName($zip))" |
        Out-File -LiteralPath "$OutputDir/SHA256SUMS-$version.txt" -Encoding ascii -NoClobber
    $hash
} finally { Pop-Location }
