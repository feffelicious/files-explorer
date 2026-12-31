# Opens a drive, changes something on it while the app is closed, and opens it again.
# Then the app has to tell what has changed.
param([string]$App)
$ErrorActionPreference = 'Stop'
. $PSScriptRoot/window.ps1

$place = "$env:SystemDrive\fx changes"
$kept = "$env:LOCALAPPDATA\Files Explorer"

function Make([string]$Path, [long]$Size) {
    $stream = [System.IO.File]::Create("$place\$Path")
    $stream.SetLength($Size)
    $stream.Close()
}

function Open {
    Start-Process $App "$env:SystemDrive", '--dark' -PassThru
}

function Close($Process) {
    $window = Await 'the window' 10 { Get-Process -Id $Process.Id | Where-Object MainWindowTitle }
    $null = $window.CloseMainWindow()
    if (-not $Process.WaitForExit(10000)) { $Process.Kill(); throw 'the app did not close' }
}

# Nothing is known of this drive, neither from now nor from before.
Remove-Item "$kept\*" -Include *.index, *.past -ErrorAction Ignore
$null = New-Item -ItemType Directory "$place\deep\deeper"
Make 'old film.mp4' 1500MB
Make 'moving.iso' 900MB
Make 'growing.vhdx' 400MB
try {
    $process = Open
    $past = Await 'how the drive is now' 90 { Get-ChildItem $kept -Filter *.past -ErrorAction Ignore }
    Write-Host "Kept: $($past.Name), $([Math]::Round($past.Length / 1KB)) KB"
    Get-ChildItem $kept | Format-Table Name, Length | Out-String | Write-Host
    Close $process

    Remove-Item "$place\old film.mp4"
    Make 'new game.pak' 4000MB
    Move-Item "$place\moving.iso" "$place\deep\deeper\moved.iso"
    Make 'growing.vhdx' 1000MB

    $process = Open
    $link = Await 'the difference' 60 { Named '(more|less) since today' }
    Write-Host "The summary says: $($link.Current.Name)"
    $link.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $expected = @(
        '^new game\.pak, \+3\.91 GB, in fx changes\. Then: New\. Now: 3\.91 GB\.$'
        '^old film\.mp4, \u22121\.46 GB, in fx changes\. Then: 1\.46 GB\. Now: Deleted\.$'
        '^growing\.vhdx, \+600 MB, in fx changes\. Then: 400 MB\. Now: 1,?000 MB\.$'
        '^moving\.iso, \u2212900 MB, in fx changes\. Then: 900 MB\. Now: Moved\.$'
        '^moved\.iso, \+900 MB, in fx changes\\deep\\deeper\. Then: Moved\. Now: 900 MB\.$'
    )
    foreach ($row in $expected) {
        $found = Await $row 20 { Named $row }
        Write-Host $found.Current.Name
    }
    Picture 'changes'
    Close $process
} finally {
    if (-not $process.HasExited) { $process.Kill() }
    Remove-Item -Recurse $place
}
