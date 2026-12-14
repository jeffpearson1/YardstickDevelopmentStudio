# Yardstick Development Studio: install Windows updates in the test VM and save
# its clean checkpoint again.
#
# Run by the Studio's elevated worker with Windows PowerShell 5.1, from the
# worker's own folder (writable only by SYSTEM and Administrators). It:
#   1. restores the VM's YDS-Clean checkpoint and starts it;
#   2. installs the available software updates (quality, security, .NET,
#      Defender definitions; not drivers) in rounds, restarting the VM between
#      rounds, until Windows finds none. Each round runs in the VM as SYSTEM from
#      a scheduled task: Windows Update refuses to download or install for a
#      remote session such as PowerShell Direct. Its log streams to the console;
#   3. lets Windows settle and saves YDS-Clean again (the new checkpoint first,
#      so there is never a moment without one).
# If anything fails, YDS-Clean is left as it was and the VM is restored to it.
# It prints "YDS-CHECKPOINT <unix time>" when it saved the checkpoint, and ends
# with "YDS-RESULT {json}".
#
# in.json: { name, credentialPath }
param(
    [Parameter(Mandatory)][string]$InputPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$in = Get-Content -LiteralPath $InputPath -Raw | ConvertFrom-Json
$marker = 'Built by Yardstick Development Studio for live install tests.'
$checkpointName = 'YDS-Clean'
$guestDir = 'C:\YDS\Update'
$taskName = 'YDS Windows Update'
$maxRounds = 8
$roundHours = 3

function Say([string]$Text) { Write-Host ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $Text) }
function Send-Result($Result) { Write-Host ('YDS-RESULT ' + ($Result | ConvertTo-Json -Compress -Depth 4)) }
function Get-UnixTime { [int64]([DateTime]::UtcNow - [DateTime]'1970-01-01').TotalSeconds }

function Open-Guest($Vm, $Credential, [int]$Minutes = 5) {
    $started = Get-Date
    while ($true) {
        try {
            return New-PSSession -VMId $Vm.Id -Credential $Credential -ErrorAction Stop
        } catch {
            if ((Get-VM -Id $Vm.Id).State -ne 'Running') { throw "The VM stopped while starting (it is $((Get-VM -Id $Vm.Id).State))." }
            if ((Get-Date) -gt $started.AddMinutes($Minutes)) { throw "Could not connect to the VM over PowerShell Direct within $Minutes minutes: $($_.Exception.Message)" }
            Start-Sleep -Seconds 5
        }
    }
}

function Restore-Clean($Vm, $Snapshot) {
    if (@('Off', 'Saved') -notcontains [string]$Vm.State) { Stop-VM -VM $Vm -TurnOff -Force }
    Restore-VMSnapshot -VMSnapshot $Snapshot -Confirm:$false
}

function Get-Clean($Vm) {
    $clean = Get-VMSnapshot -VM $Vm -Name $checkpointName -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $clean) {
        # A save that was interrupted between removing the old checkpoint and renaming the new one.
        $fresh = Get-VMSnapshot -VM $Vm -Name "$checkpointName-new" -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($fresh) {
            Say "Finishing an interrupted save of '$checkpointName'."
            $fresh | Rename-VMSnapshot -NewName $checkpointName
            $clean = Get-VMSnapshot -VM $Vm -Name $checkpointName | Select-Object -First 1
        }
    }
    $clean
}

function Get-BootTime($Session) {
    Invoke-Command -Session $Session -ScriptBlock { (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().Ticks }
}

# Runs in the VM as SYSTEM. Writes its progress to log.txt and, last, result.json.
$guestRound = @'
$ErrorActionPreference = 'Stop'
$dir = 'C:\YDS\Update'
$log = Join-Path $dir 'log.txt'
function Log([string]$Text) { Add-Content -LiteralPath $log -Value ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $Text) -Encoding UTF8 }
function Done($Result) {
    $tmp = Join-Path $dir 'result.tmp'
    $Result | ConvertTo-Json -Compress -Depth 4 | Set-Content -LiteralPath $tmp -Encoding UTF8
    Move-Item -LiteralPath $tmp -Destination (Join-Path $dir 'result.json') -Force
}
try {
    $session = New-Object -ComObject Microsoft.Update.Session
    $session.ClientApplicationID = 'Yardstick Development Studio'
    Log 'Searching for updates.'
    $found = $session.CreateUpdateSearcher().Search("IsInstalled=0 and IsHidden=0 and Type='Software'")
    $todo = New-Object -ComObject Microsoft.Update.UpdateColl
    foreach ($u in $found.Updates) {
        if ($u.InstallationBehavior.CanRequestUserInput) { Log "Skipping (it asks for input): $($u.Title)"; continue }
        if (-not $u.EulaAccepted) { $u.AcceptEula() }
        [void]$todo.Add($u)
    }
    if ($todo.Count -eq 0) {
        Log 'No updates left to install.'
        Done ([ordered]@{ found = 0; installed = 0; failed = @(); rebootRequired = $false; error = '' })
        return
    }
    foreach ($u in $todo) { Log "Found: $($u.Title)" }
    Log "Downloading $($todo.Count) update(s)."
    $downloader = $session.CreateUpdateDownloader()
    $downloader.Updates = $todo
    [void]$downloader.Download()
    $ready = New-Object -ComObject Microsoft.Update.UpdateColl
    $failed = @()
    foreach ($u in $todo) { if ($u.IsDownloaded) { [void]$ready.Add($u) } else { $failed += "$($u.Title) (did not download)" } }
    $installed = 0
    $reboot = $false
    if ($ready.Count -gt 0) {
        Log "Installing $($ready.Count) update(s)."
        $installer = $session.CreateUpdateInstaller()
        $installer.Updates = $ready
        $result = $installer.Install()
        $reboot = [bool]$result.RebootRequired
        for ($i = 0; $i -lt $ready.Count; $i++) {
            $r = $result.GetUpdateResult($i)
            $title = $ready.Item($i).Title
            # 2 succeeded, 3 succeeded with errors, 4 failed, 5 aborted.
            if ($r.ResultCode -eq 2 -or $r.ResultCode -eq 3) { $installed++; Log "Installed: $title" }
            else { $failed += "$title (result $($r.ResultCode), 0x$('{0:X8}' -f $r.HResult))"; Log "FAILED: $title" }
        }
    }
    Done ([ordered]@{ found = $todo.Count; installed = $installed; failed = $failed; rebootRequired = $reboot; error = '' })
} catch {
    Log "FAILED: $($_.Exception.Message)"
    Done ([ordered]@{ found = 0; installed = 0; failed = @(); rebootRequired = $false; error = $_.Exception.Message })
}
'@

$name = [string]$in.name
$vm = $null
$clean = $null
$session = $null
$saved = $false

try {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Updating the VM must run elevated.'
    }
    Import-Module Hyper-V -ErrorAction Stop

    # The same lock as the tests: an update and a test never share the VM.
    $mutex = New-Object System.Threading.Mutex($false, "Global\YDS-VmTest-$name")
    try { $owned = $mutex.WaitOne(0) } catch [System.Threading.AbandonedMutexException] { $owned = $true }
    if (-not $owned) {
        Say "A test is using '$name'. Waiting for it to finish."
        try { [void]$mutex.WaitOne() } catch [System.Threading.AbandonedMutexException] { }
    }

    $vm = Get-VM -Name $name -ErrorAction SilentlyContinue
    if (-not $vm) { throw "The test VM '$name' was not found. Build it again in Settings > Test machine." }
    if ([string]$vm.Notes -notlike "*$marker*") { throw "The VM '$name' was not built by the Studio, so it is not updated." }
    $clean = Get-Clean $vm
    if (-not $clean) { throw "The VM '$name' has no '$checkpointName' checkpoint. Build it again in Settings > Test machine." }
    $credential = Import-Clixml -LiteralPath ([string]$in.credentialPath)

    Say "Restoring '$name' to its clean checkpoint."
    Restore-Clean $vm $clean
    Start-VM -VM $vm
    $session = Open-Guest $vm $credential
    $utcTicks = [DateTime]::UtcNow.Ticks
    Invoke-Command -Session $session -ArgumentList $utcTicks -ScriptBlock {
        param($ticks)
        Set-Date -Date ([DateTime]::new($ticks, [DateTimeKind]::Utc).ToLocalTime()) | Out-Null
    }

    # ---- update rounds ------------------------------------------------------------
    $total = 0
    $failures = @()
    $finished = $false
    for ($round = 1; $round -le $maxRounds; $round++) {
        Say "Round $round`: looking for Windows updates in the VM."
        Invoke-Command -Session $session -ArgumentList $guestDir, $taskName, $guestRound -ScriptBlock {
            param($dir, $task, $script)
            $ErrorActionPreference = 'Stop'
            New-Item -ItemType Directory -Force -Path $dir | Out-Null
            Remove-Item -LiteralPath (Join-Path $dir 'log.txt'), (Join-Path $dir 'result.json') -Force -ErrorAction SilentlyContinue
            Set-Content -LiteralPath (Join-Path $dir 'round.ps1') -Value $script -Encoding UTF8
            $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$dir\round.ps1`""
            $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
            $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 4)
            Register-ScheduledTask -TaskName $task -Action $action -Principal $principal -Settings $settings -Force | Out-Null
            Start-ScheduledTask -TaskName $task
        }
        $shown = 0
        $deadline = (Get-Date).AddHours($roundHours)
        $outcome = $null
        while (-not $outcome) {
            Start-Sleep -Seconds 10
            $poll = Invoke-Command -Session $session -ArgumentList $guestDir, $taskName -ScriptBlock {
                param($dir, $task)
                $log = Join-Path $dir 'log.txt'
                $result = Join-Path $dir 'result.json'
                [pscustomobject]@{
                    lines  = @(if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Encoding UTF8 })
                    result = if (Test-Path -LiteralPath $result) { Get-Content -LiteralPath $result -Raw -Encoding UTF8 } else { '' }
                    state  = [string](Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue).State
                }
            }
            $lines = @($poll.lines)
            for ($i = $shown; $i -lt $lines.Count; $i++) { Write-Host "    $($lines[$i])" }
            $shown = $lines.Count
            if ($poll.result) {
                $outcome = $poll.result | ConvertFrom-Json
            } elseif ($poll.state -ne 'Running' -and $poll.state -ne 'Queued') {
                # Give a just-finished round a moment to write its result before calling it lost.
                Start-Sleep -Seconds 5
                $again = Invoke-Command -Session $session -ArgumentList $guestDir -ScriptBlock { param($dir) Test-Path -LiteralPath (Join-Path $dir 'result.json') }
                if (-not $again) { throw "The update task in the VM stopped without a result (it is $($poll.state))." }
            } elseif ((Get-Date) -gt $deadline) {
                throw "Round $round did not finish within $roundHours hours."
            }
        }
        if ($outcome.error) { throw "Windows Update in the VM failed: $($outcome.error)" }
        $total += [int]$outcome.installed
        $failures += @($outcome.failed | Where-Object { $_ })
        if ([int]$outcome.found -eq 0) { $finished = $true; break }
        if ([int]$outcome.installed -eq 0 -and -not $outcome.rebootRequired) {
            throw "No update installed in round $round`: $(@($outcome.failed) -join '; ')"
        }
        if ($outcome.rebootRequired) {
            Say 'Restarting the VM to finish installing.'
            $before = Get-BootTime $session
            Invoke-Command -Session $session -ScriptBlock { Restart-Computer -Force }
            Remove-PSSession $session
            $session = $null
            # Windows can spend a long time finishing updates while it restarts.
            $deadline = (Get-Date).AddMinutes(45)
            while (-not $session) {
                Start-Sleep -Seconds 15
                if ((Get-Date) -gt $deadline) { throw 'The VM did not come back within 45 minutes of restarting.' }
                try { $candidate = Open-Guest $vm $credential 1 } catch { continue }
                try { $after = Get-BootTime $candidate } catch { $after = $before }
                if ($after -ne $before) { $session = $candidate } else { Remove-PSSession $candidate -ErrorAction SilentlyContinue }
            }
            Say 'The VM is back.'
        }
    }
    if (-not $finished) { Say "Stopping after $maxRounds rounds; the next update installs what is left." }

    # ---- save the checkpoint ------------------------------------------------------
    $guest = Invoke-Command -Session $session -ArgumentList $guestDir, $taskName -ScriptBlock {
        param($dir, $task)
        Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
        $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
        [pscustomobject]@{ build = '{0}.{1}' -f $cv.CurrentBuild, $cv.UBR }
    }
    Remove-PSSession $session
    $session = $null
    Say "Windows is at build $($guest.build). Letting it settle, then saving the clean checkpoint."
    Start-Sleep -Seconds 60
    $fresh = "$checkpointName-new"
    Get-VMSnapshot -VM $vm -Name $fresh -ErrorAction SilentlyContinue | Remove-VMSnapshot
    Checkpoint-VM -VM $vm -SnapshotName $fresh
    Remove-VMSnapshot -VMSnapshot $clean
    Get-VMSnapshot -VM $vm -Name $fresh | Rename-VMSnapshot -NewName $checkpointName
    $clean = Get-VMSnapshot -VM $vm -Name $checkpointName | Select-Object -First 1
    $saved = $true
    $unix = Get-UnixTime
    Write-Host "YDS-CHECKPOINT $unix"
    Say "Saved '$checkpointName' with $total update(s) installed."
    foreach ($f in $failures) { Say "Not installed: $f" }
    Send-Result ([ordered]@{ ok = $true; vmId = [string]$vm.Id; checkpointUnix = $unix; osBuild = $guest.build; installed = $total; failed = @($failures); message = '' })
    exit 0
} catch {
    $message = $_.Exception.Message
    Say "FAILED: $message"
    if (-not $saved -and $clean) { Say "The clean checkpoint is unchanged." }
    Send-Result ([ordered]@{ ok = $false; vmId = [string]$vm.Id; message = $message })
    exit 1
} finally {
    if ($session) { Remove-PSSession $session -ErrorAction SilentlyContinue }
    if ($vm -and $clean) {
        try {
            Restore-Clean (Get-VM -Id $vm.Id) $clean
            Say "Restored '$name' to its clean checkpoint."
        } catch {
            Say "WARNING: could not restore '$name' to its clean checkpoint: $($_.Exception.Message) The next test restores it."
        }
    }
    if ($mutex) { try { $mutex.ReleaseMutex() } catch { } }
}
