# Prepares Windows 11 for microbox and starts its installation: WSL2, Ubuntu 24.04 in it, and
# nested virtualization, then install.sh and `microbox setup` in Ubuntu.
#
#   powershell -NoProfile -Command "irm https://github.com/pmkDev/agent-microbox/releases/latest/download/install.ps1 | iex"
#
# What it does, what you trust and how to undo it:
# https://github.com/pmkDev/agent-microbox/blob/main/docs/install.md#windows
#
# It takes no options. The only variable that it looks at is CI: when that is set, nobody can answer,
# and it does nothing. It remembers nothing: every start looks again and goes on from what is there.
# Everything is in functions, and the last line starts them: a script that arrived only in part
# does nothing.
#
# For whoever changes it:
# - It must run in Windows PowerShell 5.1, which every Windows has. That reads a file without a
#   mark in the code page of the system, so there are only ASCII characters here.
# - No `exit`: in a PowerShell window that would close the window, with all that was said.
# - What WSL does is taken from its source (https://github.com/microsoft/WSL) and documentation.

# --- What it says and asks ---------------------------------------------------------------------

# The first line starts with `microbox: `, further ones with the mark that microbox uses too.
function Write-Text([string] $Text) {
    $lines = $Text -split "`r?`n"
    Write-Host "microbox: $($lines[0])"
    foreach ($line in ($lines | Select-Object -Skip 1)) { Write-Host "  | $line" }
}

function Write-Finding([string] $State, [string] $Text) {
    Write-Host ('  {0,-9}{1}' -f $State, $Text)
}

# Everything but y and yes is a no.
function Confirm-Yes([string] $Question) {
    @('y', 'yes') -contains "$(Read-Answer "$Question [y/N]")".Trim()
}

# Explains a change and asks. Nothing changes before a yes.
function Confirm-Step([string] $Changes, [string] $Undo, [string] $Command) {
    Write-Text "next step: $Changes`nTo undo it: $Undo`nCommand: $Command"
    if (Confirm-Yes 'Do it now?') { return $true }
    Write-Text "not done. $again"
    $false
}

# --- This machine ------------------------------------------------------------------------------
# The tests put a machine that does not exist in place of the functions of this part.

function Get-LanguageMode { "$($ExecutionContext.SessionState.LanguageMode)" }

function Get-SessionFact {
    @{
        System           = "$([Environment]::OSVersion.Platform)"
        Wide             = [Environment]::Is64BitProcess
        Ci               = "$env:CI"
        Window           = $Host.Name
        InputRedirected  = [Console]::IsInputRedirected
        OutputRedirected = [Console]::IsOutputRedirected
    }
}

# Why it cannot work in this PowerShell, or nothing.
function Get-Obstacle {
    # First: in another mode not even the facts can be found out.
    if ((Get-LanguageMode) -ne 'FullLanguage') {
        return 'a policy of this machine restricts PowerShell (language mode), and this script needs all of it'
    }
    $session = Get-SessionFact
    if ($session.System -ne 'Win32NT') {
        'this is not Windows. On Linux, install.sh installs microbox'
    } elseif (-not $session.Wide) {
        'this is a 32-bit PowerShell, which does not see WSL. Open the PowerShell without (x86) in its name'
    } elseif ($session.Ci -or $session.Window -ne 'ConsoleHost' -or $session.InputRedirected -or $session.OutputRedirected) {
        'it asks before each change, and nobody can answer here. Start it in a window of PowerShell or in Windows Terminal'
    }
}

function Get-RegistryValue([string] $Key, [string] $Name) {
    try { (Get-ItemProperty -LiteralPath $Key -Name $Name -ErrorAction Stop).$Name } catch { $null }
}

function Get-CimValue([string] $Class, [string] $Property, [string] $Filter) {
    try {
        $found = if ($Filter) { Get-CimInstance -ClassName $Class -Filter $Filter -ErrorAction Stop }
        else { Get-CimInstance -ClassName $Class -ErrorAction Stop }
        ($found | Select-Object -First 1).$Property
    } catch { $null }
}

# What cannot be found out is $null.
function Get-WindowsFact {
    $control = 'HKLM:\SYSTEM\CurrentControlSet\Control'
    @{
        Build      = [Environment]::OSVersion.Version.Build
        Product    = Get-RegistryValue "$control\ProductOptions" 'ProductType'
        Processor  = Get-RegistryValue "$control\Session Manager\Environment" 'PROCESSOR_ARCHITECTURE'
        # While a hypervisor runs, Windows calls the firmware's switch off, whatever it is.
        Hypervisor = Get-CimValue 'Win32_ComputerSystem' 'HypervisorPresent'
        Firmware   = Get-CimValue 'Win32_Processor' 'VirtualizationFirmwareEnabled'
        Model      = "$(Get-CimValue 'Win32_ComputerSystem' 'Manufacturer') $(Get-CimValue 'Win32_ComputerSystem' 'Model')"
    }
}

# From the registry and the services, not from wsl.exe: where WSL is missing or broken, some
# versions of that program offer to install it at the press of any key.
function Get-WslFact {
    $lxss = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss'
    @{
        # WSLService belongs to the current WSL, LxssManager to the older ones.
        Service   = [bool] (Get-Service -Name 'WSLService', 'LxssManager' -ErrorAction SilentlyContinue)
        Version   = Get-RegistryValue "HKLM:\$lxss\MSI" 'Version'
        Compute   = [bool] (Get-Service -Name 'vmcompute' -ErrorAction SilentlyContinue)
        # Hyper-V alone brings the service above too, but the driver only comes with the feature. WSL
        # looks for it from this build on (wslutil.cpp, IsVirtualMachinePlatformInstalled).
        Network   = [bool] (Get-Service -Name 'HNS' -ErrorAction SilentlyContinue) -and
            ([Environment]::OSVersion.Version.Build -lt 22621 -or
                (Test-Path -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\vfpext'))
        # 1: on.
        Platform  = Get-CimValue 'Win32_OptionalFeature' 'InstallState' "Name='VirtualMachinePlatform'"
        # WSL writes here which parts of Windows it turned on since Windows started.
        SinceBoot = Get-RegistryValue "HKCU:\$lxss\InstallStatus" '(default)'
        # The version of WSL for new distributions, when the user chose one.
        Default   = Get-RegistryValue "HKCU:\$lxss" 'DefaultVersion'
    }
}

function Get-ConfigPath {
    Join-Path ([Environment]::GetFolderPath('UserProfile')) '.wslconfig'
}

function Test-KeyWaiting { [Console]::KeyAvailable }

function Skip-Key { $null = [Console]::ReadKey($true) }

function Read-Answer([string] $Question) {
    # What was typed before the question is no answer to it.
    while (Test-KeyWaiting) { Skip-Key }
    Read-Host $Question
}

function Join-Argument([string[]] $Arguments) {
    $quoted = foreach ($argument in $Arguments) {
        if ($argument -match '["]|\\$') { throw "cannot hand this over: $argument" }
        if ($argument -match '[^\w./:=~-]') { "`"$argument`"" } else { $argument }
    }
    $quoted -join ' '
}

function Start-Program([Diagnostics.ProcessStartInfo] $Start) { [Diagnostics.Process]::Start($Start) }

# Runs a program with nothing to read, and gives its exit code and what it wrote to stdout.
function Get-Output([string] $Program, [string[]] $Arguments) {
    $start = New-Object System.Diagnostics.ProcessStartInfo $Program, (Join-Argument $Arguments)
    $start.UseShellExecute = $false
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    # Without this, wsl.exe writes UTF-16. An older one does so anyway: of the ASCII in it, which is
    # all that is looked at here, only zeros between the letters are left to remove.
    $start.EnvironmentVariables['WSL_UTF8'] = '1'
    $process = Start-Program $start
    $process.StandardInput.Close()
    $errors = $process.StandardError.ReadToEndAsync()
    $text = $process.StandardOutput.ReadToEnd()
    $process.WaitForExit()
    $null = $errors.Result
    @{ Code = $process.ExitCode; Text = $text -replace "`0", '' }
}

# Runs a program in this window, where the user sees it and can answer it. Gives its exit code.
function Invoke-Here([string] $Program, [string[]] $Arguments) {
    $start = New-Object System.Diagnostics.ProcessStartInfo $Program, (Join-Argument $Arguments)
    $start.UseShellExecute = $false
    $process = Start-Program $start
    $process.WaitForExit()
    $process.ExitCode
}

function Get-SystemDirectory { [Environment]::SystemDirectory }

# With its whole path: Windows looks for a bare name in other directories too.
function Get-SystemProgram([string] $Name) { "$(Get-SystemDirectory)\$Name" }

function Get-WslOutput([string[]] $Arguments) { Get-Output (Get-SystemProgram 'wsl.exe') $Arguments }

function Invoke-Wsl([string[]] $Arguments) { Invoke-Here (Get-SystemProgram 'wsl.exe') $Arguments }

# Runs a program of Windows as administrator, in a window of its own that stays open after a
# failure. Gives its exit code, or nothing when Windows did not get the permission.
function Invoke-Elevated([string] $Name, [string] $Arguments) {
    $inside = "`$global:LASTEXITCODE = 1; & '$(Get-SystemProgram $Name)' $Arguments; " +
        "`$code = `$LASTEXITCODE; if (@(0, 3010) -notcontains `$code) " +
        "{ `$null = Read-Host 'That did not work. Enter closes this window' }; exit `$code"
    $start = New-Object System.Diagnostics.ProcessStartInfo (
        Get-SystemProgram 'WindowsPowerShell\v1.0\powershell.exe'), "-NoProfile -Command `"$inside`""
    $start.UseShellExecute = $true
    $start.Verb = 'runas'
    try { $process = Start-Program $start } catch { return $null }
    $process.WaitForExit()
    $process.ExitCode
}

# --- Windows -----------------------------------------------------------------------------------

# Whether this Windows runs in a virtual machine, by the names that these give themselves. Windows
# only says that a hypervisor runs, and that can be its own or the one of the host. The names are
# from Microsoft (https://learn.microsoft.com/archive/technet-wiki/942.hyper-v-how-to-detect-if-a-computer-is-a-vm-using-script)
# and from systemd (src/basic/virt.c). One with another name is not noticed.
function Test-Guest($Windows) {
    "$($Windows.Model)" -match ('Virtual Machine|VMware|VirtualBox|innotek|KVM|QEMU|Xen|Parallels|Bochs|BHYVE|' +
        'KubeVirt|OpenStack|Amazon EC2|Google Compute Engine|Alibaba Cloud ECS')
}

# Everything that no step here can bring. Changes nothing.
function Test-Windows {
    $windows = Get-WindowsFact
    $name = if ($windows.Product -and $windows.Product -ne 'WinNT') { 'Windows Server' }
    elseif ($windows.Build -ge 22000) { 'Windows 11' }
    else { 'Windows 10 or older' }
    $name = "$name (build $($windows.Build)), processor $($windows.Processor)"
    $supported = $name.StartsWith('Windows 11') -and $windows.Processor -eq 'AMD64'
    # The switch in the firmware does not matter where a hypervisor already runs.
    $guest = ($windows.Hypervisor -or $windows.Firmware) -and (Test-Guest $windows)
    $virtualization = if ($guest) { 'unknown' }
    elseif ($windows.Hypervisor -or $windows.Firmware) { 'on' }
    elseif ($null -eq $windows.Firmware -or $null -eq $windows.Hypervisor) { 'unknown' }
    else { 'off' }

    Write-Text 'what microbox needs on Windows:'
    Write-Finding $(if ($supported) { 'ok' } else { 'MISSING' }) "Windows: $name"
    Write-Finding $(if ($virtualization -eq 'on') { 'ok' } elseif ($virtualization -eq 'off') { 'MISSING' } else { 'unknown' }) `
        "Virtualization: $virtualization$(if ($guest) { ", because this is a virtual machine ($($windows.Model -replace '[^\x20-\x7e]', '?'))" })"
    if (-not $supported) {
        Write-Text ("it needs Windows 11 on an x86_64 processor (AMD64). Nothing was changed. The live demo shows boxes at work without an installation:`n" +
            'https://amp-live-demo.philippkoulen.workers.dev')
        return $false
    }
    if ($virtualization -eq 'off') {
        Write-Text ("the processor's virtualization is off, and WSL2 needs it. Turn it on in the firmware of the computer (BIOS or UEFI), where it is often called VT-x, AMD-V or SVM. Microsoft says how to get there:`n" +
            "https://support.microsoft.com/windows/c5578302-6e43-4b4b-a449-8ced115f58e1`n" +
            "If this Windows runs in a virtual machine, its host must allow nested virtualization.`nNothing was changed. $again")
        return $false
    }
    if ($guest) {
        Write-Text ("WSL2 works in a virtual machine only when the host allows nested virtualization, and that does not show here. Without it, the steps below end with an Ubuntu that does not start. If you are not sure, say no to the first one and look at the host. On Hyper-V it is this command, as administrator and with this machine turned off:`n" +
            "Set-VMProcessor -VMName <name> -ExposeVirtualizationExtensions `$true`n" +
            "More: https://learn.microsoft.com/windows/wsl/faq#can-i-run-wsl-2-in-a-virtual-machine-`n" +
            "With it WSL2 works, but a box may still not start: it would be a virtual machine in the one of WSL, in this one. Microsoft supports WSL2 in a virtual machine of Hyper-V, but no virtualization other than Hyper-V there, and a box uses KVM:`n" +
            'https://learn.microsoft.com/windows-server/virtualization/hyper-v/nested-virtualization')
    }
    $true
}

# --- WSL ---------------------------------------------------------------------------------------

# Whether the feature waits for a restart since WSL turned it on.
function Test-Waiting($Wsl) { "$($Wsl.SinceBoot)" -match 'VirtualMachinePlatform' }

# WSL itself looks at the same: what the feature brings, and the feature.
function Test-Platform($Wsl) {
    -not (Test-Waiting $Wsl) -and $Wsl.Compute -and $Wsl.Network -and ($null -eq $Wsl.Platform -or $Wsl.Platform -eq 1)
}

# The window with the command is gone after a restart.
function Write-Restart {
    Write-Text ("Windows has to restart before WSL2 works. RESTART IT YOURSELF, then type the same command again:`n" +
        'powershell -NoProfile -Command "irm https://github.com/pmkDev/agent-microbox/releases/latest/download/install.ps1 | iex"' +
        "`nIt looks again and goes on from there. Nothing starts by itself.`nIf you have restarted already: $troubleshooting")
}

# All parts of WSL2 are there. Without the hypervisor Ubuntu would be downloaded and then not start.
function Test-Hypervisor([string] $Version) {
    if ((Get-WindowsFact).Hypervisor -ne $false) {
        Write-Finding 'ok' "WSL2: $(if ($Version) { $Version } else { 'an older version' })"
        return $true
    }
    Write-Finding 'MISSING' 'WSL2: the hypervisor of Windows does not run'
    Write-Text ("WSL2 needs it. If you have not restarted Windows since WSL was installed, do that. Otherwise it is probably turned off, which some do for other programs with virtual machines, such as older versions of VirtualBox and VMware. This script does not change that. In a PowerShell as administrator, this turns it on with the next restart:`n" +
        "bcdedit /set hypervisorlaunchtype Auto`nMore: $troubleshooting`n$again")
    $false
}

function Install-Wsl {
    $wsl = Get-WslFact
    if ($wsl.Service -and (Test-Platform $wsl)) { return Test-Hypervisor $wsl.Version }
    Write-Finding 'MISSING' 'WSL2'
    if (-not (Test-Platform $wsl) -and ($wsl.Platform -eq 1 -or (Test-Waiting $wsl))) {
        # Turned on, and nothing of it is there yet.
        Write-Restart
        return $false
    }
    if ($wsl.Service) {
        # The current WSL can do this itself with `wsl --install --no-distribution`. An older one shows
        # its help instead (https://learn.microsoft.com/windows/wsl/install).
        $program = 'dism.exe'
        $arguments = '/online /enable-feature /featurename:VirtualMachinePlatform /all /norestart'
        $changes = "it turns on the Windows feature Virtual Machine Platform, which WSL2 needs. WSL is already there."
        $undo = 'turn "Virtual Machine Platform" off under "Turn Windows features on or off".'
    } else {
        $program = 'wsl.exe'
        $arguments = '--install --no-distribution'
        $changes = "it installs the Windows Subsystem for Linux (WSL) from Microsoft and turns on the Windows feature Virtual Machine Platform, which it needs."
        $undo = '`wsl --uninstall`, then turn "Virtual Machine Platform" off under "Turn Windows features on or off".'
    }
    $changes += ' Older versions of VirtualBox and VMware do not work beside that feature.'
    $changes += ' Windows asks for your permission, and a window of its own opens. Afterwards Windows usually has to restart; this script does not do that.'
    if (-not (Confirm-Step $changes $undo "$($program -replace '\.exe$') $arguments")) { return $false }
    $code = Invoke-Elevated $program $arguments
    if ($null -eq $code) {
        Write-Text "Windows did not get your permission, so nothing was changed. $again"
        return $false
    }
    # 3010: done, and Windows has to restart.
    if (@(0, 3010) -notcontains $code) {
        Write-Text "that did not work (exit code $code). What helps: $troubleshooting`n$again"
        return $false
    }
    $wsl = Get-WslFact
    if ($code -eq 0 -and $wsl.Service -and (Test-Platform $wsl)) { return Test-Hypervisor $wsl.Version }
    Write-Restart
    $false
}

# What runs in WSL now, for the steps that end it. The names are shown as they are only when they
# are plain text.
function Get-Running {
    $names = (Get-WslOutput '--list', '--running', '--quiet').Text -split "`r?`n" | Where-Object { $_.Trim() }
    if (-not $names) { return 'No distribution runs now.' }
    "These run now: $((($names | ForEach-Object { $_.Trim() }) -join ', ') -replace '[^\x20-\x7e]', '?')."
}

# The installation of a distribution without starting it needs WSL 2.4.4 or newer.
function Test-WslVersion {
    $known = [version] '0.0'
    [version]::TryParse("$((Get-WslFact).Version)", [ref] $known) -and $known -ge [version] '2.4.4'
}

function Update-Wsl {
    if (Test-WslVersion) { return $true }
    $changes = "it updates WSL, which is too old to install Ubuntu here (it needs 2.4.4). That ends everything that runs in WSL, in every distribution, with what is not saved there. $(Get-Running)"
    $undo = 'https://github.com/microsoft/WSL/releases has the older versions.'
    if (-not (Confirm-Step $changes $undo 'wsl --update')) { return $false }
    $code = Invoke-Wsl '--update'
    if (Test-WslVersion) { return $true }
    Write-Text "WSL is still too old (exit code $code). What helps: $troubleshooting`n$again"
    $false
}

# --- Ubuntu ------------------------------------------------------------------------------------

# The version of WSL that the distribution $Name uses, or nothing when it is not there.
function Get-DistributionVersion([string] $Name) {
    # `NAME STATE VERSION`, the default with a star in front.
    $line = (Get-WslOutput '--list', '--verbose').Text -split "`r?`n" |
        Where-Object { $_ -match "^[\s*]*$([regex]::Escape($Name))\s.*\s([12])\s*$" } | Select-Object -First 1
    if ($line) { [int] $line.Trim().Substring($line.Trim().Length - 1) }
}

function Get-UbuntuOutput([string] $Ubuntu, [string[]] $Command) {
    Get-WslOutput (@('--distribution', $Ubuntu, '--exec') + $Command)
}

# The name of the distribution with Ubuntu 24.04, or nothing. The one from the Store, whose name is
# only `Ubuntu`, has another version for some.
function Find-Ubuntu {
    if (Get-DistributionVersion 'Ubuntu-24.04') { return 'Ubuntu-24.04' }
    if ((Get-DistributionVersion 'Ubuntu') -and
        (Get-UbuntuOutput 'Ubuntu' 'cat', '/etc/os-release').Text -match '(?m)^VERSION_ID="24\.04"\s*$') { 'Ubuntu' }
}

# Gives the name of the distribution, or nothing when it cannot go on.
function Install-Ubuntu {
    $ubuntu = Find-Ubuntu
    if (-not $ubuntu) {
        Write-Finding 'MISSING' 'Ubuntu 24.04 in WSL'
        if (-not (Update-Wsl)) { return }
        $changes = 'it downloads Ubuntu 24.04 (about 400 MB) and adds it to WSL as the distribution Ubuntu-24.04. Your other distributions stay as they are.'
        $undo = '`wsl --unregister Ubuntu-24.04`, which deletes it with all files in it.'
        $command = '--install', '--distribution', 'Ubuntu-24.04', '--no-launch'
        # Only where the user made WSL1 the default. Otherwise a new distribution gets WSL2.
        if ((Get-WslFact).Default -eq 1) { $command += '--version', '2' }
        if (-not (Confirm-Step $changes $undo "wsl $command")) { return }
        $code = Invoke-Wsl $command
        $ubuntu = Find-Ubuntu
        if (-not $ubuntu) {
            Write-Text "Ubuntu 24.04 is still not there (exit code $code). What WSL said about it stands above. What helps: $troubleshooting`n$again"
            return
        }
    }
    if ((Get-DistributionVersion $ubuntu) -ne 2) {
        Write-Finding 'MISSING' "WSL2 for $ubuntu, which uses WSL1"
        Write-Text "WSL1 has no virtual machines, so no box can start there. This script does not convert your files. ``wsl --set-version $ubuntu 2`` does; make a copy first, with ``wsl --export $ubuntu <file>``. $again"
        return
    }
    $started = Get-UbuntuOutput $ubuntu 'true'
    if ($started.Code -ne 0) {
        Write-Finding 'MISSING' "Ubuntu 24.04: $ubuntu does not start (exit code $($started.Code))"
        Write-Text "``wsl --distribution $ubuntu`` shows why. What helps: $troubleshooting`n$again"
        return
    }
    Write-Finding 'ok' "Ubuntu 24.04: the distribution $ubuntu"
    $ubuntu
}

function Test-User([string] $Ubuntu) { (Get-UbuntuOutput $Ubuntu 'id', '-u').Text.Trim() -match '^[1-9]\d*$' }

# Ubuntu asks for its user the first time that somebody opens it.
function Add-User([string] $Ubuntu) {
    if (Test-User $Ubuntu) {
        Write-Finding 'ok' 'Your user in Ubuntu'
        return $true
    }
    Write-Finding 'MISSING' 'Your user in Ubuntu'
    $changes = "it opens Ubuntu, which asks you for a user name and a password of your choice. The password is not shown while you type, and ``sudo`` asks for it later.`nWhen Ubuntu waits for a command (`$ at the end of the line), type ``exit``: this script then goes on."
    if (-not (Confirm-Step $changes 'the user is part of Ubuntu and goes with it.' "wsl --distribution $Ubuntu")) { return $false }
    $null = Invoke-Wsl '--distribution', $Ubuntu
    if (Test-User $Ubuntu) {
        Write-Finding 'ok' 'Your user in Ubuntu'
        return $true
    }
    Write-Text "$Ubuntu still starts as root. microbox is installed for a user: make one there and make it the default (https://learn.microsoft.com/windows/wsl/wsl-config#user-settings). $again"
    $false
}

# --- .wslconfig --------------------------------------------------------------------------------
# WSL reads it with a grammar of its own (src/shared/configfile/configfile.cpp in its source): the
# first entry with a name counts, upper and lower case are the same, a line that it does not
# understand is skipped, `#` starts a comment outside of quotes, and a backslash at the end of a
# value takes the next line along.

# Where the value ends that starts at the beginning of $Rest, and whether it goes on in the next line.
function Measure-Value([string] $Rest) {
    $quoted = $false
    for ($i = 0; $i -lt $Rest.Length; $i++) {
        switch ($Rest[$i]) {
            '\' {
                if ($i -eq $Rest.Length - 1) { return @{ Length = $Rest.Length; Continued = $true } }
                $i++
            }
            '"' { $quoted = -not $quoted }
            '#' { if (-not $quoted) { return @{ Length = $i; Continued = $false } } }
        }
    }
    @{ Length = $Rest.Length; Continued = $false }
}

# The entry nestedVirtualization in the text of a .wslconfig, as WSL reads it.
function Find-NestedVirtualization([string] $Text) {
    # The lines at 0, 2, 4, ..., and between them how each one ends.
    $parts = $Text -split '(\r\n|\n|\r)'
    $found = @{ Parts = $parts; Value = 'absent'; Line = -1; Start = 0; Length = 0; Header = -1 }
    $section = ''
    $continued = $false
    for ($i = 0; $i -lt $parts.Length; $i += 2) {
        $line = $parts[$i]
        if ($continued) {
            $continued = (Measure-Value $line).Continued
            continue
        }
        # In front of the first line there can be the mark of UTF-8 (as three characters) or UTF-16.
        $mark = if ($i -eq 0) { '(?:\xEF\xBB\xBF|\uFEFF)?' } else { '' }
        if ($line -match "^$mark[ \t]*\[([a-z][a-z0-9]*)\][ \t]*(#.*)?$") {
            $section = $Matches[1]
            if ($section -eq 'wsl2' -and $found.Header -lt 0) { $found.Header = $i }
        } elseif ($line -match "^($mark[ \t]*([a-z][a-z0-9]*)[ \t]*=[ \t]*)(.*)$") {
            $start, $name, $rest = $Matches[1].Length, $Matches[2], $Matches[3]
            $value = Measure-Value $rest
            $continued = $value.Continued
            if ($section -eq 'wsl2' -and $name -eq 'nestedVirtualization' -and $found.Line -lt 0) {
                $raw = $rest.Substring(0, $value.Length).TrimEnd(' ', "`t")
                $found.Line, $found.Start, $found.Length = $i, $start, $raw.Length
                $found.Value = if ($continued) { 'unclear' } else { switch ($raw -replace '"', '') {
                    { @('true', '1') -contains $_ } { 'true' }
                    { @('false', '0') -contains $_ } { 'false' }
                    # WSL warns about it and takes its default.
                    default { 'invalid' }
                } }
            }
        }
    }
    $found
}

# The text with nestedVirtualization=true and everything else as it was, or nothing when that
# cannot be done.
function Set-NestedVirtualization([string] $Text) {
    $found = Find-NestedVirtualization $Text
    # Its value goes on in the next line.
    if ($found.Value -eq 'unclear') { return }
    $parts = $found.Parts
    $ending = if ($parts.Length -gt 1) { $parts[1] } else { "`r`n" }
    if ($found.Line -ge 0) {
        $line = $parts[$found.Line]
        $parts[$found.Line] = $line.Substring(0, $found.Start) + 'true' + $line.Substring($found.Start + $found.Length)
        $new = $parts -join ''
    } elseif ($found.Header -ge 0) {
        $parts[$found.Header] += "${ending}nestedVirtualization=true"
        $new = $parts -join ''
    } else {
        $new = $Text
        if ($parts[-1]) { $new += $ending }
        $new += "[wsl2]${ending}nestedVirtualization=true$ending"
    }
    # Whatever is unusual in the file: it is only written when WSL will read it as meant.
    if ((Find-NestedVirtualization $new).Value -eq 'true') { $new }
}

# The text of the file, with an encoding that gives back the same bytes, or nothing when there is
# no file. WSL reads UTF-16 with its mark, and UTF-8 otherwise. For that Latin-1 is enough: it keeps
# every byte, and what is looked for and added is ASCII.
function Read-Config([string] $Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    $bytes = [IO.File]::ReadAllBytes($Path)
    $encoding = [Text.Encoding]::GetEncoding(28591)
    if ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) { $encoding = [Text.Encoding]::Unicode }
    @{ Text = $encoding.GetString($bytes); Encoding = $encoding; Bytes = $bytes }
}

# Turns nested virtualization on in the file, after making a copy of it. Says what it did.
function Edit-Config([string] $Path) {
    $config = Read-Config $Path
    if (-not $config) {
        [IO.File]::WriteAllText($Path, "[wsl2]`r`nnestedVirtualization=true`r`n", [Text.Encoding]::ASCII)
        Write-Text "done: $Path is new. To undo it, delete the file."
        return
    }
    $new = Set-NestedVirtualization $config.Text
    if (-not $new -or $config.Text.Contains("`0")) {
        throw "$Path has a form that this script does not change. Put nestedVirtualization=true below [wsl2] yourself"
    }
    $copy = "$Path.microbox-$(Get-Date -Format 'yyyyMMdd-HHmmss')"
    [IO.File]::Copy($Path, $copy, $false)
    # Before anything can go wrong with the file itself.
    Write-Text "a copy of the file as it was: $copy"
    $bytes = $config.Encoding.GetBytes($new)
    # In its place, so that its rights, a link and a hidden file stay as they are.
    $file = [IO.File]::Open($Path, 'Open', 'Write')
    try {
        $file.Write($bytes, 0, $bytes.Length)
        $file.SetLength($bytes.Length)
    } finally { $file.Dispose() }
    Write-Text 'done. To undo it, put the copy in its place.'
}

# --- Nested virtualization ---------------------------------------------------------------------

# Whether virtual machines can start in WSL: then its processor has one of these properties.
function Test-Nested([string] $Ubuntu) {
    (Get-UbuntuOutput $Ubuntu 'grep', '-qwE', 'vmx|svm', '/proc/cpuinfo').Code -eq 0
}

function Enable-NestedVirtualization([string] $Ubuntu) {
    $path = Get-ConfigPath
    $config = Read-Config $path
    $value = if ($config) { (Find-NestedVirtualization $config.Text).Value } else { 'absent' }
    $works = Test-Nested $Ubuntu
    # On Windows 11 it is on by default, so most need no entry. One that turns it off can be newer
    # than the start of WSL.
    if ($works -and $value -ne 'false') {
        Write-Finding 'ok' 'Nested virtualization: on in WSL'
        return $true
    }
    Write-Finding 'MISSING' "Nested virtualization$(if ($value -eq 'false') { ": $path turns it off" })"
    if ($value -ne 'true') {
        $changes = if ($value -eq 'false') {
            "it changes nestedVirtualization to true in $path. Somebody turned it off there; with it, programs in WSL can start virtual machines, which a box is."
        } else {
            "it puts nestedVirtualization=true below [wsl2] into $path, so that programs in WSL can start virtual machines, which a box is."
        }
        $changes += ' It holds for all your distributions. A copy of the file is made first, and its other entries stay.'
        if (-not (Confirm-Step $changes 'put the copy in its place, or delete the file if there was none.' "add nestedVirtualization=true to $path")) {
            return $false
        }
        Edit-Config $path
    }
    if ($works) { return $true }

    $changes = "it ends WSL, which reads $path only when it starts. THAT ENDS EVERYTHING THAT RUNS IN WSL, in every distribution, with what is not saved there; Docker Desktop can be part of it. $(Get-Running)"
    if (-not (Confirm-Step $changes 'nothing to undo. What you need starts again when you open it.' 'wsl --shutdown')) {
        return $false
    }
    $code = Invoke-Wsl '--shutdown'
    if (Test-Nested $Ubuntu) {
        Write-Finding 'ok' 'Nested virtualization: on in WSL'
        return $true
    }
    Write-Text ("virtual machines still cannot start in WSL (exit code $code), so no box can. Reasons can be:`n" +
        "- This Windows runs in a virtual machine. WSL2 can work there and a box still not.`n" +
        "- $path has safeMode=true or a kernel of its own.`n" +
        "- Your company does not allow it (the policy AllowNestedVirtualization of WSL).`n$again")
    $false
}

# --- microbox ----------------------------------------------------------------------------------

function Start-Setup([string] $Ubuntu) {
    # Always bash, whatever the user's shell is.
    $in = '--distribution', $Ubuntu, '--cd', '~', '--exec', 'bash', '-c'
    $there = { (Get-WslOutput ($in + 'test -x ~/.local/bin/microbox')).Code -eq 0 }
    if (& $there) {
        Write-Finding 'ok' 'microbox in Ubuntu'
    } else {
        Write-Finding 'MISSING' 'microbox in Ubuntu'
        $install = 'curl -fsSL https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh | sh'
        $changes = "it installs microbox in Ubuntu, in your home directory there and without ``sudo``. It downloads about 270 MB."
        $undo = 'https://github.com/pmkDev/agent-microbox/blob/main/docs/install.md#remove-microbox'
        if (-not (Confirm-Step $changes $undo "$install   (in Ubuntu)")) { return }
        $code = Invoke-Wsl ($in + "set -o pipefail; $install")
        if ($code -ne 0 -or -not (& $there)) {
            Write-Text "microbox is not installed (exit code $code). The reason stands above. $again"
            return
        }
    }
    Write-Text 'Windows is ready. `microbox setup` goes on in Ubuntu. It asks before each change too.'
    # 3: something is still missing, or a new login is needed.
    while (($code = Invoke-Wsl ($in + '~/.local/bin/microbox setup')) -eq 3) {
        Write-Text 'setup is not done. If it said that you have to log in again: a new start from here is a new login.'
        if (-not (Confirm-Yes 'Start it again now?')) { break }
    }
    if ($code -ne 0) {
        Write-Text "``microbox setup`` ended with exit code ${code}: something is still missing, or the demo or the first run did not go well. What it said stands above. $again"
    }
    Write-Text "from now on microbox is in Ubuntu: open it from the Start menu, or type ``wsl --distribution $Ubuntu --cd ~``."
}

function Install-Microbox {
    $ErrorActionPreference = 'Stop'
    Set-StrictMode -Version 2.0
    # The functions above read these two.
    $again = 'Type the same command again to go on from here.'
    $troubleshooting = 'https://learn.microsoft.com/windows/wsl/troubleshooting'
    $obstacle = Get-Obstacle
    if ($obstacle) {
        Write-Text "it cannot go on: $obstacle. Nothing was changed."
        return
    }
    try {
        if (-not (Test-Windows)) { return }
        if (-not (Install-Wsl)) { return }
        $ubuntu = Install-Ubuntu
        if (-not $ubuntu) { return }
        if (-not (Add-User $ubuntu)) { return }
        if (-not (Enable-NestedVirtualization $ubuntu)) { return }
        Start-Setup $ubuntu
    } catch {
        Write-Text "it stopped: $($_.Exception.Message). $again"
    }
}

Install-Microbox
