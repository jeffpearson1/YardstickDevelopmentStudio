# Yardstick Development Studio: one live install test in the test VM.
#
# Run by the Studio's elevated worker with Windows PowerShell 5.1, from the
# worker's own folder (writable only by SYSTEM and Administrators). It:
#   1. restores the VM's YDS-Clean checkpoint and starts it (a restored
#      checkpoint comes back Saved, so Start-VM resumes it in seconds), then
#      sets the guest's clock from this computer's;
#   2. once per clean checkpoint: installs PowerShell 7 (the harness needs it)
#      and powershell-yaml in the guest, adds the standard user ydsuser and
#      signs the VM in as it, and saves the checkpoint again;
#   3. copies in the workspace (without .git and Artifacts) and any media the
#      recipe stages in the software dropbox;
#   4. runs Invoke-RecipeInstallTest.ps1 in the guest with pwsh from a scheduled
#      task, as the Intune Management Extension would: as SYSTEM for a
#      system-context recipe, or unelevated in ydsuser's desktop session for an
#      installExperience: user one. Its log streams into the job;
#   5. copies the run's results into the workspace's _install-tests folder,
#      where the Studio reads them as it does for a test on this computer;
#   6. optionally checkpoints a failed VM as YDS-Failed-<time>, then turns the
#      VM off and restores YDS-Clean again.
# It prints "YDS-CHECKPOINT <unix time>" when it saved the clean checkpoint
# again, and ends with "YDS-RESULT {json}".
#
# in.json: { name, credentialPath, workspace, recipe (relative to the
#            workspace), harnessArgs[], userScope, dropboxSource, dropboxFolder,
#            resultsRoot, keepFailed, stagingDir }
param(
    [Parameter(Mandatory)][string]$InputPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$in = Get-Content -LiteralPath $InputPath -Raw | ConvertFrom-Json
$marker = 'Built by Yardstick Development Studio for live install tests.'
$checkpointName = 'YDS-Clean'
$guestRoot = 'C:\YDS'
$guestPwsh = 'C:\Program Files\PowerShell\7\pwsh.exe'
$testUser = 'ydsuser'
$taskName = 'YDS install test'

function Say([string]$Text) { Write-Host ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $Text) }
function Send-Result($Result) { Write-Host ('YDS-RESULT ' + ($Result | ConvertTo-Json -Compress -Depth 4)) }
function Get-UnixTime { [int64]([DateTime]::UtcNow - [DateTime]'1970-01-01').TotalSeconds }

function Find-PowerShellYaml {
    # Windows PowerShell's module path leaves out PowerShell 7's folders.
    $roots = @($env:PSModulePath -split ';') + @(
        (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'PowerShell\Modules'),
        (Join-Path $env:ProgramFiles 'PowerShell\Modules'),
        (Join-Path $env:ProgramFiles 'PowerShell\7\Modules'))
    $roots | Where-Object { $_ } | Select-Object -Unique | ForEach-Object {
        Get-ChildItem -LiteralPath (Join-Path $_ 'powershell-yaml') -Directory -ErrorAction SilentlyContinue |
            Where-Object { (Test-Path -LiteralPath (Join-Path $_.FullName 'powershell-yaml.psd1')) -and ($_.Name -as [version]) } |
            ForEach-Object { [pscustomobject]@{ Version = [version]$_.Name; ModuleBase = $_.FullName } }
    } | Sort-Object Version -Descending | Select-Object -First 1
}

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

function Get-BootTime($Session) {
    Invoke-Command -Session $Session -ScriptBlock { (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().Ticks }
}

# A session on the VM once it has restarted (its boot time changed).
function Wait-Restart($Vm, $Credential, $Before, [int]$Minutes) {
    $deadline = (Get-Date).AddMinutes($Minutes)
    while ($true) {
        Start-Sleep -Seconds 10
        if ((Get-Date) -gt $deadline) { throw "The VM did not come back within $Minutes minutes of restarting." }
        try { $candidate = Open-Guest $Vm $Credential 1 } catch { continue }
        try { $after = Get-BootTime $candidate } catch { $after = $Before }
        if ($after -ne $Before) { return $candidate }
        Remove-PSSession $candidate -ErrorAction SilentlyContinue
    }
}

# Waits until the standard user's desktop (explorer.exe) is running.
function Wait-UserDesktop($Session, [int]$Minutes) {
    $deadline = (Get-Date).AddMinutes($Minutes)
    while ($true) {
        $signedIn = Invoke-Command -Session $Session -ArgumentList $testUser -ScriptBlock {
            param($user)
            [bool](Get-Process explorer -IncludeUserName -ErrorAction SilentlyContinue | Where-Object { "$($_.UserName)" -like "*\$user" })
        }
        if ($signedIn) { return }
        if ((Get-Date) -gt $deadline) { throw "The standard user '$testUser' did not sign in to the VM within $Minutes minutes." }
        Start-Sleep -Seconds 5
    }
}

function Restore-Clean($Vm, $Snapshot) {
    # Off and Saved can be restored as they are.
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

$name = [string]$in.name
$staging = [string]$in.stagingDir
$vm = $null
$clean = $null
$session = $null
$exitCode = $null
$resultDir = $null

try {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'The VM test must run elevated.'
    }
    Import-Module Hyper-V -ErrorAction Stop

    # One test at a time per VM, even from two Studio windows.
    $mutex = New-Object System.Threading.Mutex($false, "Global\YDS-VmTest-$name")
    try { $owned = $mutex.WaitOne(0) } catch [System.Threading.AbandonedMutexException] { $owned = $true }
    if (-not $owned) {
        Say "Another test is using '$name'. Waiting for it to finish."
        try { [void]$mutex.WaitOne() } catch [System.Threading.AbandonedMutexException] { }
    }

    $vm = Get-VM -Name $name -ErrorAction SilentlyContinue
    if (-not $vm) { throw "The test VM '$name' was not found. Build it again in Settings > Test machine." }
    if ([string]$vm.Notes -notlike "*$marker*") { throw "The VM '$name' was not built by the Studio, so it is not used for tests." }
    $clean = Get-Clean $vm
    if (-not $clean) { throw "The VM '$name' has no '$checkpointName' checkpoint. Build it again in Settings > Test machine." }
    $credential = Import-Clixml -LiteralPath ([string]$in.credentialPath)

    # ---- clean start --------------------------------------------------------------
    Say "Restoring '$name' to its clean checkpoint."
    Restore-Clean $vm $clean
    Start-VM -VM $vm
    $session = Open-Guest $vm $credential
    $utcTicks = [DateTime]::UtcNow.Ticks
    Invoke-Command -Session $session -ArgumentList $utcTicks -ScriptBlock {
        param($ticks)
        Set-Date -Date ([DateTime]::new($ticks, [DateTimeKind]::Utc).ToLocalTime()) | Out-Null
    }

    # ---- prerequisites, once per clean checkpoint ---------------------------------
    $needs = Invoke-Command -Session $session -ArgumentList $guestPwsh -ScriptBlock {
        param($pwsh)
        $hasPwsh = Test-Path -LiteralPath $pwsh
        $hasYaml = $false
        if ($hasPwsh) {
            $hasYaml = (& $pwsh -NoProfile -NonInteractive -Command "[bool](Get-Module -ListAvailable powershell-yaml | Where-Object Version -ge ([version]'0.4.12'))") -eq 'True'
        }
        # User-scope recipes run as a standard user signed in to the desktop, as with Intune.
        $winlogon = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
        $hasUser = [bool](Get-LocalUser -Name $using:testUser -ErrorAction SilentlyContinue) -and ([string]$winlogon.DefaultUserName -eq $using:testUser)
        [pscustomobject]@{ pwsh = -not $hasPwsh; yaml = -not $hasYaml; user = -not $hasUser }
    }
    if ($needs.pwsh -or $needs.yaml -or $needs.user) {
        if ($needs.pwsh) {
            Say 'Installing PowerShell 7 in the VM (once; the clean checkpoint is saved again afterwards).'
            # The x64 zip: releases from 7.7 ship no MSI. Its hash must match the
            # release's hashes.sha256 and pwsh.exe must carry Microsoft's signature.
            Invoke-Command -Session $session -ArgumentList $guestRoot, $guestPwsh -ScriptBlock {
                param($root, $pwsh)
                $ErrorActionPreference = 'Stop'
                $ProgressPreference = 'SilentlyContinue'
                [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
                $release = Invoke-RestMethod -UseBasicParsing -Uri 'https://api.github.com/repos/PowerShell/PowerShell/releases/latest' -Headers @{ 'User-Agent' = 'YardstickDevelopmentStudio' }
                $asset = @($release.assets | Where-Object { $_.name -like 'PowerShell-*-win-x64.zip' }) | Select-Object -First 1
                $sums = @($release.assets | Where-Object { $_.name -eq 'hashes.sha256' }) | Select-Object -First 1
                if (-not $asset -or -not $sums) { throw "PowerShell's latest release ($($release.tag_name)) has no x64 zip with hashes." }
                New-Item -ItemType Directory -Force -Path $root | Out-Null
                $zip = Join-Path $root $asset.name
                $sumsFile = Join-Path $root 'hashes.sha256'
                Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile $zip
                Invoke-WebRequest -UseBasicParsing -Uri $sums.browser_download_url -OutFile $sumsFile
                # Lines are "<sha256> *<file name>" (UTF-16, which Get-Content reads by its BOM).
                $expected = Get-Content -LiteralPath $sumsFile | ForEach-Object {
                    $parts = "$_".Trim() -split '\s+', 2
                    if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $asset.name) { $parts[0] }
                } | Select-Object -First 1
                $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
                if (-not $expected -or $actual -ne $expected) {
                    throw "$($asset.name)'s SHA-256 ($actual) does not match the release's hashes.sha256 ($expected)."
                }
                $target = Split-Path -Parent $pwsh
                if (Test-Path -LiteralPath $target) { Remove-Item -LiteralPath $target -Recurse -Force }
                Add-Type -AssemblyName System.IO.Compression.FileSystem
                [System.IO.Compression.ZipFile]::ExtractToDirectory($zip, $target)
                Remove-Item -LiteralPath $zip, $sumsFile -Force -ErrorAction SilentlyContinue
                $signature = Get-AuthenticodeSignature -FilePath $pwsh
                if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notlike '*O=Microsoft Corporation*') {
                    Remove-Item -LiteralPath $target -Recurse -Force -ErrorAction SilentlyContinue
                    throw "pwsh.exe's signature is not a valid Microsoft one ($($signature.Status))."
                }
                $version = & $pwsh -NoProfile -NonInteractive -Command '$PSVersionTable.PSVersion.ToString()'
                if ($LASTEXITCODE -ne 0) { throw "PowerShell 7 was unpacked but does not start (exit code $LASTEXITCODE)." }
                Write-Output "PowerShell $version"
            } | ForEach-Object { Say "Installed $_ in the VM." }
        }
        if ($needs.yaml) {
            $yaml = Find-PowerShellYaml
            if (-not $yaml -or $yaml.Version -lt [version]'0.4.12') {
                throw 'powershell-yaml 0.4.12 or later is not installed on this computer, so it cannot be copied into the VM. Install it (Install-Module powershell-yaml) and run the test again.'
            }
            Say "Installing powershell-yaml $($yaml.Version) in the VM."
            $destination = "C:\Program Files\WindowsPowerShell\Modules\powershell-yaml\$($yaml.Version)"
            Invoke-Command -Session $session -ArgumentList $destination -ScriptBlock { param($d) New-Item -ItemType Directory -Force -Path $d | Out-Null }
            Copy-Item -ToSession $session -Path (Join-Path $yaml.ModuleBase '*') -Destination $destination -Recurse -Force
        }
        if ($needs.user) {
            Say "Adding the standard user '$testUser' and signing the VM in as it (user-scope recipes run in its desktop, as with Intune)."
            Invoke-Command -Session $session -ArgumentList $testUser -ScriptBlock {
                param($user)
                $ErrorActionPreference = 'Stop'
                # A random password nobody needs: the VM signs in by itself and tasks run in that session.
                $bytes = New-Object byte[] 24
                [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
                $plain = 'Yd1!' + [Convert]::ToBase64String($bytes)
                $secure = ConvertTo-SecureString $plain -AsPlainText -Force
                if (Get-LocalUser -Name $user -ErrorAction SilentlyContinue) {
                    Set-LocalUser -Name $user -Password $secure -PasswordNeverExpires $true
                } else {
                    New-LocalUser -Name $user -Password $secure -PasswordNeverExpires -AccountNeverExpires -FullName 'YDS test user' -Description 'Standard user for user-scope install tests' | Out-Null
                }
                # Users only: never an administrator.
                Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user -ErrorAction SilentlyContinue
                $winlogon = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
                Set-ItemProperty -Path $winlogon -Name AutoAdminLogon -Value '1'
                Set-ItemProperty -Path $winlogon -Name DefaultUserName -Value $user
                Set-ItemProperty -Path $winlogon -Name DefaultDomainName -Value $env:COMPUTERNAME
                Set-ItemProperty -Path $winlogon -Name DefaultPassword -Value $plain
                Remove-ItemProperty -Path $winlogon -Name AutoLogonCount -ErrorAction SilentlyContinue
                # Straight to the desktop: no first-sign-in animation or privacy screens.
                Set-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' -Name EnableFirstLogonAnimation -Value 0 -Type DWord
                $oobe = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE'
                New-Item -Path $oobe -Force | Out-Null
                Set-ItemProperty -Path $oobe -Name DisablePrivacyExperience -Value 1 -Type DWord
            }
            Say 'Restarting the VM so it signs in as the standard user.'
            $before = Get-BootTime $session
            Invoke-Command -Session $session -ScriptBlock { Restart-Computer -Force }
            Remove-PSSession $session
            $session = Wait-Restart $vm $credential $before 15
            Wait-UserDesktop $session 10
        }

        Remove-PSSession $session
        $session = $null
        Say 'Letting Windows settle, then saving the clean checkpoint again.'
        Start-Sleep -Seconds 30
        # The new one first, so there is never a moment without a clean checkpoint.
        $fresh = "$checkpointName-new"
        Get-VMSnapshot -VM $vm -Name $fresh -ErrorAction SilentlyContinue | Remove-VMSnapshot
        Checkpoint-VM -VM $vm -SnapshotName $fresh
        Remove-VMSnapshot -VMSnapshot $clean
        Get-VMSnapshot -VM $vm -Name $fresh | Rename-VMSnapshot -NewName $checkpointName
        $clean = Get-VMSnapshot -VM $vm -Name $checkpointName | Select-Object -First 1
        Write-Host "YDS-CHECKPOINT $(Get-UnixTime)"
        $session = Open-Guest $vm $credential
    }

    # ---- the workspace and staged media -------------------------------------------
    Say 'Copying the workspace into the VM.'
    $bundle = Join-Path $staging 'Yardstick'
    $null = New-Item -ItemType Directory -Force -Path $bundle
    $null = & robocopy.exe ([string]$in.workspace) $bundle /E /NFL /NDL /NJH /NJS /NP /R:1 /W:1 /XJ `
        /XD (Join-Path ([string]$in.workspace) '.git') (Join-Path ([string]$in.workspace) 'Artifacts') (Join-Path ([string]$in.workspace) 'Temp') (Join-Path ([string]$in.workspace) 'PackagerLogs') `
        /XF '*.log'
    if ($LASTEXITCODE -ge 8) { throw "Copying the workspace failed (robocopy exit code $LASTEXITCODE)." }
    $dropboxSource = [string]$in.dropboxSource
    if ($dropboxSource) {
        # The guest cannot reach this computer's dropbox, so it gets this recipe's media and a preference pointing at it.
        $preferences = Join-Path $bundle 'Local\preferences.yaml'
        if (Test-Path -LiteralPath $preferences) {
            $lines = @(Get-Content -LiteralPath $preferences | Where-Object { $_ -notmatch '^\s*SoftwareDropbox\s*:' })
            Set-Content -LiteralPath $preferences -Value ($lines + "SoftwareDropbox: '$guestRoot\Dropbox'") -Encoding UTF8
        }
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = Join-Path $staging 'workspace.zip'
    [System.IO.Compression.ZipFile]::CreateFromDirectory($bundle, $zip, [System.IO.Compression.CompressionLevel]::Fastest, $false)
    Invoke-Command -Session $session -ArgumentList $guestRoot -ScriptBlock {
        param($root)
        if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
        New-Item -ItemType Directory -Force -Path $root | Out-Null
        # The standard user runs user-scope tests from here and writes their results.
        & icacls.exe $root /grant '*S-1-5-32-545:(OI)(CI)M' /Q | Out-Null
    }
    Copy-Item -ToSession $session -LiteralPath $zip -Destination "$guestRoot\workspace.zip"
    Invoke-Command -Session $session -ArgumentList $guestRoot -ScriptBlock {
        param($root)
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [System.IO.Compression.ZipFile]::ExtractToDirectory("$root\workspace.zip", "$root\Yardstick")
        Remove-Item -LiteralPath "$root\workspace.zip" -Force
    }
    if ($dropboxSource) {
        if (Test-Path -LiteralPath $dropboxSource) {
            Say "Copying the staged media from $dropboxSource."
            $target = "$guestRoot\Dropbox\$([string]$in.dropboxFolder)"
            Invoke-Command -Session $session -ArgumentList $target -ScriptBlock { param($d) New-Item -ItemType Directory -Force -Path $d | Out-Null }
            Copy-Item -ToSession $session -Path (Join-Path $dropboxSource '*') -Destination $target -Recurse -Force
        } else {
            Say "Nothing is staged at $dropboxSource; the harness reports it."
        }
    }

    # ---- the test -----------------------------------------------------------------
    $recipe = Join-Path "$guestRoot\Yardstick" ([string]$in.recipe)
    # System-scope recipes run as SYSTEM and user-scope ones as the signed-in standard
    # user, unelevated, as the Intune Management Extension runs them.
    $userScope = [bool]$in.userScope
    $contextArg = if ($userScope) { '-NoElevate' } else { '-ElevatedChild' }
    $harnessArgs = @('-RecipePath', $recipe, $contextArg, '-RunRoot', "$guestRoot\Run", '-ArtifactsPath', "$guestRoot\Artifacts") + @($in.harnessArgs | ForEach-Object { [string]$_ })
    if ($userScope) {
        Wait-UserDesktop $session 5
        Say "Running the live install test in the VM as the signed-in standard user '$testUser'."
    } else {
        Say 'Running the live install test in the VM as SYSTEM.'
    }
    Invoke-Command -Session $session -ArgumentList $guestRoot, $guestPwsh, (, $harnessArgs), $taskName, $(if ($userScope) { $testUser } else { '' }) -ScriptBlock {
        param($root, $pwsh, $arguments, $task, $user)
        $ErrorActionPreference = 'Stop'
        $arguments | ConvertTo-Json | Set-Content -LiteralPath "$root\harness-args.json" -Encoding UTF8
        Remove-Item -LiteralPath "$root\harness.log", "$root\harness.exit" -Force -ErrorAction SilentlyContinue
        # The task's own script: runs the harness, appends each line to the log, then writes the exit code.
        Set-Content -LiteralPath "$root\run-harness.ps1" -Encoding UTF8 -Value @"
`$env:NO_COLOR = '1'
`$arguments = @(Get-Content -LiteralPath '$root\harness-args.json' -Raw | ConvertFrom-Json)
& '$pwsh' -NoProfile -NonInteractive -ExecutionPolicy Bypass -File '$root\Yardstick\Tests\RecipeHarness\Invoke-RecipeInstallTest.ps1' @arguments 2>&1 | ForEach-Object { Add-Content -LiteralPath '$root\harness.log' -Value "`$_" -Encoding UTF8 }
Set-Content -LiteralPath '$root\harness.exit' -Value `$LASTEXITCODE
"@
        $action = New-ScheduledTaskAction -Execute $pwsh -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$root\run-harness.ps1`""
        $principal = if ($user) {
            New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$user" -LogonType Interactive -RunLevel Limited
        } else {
            New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
        }
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 12)
        Register-ScheduledTask -TaskName $task -Action $action -Principal $principal -Settings $settings -Force | Out-Null
        Start-ScheduledTask -TaskName $task
    }
    $shown = 0
    while ($null -eq $exitCode) {
        Start-Sleep -Seconds 3
        $poll = Invoke-Command -Session $session -ArgumentList $guestRoot, $taskName -ScriptBlock {
            param($root, $task)
            [pscustomobject]@{
                lines = @(if (Test-Path -LiteralPath "$root\harness.log") { Get-Content -LiteralPath "$root\harness.log" -Encoding UTF8 })
                exit  = if (Test-Path -LiteralPath "$root\harness.exit") { "$(Get-Content -LiteralPath "$root\harness.exit" -Raw)".Trim() } else { '' }
                state = [string](Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue).State
            }
        }
        $lines = @($poll.lines)
        for ($i = $shown; $i -lt $lines.Count; $i++) { Write-Host $lines[$i] }
        $shown = $lines.Count
        if ($poll.exit -ne '') {
            $exitCode = [int]$poll.exit
        } elseif ($poll.state -ne 'Running' -and $poll.state -ne 'Queued') {
            Start-Sleep -Seconds 3
            $late = Invoke-Command -Session $session -ArgumentList $guestRoot -ScriptBlock { param($root) Test-Path -LiteralPath "$root\harness.exit" }
            if (-not $late) { throw "The test task in the VM stopped without finishing (it is $($poll.state))." }
        }
    }

    # ---- results ------------------------------------------------------------------
    $resultDir = Join-Path ([string]$in.resultsRoot) (Get-Date -Format 'yyyyMMdd-HHmmss')
    New-Item -ItemType Directory -Force -Path $resultDir | Out-Null
    $hasRun = Invoke-Command -Session $session -ArgumentList $guestRoot -ScriptBlock { param($root) Test-Path -LiteralPath "$root\Run" }
    if ($hasRun) {
        Copy-Item -FromSession $session -Path "$guestRoot\Run\*" -Destination $resultDir -Recurse -Force
        Say "Results copied to $resultDir."
    } else {
        Say 'The harness wrote no results in the VM.'
    }
    if ($exitCode -ne 0 -and [bool]$in.keepFailed) {
        $failedName = 'YDS-Failed-{0:yyyyMMdd-HHmmss}' -f (Get-Date)
        Remove-PSSession $session
        $session = $null
        Checkpoint-VM -VM $vm -SnapshotName $failedName
        Say "Kept the VM as the test left it in the checkpoint '$failedName'. Delete it in Hyper-V Manager when you are done with it."
    }
    Send-Result ([ordered]@{ ok = $true; harnessExit = $exitCode; results = $resultDir; message = '' })
    if ($null -eq $exitCode) { exit 1 }
    exit $exitCode
} catch {
    $message = $_.Exception.Message
    Say "FAILED: $message"
    Send-Result ([ordered]@{ ok = $false; harnessExit = $exitCode; results = $resultDir; message = $message })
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
    if ($staging -and (Test-Path -LiteralPath $staging)) { Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue }
    if ($mutex) { try { $mutex.ReleaseMutex() } catch { } }
}
