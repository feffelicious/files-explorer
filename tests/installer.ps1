# Installs the app, opens it from where it is then, installs it again on top, and
# removes it. After that, nothing of it may be left.
param([string]$Setup)
$ErrorActionPreference = 'Stop'
$program = "$env:ProgramFiles\Files Explorer\files-explorer.exe"
$shortcut = "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\Files Explorer.lnk"
$kept = "$env:LOCALAPPDATA\Files Explorer"
$list = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*'

function Run([string]$File, [string[]]$Arguments) {
    $process = Start-Process $File $Arguments -PassThru
    if (-not $process.WaitForExit(60000)) { $process.Kill(); throw "$File did not finish" }
    if ($process.ExitCode -ne 0) { throw "$File ended with $($process.ExitCode)" }
}

function Entry { @(Get-ItemProperty $list | Where-Object DisplayName -like 'Files Explorer*') }

$quiet = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
Run $Setup $quiet
foreach ($file in $program, $shortcut, "$env:ProgramFiles\Files Explorer\Licences of others.txt") { if (-not (Test-Path $file)) { throw "$file is missing" } }
(Entry) | Format-List DisplayName, DisplayVersion, Publisher, EstimatedSize, InstallLocation
$rights = (Get-Acl $program).Access | Where-Object { "$($_.FileSystemRights)" -match 'Write|Modify|FullControl' }
$rights | ForEach-Object { "$($_.IdentityReference) can change it" }
if ($rights.IdentityReference -match 'Users$|Everyone|Authenticated') { throw 'anybody can change the program' }

# A newer version comes while the app is open.
$app = Start-Process $program 'C:' -PassThru
Start-Sleep 10
if ($app.HasExited) { throw 'the app does not open' }
if (-not (Test-Path $kept)) { throw 'nothing was kept, so nothing can be removed' }
Run $Setup $quiet
if (-not $app.HasExited) { throw 'the app is still open' }
if ((Entry).Count -ne 1) { throw 'it is installed twice' }

Run (Entry)[0].UninstallString.Trim('"') $quiet
# The uninstaller goes on for a moment as a copy of itself.
for ($i = 0; $i -lt 40 -and (Test-Path (Split-Path $program)); $i++) { Start-Sleep -Milliseconds 500 }
foreach ($left in (Split-Path $program), $shortcut, $kept) { if (Test-Path $left) { throw "$left is still there" } }
if (Entry) { throw 'Windows still lists it' }
Write-Output 'Installed, updated and removed.'
