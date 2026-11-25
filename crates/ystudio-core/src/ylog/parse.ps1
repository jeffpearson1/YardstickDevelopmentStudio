#Requires -Version 7.0
<#
Reads one run of a Yardstick log (YLog.log) for Yardstick Development Studio with
Yardstick's own parser, Modules\YardstickLog.psm1, and writes what each recipe
did as JSON. It only reads: the log, and the module it is given.

Input (JSON at -InputPath): { "module": "<YardstickLog.psm1>", "log": "<YLog.log>", "index": <run, -1 = latest> }
Result (JSON at -ResultPath): { "ok", "runs": [{ "index", "start" }], "run", "start", "apps": [...] } or { "ok": false, "error" }
#>
param(
    [Parameter(Mandatory)][string]$InputPath,
    [Parameter(Mandatory)][string]$ResultPath
)

$ErrorActionPreference = 'Stop'
$MaxLines = 150
$MaxLineLength = 1000

try {
    $in = Get-Content -LiteralPath $InputPath -Raw | ConvertFrom-Json
    Import-Module -Name $in.module -Force
    $all = @(Get-Content -LiteralPath $in.log)

    $runs = [System.Collections.Generic.List[object]]::new()
    for ($i = 0; $i -lt $all.Count; $i++) {
        if ($all[$i] -match '^LOGGING STARTED AT (.+)$') {
            $runs.Add([ordered]@{ index = $runs.Count; start = $Matches[1].Trim() })
        }
    }
    $index = [int]$in.index
    if ($index -ge $runs.Count) { $index = -1 }
    $selected = if ($runs.Count -eq 0) { 0 } elseif ($index -lt 0) { $runs.Count + $index } else { $index }

    $run = Get-YardstickLogRun -Lines $all -Index $index
    $entries = ConvertTo-YardstickLogEntry -Lines $run.Lines
    $apps = ConvertFrom-YardstickLog -Entries $entries

    # Each recipe's own lines, for the agent: from its "Starting update for" to the next one.
    $own = @{}
    $current = $null
    foreach ($e in $entries) {
        if ($e.Message -match '^(?:\[[^\]]+\] )?Starting update for (.+?)\.\.\.$') { $current = $Matches[1] }
        if (-not $current) { continue }
        if (-not $own.ContainsKey($current)) { $own[$current] = [System.Collections.Generic.List[string]]::new() }
        $text = '{0:HH:mm:ss} {1}' -f $e.Time, $e.Message
        if ($text.Length -gt $MaxLineLength) { $text = $text.Substring(0, $MaxLineLength) + ' ...' }
        $own[$current].Add($text)
    }

    $out = foreach ($a in $apps) {
        $mine = if ($own.ContainsKey($a.Id)) { @($own[$a.Id]) } else { @() }
        if ($mine.Count -gt $MaxLines) { $mine = $mine[($mine.Count - $MaxLines)..($mine.Count - 1)] }
        $failures = foreach ($f in $a.Failures) {
            $stage = if ($f.Stage) { $f.Stage } else { Get-YardstickFailureStage -ErrorMessage $f.ErrorMessage }
            [ordered]@{ stage = [string]$stage; message = [string]$f.ErrorMessage }
        }
        [ordered]@{
            id          = [string]$a.Id
            displayName = $a.DisplayName
            version     = $a.Version
            succeeded   = [bool]$a.Succeeded
            failures    = @($failures)
            errors      = @($a.ErrorLines | ForEach-Object { [string]$_ })
            lines       = @($mine)
        }
    }

    $result = [ordered]@{ ok = $true; runs = @($runs); run = $selected; start = [string]$run.StartTime; apps = @($out) }
}
catch {
    $result = [ordered]@{ ok = $false; error = $_.Exception.Message }
}

$result | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $ResultPath -Encoding utf8
