# Makes a release: raises the version, tests both copies, builds the one file
# people download and signs it for the updater.
#
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Version 1.0.1 -Notes "What is new"
#   ... the same with -Publish: commits, tags, pushes and puts it on GitHub
#
# Needs the private key made by make-keys.ps1, and for -Publish the GitHub
# CLI (gh), signed in. Installed copies find the release within ten minutes.
# Before anything is changed or built it stops if the key file is missing and,
# with -Publish, if origin or the update feed in src\update\mod.rs isn't the
# repository named in Cargo.toml, or if the tag is there already. gh is always
# told which repository to use.
param(
    [Parameter(Mandatory = $true)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [string]$Notes = '',
    [string]$Keys,
    [string]$Gh = 'gh',
    [switch]$Publish
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (-not $Keys) { $Keys = Join-Path (Split-Path $root) 'Deskmate-Keys' }
# The owner's Rust; elsewhere the usual one is used.
if (Test-Path 'E:\Rust\cargo\bin') {
    $env:RUSTUP_HOME = 'E:\Rust\rustup'; $env:CARGO_HOME = 'E:\Rust\cargo'
    $env:Path = "E:\Rust\cargo\bin;$env:Path"
    $env:TEMP = Join-Path $root '.tmp'; $env:TMP = $env:TEMP
}
function Step([string]$what, [scriptblock]$do) {
    Write-Host "== $what"
    & $do
    if ($LASTEXITCODE -ne 0) { throw "$what failed" }
}
# A test feed must never end up in a release.
Remove-Item Env:DESKMATE_FEED -ErrorAction SilentlyContinue
Push-Location $root
try {
    # The same file sign-update.ps1 reads. Only looked for, never read.
    $keyFile = Join-Path $Keys 'update-key.txt'
    if (-not (Test-Path -LiteralPath $keyFile -PathType Leaf)) { throw "The update key isn't there: looked for $keyFile" }
    if ($Publish) {
        # Releases go to the repository Cargo.toml names, and installed copies
        # only look for updates in the one the feed names.
        $repo = ([regex]'(?m)^repository = "https://github\.com/([^/"]+)/([^/"]+?)(?:\.git)?/?"').Match([IO.File]::ReadAllText("$root\Cargo.toml"))
        if (-not $repo.Success) { throw 'Cargo.toml has no GitHub repository' }
        $slug = "$($repo.Groups[1].Value)/$($repo.Groups[2].Value)"
        $origin = "$(git remote get-url origin)".Trim()
        $at = ([regex]'^(?:https://(?:[^/@]+@)?github\.com/|git@github\.com:|ssh://git@github\.com/)([^/]+)/(.+?)(?:\.git)?/?$').Match($origin)
        if (-not $at.Success -or "$($at.Groups[1].Value)/$($at.Groups[2].Value)" -ne $slug) { throw "origin is $origin, not $slug" }
        $feed = ([regex]'None => "https://github\.com/([^/"]+)/([^/"]+)/').Match([IO.File]::ReadAllText("$root\src\update\mod.rs"))
        if (-not $feed.Success -or "$($feed.Groups[1].Value)/$($feed.Groups[2].Value)" -ne $slug) { throw "The update feed in src\update\mod.rs isn't $slug" }
        if (git tag --list "v$Version") { throw "v$Version is there already" }
        if (git ls-remote --tags origin "refs/tags/v$Version") { throw "v$Version is there already on origin" }
        if ($LASTEXITCODE -ne 0) { throw 'origin could not be asked about tags' }
        if (git status --porcelain) { throw 'There are changes that are not committed' }
        Step 'GitHub' { & $Gh auth status }
    }
    # Only the package's own version, the first in the file.
    $toml = [IO.File]::ReadAllText("$root\Cargo.toml")
    $new = ([regex]'(?m)^version = "[^"]*"').Replace($toml, "version = `"$Version`"", 1)
    if ($new -ne $toml) { [IO.File]::WriteAllText("$root\Cargo.toml", $new) }
    Step 'Tests' { cargo test --quiet }
    # The Store's copy, in the target folder store.ps1 uses.
    Step 'Tests of the Store copy' { cargo test --quiet --features store --target-dir target\store }
    Step 'Build' { cargo build --release }

    $dist = Join-Path $root 'dist'
    New-Item -ItemType Directory -Force $dist | Out-Null
    $setup = Join-Path $dist 'Deskmate-Setup.exe'
    $offer = Join-Path $dist 'update.json'
    Copy-Item 'target\release\deskmate.exe' $setup -Force
    & (Join-Path $PSScriptRoot 'sign-update.ps1') -File $setup -Version $Version -Out $offer -Keys $Keys
    Write-Host "Ready: $setup"

    if (-not $Publish) { return }
    if (git status --porcelain) {
        Step 'Commit' { git commit -q -m "chore: release $Version" -- Cargo.toml Cargo.lock }
    }
    Step 'Tag' { git tag "v$Version" }
    Step 'Push' { git push origin HEAD "v$Version" }
    # Both files at once: "latest" must never have one without the other.
    $text = Join-Path $dist 'notes.md'
    [IO.File]::WriteAllText($text, $(if ($Notes) { $Notes } else { "Deskmate $Version" }))
    Step 'Release' { & $Gh release create "v$Version" $setup $offer --repo $slug --title "Deskmate $Version" --notes-file $text --latest }
} finally { Pop-Location }
