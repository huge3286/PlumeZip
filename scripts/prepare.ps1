# Download the official console binaries without installing anything.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$vendor = Join-Path $repo 'vendor'
New-Item -ItemType Directory -Force -Path $vendor | Out-Null
$assets = @{
  '7zr.exe' = '62EAEFC9B69B9E9946438F552BA465521988C10611ED5E703E6BBB15747F2BEB'
  '7z2607-x64.exe' = '8E060D5A418D7F546BFE731676C8ECCF7955F529F17B15A33BF4059200C37E49'
}
foreach ($key in $assets.Keys) {
    $dst = Join-Path $vendor $key
    if (!(Test-Path -LiteralPath $dst) -or (Get-FileHash -LiteralPath $dst).Hash -ne $assets[$key]) {
        Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/ip7z/7zip/releases/download/26.07/$key" -OutFile $dst
    }
    if ((Get-FileHash -LiteralPath $dst).Hash -ne $assets[$key]) {throw "Invalid hash: $key"}
}
& (Join-Path $vendor '7zr.exe') e (Join-Path $vendor '7z2607-x64.exe') "-o$vendor" -y 7z.exe 7z.dll License.txt
if ($LASTEXITCODE -ne 0) {throw "7-Zip extraction failed"}
Write-Output "Ready for cargo build --release --locked"
