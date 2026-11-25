# Regenerates the screenshots: real db-xctr (Linux build) in tmux in Docker against the
# docker compose databases, then SVG -> PNG with headless Edge or Chrome on the host.
# Needs: `docker compose up -d --wait` in the repo root first.
param([string]$Network = "db-xctr_default")
$ErrorActionPreference = "Stop"
$here = $PSScriptRoot
$repo = (Resolve-Path "$here\..\..").Path

docker build -q -t db-xctr-screenshots $here
if ($LASTEXITCODE) { throw "docker build failed" }
docker run --rm --network $Network `
    -v "${repo}:/src" `
    -v db-xctr-screenshots-target:/target `
    -v db-xctr-screenshots-cargo:/usr/local/cargo/registry `
    db-xctr-screenshots bash /src/docs/screenshots/scenes.sh
if ($LASTEXITCODE) { throw "scenes failed" }

$browser = @(
    "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
    "$env:ProgramFiles\Google\Chrome\Application\chrome.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $browser) { Write-Warning "no Edge or Chrome: SVG only"; return }
$profileDir = Join-Path ([IO.Path]::GetTempPath()) "db-xctr-shots-browser"
foreach ($svg in Get-ChildItem $here -Filter *.svg) {
    $m = [regex]::Match((Get-Content $svg.FullName -TotalCount 1), 'width="(\d+)" height="(\d+)"')
    $png = [IO.Path]::ChangeExtension($svg.FullName, ".png")
    $url = "file:///" + ($svg.FullName -replace '\\', '/')
    Remove-Item $png -ErrorAction SilentlyContinue
    # Start-Process -Wait: the browser detaches, so `&` returns before the PNG exists.
    Start-Process -Wait -FilePath $browser -ArgumentList "--headless", "--disable-gpu",
        "--hide-scrollbars", "--user-data-dir=`"$profileDir`"", "--screenshot=`"$png`"",
        "--window-size=$($m.Groups[1].Value),$($m.Groups[2].Value)",
        "--default-background-color=00000000", $url
    if (-not (Test-Path $png)) { throw "no PNG for $($svg.Name)" }
    Write-Host "wrote $($svg.BaseName).png"
}
