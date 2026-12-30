# Makes target\installer\files-explorer-setup.exe from the program in target\release.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$program = Get-Item "$root\target\release\files-explorer.exe"
# The build script of the app draws it.
$icon = Get-ChildItem "$root\target\release\build" -Recurse -Filter icon.ico | Sort-Object LastWriteTime | Select-Object -Last 1
if (-not $icon) { throw 'build the app first: cargo build --release' }

$compilers = @(Get-Command ISCC.exe -ErrorAction Ignore | ForEach-Object Source)
$compilers += Get-Item "${env:ProgramFiles(x86)}\Inno Setup *\ISCC.exe", "$env:ProgramFiles\Inno Setup *\ISCC.exe", "$env:LOCALAPPDATA\Programs\Inno Setup *\ISCC.exe" -ErrorAction Ignore | ForEach-Object FullName
if (-not $compilers) { throw 'this needs Inno Setup 6: winget install JRSoftware.InnoSetup' }
& $compilers[0] /Q "/DIcon=$($icon.FullName)" "$PSScriptRoot\setup.iss"
if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
$setup = Get-Item "$root\target\installer\files-explorer-setup.exe"
Write-Output ('{0}, {1:n1} MB, from a program of {2:n1} MB' -f $setup.Name, ($setup.Length / 1MB), ($program.Length / 1MB))
