param([Parameter(Mandatory = $true)][string] $InstallerPath)

$ErrorActionPreference = 'Stop'
$setup = (Resolve-Path -LiteralPath $InstallerPath).Path
$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
if ([int]$os.BuildNumber -lt 22000 -or $cpu.Architecture -ne 9) {
    throw 'This check requires Windows 11 on an Intel or AMD x64 PC.'
}
$reg = 'HKCU:\Software\MapAI'
$uninstallReg = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MapAI'
$links = @(
    (Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Map AI.lnk'),
    (Join-Path ([Environment]::GetFolderPath('Programs')) 'Map AI.lnk')
)
if ((Test-Path -LiteralPath $reg) -or (Test-Path -LiteralPath $uninstallReg) -or
    (Get-Process -Name MapAI -ErrorAction SilentlyContinue) -or
    ($links | Where-Object { Test-Path -LiteralPath $_ })) {
    throw 'Run this check from a new Windows user or disposable Windows 11 environment.'
}
$temp = Join-Path ([IO.Path]::GetTempPath()) ('MapAI verify ' + [guid]::NewGuid())
$directoryName = 'Map AI ' + [char]0x0111 + [char]0x1EB7 + 't'
$install = Join-Path $temp $directoryName
$app = Join-Path $install 'MapAI.exe'
$uninstaller = Join-Path $install 'Uninstall Map AI.exe'
$originalData = $env:MACH_DATA_DIR

function Invoke-Installer([string] $File, [string] $ArgsText) {
    $proc = Start-Process -FilePath $File -ArgumentList $ArgsText -PassThru -Wait
    if ($proc.ExitCode -ne 0) { throw "Installer exited with code $($proc.ExitCode)." }
}

function Assert-Window($Process) {
    $until = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $until) {
        $Process.Refresh()
        if ($Process.HasExited) { throw 'Map AI exited before creating a window.' }
        if ($Process.MainWindowHandle -ne [IntPtr]::Zero) { return }
        Start-Sleep -Milliseconds 250
    }
    throw 'Map AI did not create a window within 30 seconds.'
}

try {
    New-Item -ItemType Directory -Path $temp | Out-Null
    $env:MACH_DATA_DIR = Join-Path $temp 'data'
    Invoke-Installer $setup "/S /D=$install"
    if (!(Test-Path -LiteralPath $app) -or !(Test-Path -LiteralPath $uninstaller)) {
        throw 'Installation did not write the executable and uninstaller.'
    }
    if ((Get-ItemProperty -LiteralPath $reg).InstallDir -ne $install) {
        throw 'Installer did not save the requested directory.'
    }

    $process = Start-Process -FilePath $app -PassThru
    Assert-Window $process
    New-Item -ItemType Directory -Path $env:MACH_DATA_DIR -Force | Out-Null
    $marker = Join-Path $env:MACH_DATA_DIR 'verification-marker.txt'
    Set-Content -LiteralPath $marker 'keep'
    $process.CloseMainWindow() | Out-Null
    if (!$process.WaitForExit(10000)) { throw 'Map AI did not close.' }

    # Rerun the same setup in update mode to verify path quoting and restart.
    # Do not use Start-Process -Wait here because the installer launches Map AI.
    $update = Start-Process -FilePath $setup -ArgumentList "/S /UPDATE /D=$install" -PassThru
    if (!$update.WaitForExit(30000) -or $update.ExitCode -ne 0) { throw 'Silent update failed.' }
    $until = (Get-Date).AddSeconds(15)
    $restarted = $null
    while (!$restarted -and (Get-Date) -lt $until) {
        $restarted = Get-Process -Name MapAI -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -eq $app } | Select-Object -First 1
        if (!$restarted) { Start-Sleep -Milliseconds 250 }
    }
    if (!$restarted) { throw 'Silent update did not relaunch Map AI.' }
    Assert-Window $restarted
    $restarted.CloseMainWindow() | Out-Null
    if (!$restarted.WaitForExit(10000)) { throw 'Updated Map AI did not close.' }

    Invoke-Installer $uninstaller '/S'
    if ((Test-Path -LiteralPath $app) -or (Test-Path -LiteralPath $uninstallReg)) {
        throw 'Uninstall did not clean up the executable or registration.'
    }
    if (!(Test-Path -LiteralPath $marker)) { throw 'Uninstall removed user data.' }
    Write-Host 'PASS: install, window launch, silent update, restart, and uninstall.'
} finally {
    $env:MACH_DATA_DIR = $originalData
}
