# Opens the app in a few ways and writes a picture of each to the output, as base64.
param([string]$App)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms

function Show([string]$Name, [string[]]$Arguments, [int]$Seconds, [string]$Keys) {
    $options = @{ FilePath = $App; PassThru = $true }
    if ($Arguments) { $options.ArgumentList = $Arguments }
    $process = Start-Process @options
    Start-Sleep $Seconds
    if ($Keys) {
        [System.Windows.Forms.SendKeys]::SendWait($Keys)
        Start-Sleep 5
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
    # Closing the window has to end the helper as well.
    $null = $process.CloseMainWindow()
    if (-not $process.WaitForExit(10000)) { $process.Kill(); throw "$Name did not close" }
    Start-Sleep 1
    $left = Get-Process files-explorer -ErrorAction SilentlyContinue
    if ($left) { $left | Stop-Process; throw "$Name left a helper behind" }
}

Show 'start' @('--dark') 5
Show 'drive' @('C:', '--dark') 25
Show 'search' @('C:', '--light') 15 '^fgit size:>1MB'
Show 'known' @('--light') 5
Show 'folder' @('"C:\Program Files"', '--light') 15
