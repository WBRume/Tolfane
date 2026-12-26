[CmdletBinding()]
param(
    [ValidateSet('start','close','check')][string]$Action,
    [Parameter(ValueFromRemainingArguments=$true)][string[]]$Components
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$run = Join-Path $root 'tmp\run-pids'
$services = @('node','control','web','desktop')
if (-not $Components) {
    $Components = if ($Action -eq 'start') { @('node','control','web') } else { $services }
}
foreach ($item in $Components) {
    if ($services -notcontains $item) { throw "Unknown target $item. Choose node, control, web or desktop." }
}
if ($Action -eq 'start' -and $Components -contains 'web' -and $Components -contains 'desktop') {
    throw 'Desktop starts its own Vite instance. Select one UI.'
}
Set-Location -LiteralPath $root
if ($Action -eq 'start') { New-Item -ItemType Directory -Path $run -Force | Out-Null }
function Get-DevSettings([string]$file, [string[]]$keys) {
    if (-not (Test-Path -LiteralPath $file)) { return }
    foreach ($line in Get-Content -LiteralPath $file -Encoding utf8) {
        if ($line -match '^\s*(WORKSPACE_[A-Z0-9_]+)\s*=\s*(.*?)\s*$' -and $keys -contains $Matches[1]) {
            [Environment]::SetEnvironmentVariable($Matches[1],$Matches[2].Trim('"').Trim("'"))
        }
    }
}
function Get-DevProcess([string]$file) {
    if (!(Test-Path -LiteralPath $file)) { return }
    $saved = Get-Content -Raw -LiteralPath $file | ConvertFrom-Json
    $running = Get-Process -Id $saved.Id -ErrorAction SilentlyContinue
    if ($running -and ($running.StartTime.ToUniversalTime().Ticks.ToString() -eq $saved.Birth)) { return $running }
}
function Invoke-DevComponent([string]$Name) {
    $file = Join-Path $run "$Name.json"
    $running = Get-DevProcess $file
    if ($Action -eq 'close') {
        if ($running) {
            & taskkill.exe /PID $running.Id /T /F | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Failed to stop $Name" }
        }
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
        return
    }
    if ($running) { Write-Host "$Name already running ($($running.Id))"; return }
    $directory = $root
    $arguments = @()
    switch ($Name) {
        'control' {
            $directory = Join-Path $root 'services\control'
            $exe = @('.venv\Scripts\python.exe','services\control\venv\Scripts\python.exe','services\control\.venv\Scripts\python.exe') |
                Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
            if (!$exe) { throw 'Create the repository virtual environment first.' }
            $exe = (Resolve-Path -LiteralPath $exe).Path
            $arguments = @('-m','uvicorn','app.main:app','--host','127.0.0.1','--port','8000')
        }
        'node' {
            $exe = Join-Path $root 'target\debug\workspace-agent.exe'
            Get-Command cargo.exe -ErrorAction Stop | Out-Null
            if ($Action -eq 'start') {
                & cargo.exe build --locked -p workspace-agent
                if ($LASTEXITCODE) { throw 'Node build failed' }
                Get-DevSettings 'services\control\.env' @('WORKSPACE_AGENT_TOKEN','WORKSPACE_NODE_ID','WORKSPACE_STORAGE_STRATEGY')
                $keys = Get-Content 'services\workspace-agent\.env.example' | ForEach-Object {
                    if ($_ -match '^(?:# )?(WORKSPACE_[A-Z0-9_]+)=') { $Matches[1] }
                }
                Get-DevSettings 'services\workspace-agent\.env' $keys
                if (!$env:WORKSPACE_DATA_ROOT) { $env:WORKSPACE_DATA_ROOT = Join-Path $root 'services\workspace-agent\.state' }
                if (!$env:WORKSPACE_AGENT_TOKEN -and $Components -contains 'control') {
                    $buffer = New-Object byte[] 32
                    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
                    try { $rng.GetBytes($buffer) } finally { $rng.Dispose() }
                    $env:WORKSPACE_AGENT_TOKEN = [Convert]::ToBase64String($buffer)
                }
                if (!$env:WORKSPACE_AGENT_TOKEN) { throw 'Configure WORKSPACE_AGENT_TOKEN in a private .env file first.' }
                if (!$env:WORKSPACE_AGENT_BIND) { $env:WORKSPACE_AGENT_BIND='127.0.0.1:8098' }
                $env:WORKSPACE_AGENT_URL = 'http://' + $env:WORKSPACE_AGENT_BIND
            }
        }
        default {
            $exe = (Get-Command npm.cmd -ErrorAction Stop).Source
            $script = if ($Name -eq 'desktop') { 'dev:desktop' } else { 'dev' }
            $arguments = @('run',$script)
        }
    }
    if ($Action -eq 'check') { Write-Host "$Name checked"; return }
    $options = @{
        FilePath=$exe; WorkingDirectory=$directory; WindowStyle='Hidden'; PassThru=$true
        RedirectStandardOutput=(Join-Path $run "$Name.out.log")
        RedirectStandardError=(Join-Path $run "$Name.err.log")
    }
    if ($arguments.Count) { $options.ArgumentList=$arguments }
    $proc = Start-Process @options
    $proc | Select-Object Id,@{Name='Birth';Expression={$_.StartTime.ToUniversalTime().Ticks.ToString()}} |
        ConvertTo-Json | Set-Content -LiteralPath $file
    Start-Sleep -Milliseconds 700
    if ($proc.HasExited) { throw "$Name exited. See tmp\run-pids\$Name.err.log" }
    Write-Host "$Name started ($($proc.Id))"
}
if ($Action -eq 'close') { [Array]::Reverse($services) }
foreach ($service in $services) {
    if ($Components -notcontains $service) { continue }
    if ($service -in @('web','desktop')) {
        foreach ($key in @('WORKSPACE_AGENT_TOKEN','WORKSPACE_JOINT_TOKEN')) { [Environment]::SetEnvironmentVariable($key,$null) }
    }
    if ($service -eq 'control') { [Environment]::SetEnvironmentVariable('WORKSPACE_JOINT_TOKEN',$null) }
    Invoke-DevComponent $service
}
