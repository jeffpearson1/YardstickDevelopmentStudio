# Yardstick Development Studio: build the Hyper-V test VM.
#
# Run ELEVATED by the Studio's elevated worker, in Windows PowerShell 5.1 (the
# DISM cmdlets are not reliable in PowerShell 7). It:
#   1. creates the Studio's internal switch and NAT network, if missing;
#   2. applies the Windows 11 edition from the user's ISO to a new dynamic VHDX,
#      makes it bootable (UEFI) and adds an unattend.xml that skips OOBE and
#      creates a local administrator with a random password;
#   3. creates a Generation 2 VM with Secure Boot and a virtual TPM, and starts it;
#   4. over PowerShell Direct: sets the VM's address, turns off automatic updates
#      (the Studio installs them), installs powershell-yaml from this computer and
#      removes the unattend file;
#   5. takes the YDS-Clean checkpoint with the VM running at its desktop.
# It ends with one line, "YDS-RESULT {json}", that the Studio reads.
#
# A VM it created is left turned off if a later step fails, for a look in Hyper-V
# Manager; the next build removes it (it carries the Studio's note and has no
# YDS-Clean checkpoint). It never touches another VM, switch or NAT network.
#
# in.json: { name, computerName, media, edition, folder, cpus, memoryGb, diskGb,
#            switchName, natPrefix, credentialPath, replaceId }
#
# replaceId: the Hyper-V id of the VM a rebuild replaces. Only a VM with that id
# and the Studio's note is removed when it already has YDS-Clean. A failed
# result says "replaced": true once that VM is gone.
param(
    [Parameter(Mandatory)][string]$InputPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$in = Get-Content -LiteralPath $InputPath -Raw | ConvertFrom-Json
$marker = 'Built by Yardstick Development Studio for live install tests.'
$checkpointName = 'YDS-Clean'
$adminUser = 'ydsadmin'

function Say([string]$Text) { Write-Host ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $Text) }
function Send-Result($Result) { Write-Host ('YDS-RESULT ' + ($Result | ConvertTo-Json -Compress -Depth 4)) }

function ConvertTo-UInt32Address([string]$Address) {
    $bytes = [System.Net.IPAddress]::Parse($Address).GetAddressBytes()
    [Array]::Reverse($bytes)
    [BitConverter]::ToUInt32($bytes, 0)
}
function ConvertFrom-UInt32Address([uint32]$Value) {
    $bytes = [BitConverter]::GetBytes($Value)
    [Array]::Reverse($bytes)
    ([System.Net.IPAddress]::new($bytes)).ToString()
}

function New-Password {
    # No XML-special characters: it goes into unattend.xml.
    $alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789'
    $bytes = New-Object byte[] 24
    [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
    $random = -join ($bytes | ForEach-Object { $alphabet[$_ % $alphabet.Length] })
    # Upper, lower, digit and symbol, whatever the random part holds.
    'Yd5-' + $random
}

function New-Unattend([string]$ComputerName, [string]$Password, [string]$Language, [string]$TimeZone) {
    $component = 'processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS"'
    @"
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" $component>
      <ComputerName>$ComputerName</ComputerName>
      <TimeZone>$TimeZone</TimeZone>
    </component>
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" $component>
      <InputLocale>$Language</InputLocale>
      <SystemLocale>$Language</SystemLocale>
      <UILanguage>$Language</UILanguage>
      <UserLocale>$Language</UserLocale>
    </component>
    <component name="Microsoft-Windows-Shell-Setup" $component>
      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <HideLocalAccountScreen>true</HideLocalAccountScreen>
        <ProtectYourPC>3</ProtectYourPC>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>$adminUser</Name>
            <DisplayName>YDS test administrator</DisplayName>
            <Group>Administrators</Group>
            <Password><Value>$Password</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <Username>$adminUser</Username>
        <Password><Value>$Password</Value><PlainText>true</PlainText></Password>
        <LogonCount>999999</LogonCount>
      </AutoLogon>
    </component>
  </settings>
</unattend>
"@
}

$name = [string]$in.name
$vmFolder = Join-Path ([string]$in.folder) $name
$vhdPath = Join-Path $vmFolder "$name.vhdx"
$buildMarker = Join-Path $vmFolder 'yds-build.txt'
$media = [string]$in.media
$replaceId = [string]$in.replaceId
$isoMountedHere = $false
$replaced = $false
$vhdMounted = $false
$vm = $null

try {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'This build must run elevated.'
    }
    Import-Module Hyper-V, Storage, Dism -ErrorAction Stop

    # The tests' and updates' lock: a rebuild never removes a VM in use.
    $mutex = New-Object System.Threading.Mutex($false, "Global\YDS-VmTest-$name")
    try { $owned = $mutex.WaitOne(0) } catch [System.Threading.AbandonedMutexException] { $owned = $true }
    if (-not $owned) {
        Say "A test or update is using '$name'. Waiting for it to finish."
        try { [void]$mutex.WaitOne() } catch [System.Threading.AbandonedMutexException] { }
    }

    # ---- leftovers of an interrupted build ------------------------------------
    $existing = Get-VM -Name $name -ErrorAction SilentlyContinue
    if ($existing) {
        $ours = [string]$existing.Notes -like "*$marker*"
        $clean = Get-VMSnapshot -VM $existing -Name $checkpointName -ErrorAction SilentlyContinue
        # A rebuild replaces the VM the Studio recorded, and only that one.
        $replacing = $ours -and $replaceId -and ([string]$existing.Id -eq $replaceId)
        if (-not $ours -or ($clean -and -not $replacing)) {
            throw "A VM named '$name' already exists. Choose another name in Settings, or remove that VM in Hyper-V Manager."
        }
        if ($replacing) {
            Say "Removing '$name' and its checkpoints, to build it again."
        } else {
            Say "Removing '$name', left behind by an earlier build that did not finish."
        }
        Stop-VM -VM $existing -TurnOff -Force -ErrorAction SilentlyContinue
        Remove-VM -VM $existing -Force
        $replaced = $replacing
    }
    if (Test-Path -LiteralPath $vmFolder) {
        if (-not (Test-Path -LiteralPath $buildMarker)) {
            throw "The folder '$vmFolder' already exists and was not made by the Studio. Choose another VM folder or name."
        }
        Dismount-VHD -Path $vhdPath -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $vmFolder -Recurse -Force
    }

    # ---- network ----------------------------------------------------------------
    $switchName = [string]$in.switchName
    $prefix = [string]$in.natPrefix
    $parts = $prefix.Split('/')
    $length = [int]$parts[1]
    $all = [uint64]4294967295
    $mask = [uint32](($all -shl (32 - $length)) -band $all)
    $network = (ConvertTo-UInt32Address $parts[0]) -band $mask
    $gatewayIp = ConvertFrom-UInt32Address ($network + 1)
    $guestIp = ConvertFrom-UInt32Address ($network + 2)

    $switch = Get-VMSwitch -Name $switchName -ErrorAction SilentlyContinue
    if ($switch -and $switch.SwitchType -ne 'Internal') {
        throw "A $($switch.SwitchType) switch named '$switchName' already exists. Choose another switch name."
    }
    if (-not $switch) {
        Say "Creating the internal switch '$switchName'."
        New-VMSwitch -Name $switchName -SwitchType Internal | Out-Null
    }
    $alias = "vEthernet ($switchName)"
    $ifIndex = (Get-NetAdapter -Name $alias).ifIndex
    $current = @(Get-NetIPAddress -InterfaceIndex $ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue)
    if (-not ($current | Where-Object { $_.IPAddress -eq $gatewayIp -and $_.PrefixLength -eq $length })) {
        $current | Remove-NetIPAddress -Confirm:$false -ErrorAction SilentlyContinue
        New-NetIPAddress -InterfaceIndex $ifIndex -IPAddress $gatewayIp -PrefixLength $length | Out-Null
    }
    $nat = Get-NetNat -Name $switchName -ErrorAction SilentlyContinue
    if ($nat -and $nat.InternalIPInterfaceAddressPrefix -ne $prefix) {
        throw "The NAT network '$switchName' uses $($nat.InternalIPInterfaceAddressPrefix), not $prefix. Remove it (Remove-NetNat) or set the network back in Settings."
    }
    if (-not $nat) {
        Say "Creating the NAT network $prefix."
        New-NetNat -Name $switchName -InternalIPInterfaceAddressPrefix $prefix | Out-Null
    }
    # The VM resolves names with this computer's own DNS servers.
    $route = Get-NetRoute -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue |
        Where-Object { $_.InterfaceAlias -ne $alias } | Sort-Object RouteMetric | Select-Object -First 1
    $dns = @()
    if ($route) { $dns = @((Get-DnsClientServerAddress -InterfaceIndex $route.InterfaceIndex -AddressFamily IPv4).ServerAddresses) }
    if ($dns.Count -eq 0) { throw 'This computer has no IPv4 default route with DNS servers, so the VM could not reach the internet.' }

    # ---- media ------------------------------------------------------------------
    $image = Get-DiskImage -ImagePath $media
    if ($image.Attached -and -not ($image | Get-Volume).DriveLetter) {
        # Mounted without a drive letter (an interrupted eject or build): mount it afresh.
        Say "Remounting $([System.IO.Path]::GetFileName($media)), which is mounted without a drive letter."
        Dismount-DiskImage -ImagePath $media | Out-Null
        $image = Get-DiskImage -ImagePath $media
    }
    if (-not $image.Attached) {
        Say "Mounting $([System.IO.Path]::GetFileName($media))."
        Mount-DiskImage -ImagePath $media -Access ReadOnly -StorageType ISO | Out-Null
        $isoMountedHere = $true
        $image = Get-DiskImage -ImagePath $media
    }
    $isoLetter = ($image | Get-Volume).DriveLetter
    if (-not $isoLetter) {
        throw "Windows mounted $([System.IO.Path]::GetFileName($media)) without a drive letter. Check that automatic drive letters are on (mountvol /E) and that a letter is free."
    }
    $wim = "${isoLetter}:\sources\install.wim"
    if (-not (Test-Path -LiteralPath $wim)) { $wim = "${isoLetter}:\sources\install.esd" }
    if (-not (Test-Path -LiteralPath $wim)) { throw "$([System.IO.Path]::GetFileName($media)) is not Windows installation media (no sources\install.wim)." }
    $edition = [string]$in.edition
    $images = @(Get-WindowsImage -ImagePath $wim)
    $pick = $images | Where-Object { $_.ImageName -eq $edition } | Select-Object -First 1
    if (-not $pick) {
        throw "The media has no '$edition' image; it has: $(($images | ForEach-Object ImageName) -join ', '). Use your organisation's volume-license media."
    }
    $detail = Get-WindowsImage -ImagePath $wim -Index $pick.ImageIndex
    if (@('9', 'x64', 'amd64') -notcontains [string]$detail.Architecture) {
        throw "The '$edition' image is for $($detail.Architecture), not x64."
    }
    $language = ([string]@($detail.Languages)[0]).Split(' ')[0]
    if ([string]::IsNullOrWhiteSpace($language)) { $language = 'en-US' }
    Say "Using $($pick.ImageName) $($detail.Version) ($language)."

    # ---- disk -------------------------------------------------------------------
    New-Item -ItemType Directory -Force -Path $vmFolder | Out-Null
    Set-Content -LiteralPath $buildMarker -Value $marker
    Say "Creating a $([int]$in.diskGb) GB dynamic disk."
    New-VHD -Path $vhdPath -SizeBytes ([uint64]$in.diskGb * 1GB) -Dynamic | Out-Null
    $disk = Mount-VHD -Path $vhdPath -Passthru | Get-Disk
    $vhdMounted = $true
    $number = $disk.Number
    Initialize-Disk -Number $number -PartitionStyle GPT
    Get-Partition -DiskNumber $number -ErrorAction SilentlyContinue | Remove-Partition -Confirm:$false -ErrorAction SilentlyContinue
    $basic = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'
    # The system partition is formatted as a basic one and marked as EFI last, so it can have a drive letter meanwhile.
    $system = New-Partition -DiskNumber $number -Size 260MB -GptType $basic -AssignDriveLetter
    Format-Volume -Partition $system -FileSystem FAT32 -NewFileSystemLabel 'System' -Confirm:$false | Out-Null
    New-Partition -DiskNumber $number -Size 16MB -GptType '{e3c9e316-0b5c-4db8-817d-f92df00215ae}' | Out-Null
    $windows = New-Partition -DiskNumber $number -UseMaximumSize -GptType $basic -AssignDriveLetter
    Format-Volume -Partition $windows -FileSystem NTFS -NewFileSystemLabel 'Windows' -Confirm:$false | Out-Null
    $systemLetter = (Get-Partition -DiskNumber $number -PartitionNumber $system.PartitionNumber).DriveLetter
    $windowsLetter = (Get-Partition -DiskNumber $number -PartitionNumber $windows.PartitionNumber).DriveLetter

    Say 'Applying Windows to the disk. This takes several minutes.'
    # dism.exe rather than Expand-WindowsImage: the cmdlet runs DISM inside this
    # process, and a crash there ended the whole script with no message and no cleanup.
    $dismLog = Join-Path $vmFolder 'dism-apply.log'
    $out = & "$env:SystemRoot\System32\Dism.exe" /English /Apply-Image "/ImageFile:$wim" "/Index:$($pick.ImageIndex)" "/ApplyDir:${windowsLetter}:\" "/LogPath:$dismLog" 2>&1
    $code = $LASTEXITCODE
    if ($code -ne 0) {
        $said = @($out | ForEach-Object { "$_".Trim() } | Where-Object { $_ -and $_ -notmatch '^\[[= .%0-9]*\]$' }) | Select-Object -Last 4
        $logged = @(Get-Content -LiteralPath $dismLog -ErrorAction SilentlyContinue | Where-Object { $_ -match ', Error ' } | ForEach-Object { ($_ -split ', Error\s+', 2)[1].Trim() }) | Select-Object -Last 3
        throw ("Applying Windows failed (DISM exit code {0}, 0x{1:X8}). {2} {3}" -f $code, $code, ($said -join ' '), ($logged -join ' ')).Trim()
    }
    $out = & "$env:SystemRoot\System32\bcdboot.exe" "${windowsLetter}:\Windows" /s "${systemLetter}:" /f UEFI 2>&1
    if ($LASTEXITCODE -ne 0) { throw "bcdboot failed: $out" }

    $computerName = [string]$in.computerName
    $password = New-Password
    $panther = "${windowsLetter}:\Windows\Panther"
    New-Item -ItemType Directory -Force -Path $panther | Out-Null
    Set-Content -LiteralPath (Join-Path $panther 'unattend.xml') -Value (New-Unattend $computerName $password $language (Get-TimeZone).Id) -Encoding UTF8
    $credential = New-Object System.Management.Automation.PSCredential("$computerName\$adminUser", (ConvertTo-SecureString $password -AsPlainText -Force))
    # DPAPI: only this user, on this computer, can read it.
    $credential | Export-Clixml -LiteralPath ([string]$in.credentialPath)

    Remove-PartitionAccessPath -DiskNumber $number -PartitionNumber $system.PartitionNumber -AccessPath "${systemLetter}:\"
    Set-Partition -DiskNumber $number -PartitionNumber $system.PartitionNumber -GptType '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
    Dismount-VHD -Path $vhdPath
    $vhdMounted = $false
    if ($isoMountedHere) {
        Dismount-DiskImage -ImagePath $media | Out-Null
        $isoMountedHere = $false
    }

    # ---- virtual machine --------------------------------------------------------
    Say "Creating the VM '$name' ($([int]$in.cpus) processors, $([int]$in.memoryGb) GB)."
    $vm = New-VM -Name $name -Generation 2 -MemoryStartupBytes ([int64]$in.memoryGb * 1GB) -VHDPath $vhdPath -SwitchName $switchName -Path ([string]$in.folder)
    Set-VM -VM $vm -ProcessorCount ([int]$in.cpus) -StaticMemory -CheckpointType Standard -AutomaticCheckpointsEnabled $false `
        -AutomaticStartAction Nothing -AutomaticStopAction ShutDown -Notes $marker
    Set-VMFirmware -VM $vm -EnableSecureBoot On -SecureBootTemplate MicrosoftWindows
    Set-VMKeyProtector -VM $vm -NewLocalKeyProtector
    Enable-VMTPM -VM $vm
    Enable-VMIntegrationService -VM $vm -Name 'Guest Service Interface'
    Start-VM -VM $vm

    Say 'Windows is setting itself up in the VM. This takes 5 to 15 minutes.'
    $started = Get-Date
    $nextNote = $started.AddMinutes(3)
    while ($true) {
        $ready = $false
        try {
            $ready = Invoke-Command -VMName $name -Credential $credential -ErrorAction Stop -ScriptBlock { [bool](Get-Process explorer -ErrorAction SilentlyContinue) }
        } catch { }
        if ($ready) { break }
        if ((Get-VM -Id $vm.Id).State -ne 'Running') { throw "The VM stopped during Windows setup (it is $((Get-VM -Id $vm.Id).State))." }
        if ((Get-Date) -gt $started.AddMinutes(45)) { throw 'Windows setup did not reach the desktop within 45 minutes. Open the VM in Hyper-V Manager to see where it stopped.' }
        if ((Get-Date) -gt $nextNote) {
            Say ('Still setting up ({0:N0} minutes).' -f ((Get-Date) - $started).TotalMinutes)
            $nextNote = (Get-Date).AddMinutes(3)
        }
        Start-Sleep -Seconds 15
    }
    Say 'Windows is at the desktop. Configuring it.'

    # ---- guest configuration ----------------------------------------------------
    $session = New-PSSession -VMName $name -Credential $credential
    try {
        Invoke-Command -Session $session -ArgumentList $guestIp, $length, $gatewayIp, $dns -ScriptBlock {
            param($ip, $length, $gateway, $dns)
            $ErrorActionPreference = 'Stop'
            $adapter = Get-NetAdapter | Where-Object Status -eq 'Up' | Select-Object -First 1
            if (-not $adapter) { throw 'The VM has no connected network adapter.' }
            Get-NetIPAddress -InterfaceIndex $adapter.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue | Remove-NetIPAddress -Confirm:$false -ErrorAction SilentlyContinue
            Remove-NetRoute -InterfaceIndex $adapter.ifIndex -DestinationPrefix '0.0.0.0/0' -Confirm:$false -ErrorAction SilentlyContinue
            New-NetIPAddress -InterfaceIndex $adapter.ifIndex -IPAddress $ip -PrefixLength $length -DefaultGateway $gateway | Out-Null
            Set-DnsClientServerAddress -InterfaceIndex $adapter.ifIndex -ServerAddresses $dns
            # Updates are installed by the Studio, then saved in the checkpoint.
            $au = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU'
            New-Item -Path $au -Force | Out-Null
            Set-ItemProperty -Path $au -Name NoAutoUpdate -Value 1 -Type DWord
            foreach ($setting in 'standby-timeout-ac', 'monitor-timeout-ac', 'hibernate-timeout-ac') { powercfg.exe /change $setting 0 | Out-Null }
            Set-ExecutionPolicy -ExecutionPolicy RemoteSigned -Scope LocalMachine -Force
            Remove-Item -LiteralPath "$env:SystemRoot\Panther\unattend.xml" -Force -ErrorAction SilentlyContinue
        }
        Say "The VM is $guestIp, behind NAT."

        $online = $false
        foreach ($attempt in 1..6) {
            $online = Invoke-Command -Session $session -ScriptBlock {
                try { (Invoke-WebRequest -UseBasicParsing -Uri 'http://www.msftconnecttest.com/connecttest.txt' -TimeoutSec 20).Content -eq 'Microsoft Connect Test' } catch { $false }
            }
            if ($online) { break }
            Start-Sleep -Seconds 10
        }
        if ($online) { Say 'The VM can reach the internet.' } else { Say 'WARNING: the VM cannot reach the internet yet, so live tests that download installers will fail.' }

        # This script runs in Windows PowerShell, whose module path leaves out
        # PowerShell 7's folders, where the module is often installed.
        $roots = @($env:PSModulePath -split ';') + @(
            (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'PowerShell\Modules'),
            (Join-Path $env:ProgramFiles 'PowerShell\Modules'),
            (Join-Path $env:ProgramFiles 'PowerShell\7\Modules'))
        $yaml = $roots | Where-Object { $_ } | Select-Object -Unique | ForEach-Object {
            Get-ChildItem -LiteralPath (Join-Path $_ 'powershell-yaml') -Directory -ErrorAction SilentlyContinue |
                Where-Object { (Test-Path -LiteralPath (Join-Path $_.FullName 'powershell-yaml.psd1')) -and ($_.Name -as [version]) } |
                ForEach-Object { [pscustomobject]@{ Version = [version]$_.Name; ModuleBase = $_.FullName } }
        } | Sort-Object Version -Descending | Select-Object -First 1
        if ($yaml) {
            $destination = "C:\Program Files\WindowsPowerShell\Modules\powershell-yaml\$($yaml.Version)"
            Invoke-Command -Session $session -ArgumentList $destination -ScriptBlock { param($d) New-Item -ItemType Directory -Force -Path $d | Out-Null }
            Copy-Item -ToSession $session -Path (Join-Path $yaml.ModuleBase '*') -Destination $destination -Recurse -Force
            Say "Installed powershell-yaml $($yaml.Version) in the VM."
        } else {
            Say 'WARNING: powershell-yaml is not installed on this computer, so it was not copied into the VM. The harness needs it.'
        }

        $guest = Invoke-Command -Session $session -ScriptBlock {
            $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
            cscript.exe //nologo "$env:SystemRoot\System32\slmgr.vbs" /ato | Out-Null
            $license = Get-CimInstance SoftwareLicensingProduct -Filter "PartialProductKey IS NOT NULL AND ApplicationID='55c92734-d682-4d71-983e-d6ec3f16059f'" |
                Select-Object -First 1
            [pscustomobject]@{
                build     = '{0}.{1}' -f $cv.CurrentBuild, $cv.UBR
                version   = [string]$cv.DisplayVersion
                activated = ($license -and $license.LicenseStatus -eq 1)
            }
        }
    } finally {
        Remove-PSSession -Session $session -ErrorAction SilentlyContinue
    }
    if ($guest.activated) { Say 'Windows is activated.' } else { Say 'Windows is not activated yet (no KMS server answered). Tests still run; activate it from inside the VM if your licence needs it.' }

    # ---- checkpoint -------------------------------------------------------------
    Say 'Letting Windows settle for a minute before the checkpoint.'
    Start-Sleep -Seconds 60
    Checkpoint-VM -VM $vm -SnapshotName $checkpointName
    $taken = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    Say "Saved the '$checkpointName' checkpoint. The VM is ready."

    Send-Result ([ordered]@{
        ok             = $true
        vmId           = $vm.Id.ToString()
        checkpointUnix = $taken
        osBuild        = $guest.build
        edition        = ('{0} {1}' -f $pick.ImageName, $guest.version).Trim()
        online         = [bool]$online
        activated      = [bool]$guest.activated
        message        = ''
    })
    exit 0
} catch {
    $message = $_.Exception.Message
    Say "FAILED: $message"
    if ($vhdMounted) { Dismount-VHD -Path $vhdPath -ErrorAction SilentlyContinue }
    if ($vm) {
        Stop-VM -VM $vm -TurnOff -Force -ErrorAction SilentlyContinue
        Say "Left '$name' turned off so you can look at it in Hyper-V Manager. The next build removes it."
    } elseif (Test-Path -LiteralPath $buildMarker) {
        Remove-Item -LiteralPath $vmFolder -Recurse -Force -ErrorAction SilentlyContinue
    }
    Send-Result ([ordered]@{ ok = $false; replaced = $replaced; message = $message })
    exit 1
} finally {
    if ($isoMountedHere) { Dismount-DiskImage -ImagePath $media -ErrorAction SilentlyContinue | Out-Null }
    if ($mutex) { try { $mutex.ReleaseMutex() } catch { } }
}
