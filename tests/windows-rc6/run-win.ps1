param(
    [Parameter(Mandatory=$true)][string]$Binary,
    [Parameter(Mandatory=$true)][string]$Fixture,
    [Parameter(Mandatory=$true)][string]$Artifacts,
    [string]$ExpectedSha = '1aa09e480f4ee3122912156e83e316d1a41d38df0a09aae5a303ccce483c9750'
)
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -and $env:OS -ne 'Windows_NT') { throw 'Native Windows runner required' }
$exe = (Resolve-Path -LiteralPath $Binary).Path
$sample = (Resolve-Path -LiteralPath $Fixture).Path
if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant() -ne $ExpectedSha) {
    throw 'EXE digest mismatch before native process launch'
}
if ((Get-FileHash -LiteralPath $sample -Algorithm SHA256).Hash.ToLowerInvariant() -ne 'f11bd0cd5753844f98888f9044be6d34c46d608c6cf30ddc809c889c0acd4256') {
    throw 'Silent fixture digest mismatch'
}
python -X utf8 "$PSScriptRoot\rc6_dashboard_qa.py" --binary $exe --fixture $sample --sha256 $ExpectedSha --artifacts $Artifacts
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
python -X utf8 "$PSScriptRoot\kadr_winqa.py" --binary $exe --fixture $sample --sha256 $ExpectedSha --profile "$PSScriptRoot\pipe-profile.json"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
