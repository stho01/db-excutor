# Regenerates the screenshots: real db-xctr (Linux build) in tmux in Docker against the
# docker compose databases, then SVG -> PNG with headless Edge or Chrome on the host.
# -Video: records lsp-completion.mp4 and .gif instead (lsp-video.sh, frames in video-frames/,
# needs ffmpeg on PATH); the still screenshots are not touched.
# -LspMysql: only checks the real sqls against the compose MySQL (lsp-mysql.sh), no images.
# Needs: `docker compose up -d --wait` in the repo root first.
param([string]$Network = "db-xctr_default", [switch]$Video, [switch]$LspMysql)
$ErrorActionPreference = "Stop"
$here = $PSScriptRoot
$repo = (Resolve-Path "$here\..\..").Path
$script, $dir = if ($Video) { "lsp-video.sh", "$here\video-frames" }
    elseif ($LspMysql) { "lsp-mysql.sh", $null } else { "scenes.sh", $here }

docker build -q -t db-xctr-screenshots $here
if ($LASTEXITCODE) { throw "docker build failed" }
docker run --rm --network $Network `
    -v "${repo}:/src" `
    -v db-xctr-screenshots-target:/target `
    -v db-xctr-screenshots-cargo:/usr/local/cargo/registry `
    db-xctr-screenshots bash /src/docs/screenshots/$script
if ($LASTEXITCODE) { throw "$script failed" }
if ($LspMysql) { return }

$browser = @(
    "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
    "$env:ProgramFiles\Google\Chrome\Application\chrome.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $browser) { Write-Warning "no Edge or Chrome: SVG only"; return }
$profileDir = Join-Path ([IO.Path]::GetTempPath()) "db-xctr-shots-browser"
foreach ($svg in Get-ChildItem $dir -Filter *.svg) {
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
if (-not $Video) { return }

# frames.txt (from lsp-video.sh) holds each frame's duration; fps=30 makes it constant-rate.
$even = "scale=trunc(iw/2)*2:trunc(ih/2)*2"
ffmpeg -v error -y -f concat -i "$dir\frames.txt" -vf "fps=30,$even,format=yuv420p" `
    -c:v libx264 -crf 20 -movflags +faststart "$here\lsp-completion.mp4"
if ($LASTEXITCODE) { throw "ffmpeg mp4 failed" }
ffmpeg -v error -y -i "$here\lsp-completion.mp4" `
    -vf "fps=10,split[a][b];[a]palettegen[p];[b][p]paletteuse" "$here\lsp-completion.gif"
if ($LASTEXITCODE) { throw "ffmpeg gif failed" }
Write-Host "wrote lsp-completion.mp4 and lsp-completion.gif"
