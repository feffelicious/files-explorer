# Opens the app in a few ways and writes a picture of each to the output, as base64.
param([string]$App)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms

function Show([string]$Name, [string[]]$Arguments, [int]$Seconds, [object[]]$Keys) {
    $options = @{ FilePath = $App; PassThru = $true }
    if ($Arguments) { $options.ArgumentList = $Arguments }
    $process = Start-Process @options
    Start-Sleep $Seconds
    foreach ($some in $Keys) {
        if ($some -is [scriptblock]) { & $some } else { [System.Windows.Forms.SendKeys]::SendWait($some) }
        Start-Sleep 3
    }
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = [System.Drawing.Bitmap]::new($screen.Width, $screen.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($picture)
    $graphics.CopyFromScreen($screen.Location, [System.Drawing.Point]::Empty, $screen.Size)
    $stream = [System.IO.MemoryStream]::new()
    $picture.Save($stream, [System.Drawing.Imaging.ImageFormat]::Jpeg)
    Write-Output "::group::$Name"
    Write-Output "picture $Name $([Convert]::ToBase64String($stream.ToArray()))"
    Write-Output '::endgroup::'
    if ($process.HasExited) { throw "$Name ended by itself" }
    # The taskbar shows the icon of the app, of which this is one of the colours.
    $orange = 0
    foreach ($x in 0..($screen.Width - 1)) {
        foreach ($y in ($screen.Height - 48)..($screen.Height - 1)) {
            $c = $picture.GetPixel($x, $y)
            if ([Math]::Abs($c.R - 0xf0) -le 3 -and [Math]::Abs($c.G - 0x82) -le 3 -and [Math]::Abs($c.B - 0x4a) -le 3) { $orange++ }
        }
    }
    if ($orange -lt 40) { throw "$Name has no icon in the taskbar" }
    # Closing the window has to end the helper as well.
    $null = $process.CloseMainWindow()
    if (-not $process.WaitForExit(10000)) { $process.Kill(); throw "$Name did not close" }
    Start-Sleep 1
    $left = Get-Process files-explorer -ErrorAction SilentlyContinue
    if ($left) { $left | Stop-Process; throw "$Name left a helper behind" }
}

# Turns a contrast theme of Windows on and off, as its settings do.
Add-Type @'
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class Contrast {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Info { public int Size; public int Flags; public string Scheme; }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SystemParametersInfo(int action, int size, ref Info info, int save);
    public static void Turn(bool on) {
        var info = new Info { Flags = on ? 3 : 2, Scheme = on ? "High Contrast Black" : "" };
        info.Size = Marshal.SizeOf(info);
        if (!SystemParametersInfo(0x43, info.Size, ref info, 3)) throw new Win32Exception();
    }
}
'@

# What is chosen in the settings is there the next time.
Show 'settings' @() 5 '^,', '{TAB}', '{TAB}', '{TAB}', '{TAB}', ' '
$settings = Get-Content -Raw "$env:LOCALAPPDATA\Files Explorer\settings.txt"
Write-Output $settings
if ($settings -notmatch 'colours = dark') { throw 'the colours were not kept' }
Show 'start' @() 5
Show 'drive' @('C:', '--dark') 25
Show 'search' @('C:', '--light') 15 '^fgit size:>1MB'
Show 'known' @('--light') 5
# While the app is open, and nobody touches it.
try { Show 'contrast' @('C:', '--light') 15 { [Contrast]::Turn($true) }, '{DOWN}{DOWN}' } finally { [Contrast]::Turn($false) }
Show 'folder' @('"C:\Program Files"', '--light') 15

# Moves files to the Recycle Bin like a user does, in a folder and on a drive that is followed.
$place = 'C:\fx pictures'
$null = New-Item -ItemType Directory $place
foreach ($file in @{ 'film.mp4' = 300MB; 'song.mp3' = 20MB; 'other film.mp4' = 200MB }.GetEnumerator()) {
    $stream = [System.IO.File]::Create("$place\$($file.Key)")
    $stream.SetLength($file.Value)
    $stream.Close()
}
Show 'question' @("`"$place`"", '--dark') 5 '{DOWN}{DOWN}', '+{DOWN}', '^c', '{DELETE}'
$copied = (Get-Clipboard) -join ', '
Write-Output "Copied: $copied"
if ($copied -ne "$place\other film.mp4, $place\film.mp4") { throw 'the paths were not copied' }
if ((Get-ChildItem $place).Count -ne 3) { throw 'something is gone without a yes' }
Show 'recycled' @("`"$place`"", '--light') 5 '{DOWN}{DOWN}', '{DELETE}', '{ENTER}'
if (Test-Path "$place\film.mp4") { throw 'the largest file is still there' }
Set-Clipboard 'other film'
Show 'live' @('C:', '--dark') 25 '^f', '^v', '{ENTER}', '{DOWN}{DOWN}{RIGHT}{DOWN}', '{DELETE}', '{ENTER}', '{F2}'
if (Test-Path "$place\other film.mp4") { throw 'the other film is still there' }
$names = (New-Object -ComObject Shell.Application).Namespace(10).Items() | ForEach-Object Name
Write-Output "In the Recycle Bin: $($names -join ', ')"
if (($names | Where-Object { $_ -like '*film*' }).Count -ne 2) { throw 'the films are not in the Recycle Bin' }
Remove-Item -Recurse $place
