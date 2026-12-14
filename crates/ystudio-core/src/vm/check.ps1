# Yardstick Development Studio: test VM readiness check.
#
# READ-ONLY and unelevated. It reads this computer's Hyper-V service, the user's
# group memberships, processors, memory, free disk space, the Windows media file
# and the IP networks in use. It never creates, changes or deletes anything apart
# from -ResultPath, and never calls a Hyper-V cmdlet (those need elevation; the
# Studio's elevated worker uses them when it builds the VM).
#
# Studio runs it as: pwsh -File Studio-VmCheck.ps1 -InputPath in.json -ResultPath out.json
# in.json: { name, media, folder, cpus, memoryGb, diskGb, switchName, natPrefix }
param(
    [Parameter(Mandatory)][string]$InputPath,
    [Parameter(Mandatory)][string]$ResultPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$in = Get-Content -LiteralPath $InputPath -Raw | ConvertFrom-Json
$checks = [System.Collections.Generic.List[object]]::new()
$hostInfo = [ordered]@{ os = ''; logical_processors = 0; free_memory_gb = 0.0; free_disk_gb = 0.0 }

function Add-Check {
    param([string]$Id, [ValidateSet('Pass', 'Warn', 'Fail', 'Skip')][string]$Level, [string]$Detail)
    $checks.Add([ordered]@{ id = $Id; level = $Level; detail = $Detail })
    Write-Host ('[{0}] {1}: {2}' -f $Level, $Id, $Detail)
}

function Format-Gb([double]$Value) { '{0:N0} GB' -f $Value }

function ConvertTo-UInt32Address([string]$Address) {
    $bytes = [System.Net.IPAddress]::Parse($Address).GetAddressBytes()
    [Array]::Reverse($bytes)
    [BitConverter]::ToUInt32($bytes, 0)
}

$ok = $false
try {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    $hostInfo.os = [string]$os.Caption
    $hostInfo.free_memory_gb = [math]::Round(([double]$os.FreePhysicalMemory) / 1MB, 1)

    # ---- Hyper-V -------------------------------------------------------------
    $vmms = Get-Service -Name vmms -ErrorAction SilentlyContinue
    if ($null -eq $vmms) {
        Add-Check 'hyperv' 'Fail' 'Hyper-V is not installed on this computer. Turn on the Hyper-V role (Windows Server) or feature (Windows 11 Pro or Enterprise), then restart.'
    } elseif ($vmms.Status -ne 'Running') {
        Add-Check 'hyperv' 'Fail' "Hyper-V is installed, but its Virtual Machine Management service is $($vmms.Status)."
    } elseif (-not (Get-Module -ListAvailable -Name Hyper-V)) {
        Add-Check 'hyperv' 'Fail' 'Hyper-V is running, but its PowerShell module is not installed. Add the Hyper-V Module for Windows PowerShell feature.'
    } else {
        Add-Check 'hyperv' 'Pass' "Hyper-V is running on $($hostInfo.os)."
    }

    # ---- rights ---------------------------------------------------------------
    # whoami lists deny-only groups too, which is how an unelevated administrator appears.
    $groups = (whoami.exe /groups /fo csv | ConvertFrom-Csv)
    $sids = @($groups | ForEach-Object { $_.SID })
    if ($sids -contains 'S-1-5-32-544') {
        Add-Check 'rights' 'Pass' 'You are an administrator. The Studio runs Hyper-V operations through its elevated worker, with one UAC prompt per run.'
    } else {
        Add-Check 'rights' 'Warn' "You are not an administrator of this computer, so each run's UAC prompt will ask for an administrator's sign-in."
    }

    # ---- processors -----------------------------------------------------------
    $logical = [int](Get-CimInstance -ClassName Win32_ComputerSystem).NumberOfLogicalProcessors
    $hostInfo.logical_processors = $logical
    $cpus = [int]$in.cpus
    if ($logical -le $cpus) {
        Add-Check 'processors' 'Fail' "The VM is set to $cpus processors, but this computer has $logical. Give it fewer."
    } else {
        Add-Check 'processors' 'Pass' "$cpus of this computer's $logical logical processors."
    }

    # ---- memory ---------------------------------------------------------------
    $memoryGb = [int]$in.memoryGb
    if ($hostInfo.free_memory_gb -lt $memoryGb) {
        Add-Check 'memory' 'Warn' "The VM is set to $(Format-Gb $memoryGb) of memory, but only $(Format-Gb $hostInfo.free_memory_gb) is free right now. It will not start until enough is free."
    } else {
        Add-Check 'memory' 'Pass' "$(Format-Gb $memoryGb) of memory; $(Format-Gb $hostInfo.free_memory_gb) is free."
    }

    # ---- disk -----------------------------------------------------------------
    # The folder may not exist yet; measure the drive it will be on.
    $folder = [string]$in.folder
    $diskGb = [int]$in.diskGb
    $root = [System.IO.Path]::GetPathRoot($folder)
    if ([string]::IsNullOrEmpty($root) -or -not (Test-Path -LiteralPath $root)) {
        Add-Check 'disk' 'Fail' "The VM folder '$folder' is not on a drive this computer has."
    } else {
        $drive = [System.IO.DriveInfo]::new($root)
        $hostInfo.free_disk_gb = [math]::Round($drive.AvailableFreeSpace / 1GB, 1)
        # Windows and its updates take about 30 GB; checkpoints and test installs grow from there.
        $minimum = 40
        if ($hostInfo.free_disk_gb -lt $minimum) {
            Add-Check 'disk' 'Fail' "$root has $(Format-Gb $hostInfo.free_disk_gb) free. The VM needs at least $(Format-Gb $minimum) to start with."
        } elseif ($hostInfo.free_disk_gb -lt $diskGb) {
            Add-Check 'disk' 'Warn' "$root has $(Format-Gb $hostInfo.free_disk_gb) free, less than the VM disk's $(Format-Gb $diskGb) maximum. It starts small, but could fill the drive."
        } else {
            Add-Check 'disk' 'Pass' "$root has $(Format-Gb $hostInfo.free_disk_gb) free for the VM's disk (up to $(Format-Gb $diskGb))."
        }
    }

    # ---- media ----------------------------------------------------------------
    $media = [string]$in.media
    if ([string]::IsNullOrWhiteSpace($media)) {
        Add-Check 'media' 'Fail' 'No Windows 11 media is chosen. Choose your organisation''s volume-license Windows 11 Enterprise ISO.'
    } elseif (-not (Test-Path -LiteralPath $media -PathType Leaf)) {
        Add-Check 'media' 'Fail' "The Windows media '$media' was not found."
    } elseif ([System.IO.Path]::GetExtension($media) -ne '.iso') {
        Add-Check 'media' 'Fail' "'$media' is not an ISO file."
    } else {
        $sizeGb = (Get-Item -LiteralPath $media).Length / 1GB
        if ($sizeGb -lt 3) {
            Add-Check 'media' 'Warn' "'$([System.IO.Path]::GetFileName($media))' is only $('{0:N1}' -f $sizeGb) GB, small for Windows 11 media. The edition is checked when the VM is built."
        } else {
            Add-Check 'media' 'Pass' "'$([System.IO.Path]::GetFileName($media))' ($('{0:N1}' -f $sizeGb) GB). The edition is checked when the VM is built."
        }
    }

    # ---- network --------------------------------------------------------------
    # The NAT network must not overlap one this computer already uses, other than
    # the Studio's own switch adapter from an earlier build.
    $prefix = [string]$in.natPrefix
    $ownAdapter = "vEthernet ($([string]$in.switchName))"
    $parts = $prefix.Split('/')
    $length = [int]$parts[1]
    # 0xFFFFFFFF would parse as Int32 -1, so the mask is built from a UInt64.
    $all = [uint64]4294967295
    $mask = [uint32](($all -shl (32 - $length)) -band $all)
    $network = (ConvertTo-UInt32Address $parts[0]) -band $mask
    $clash = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object {
        $_.InterfaceAlias -ne $ownAdapter -and ((ConvertTo-UInt32Address $_.IPAddress) -band $mask) -eq $network
    } | Select-Object -First 1
    if ($null -ne $clash) {
        Add-Check 'network' 'Fail' "This computer's adapter '$($clash.InterfaceAlias)' already uses $($clash.IPAddress), inside the VM network $prefix. Choose another network."
    } else {
        Add-Check 'network' 'Pass' "The VM reaches the internet through NAT on $prefix, behind this computer's own address."
    }

    $ok = $true
} catch {
    Add-Check 'error' 'Fail' "The check stopped: $($_.Exception.Message)"
}

[ordered]@{ ok = $ok; host = $hostInfo; checks = $checks } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $ResultPath -Encoding UTF8
