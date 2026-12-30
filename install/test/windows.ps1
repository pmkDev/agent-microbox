# Checks install/install.ps1 (ticket #145): what it finds out, says, asks and changes, on machines
# that do not exist. Their place is the part "This machine" of the script; the rest runs as it is.
# At the end that part itself runs against a stand-in for wsl.exe and, on Windows, on the real one.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File install\test\windows.ps1
#
# CI runs it on Windows with Windows PowerShell 5.1, which every Windows has, and with PowerShell 7
# (install.yml). With PowerShell 7 it runs on Linux too. It needs nothing else, and changes nothing
# outside a directory of its own. What only a real Windows 11 shows: docs/install.md, "Try it on a
# real Windows".
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

$root = Split-Path (Split-Path $PSScriptRoot)
$file = Join-Path $root 'install/install.ps1'
$source = [IO.File]::ReadAllText($file) -replace "`r`n", "`n"
$onWindows = [Environment]::OSVersion.Platform -eq 'Win32NT'
$work = Join-Path ([IO.Path]::GetTempPath()) "microbox-windows-$PID"
$null = New-Item -ItemType Directory -Path $work

# Everything but the line that starts it.
$start = "`nInstall-Microbox`n"
if (-not $source.EndsWith($start)) { throw 'the last line of install.ps1 does not start it' }
. ([scriptblock]::Create($source.Substring(0, $source.Length - $start.Length)))

# --- The checks --------------------------------------------------------------------------------

$script:failed = 0
$script:passed = 0
function Test([string] $Name, [scriptblock] $Check) {
    try {
        & $Check
        $script:passed++
        [Console]::Out.WriteLine("ok      $Name")
    } catch {
        $script:failed++
        [Console]::Out.WriteLine("FAILED  $Name`n        $($_.Exception.Message)`n        $($_.ScriptStackTrace -replace "`n", "`n        ")")
    }
}
function Assert-Equal($Found, $Expected, [string] $What = '') {
    $found = @($Found) -join "`n"
    $expected = @($Expected) -join "`n"
    if ($found -cne $expected) { throw "$What`nexpected: $expected`nfound:    $found" }
}
function Assert-Said([string[]] $Texts) {
    foreach ($text in $Texts) {
        if (-not $script:said.Contains($text)) { throw "it did not say `"$text`", but:`n$script:said" }
    }
}
function Assert-NotSaid([string] $Text) {
    if ($script:said.Contains($Text)) { throw "it said `"$Text`":`n$script:said" }
}

# --- A machine that does not exist -------------------------------------------------------------

$config = Join-Path $work '.wslconfig'
$installIt = 'set -o pipefail; curl -fsSL https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh | sh'
$documented = 'powershell -NoProfile -Command "irm https://github.com/pmkDev/agent-microbox/releases/latest/download/install.ps1 | iex"'
$inUbuntu = '--distribution Ubuntu-24.04 --cd ~ --exec bash -c'

# A Windows 11 on which everything is ready, with the changes of $Differences.
function New-Machine([hashtable] $Differences = @{}) {
    Get-ChildItem -LiteralPath $work -Force -Filter '.wslconfig*' | Remove-Item -Force
    $machine = @{
        Windows       = @{ Build = 26100; Product = 'WinNT'; Processor = 'AMD64'; Hypervisor = $true; Firmware = $false; Model = 'Contoso Laptop 5' }
        Wsl           = @{ Service = $true; Version = '2.6.1'; Compute = $true; Network = $true; Platform = 1; SinceBoot = $null; Default = $null }
        # Name: version of WSL, version of Ubuntu, user.
        Distributions = @{ 'Ubuntu-24.04' = @(2, '24.04', 1000) }
        Running       = @()
        # Whether virtual machines can start in WSL now, and after its next start.
        Nested        = $true
        NestedLater   = { -not (Test-Path $config) -or [IO.File]::ReadAllText($config) -notmatch '(?m)^nestedVirtualization=false' }
        Microbox      = $true
        # What the user answers, one after the other. $null: yes to everything.
        Answers       = @()
        # Exit codes of what changes something: the first part of a command, and its code.
        Codes         = @{}
        SetupCodes    = @(0)
        AfterElevated = {}
    }
    foreach ($name in $Differences.Keys) { $machine[$name] = $Differences[$name] }
    $machine
}
# As Windows 11 comes from the shop.
function New-FreshMachine {
    New-Machine @{
        Windows = @{ Build = 26100; Product = 'WinNT'; Processor = 'AMD64'; Hypervisor = $false; Firmware = $true; Model = 'Contoso Laptop 5' }
        Wsl = @{ Service = $false; Version = $null; Compute = $false; Network = $false; Platform = 2; SinceBoot = $null; Default = $null }
        Distributions = @{}; Microbox = $false; Answers = $null
    }
}

function Write-Host([string] $Text) { $script:said += "$Text`n" }
# The script turns every error into a sentence, so that Start-It has to know of this one.
function Stop-Test([string] $Reason) {
    $m.Broken = $Reason
    throw $Reason
}
function Get-Obstacle {}
function Get-WindowsFact { $m.Windows }
function Get-WslFact { $m.Wsl.Clone() }
function Get-ConfigPath { $config }
function Read-Answer([string] $Question) {
    $m.Asked += 1
    $script:said += "$Question`n"
    if ($null -eq $m.Answers) { return 'y' }
    if ($m.Asked -gt $m.Answers.Count) { Stop-Test "asked too often: $Question" }
    $m.Answers[$m.Asked - 1]
}
function Invoke-Elevated([string] $Name, [string] $Arguments) {
    $m.Changes += "elevated $Name $Arguments"
    & $m.AfterElevated
    if ($m.Codes.ContainsKey($Name)) { $m.Codes[$Name] } else { 0 }
}
# What only looks. As the real one answers: names in columns, the default with a star.
function Get-WslOutput([string[]] $Arguments) {
    if (-not ($m.Wsl.Service -and $m.Wsl.Compute)) { Stop-Test "wsl.exe was started without WSL: $Arguments" }
    $answer = { param($Code, $Text = '') @{ Code = $Code; Text = $Text } }
    $names = @($m.Distributions.Keys | Sort-Object)
    switch -Regex ($Arguments -join ' ') {
        '^--list --verbose$' {
            if (-not $names) { return & $answer -1 "No distributions.`r`n" }
            $lines = foreach ($name in $names) {
                '{0} {1,-20}{2,-16}{3}' -f $(if ($name -eq $names[0]) { '*' } else { ' ' }), $name, 'Stopped', $m.Distributions[$name][0]
            }
            return & $answer 0 ("  NAME                STATE           VERSION`r`n" + ($lines -join "`r`n") + "`r`n")
        }
        '^--list --running --quiet$' { return & $answer 0 (($m.Running | ForEach-Object { "$_`r`n" }) -join '') }
        '^--distribution (\S+) (?:--cd ~ )?--exec (.*)$' {
            $name, $command = $Matches[1], $Matches[2]
            if (-not $m.Distributions.ContainsKey($name)) { return & $answer -1 'There is no distribution with the supplied name.' }
            switch ($command) {
                'true' { return & $answer $(if ($m.Codes.ContainsKey('start')) { $m.Codes['start'] } else { 0 }) }
                'id -u' { return & $answer 0 "$($m.Distributions[$name][2])`n" }
                'cat /etc/os-release' { return & $answer 0 "NAME=`"Ubuntu`"`nVERSION_ID=`"$($m.Distributions[$name][1])`"`nID=ubuntu`n" }
                'grep -qwE vmx|svm /proc/cpuinfo' { return & $answer $(if ($m.Nested) { 0 } else { 1 }) }
                'bash -c test -x ~/.local/bin/microbox' { return & $answer $(if ($m.Microbox) { 0 } else { 1 }) }
            }
        }
    }
    Stop-Test "the test does not know: wsl $Arguments"
}
# What changes something, or lets something else do so.
function Invoke-Wsl([string[]] $Arguments) {
    $command = $Arguments -join ' '
    $m.Changes += "wsl $command"
    $code = if ($m.Codes.ContainsKey($Arguments[0])) { $m.Codes[$Arguments[0]] } else { 0 }
    if ($code -ne 0) { return $code }
    switch -Wildcard ($command) {
        '--install *' {
            $version = if ($m.Wsl.Default -eq 1 -and -not $command.EndsWith('--version 2')) { 1 } else { 2 }
            $m.Distributions['Ubuntu-24.04'] = @($version, '24.04', 0)
        }
        '--update' { $m.Wsl.Version = '2.6.1' }
        '--shutdown' { $m.Nested = & $m.NestedLater }
        '--distribution Ubuntu-24.04' { $m.Distributions['Ubuntu-24.04'][2] = 1000 }
        '*install.sh*' { $m.Microbox = $true }
        '*microbox setup' {
            $code = $m.SetupCodes[0]
            $m.SetupCodes = @($m.SetupCodes | Select-Object -Skip 1)
        }
    }
    $code
}

# Starts it as the user does. What it said is in $said, what it changed in $m.Changes.
function Start-It([hashtable] $Machine) {
    $script:m = $Machine
    $m.Changes = @()
    $m.Asked = 0
    $m.Broken = ''
    $script:said = ''
    Install-Microbox
    if ($m.Broken) { throw $m.Broken }
}
function Get-Files { Get-ChildItem -LiteralPath $work -Force -Filter '.wslconfig*' | Sort-Object Name | ForEach-Object { $_.Name } }
function Set-Config([string] $Text) { [IO.File]::WriteAllText($config, $Text) }
$setup = "wsl $inUbuntu ~/.local/bin/microbox setup"

# --- From a fresh Windows 11 to microbox -------------------------------------------------------

Test 'a fresh Windows 11 gets WSL, and after a restart the same command goes on to the end' {
    $machine = New-FreshMachine
    # Only the restart brings what the feature needs.
    $machine.AfterElevated = { $m.Wsl = @{ Service = $true; Version = '2.6.1'; Compute = $false; Network = $false; Platform = 1; SinceBoot = 'VirtualMachinePlatform'; Default = $null } }
    Start-It $machine
    Assert-Equal $m.Changes 'elevated wsl.exe --install --no-distribution'
    # The window is gone after the restart, and with it the command.
    Assert-Said 'RESTART IT YOURSELF', 'type the same command again', "`n  | $documented`n", 'Nothing starts by itself'

    # Too early: it changes nothing and says it again.
    Start-It $machine
    Assert-Equal $m.Changes @()
    Assert-Equal $m.Asked 0
    Assert-Said 'RESTART IT YOURSELF'

    $machine.Wsl = @{ Service = $true; Version = '2.6.1'; Compute = $true; Network = $true; Platform = 1; SinceBoot = $null; Default = $null }
    $machine.Windows.Hypervisor = $true
    $machine.Windows.Firmware = $false
    Start-It $machine
    Assert-Equal $m.Changes @(
        'wsl --install --distribution Ubuntu-24.04 --no-launch'
        'wsl --distribution Ubuntu-24.04'
        "wsl $inUbuntu $installIt"
        $setup
    )
    Assert-Equal (Get-Files) @() '.wslconfig is not needed on Windows 11'
    Assert-Said 'type `exit`'
}

Test 'on a machine that is ready it asks nothing, changes nothing and starts setup' {
    foreach ($text in $null, "[wsl2]`r`nmemory=8GB`r`n", "[wsl2]`nnestedVirtualization=true`n") {
        $machine = New-Machine
        if ($text) { Set-Config $text }
        Start-It $machine
        Assert-Equal $m.Changes $setup
        Assert-Equal $m.Asked 0
        if ($text) { Assert-Equal ([IO.File]::ReadAllText($config)) $text }
        Assert-Equal (Get-Files) $(if ($text) { '.wslconfig' } else { @() })
    }
}

# Each machine lacks one thing that a step brings.
$steps = [ordered] @{
    'WSL'                      = { New-FreshMachine }
    'the Virtual Machine Platform' = { New-Machine @{ Wsl = @{ Service = $true; Version = '2.6.1'; Compute = $false; Network = $false; Platform = 2; SinceBoot = $null; Default = $null } } }
    'a newer WSL'              = { New-Machine @{ Distributions = @{}; Wsl = @{ Service = $true; Version = '2.3.26'; Compute = $true; Network = $true; Platform = 1; SinceBoot = $null; Default = $null } } }
    'Ubuntu'                   = { New-Machine @{ Distributions = @{} } }
    'a user'                   = { New-Machine @{ Distributions = @{ 'Ubuntu-24.04' = @(2, '24.04', 0) } } }
    'the entry in .wslconfig'  = { $machine = New-Machine @{ Nested = $false }; Set-Config "[wsl2]`nnestedVirtualization=false`n"; $machine }
    'a new start of WSL'       = { $machine = New-Machine @{ Nested = $false }; Set-Config "[wsl2]`nnestedVirtualization=true`n"; $machine }
    'microbox'                 = { New-Machine @{ Microbox = $false } }
}
foreach ($missing in $steps.Keys) {
    Test "nothing changes before a yes: $missing" {
        foreach ($answer in '', 'n', 'no', 'x', 'yy', 'yes please') {
            $machine = & $steps[$missing]
            $machine.Answers = @($answer)
            $before = if (Test-Path $config) { [IO.File]::ReadAllText($config) } else { '' }
            Start-It $machine
            Assert-Equal $m.Changes @() "answer '$answer'"
            Assert-Equal $m.Asked 1
            Assert-Equal $(if (Test-Path $config) { [IO.File]::ReadAllText($config) } else { '' }) $before
            if (@(Get-Files).Count -gt 1) { throw 'a copy was made' }
            Assert-Said 'next step: ', 'To undo it: ', 'Command: ', 'Do it now? [y/N]', 'not done. Type the same command again'
        }
    }
}

Test 'y and yes are a yes, in any case' {
    foreach ($answer in 'y', 'Y', 'yes', 'YES', ' y ') {
        Start-It (New-Machine @{ Microbox = $false; Answers = @($answer) })
        Assert-Equal $m.Changes @("wsl $inUbuntu $installIt", $setup) "answer '$answer'"
    }
}

# --- Windows and virtualization ----------------------------------------------------------------

Test 'a Windows that it is not made for changes nothing and is asked nothing' {
    foreach ($case in @(
            , @(@{ Build = 19045 }, 'Windows 10 or older (build 19045)')
            , @(@{ Build = 21999 }, 'Windows 10 or older (build 21999)')
            , @(@{ Product = 'ServerNT' }, 'Windows Server (build 26100)')
            , @(@{ Processor = 'ARM64' }, 'processor ARM64')
            , @(@{ Processor = $null }, 'MISSING'))) {
        $machine = New-FreshMachine
        foreach ($name in $case[0].Keys) { $machine.Windows[$name] = $case[0][$name] }
        Start-It $machine
        Assert-Equal $m.Changes @()
        Assert-Equal $m.Asked 0
        Assert-Said $case[1], 'it needs Windows 11', 'Nothing was changed', 'https://amp-live-demo.philippkoulen.workers.dev'
    }
    $machine = New-Machine
    $machine.Windows.Build = 22000
    Start-It $machine
    Assert-Equal $m.Changes $setup 'the first Windows 11'
}

Test 'without virtualization it says what helps and changes nothing' {
    $machine = New-FreshMachine
    $machine.Windows.Firmware = $false
    Start-It $machine
    Assert-Equal $m.Changes @()
    Assert-Equal $m.Asked 0
    Assert-Said 'MISSING  Virtualization: off', 'BIOS or UEFI', 'Nothing was changed'
}

Test 'virtualization that cannot be found out is called unknown, and it goes on' {
    $machine = New-FreshMachine
    $machine.Windows.Firmware = $null
    $machine.Windows.Hypervisor = $null
    Start-It $machine
    Assert-Said 'unknown  Virtualization: unknown'
    Assert-Equal $m.Changes 'elevated wsl.exe --install --no-distribution'
}

Test 'in a virtual machine it says before the first question what the host must allow' {
    # The names of the first three are in a script of Microsoft's, the others in systemd's.
    foreach ($model in 'Microsoft Corporation Virtual Machine', 'VMware, Inc. VMware Virtual Platform', 'innotek GmbH VirtualBox',
        'VMware, Inc. VMware20,1', 'QEMU Standard PC (Q35 + ICH9, 2009)', 'Red Hat KVM', 'Xen HVM domU', 'Parallels International GmbH. Parallels ARM Virtual Machine',
        'Amazon EC2 m5.large', 'Google Google Compute Engine') {
        $machine = New-FreshMachine
        $machine.Windows.Hypervisor = $true
        $machine.Windows.Firmware = $false
        $machine.Windows.Model = $model
        $machine.Answers = @('n')
        Start-It $machine
        Assert-Equal $m.Changes @()
        Assert-Said 'unknown  Virtualization: ', $model, 'nested virtualization', 'Set-VMProcessor -VMName <name> -ExposeVirtualizationExtensions $true'
        Assert-NotSaid 'ok       Virtualization'
        # What Microsoft supports there is WSL2, not the virtual machine that a box is.
        Assert-Said 'a box may still not start'
        foreach ($hint in 'Set-VMProcessor', 'a box may still not start') {
            if ($script:said.IndexOf($hint) -gt $script:said.IndexOf('Do it now?')) { throw "after the question: $hint" }
        }
    }
    # What the host calls itself cannot change what the terminal shows.
    $machine.Windows.Model = "QEMU $([char] 0x202e)$([char] 27)[2J$([char] 7)"
    Start-It $machine
    Assert-Said '(QEMU ??[2J?)'
    # Its processor can also say that virtualization is on. That is the word of the host.
    $machine.Windows.Firmware = $true
    Start-It $machine
    Assert-Said 'unknown  Virtualization: '
    # A computer whose own hypervisor runs, and a name that shows nothing.
    foreach ($model in 'Microsoft Corporation Surface Laptop 7', 'ASUSTeK COMPUTER INC. ROG', ' ') {
        $machine = New-Machine
        $machine.Windows.Model = $model
        Start-It $machine
        Assert-Said 'ok       Virtualization: on'
        Assert-NotSaid 'Set-VMProcessor'
    }
}

# --- WSL ---------------------------------------------------------------------------------------

Test 'without the hypervisor of Windows it says what helps, before Ubuntu is downloaded' {
    $machine = New-Machine @{ Distributions = @{} }
    $machine.Windows.Hypervisor = $false
    $machine.Windows.Firmware = $true
    Start-It $machine
    Assert-Equal $m.Changes @()
    Assert-Equal $m.Asked 0
    Assert-Said 'MISSING  WSL2', 'hypervisor', 'bcdedit /set hypervisorlaunchtype Auto', 'restart'
    # What cannot be found out stops nobody.
    $machine = New-Machine
    $machine.Windows.Hypervisor = $null
    Start-It $machine
    Assert-Equal $m.Changes $setup
}

Test 'a WSL without the Virtual Machine Platform gets only that' {
    foreach ($code in 0, 3010) {
        $machine = & $steps['the Virtual Machine Platform']
        $machine.Answers = @('y')
        $machine.Codes['dism.exe'] = $code
        Start-It $machine
        Assert-Equal $m.Changes 'elevated dism.exe /online /enable-feature /featurename:VirtualMachinePlatform /all /norestart'
        Assert-Said 'RESTART IT YOURSELF'
    }
    # Hyper-V has the same service, but WSL2 needs its own feature.
    $machine = & $steps['the Virtual Machine Platform']
    $machine.Wsl.Compute = $true
    $machine.Answers = @('n')
    Start-It $machine
    Assert-Said 'MISSING  WSL2'
    # There this can look finished at once. Windows says with 3010 that it is not, and later the
    # network of the virtual machines is still missing.
    $machine.AfterElevated = { $m.Wsl.Platform = 1; $m.Wsl.Network = $true }
    $machine.Codes['dism.exe'] = 3010
    $machine.Answers = @('y')
    Start-It $machine
    Assert-Said 'RESTART IT YOURSELF'
    Assert-Equal $m.Changes.Count 1
    $machine.Wsl.Network = $false
    Start-It $machine
    Assert-Said 'RESTART IT YOURSELF'
    Assert-Equal $m.Changes @()
}

Test 'WSL2 is there only with every part of it' {
    foreach ($part in 'Service', 'Compute', 'Network', 'Platform') {
        $machine = New-Machine @{ Answers = @('n') }
        $machine.Wsl[$part] = if ($part -eq 'Platform') { 2 } else { $false }
        # Without it no distribution is looked for.
        $machine.Distributions = @{}
        Start-It $machine
        Assert-Equal $m.Changes @() $part
        Assert-Said 'MISSING  WSL2'
    }
}

Test 'a feature that WSL turned on since the last start of Windows needs a restart, whatever else is there' {
    $machine = New-Machine @{ Distributions = @{} }
    $machine.Wsl.SinceBoot = 'VirtualMachinePlatform'
    Start-It $machine
    Assert-Equal $m.Changes @()
    Assert-Said 'RESTART IT YOURSELF'
}

Test 'before the feature is turned on it says that older VirtualBox and VMware can stop working' {
    foreach ($missing in 'WSL', 'the Virtual Machine Platform') {
        $machine = & $steps[$missing]
        $machine.Answers = @('n')
        Start-It $machine
        Assert-Said 'VirtualBox', 'VMware'
    }
}

Test 'Ubuntu gets WSL2 also where WSL1 is the default' {
    $machine = New-Machine @{ Distributions = @{}; Microbox = $false; Answers = $null }
    $machine.Wsl.Default = 1
    Start-It $machine
    Assert-Equal $m.Changes[0] 'wsl --install --distribution Ubuntu-24.04 --no-launch --version 2'
    Assert-Equal $m.Changes[-1] $setup
}

Test 'a refused permission and a failure change nothing more' {
    $machine = New-FreshMachine
    $machine.Codes['wsl.exe'] = $null
    Start-It $machine
    Assert-Equal $m.Changes.Count 1
    Assert-Said 'Windows did not get your permission'
    Assert-NotSaid 'RESTART'

    $machine = New-FreshMachine
    $machine.Codes['wsl.exe'] = -1
    Start-It $machine
    Assert-Equal $m.Changes.Count 1
    Assert-Said 'did not work (exit code -1)', 'https://learn.microsoft.com/windows/wsl/troubleshooting'
    Assert-NotSaid 'RESTART'
}

Test 'a WSL that works at once needs no restart' {
    $machine = New-FreshMachine
    $machine.Wsl.Compute = $true
    $machine.Wsl.Network = $true
    $machine.Wsl.Platform = 1
    $machine.Windows.Hypervisor = $true
    $machine.AfterElevated = { $m.Wsl.Service = $true; $m.Wsl.Version = '2.6.1' }
    Start-It $machine
    Assert-NotSaid 'RESTART'
    Assert-Equal $m.Changes[-1] $setup
}

Test 'an old WSL is updated only when Ubuntu is missing, and it says what that ends' {
    foreach ($version in '2.3.26', '2.4.3.0', $null, 'no version') {
        $machine = & $steps['a newer WSL']
        $machine.Wsl.Version = $version
        $machine.Running = 'docker-desktop', "Deb$([char] 0x202e)ian"
        $machine.Answers = $null
        Start-It $machine
        Assert-Equal $m.Changes[0..1] @('wsl --update', 'wsl --install --distribution Ubuntu-24.04 --no-launch')
        Assert-Said 'ends everything that runs in WSL', 'These run now: docker-desktop, Deb'
        Assert-NotSaid ([string] [char] 0x202e)
    }
    $machine = & $steps['a newer WSL']
    $machine.Codes['--update'] = -1
    $machine.Answers = @('y')
    Start-It $machine
    Assert-Equal $m.Changes 'wsl --update'
    Assert-Said 'still too old (exit code -1)'

    $machine = New-Machine
    $machine.Wsl.Version = $null
    Start-It $machine
    Assert-Equal $m.Changes $setup 'with Ubuntu there, an older WSL does'
}

# --- Ubuntu ------------------------------------------------------------------------------------

Test 'a distribution named Ubuntu is used only when it is 24.04' {
    Start-It (New-Machine @{ Distributions = @{ 'Ubuntu' = @(2, '24.04', 1000); 'Debian' = @(2, '', 1000) } })
    Assert-Equal $m.Changes $setup.Replace('Ubuntu-24.04', 'Ubuntu')
    foreach ($others in @{ 'Ubuntu' = @(2, '26.04', 1000) }, @{ 'Ubuntu-24.04-old' = @(2, '24.04', 1000) }, @{ 'MyUbuntu-24.04' = @(2, '24.04', 1000) }) {
        Start-It (New-Machine @{ Distributions = $others; Answers = @('n') })
        Assert-Said 'MISSING  Ubuntu 24.04 in WSL', 'Your other distributions stay as they are'
        Assert-Equal $m.Changes @()
    }
}

Test 'a distribution with WSL1 is not converted' {
    Start-It (New-Machine @{ Distributions = @{ 'Ubuntu-24.04' = @(1, '24.04', 1000) } })
    Assert-Equal $m.Changes @()
    Assert-Equal $m.Asked 0
    Assert-Said 'uses WSL1', '`wsl --set-version Ubuntu-24.04 2`'
}

Test 'a failed download and an Ubuntu that does not start end it' {
    Start-It (New-Machine @{ Distributions = @{}; Codes = @{ '--install' = -1 }; Answers = @('y') })
    Assert-Said 'still not there (exit code -1)', 'https://learn.microsoft.com/windows/wsl/troubleshooting'
    Assert-NotSaid '--web-download'
    Assert-Equal $m.Changes.Count 1
    Start-It (New-Machine @{ Codes = @{ 'start' = -1 } })
    Assert-Said 'does not start (exit code -1)'
    Assert-Equal $m.Changes @()
}

Test 'without a user microbox is not installed' {
    $machine = & $steps['a user']
    $machine.Codes['--distribution'] = 1
    $machine.Answers = @('y')
    Start-It $machine
    Assert-Equal $m.Changes 'wsl --distribution Ubuntu-24.04'
    Assert-Said 'still starts as root'
}

# --- Nested virtualization ---------------------------------------------------------------------

Test 'nested virtualization that is turned off is turned on after a yes, and WSL ends after another one' {
    $machine = & $steps['the entry in .wslconfig']
    $machine.Running = 'Ubuntu-24.04', 'docker-desktop'
    $machine.Answers = 'y', 'y'
    Start-It $machine
    Assert-Equal $m.Changes @('wsl --shutdown', $setup)
    Assert-Equal ([IO.File]::ReadAllText($config)) "[wsl2]`nnestedVirtualization=true`n"
    Assert-Said 'Somebody turned it off there', 'ENDS EVERYTHING THAT RUNS IN WSL', 'These run now: Ubuntu-24.04, docker-desktop'
    $copy = @(Get-Files)[1]
    Assert-Said $copy
    Assert-Equal ([IO.File]::ReadAllText((Join-Path $work $copy))) "[wsl2]`nnestedVirtualization=false`n" 'the copy'
}

Test 'no to the end of WSL ends nothing, and the same command goes on from there' {
    $machine = & $steps['the entry in .wslconfig']
    $machine.Answers = 'y', 'n'
    Start-It $machine
    Assert-Equal $m.Changes @()
    $machine.Answers = @('y')
    Start-It $machine
    Assert-Equal $m.Changes @('wsl --shutdown', $setup)
    Assert-Equal @(Get-Files).Count 2 'no second copy'
}

Test 'an entry that turns it off only after the next start of WSL is changed, and nothing is ended' {
    $machine = New-Machine @{ Answers = @('y') }
    Set-Config "[wsl2]`nnestedVirtualization=false`n"
    Start-It $machine
    Assert-Equal $m.Changes $setup
    Assert-Equal ([IO.File]::ReadAllText($config)) "[wsl2]`nnestedVirtualization=true`n"
}

Test 'without a .wslconfig it makes one, and when nothing helps it says why and installs nothing' {
    Start-It (New-Machine @{ Nested = $false; NestedLater = { $false }; Microbox = $false; Answers = 'y', 'y' })
    Assert-Equal $m.Changes 'wsl --shutdown'
    Assert-Equal ([IO.File]::ReadAllText($config)) "[wsl2]`r`nnestedVirtualization=true`r`n"
    Assert-Equal (Get-Files) '.wslconfig'
    Assert-Said 'is new. To undo it, delete the file', 'still cannot start in WSL', 'safeMode=true', 'AllowNestedVirtualization'
    # WSL2 runs here, so a host has allowed it already.
    Assert-Said 'runs in a virtual machine. WSL2 can work there and a box still not'
    Assert-NotSaid 'its host does not allow'
}

Test 'a .wslconfig that it cannot change stays as it is, and it says so' {
    $machine = New-Machine @{ Nested = $false; Answers = @('y') }
    $bytes = [Text.Encoding]::BigEndianUnicode.GetBytes("[wsl2]`r`n")
    [IO.File]::WriteAllBytes($config, $bytes)
    Start-It $machine
    Assert-Equal ([IO.File]::ReadAllBytes($config)) $bytes
    Assert-Equal (Get-Files) '.wslconfig'
    Assert-Equal $m.Changes @()
    Assert-Said 'it stopped: ', 'yourself. Type the same command again'
}

# Text before, and after nested virtualization was turned on. By the grammar of WSL's own reader.
$entry = 'nestedVirtualization=true'
$cases = @(
    , @('', "[wsl2]`r`n$entry`r`n")
    , @("# mine`n", "# mine`n[wsl2]`n$entry`n")
    , @("# no end", "# no end`r`n[wsl2]`r`n$entry`r`n")
    , @("[wsl2]", "[wsl2]`r`n$entry")
    , @("[wsl2]`r`nmemory=8GB # half`r`n`r`n[experimental]`r`nsparseVhd=true", "[wsl2]`r`n$entry`r`nmemory=8GB # half`r`n`r`n[experimental]`r`nsparseVhd=true")
    , @("[wsl2] # x`nmemory=8GB`n", "[wsl2] # x`n$entry`nmemory=8GB`n")
    , @("  [WSL2]  `nswap=0`n[wsl2]`nx=1`n", "  [WSL2]  `n$entry`nswap=0`n[wsl2]`nx=1`n")
    , @("[experimental]`nsparseVhd=true`n", "[experimental]`nsparseVhd=true`n[wsl2]`n$entry`n")
    # The value changes, and nothing else in its line.
    , @("[wsl2]`nnestedVirtualization=false", "[wsl2]`nnestedVirtualization=true")
    , @("[wsl2]`r`n  NestedVirtualization = FALSE   # why`r`nswap=0`r`n", "[wsl2]`r`n  NestedVirtualization = true   # why`r`nswap=0`r`n")
    , @("[wsl2]`nnestedVirtualization=`"false`"`n", "[wsl2]`nnestedVirtualization=true`n")
    , @("[wsl2]`nnestedVirtualization=0`n", "[wsl2]`nnestedVirtualization=true`n")
    , @("[wsl2]`nnestedVirtualization=no`n", "[wsl2]`nnestedVirtualization=true`n")
    , @("[wsl2]`nnestedVirtualization=`n", "[wsl2]`nnestedVirtualization=true`n")
    # The first one counts.
    , @("[wsl2]`nnestedVirtualization=false`nnestedVirtualization=true`n", "[wsl2]`nnestedVirtualization=true`nnestedVirtualization=true`n")
    # What looks like it, and is not.
    , @("[wsl2]`n#nestedVirtualization=false`n", "[wsl2]`n$entry`n#nestedVirtualization=false`n")
    , @("[experimental]`nnestedVirtualization=false`n[wsl2]`n", "[experimental]`nnestedVirtualization=false`n[wsl2]`n$entry`n")
    , @("nestedVirtualization=false`n", "nestedVirtualization=false`n[wsl2]`n$entry`n")
    , @("[wsl 2]`nswap=0`n", "[wsl 2]`nswap=0`n[wsl2]`n$entry`n")
    , @("[wsl2]`nkernelCommandLine=a \`nnestedVirtualization=false`n", "[wsl2]`n$entry`nkernelCommandLine=a \`nnestedVirtualization=false`n")
    , @("[wsl2]`nkernel=C:\\a\\`nnestedVirtualization=false`n", "[wsl2]`nkernel=C:\\a\\`nnestedVirtualization=true`n")
    , @("[wsl2]`nkernelCommandLine=`"a # b`"`nnestedVirtualization=0`n", "[wsl2]`nkernelCommandLine=`"a # b`"`nnestedVirtualization=true`n")
)
Test 'only the entry changes in the text of .wslconfig' {
    foreach ($case in $cases) {
        Assert-Equal (Set-NestedVirtualization $case[0]) $case[1] "from: $($case[0])"
    }
}

Test 'a .wslconfig in every encoding that WSL reads keeps its other bytes, and its copy all of them' {
    $text = "[wsl2]`r`n# J$([char] 0xFC)rgen $([char] 0x4F60)`r`nnestedVirtualization=X # $([char] 0xE9)`r`nmemory=8GB`r`n"
    $latin = [Text.Encoding]::GetEncoding(28591)
    foreach ($encoding in (New-Object Text.UTF8Encoding $false), (New-Object Text.UTF8Encoding $true), [Text.Encoding]::Unicode, $latin) {
        foreach ($first in '', "# a comment`r`n") {
            $before, $after = 'false', 'true' | ForEach-Object {
                , [byte[]] ($encoding.GetPreamble() + $encoding.GetBytes($first + $text.Replace('X', $_)))
            }
            $null = New-Machine
            [IO.File]::WriteAllBytes($config, $before)
            if ($onWindows) { (Get-Item $config).Attributes = 'Hidden' }
            $script:said = ''
            Edit-Config $config
            Assert-Equal ([IO.File]::ReadAllBytes($config)) $after $encoding.EncodingName
            $copy = Join-Path $work @(Get-Files)[1]
            Assert-Equal ([IO.File]::ReadAllBytes($copy)) $before 'the copy'
            Assert-Said $copy
            # Windows adds other attributes when a file is written.
            if ($onWindows) { Assert-Equal ([bool] ((Get-Item $config -Force).Attributes -band [IO.FileAttributes]::Hidden)) $true 'hidden' }
        }
    }
}

Test 'when the file cannot be written, the copy is there and named' {
    $machine = & $steps['the entry in .wslconfig']
    $machine.Answers = @('y')
    $before = [IO.File]::ReadAllText($config)
    # Another program has it open and lets others only read.
    $other = [IO.File]::Open($config, 'Open', 'Read', 'Read')
    try { Start-It $machine } finally { $other.Dispose() }
    Assert-Said 'it stopped: ', 'Type the same command again'
    Assert-NotSaid 'done'
    Assert-Equal $m.Changes @()
    $copy = Join-Path $work @(Get-Files)[1]
    Assert-Said $copy
    foreach ($path in $config, $copy) { Assert-Equal ([IO.File]::ReadAllText($path)) $before $path }
}

Test 'a copy never takes the place of an older one' {
    function Get-Date { '20261230-120000' }
    $machine = & $steps['the entry in .wslconfig']
    $machine.Answers = @('y')
    $before = [IO.File]::ReadAllText($config)
    $copy = "$config.microbox-20261230-120000"
    [IO.File]::WriteAllText($copy, 'older')
    Start-It $machine
    Assert-Said 'it stopped: '
    Assert-Equal ([IO.File]::ReadAllText($copy)) 'older'
    Assert-Equal ([IO.File]::ReadAllText($config)) $before
}

Test 'a form that WSL would not read as meant is not written' {
    foreach ($text in "[wsl2]`nnestedVirtualization=fal\`nse`n", "[a]`nb=c\") {
        $null = New-Machine
        Set-Config $text
        $why = ''
        try { $null = Edit-Config $config } catch { $why = $_.Exception.Message }
        if (-not $why.Contains('yourself')) { throw "it was changed: $text" }
        Assert-Equal ([IO.File]::ReadAllText($config)) $text
        Assert-Equal (Get-Files) '.wslconfig'
    }
}

# --- microbox ----------------------------------------------------------------------------------

Test 'a failed installation in Ubuntu does not start setup' {
    Start-It (New-Machine @{ Microbox = $false; Answers = @('y'); Codes = @{ '--distribution' = 1 } })
    Assert-Equal $m.Changes "wsl $inUbuntu $installIt"
    Assert-Said 'microbox is not installed (exit code 1)'
}

Test 'when setup does not end well it says so' {
    foreach ($code in 1, 2, 3) {
        Start-It (New-Machine @{ SetupCodes = @($code); Answers = @('n') })
        Assert-Said "exit code $code", 'Type the same command again', 'wsl --distribution Ubuntu-24.04 --cd ~'
    }
    Start-It (New-Machine)
    Assert-NotSaid 'exit code'
}

Test 'after a new group setup starts again, which is a new login, after a yes' {
    Start-It (New-Machine @{ SetupCodes = 3, 3, 0; Answers = 'y', 'y' })
    Assert-Equal $m.Changes @($setup, $setup, $setup)
    Start-It (New-Machine @{ SetupCodes = @(3); Answers = @('') })
    Assert-Equal $m.Changes $setup
    Assert-Said 'a new start from here is a new login'
}

Test 'an unexpected error is one sentence and says how to go on' {
    $machine = New-Machine
    $machine.Distributions = 'nonsense'
    Start-It $machine
    Assert-Equal $m.Changes @()
    Assert-Said 'microbox: it stopped: ', 'Type the same command again'
}

# --- The script as a file ----------------------------------------------------------------------

Test 'it has only ASCII characters, functions and the line that starts them' {
    if ($source -match '[^\x0A\x20-\x7E]') { throw "there is a character that is not ASCII: $($Matches[0])" }
    $errors = $null
    $tree = [Management.Automation.Language.Parser]::ParseInput($source, [ref] $null, [ref] $errors)
    Assert-Equal $errors @()
    $others = @($tree.EndBlock.Statements | Where-Object { $_ -isnot [Management.Automation.Language.FunctionDefinitionAst] })
    Assert-Equal ($others | ForEach-Object { $_.Extent.Text }) 'Install-Microbox'
    $exits = $tree.FindAll({ param($node) $node -is [Management.Automation.Language.ExitStatementAst] }, $true)
    Assert-Equal @($exits).Count 0 'exit would close the window of the user'
}

Test 'a script that arrived only in part does nothing' {
    $lines = $source.TrimEnd("`n") -split "`n"
    for ($count = 1; $count -lt $lines.Count; $count++) {
        $errors = $null
        $tree = [Management.Automation.Language.Parser]::ParseInput(($lines[0..($count - 1)] -join "`n"), [ref] $null, [ref] $errors)
        if ($errors) { continue }
        $others = @($tree.EndBlock.Statements | Where-Object { $_ -isnot [Management.Automation.Language.FunctionDefinitionAst] })
        Assert-Equal $others.Count 0 "the first $count lines do something"
    }
}

Test 'the documents name the command that the script names' {
    $command = $documented
    if (-not $source.Contains("`n#   $command`n")) { throw 'the script does not name it' }
    $document = [IO.File]::ReadAllText((Join-Path $root 'docs/install.md')) -replace "`r`n", "`n"
    if (-not $document.Contains("`n``````powershell`n$command`n``````")) { throw 'docs/install.md does not name it' }
    $linux = 'curl -fsSL https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh | sh'
    if (-not $document.Contains("`n``````sh`n$linux`n``````") -or -not $installIt.EndsWith($linux)) { throw 'it installs otherwise than docs/install.md' }
}

# As the user starts it, but where nobody can answer: a child with the script as it is, from a
# server that sends it like GitHub, as bytes of no known kind, and from the file.
$shell = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
Test 'where nobody can answer it says so and changes nothing' {
    $path = $file.Replace("'", "''")
    $probe = New-Object Net.Sockets.TcpListener ([Net.IPAddress]::Loopback), 0
    $probe.Start()
    $address = "http://localhost:$($probe.LocalEndpoint.Port)"
    $probe.Stop()
    $server = New-Object Net.HttpListener
    $server.Prefixes.Add("$address/")
    $server.Start()
    $wanted = if ($onWindows) { 'nobody can answer here' } else { 'this is not Windows' }
    foreach ($arguments in @(
            "-NoProfile -Command `"irm $address/install.ps1 | iex; 'the window is still there'`""
            "-NoProfile -ExecutionPolicy Bypass -Command `"& '$path'; 'the window is still there'`"")) {
        $begin = New-Object Diagnostics.ProcessStartInfo $shell, $arguments
        $begin.UseShellExecute = $false
        $begin.EnvironmentVariables['no_proxy'] = 'localhost'
        # Set in CI, and a reason of its own to stop.
        $begin.EnvironmentVariables.Remove('CI')
        $begin.RedirectStandardInput = $true
        $begin.RedirectStandardOutput = $true
        $child = [Diagnostics.Process]::Start($begin)
        $child.StandardInput.Close()
        if ($arguments.Contains($address)) {
            $request = $server.GetContextAsync()
            if (-not $request.Wait(60000)) { throw 'nobody fetched the script' }
            $answer = $request.Result.Response
            $answer.ContentType = 'application/octet-stream'
            $bytes = [IO.File]::ReadAllBytes($file)
            $answer.OutputStream.Write($bytes, 0, $bytes.Length)
            $answer.Close()
        }
        $script:said = $child.StandardOutput.ReadToEnd()
        $child.WaitForExit()
        Assert-Said 'microbox: it cannot go on: ', $wanted, 'Nothing was changed.', 'the window is still there'
        Assert-Equal $script:said.Trim().Split("`n").Count 2
    }
    $server.Stop()
}

# --- The part "This machine" -------------------------------------------------------------------

# The functions of the script again, in place of the machine that does not exist.
. ([scriptblock]::Create($source.Substring(0, $source.Length - $start.Length)))

# A program that answers like wsl.exe: UTF-16 unless WSL_UTF8 is set, and with a warning on stderr.
if ($onWindows) {
    $program = Join-Path $work 'answers.exe'
    $code = @'
using System;
using System.Text;
public static class Answers {
    public static int Main(string[] arguments) {
        var old = arguments[0] == "old";
        var encoding = !old && Environment.GetEnvironmentVariable("WSL_UTF8") == "1"
            ? (Encoding) new UTF8Encoding(false) : new UnicodeEncoding(false, false);
        var text = string.Join("|", arguments) + "\r\n" + Console.In.ReadToEnd() + new string('x', 100000);
        var bytes = encoding.GetBytes(text);
        Console.OpenStandardError().Write(new byte[100000], 0, 100000);
        Console.OpenStandardOutput().Write(bytes, 0, bytes.Length);
        return 7;
    }
}
'@
    $source5 = Join-Path $work 'answers.cs'
    [IO.File]::WriteAllText($source5, $code)
    # The compiler that comes with Windows. PowerShell 7 cannot make a program of it.
    $compiler = Join-Path $env:SystemRoot 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    $null = & $compiler /nologo "/out:$program" $source5
} else {
    $program = Join-Path $work 'answers'
    [IO.File]::WriteAllText($program, @'
#!/bin/bash
code() { if [ "$WSL_UTF8" = 1 ] && [ "$1" != old ]; then cat; else iconv -t UTF-16LE; fi; }
head -c 100000 /dev/zero >&2
{ (IFS='|'; printf '%s\r\n' "$*"); cat; head -c 100000 /dev/zero | tr '\0' x; } | code "$1"
exit 7
'@.Replace("`r`n", "`n"))
    chmod +x $program
}
Test 'it reads what wsl.exe answers, also an old one' {
    foreach ($age in 'new', 'old') {
        # Only the new one can give back more than ASCII.
        $name = if ($age -eq 'new') { "J$([char] 0xFC)rgen" } else { 'Juergen' }
        $answer = Get-Output $program $age, '--exec', 'bash', '-c', 'a b; c | d', '~', 'vmx|svm', $name
        Assert-Equal $answer.Code 7
        $lines = $answer.Text -split "`r`n"
        Assert-Equal $lines[0] "$age|--exec|bash|-c|a b; c | d|~|vmx|svm|$name"
        Assert-Equal $lines[1].Length 100000
    }
}

# What stands between the script and the programs of Windows. The programs themselves are not started.
Test 'it starts the programs of Windows from their own directory, never by a name that could be found elsewhere' {
    function Get-SystemDirectory { 'C:\Windows\System32' }
    function Get-Output($Program, $Arguments) { "$Program $Arguments" }
    function Invoke-Here($Program, $Arguments) { "$Program $Arguments" }
    Assert-Equal (Get-WslOutput '--list', '--verbose') 'C:\Windows\System32\wsl.exe --list --verbose'
    Assert-Equal (Invoke-Wsl '--shutdown') 'C:\Windows\System32\wsl.exe --shutdown'
}

Test 'only one named program runs as administrator, with nothing that a profile could change' {
    function Get-SystemDirectory { 'C:\Windows\System32' }
    function Start-Program($Start) {
        $script:started = $Start
        $process = New-Object PSObject -Property @{ ExitCode = 3010 }
        $process | Add-Member ScriptMethod WaitForExit {} -PassThru
    }
    Assert-Equal (Invoke-Elevated 'dism.exe' '/online /norestart') 3010
    Assert-Equal $script:started.FileName 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe'
    Assert-Equal $script:started.Verb 'runas'
    Assert-Equal $script:started.UseShellExecute $true
    $begin = "-NoProfile -Command `"`$global:LASTEXITCODE = 1; & 'C:\Windows\System32\dism.exe' /online /norestart; "
    if (-not $script:started.Arguments.StartsWith($begin)) { throw "it runs: $($script:started.Arguments)" }
    # A failure stays on the screen, and its exit code comes back.
    $end = 'if (@(0, 3010) -notcontains $code) { $null = Read-Host ''That did not work. Enter closes this window'' }; exit $code"'
    if (-not $script:started.Arguments.EndsWith($end)) { throw "it ends with: $($script:started.Arguments)" }
    if ($script:started.Arguments -match 'Bypass|Unrestricted') { throw 'it loosens the execution policy' }

    # As Windows answers a no to its question.
    function Start-Program { throw 'The operation was canceled by the user' }
    Assert-Equal (Invoke-Elevated 'dism.exe' '/online') $null
}

Test 'what was typed before a question is no answer to it' {
    $script:keys = 'y', 'Enter', 'y'
    function Test-KeyWaiting { [bool] $script:keys }
    function Skip-Key { $script:keys = @($script:keys | Select-Object -Skip 1) }
    # The user types a no after seeing the question. What is still there would be read first.
    function Read-Host($Question) { if ($script:keys) { $script:keys[0] } else { "no to: $Question" } }
    Assert-Equal (Read-Answer 'Do it now?') 'no to: Do it now?'
    Assert-Equal (Confirm-Yes 'Do it now?') $false
}

Test 'it goes on only where it can work and somebody can answer' {
    $script:mode = 'FullLanguage'
    function Get-LanguageMode { $script:mode }
    function Get-SessionFact {
        $facts = @{ System = 'Win32NT'; Wide = $true; Ci = ''; Window = 'ConsoleHost'; InputRedirected = $false; OutputRedirected = $false }
        foreach ($name in $script:other.Keys) { $facts[$name] = $script:other[$name] }
        $facts
    }
    $nobody = 'nobody can answer here'
    foreach ($case in @(
            , @(@{ System = 'Unix' }, 'this is not Windows')
            , @(@{ Wide = $false }, 'this is a 32-bit PowerShell')
            , @(@{ Ci = 'true' }, $nobody)
            , @(@{ Window = 'Windows PowerShell ISE Host' }, $nobody)
            , @(@{ InputRedirected = $true }, $nobody)
            , @(@{ OutputRedirected = $true }, $nobody))) {
        $script:other = $case[0]
        $found = "$(Get-Obstacle)"
        if (-not $found.Contains($case[1])) { throw "$($case[0].Keys): expected `"$($case[1])`", found `"$found`"" }
    }
    $script:other = @{}
    Assert-Equal (Get-Obstacle) $null
    $script:mode = 'ConstrainedLanguage'
    if (-not "$(Get-Obstacle)".Contains('language mode')) { throw 'the language mode' }
}

Test 'it finds out that nobody can answer' {
    $functions = Join-Path $work 'functions.ps1'
    [IO.File]::WriteAllText($functions, $source.Substring(0, $source.Length - $start.Length))
    foreach ($ci in '', 'true') {
        $begin = New-Object Diagnostics.ProcessStartInfo $shell, ("-NoProfile -ExecutionPolicy Bypass -Command `". '$($functions.Replace("'", "''"))'; " +
            '$f = Get-SessionFact; $f.Ci; $f.InputRedirected; $f.OutputRedirected; $f.System; $f.Window; Get-LanguageMode"')
        $begin.UseShellExecute = $false
        $begin.EnvironmentVariables.Remove('CI')
        if ($ci) { $begin.EnvironmentVariables['CI'] = $ci }
        $begin.RedirectStandardInput = $true
        $begin.RedirectStandardOutput = $true
        $child = [Diagnostics.Process]::Start($begin)
        $child.StandardInput.Close()
        $found = $child.StandardOutput.ReadToEnd().Trim() -replace "`r`n", "`n"
        $child.WaitForExit()
        $system = if ($onWindows) { 'Win32NT' } else { 'Unix' }
        Assert-Equal $found "$(if ($ci) { "$ci`n" })True`nTrue`n$system`nConsoleHost`nFullLanguage" "CI='$ci'"
    }
}

Test 'it finds out that a policy restricts PowerShell, and does nothing' {
    $restricted = [PowerShell]::Create()
    $restricted.Runspace.SessionStateProxy.LanguageMode = 'ConstrainedLanguage'
    $null = $restricted.AddScript($source).Invoke()
    $script:said = "$($restricted.Streams.Information)"
    $restricted.Dispose()
    Assert-Said 'microbox: it cannot go on: a policy of this machine restricts PowerShell', 'Nothing was changed.'
}

Test 'it finds out that it runs in a window that is not a console, such as the one of the ISE' {
    $other = [PowerShell]::Create()
    $null = $other.AddScript($source.Substring(0, $source.Length - $start.Length) + "`n(Get-SessionFact).Window")
    $found = $other.Invoke()
    $other.Dispose()
    Assert-Equal $found 'Default Host'
}

Test 'it hands over no argument that Windows would take apart' {
    foreach ($argument in 'a "b"', 'a\') {
        $refused = $false
        try { $null = Join-Argument $argument } catch { $refused = $true }
        Assert-Equal $refused $true $argument
    }
}

Test 'it gives back the exit code of a program that the user sees' {
    $arguments = '-NoProfile', '-Command', 'exit 5'
    Assert-Equal (Invoke-Here $shell $arguments) 5
}

if ($onWindows) {
    Test 'a 32-bit PowerShell says so and changes nothing' {
        $begin = New-Object Diagnostics.ProcessStartInfo (Join-Path $env:SystemRoot 'SysWOW64\WindowsPowerShell\v1.0\powershell.exe'),
            "-NoProfile -ExecutionPolicy Bypass -File `"$file`""
        $begin.UseShellExecute = $false
        $begin.RedirectStandardOutput = $true
        # The path to the modules of PowerShell 7 is no use to it.
        $begin.EnvironmentVariables.Remove('PSModulePath')
        $child = [Diagnostics.Process]::Start($begin)
        $script:said = $child.StandardOutput.ReadToEnd()
        $child.WaitForExit()
        Assert-Said 'microbox: it cannot go on: this is a 32-bit PowerShell', 'Nothing was changed.'
    }
    # Whatever this machine is. On GitHub's runner: a Windows Server in a virtual machine.
    Test 'it finds out what this Windows is' {
        $windows = Get-WindowsFact
        Write-Output "        $($windows.Keys | ForEach-Object { "$_=$($windows[$_])" })" | Out-Host
        if ($windows.Build -lt 17763) { throw 'the build' }
        Assert-Equal (@('WinNT', 'ServerNT', 'LanmanNT') -contains $windows.Product) $true 'the product'
        Assert-Equal (@('AMD64', 'ARM64') -contains $windows.Processor) $true 'the processor'
        Assert-Equal ($windows.Hypervisor -is [bool]) $true 'the hypervisor'
        Assert-Equal ($windows.Firmware -is [bool]) $true 'the firmware'
        Assert-Equal ([bool] $windows.Model.Trim()) $true 'the model'
        # GitHub's runners are virtual machines on Hyper-V.
        if ($env:GITHUB_ACTIONS) { Assert-Equal (Test-Guest $windows) $true "a virtual machine: $($windows.Model)" }
    }
    Test 'it finds out what is there of WSL' {
        $wsl = Get-WslFact
        Write-Output "        $($wsl.Keys | ForEach-Object { "$_=$($wsl[$_])" })" | Out-Host
        Assert-Equal $wsl.Service ([bool] (Get-Service | Where-Object { @('WSLService', 'LxssManager') -contains $_.Name }))
        Assert-Equal $wsl.Compute ([bool] (Get-Service | Where-Object { $_.Name -eq 'vmcompute' }))
        if ($wsl.Network) { Assert-Equal ([bool] (Get-Service | Where-Object { $_.Name -eq 'HNS' })) $true 'the network' }
        Assert-Equal (Split-Path (Get-ConfigPath)) $env:USERPROFILE
    }
    Test 'the programs of Windows that it starts are there' {
        Assert-Equal (Get-SystemDirectory).ToLowerInvariant() (Join-Path $env:SystemRoot 'System32').ToLowerInvariant()
        foreach ($name in 'wsl.exe', 'dism.exe', 'WindowsPowerShell\v1.0\powershell.exe') {
            if (-not (Test-Path (Get-SystemProgram $name))) { throw "no $name" }
        }
    }
}

Remove-Item -Recurse -Force $work
[Console]::Out.WriteLine("`n$script:passed passed, $script:failed failed (PowerShell $($PSVersionTable.PSVersion))")
if ($script:failed -or -not $script:passed) { exit 1 }
