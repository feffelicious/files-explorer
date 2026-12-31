# Makes a few things that could go, and lets the app find them. Then it moves one kind
# of them to the Recycle Bin, with the keyboard only.
# That kind goes as a whole, so this runs only on machines that are thrown away afterwards.
param([string]$App)
$ErrorActionPreference = 'Stop'
if (-not $env:CI) { throw 'this moves crash reports of the PC to the Recycle Bin' }
. $PSScriptRoot/window.ps1

$project = "$env:SystemDrive\fx clean\shop"
$dumps = "$env:LOCALAPPDATA\CrashDumps"
$setup = "$env:USERPROFILE\Downloads\fx old setup.exe"

function Make([string]$Path, [long]$Size, [int]$Days) {
    $null = New-Item -ItemType Directory (Split-Path $Path) -Force
    $stream = [System.IO.File]::Create($Path)
    $stream.SetLength($Size)
    $stream.Close()
    (Get-Item $Path).LastWriteTime = (Get-Date).AddDays(-$Days)
}

Make "$dumps\fx game.exe.1.dmp" 900MB 3
Make "$dumps\fx game.exe.2.dmp" 700MB 2
Make "$project\package.json" 1KB 90
Make "$project\package-lock.json" 1KB 90
Make "$project\node_modules\big\index.js" 300MB 1
Make $setup 200MB 40
# This is a program and no project.
Make "$env:SystemDrive\fx clean\chat\resources\app\package.json" 1KB 90
Make "$env:SystemDrive\fx clean\chat\resources\app\yarn.lock" 1KB 90
Make "$env:SystemDrive\fx clean\chat\resources\app\node_modules\big\index.js" 300MB 1

$process = Start-Process $App "$env:SystemDrive", '--dark' -PassThru
try {
    $link = Await 'how much could go' 90 { Named ' probably safe to remove$' }
    Write-Host "The summary says: $($link.Current.Name)"
    $link.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $null = Await 'the list' 20 { Named '^Crash reports, ' }
    $all = [System.Windows.Automation.AutomationElement]::FromHandle((Get-Process -Id $process.Id).MainWindowHandle).FindAll(
        [System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    $all | Where-Object { $_.Current.Name -match ' items?\. ' } | ForEach-Object { Write-Host $_.Current.Name }
    Picture 'clean-up'

    # From row to row, and open each on the way.
    $crashes = $false
    $said = @()
    for ($i = 0; $i -lt 400; $i++) {
        [System.Windows.Forms.SendKeys]::SendWait('{DOWN}')
        Start-Sleep -Milliseconds 150
        $name = [System.Windows.Automation.AutomationElement]::FocusedElement.Current.Name
        if ($said -and $name -eq $said[-1]) {
            # It is the last row, or the PC is slow.
            Start-Sleep 1
            $name = [System.Windows.Automation.AutomationElement]::FocusedElement.Current.Name
            if ($name -eq $said[-1]) { break }
        }
        $said += $name
        if ($name -match '^(Packages in projects|Old installers)') {
            [System.Windows.Forms.SendKeys]::SendWait('{RIGHT}')
            Start-Sleep -Milliseconds 150
        }
    }
    $said | Where-Object { $_ -match ' items?\. |fx ' } | ForEach-Object { Write-Host $_ }
    foreach ($expected in '^node_modules, 300 MB, in C:\\fx clean\\shop, changed ', '^fx old setup\.exe, 200 MB, ') {
        if (-not ($said -match $expected)) { Picture 'failed'; throw "$expected is not in the list" }
    }
    if ($said -match 'resources\\app') { throw 'a part of a program is in the list' }

    [System.Windows.Forms.SendKeys]::SendWait('{HOME}')
    for ($i = 0; $i -lt 10 -and -not $crashes; $i++) {
        Start-Sleep -Milliseconds 300
        $name = [System.Windows.Automation.AutomationElement]::FocusedElement.Current.Name
        $crashes = $name -match '^Crash reports, '
        if (-not $crashes) { [System.Windows.Forms.SendKeys]::SendWait('{DOWN}') }
    }
    if (-not $crashes) { Picture 'failed'; throw 'the crash reports cannot be reached' }
    [System.Windows.Forms.SendKeys]::SendWait('{DELETE}')
    Start-Sleep 3
    Picture 'question'
    [System.Windows.Forms.SendKeys]::SendWait('{ENTER}')
    $null = Await 'the Recycle Bin' 20 { -not (Get-ChildItem $dumps -Filter 'fx game*') }
    $null = Await 'the list without them' 20 { -not (Named '^Crash reports, ') }
    if (-not (Test-Path $dumps)) { throw 'the folder itself is gone' }
    if (-not (Test-Path "$project\node_modules\big\index.js") -or -not (Test-Path $setup)) { throw 'too much is gone' }
    Picture 'cleaned-up'
    $null = (Get-Process -Id $process.Id).CloseMainWindow()
    if (-not $process.WaitForExit(10000)) { throw 'the app did not close' }
} finally {
    if (-not $process.HasExited) { $process.Kill() }
    Remove-Item -Recurse "$env:SystemDrive\fx clean"
    Remove-Item $setup
}
