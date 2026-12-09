# Yardstick Development Studio: move the test VM to another folder.
#
# Run by the Studio's elevated worker with Windows PowerShell 5.1, from the
# worker's own folder (writable only by SYSTEM and Administrators). It waits
# for any test or update using the VM (the same per-VM lock), checks that the
# new folder has room, moves the VM's configuration, virtual disk and
# checkpoints with Move-VMStorage to <to>\<name>, moves the Studio's build
# marker along, and removes the old folder once nothing is left in it.
# It ends with "YDS-RESULT {json}".
#
# in.json: { name, from, to }   (from and to are the VM folder setting, old and new)
param(
    [Parameter(Mandatory)][string]$InputPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$in = Get-Content -LiteralPath $InputPath -Raw | ConvertFrom-Json
$marker = 'Built by Yardstick Development Studio for live install tests.'

function Say([string]$Text) { Write-Host ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $Text) }
function Send-Result($Result) { Write-Host ('YDS-RESULT ' + ($Result | ConvertTo-Json -Compress -Depth 4)) }

$name = [string]$in.name
$source = Join-Path ([string]$in.from) $name
$destination = Join-Path ([string]$in.to) $name
$moved = $false

try {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Moving the VM must run elevated.'
    }
    Import-Module Hyper-V -ErrorAction Stop

    $mutex = New-Object System.Threading.Mutex($false, "Global\YDS-VmTest-$name")
    try { $owned = $mutex.WaitOne(0) } catch [System.Threading.AbandonedMutexException] { $owned = $true }
    if (-not $owned) {
        Say "A test or update is using '$name'. Waiting for it to finish."
        try { [void]$mutex.WaitOne() } catch [System.Threading.AbandonedMutexException] { }
    }

    $vm = Get-VM -Name $name -ErrorAction SilentlyContinue
    if (-not $vm) { throw "The test VM '$name' was not found." }
    if ([string]$vm.Notes -notlike "*$marker*") { throw "The VM '$name' was not built by the Studio, so it is not moved." }
    if ($source.TrimEnd('\') -eq $destination.TrimEnd('\')) { throw 'The VM is already in that folder.' }
    if ((Test-Path -LiteralPath $destination) -and (Get-ChildItem -LiteralPath $destination -Force | Select-Object -First 1)) {
        throw "'$destination' already exists and is not empty. Choose another folder."
    }

    # Room for everything the VM has: its disks and checkpoints, wherever they are.
    $paths = @($vm.ConfigurationLocation, $vm.SnapshotFileLocation, $vm.SmartPagingFilePath) +
        @(Get-VMHardDiskDrive -VM $vm | ForEach-Object { Split-Path -Parent $_.Path }) | Where-Object { $_ } | Select-Object -Unique
    $bytes = 0
    foreach ($p in $paths) {
        if (Test-Path -LiteralPath $p) {
            $bytes += (Get-ChildItem -LiteralPath $p -Recurse -File -Force -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum
        }
    }
    New-Item -ItemType Directory -Force -Path $destination | Out-Null
    $drive = Get-Item -LiteralPath ([IO.Path]::GetPathRoot($destination))
    $free = (New-Object IO.DriveInfo $drive.FullName).AvailableFreeSpace
    $needGb = [math]::Round($bytes / 1GB, 1)
    $freeGb = [math]::Round($free / 1GB, 1)
    if ($free -lt ($bytes + 5GB)) {
        throw "The VM uses $needGb GB and $($drive.FullName) has $freeGb GB free (5 GB more is kept spare)."
    }

    Say "Moving '$name' ($needGb GB) to $destination. The VM keeps its state; this can take a while."
    Move-VMStorage -VM $vm -DestinationStoragePath $destination
    $moved = $true
    $buildMarker = Join-Path $source 'yds-build.txt'
    if (Test-Path -LiteralPath $buildMarker) { Move-Item -LiteralPath $buildMarker -Destination $destination -Force }
    if ((Test-Path -LiteralPath $source) -and -not (Get-ChildItem -LiteralPath $source -Recurse -File -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $source -Recurse -Force
        Say "Removed the empty folder $source."
    } elseif (Test-Path -LiteralPath $source) {
        Say "Left $source in place: it still holds files the move did not take."
    }
    Say "Moved '$name' to $destination."
    Send-Result ([ordered]@{ ok = $true; folder = [string]$in.to; message = '' })
    exit 0
} catch {
    $message = $_.Exception.Message
    Say "FAILED: $message"
    if (-not $moved -and (Test-Path -LiteralPath $destination) -and -not (Get-ChildItem -LiteralPath $destination -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $destination -Force -ErrorAction SilentlyContinue
    }
    Send-Result ([ordered]@{ ok = $false; folder = ''; message = $message })
    exit 1
} finally {
    if ($mutex) { try { $mutex.ReleaseMutex() } catch { } }
}
