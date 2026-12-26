param([string]$SevenZip = '7z')
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$version = (Get-Content -Raw -LiteralPath (Join-Path $root 'package.json') | ConvertFrom-Json).version
$package = Get-Item -LiteralPath (Join-Path $root "release/tauri/Tolfane_$($version)_x64-setup.exe")
$listing = & $SevenZip l -slt $package.FullName
if ($LASTEXITCODE -ne 0 -or $listing -notcontains 'Type = Nsis') { throw 'NSIS listing failed' }
$entries = @($listing | Where-Object { $_.StartsWith('Path = ') } | Select-Object -Skip 1 | ForEach-Object { $_.Substring(7).Replace('/', '\') })
if ($entries -notcontains 'Tolfane.exe') { throw 'Missing application binary' }
foreach ($entry in $entries) {
    if ($entry -match '^\$PLUGINSDIR\\[^\\]+\.(dll|bmp|ico)$' -or $entry -eq 'Tolfane.exe') { continue }
    if ($env:SPEECH_BUILD_MODE -eq 'offline' -and $env:SPEECH_BUNDLE_ASSETS -eq '1' -and
        $entry -match '^offline-speech\\(manifest\.json|tokens\.txt|model\.int8\.onnx|licenses\\.+|bin\\(sherpa-onnx-offline\.exe|[^\\]+\.dll))$') { continue }
    throw "Unexpected installer payload $entry"
}
& $SevenZip t $package.FullName | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'NSIS extraction test failed' }
Write-Output "Verified $($package.Name) $($package.Length) bytes"
$entries
