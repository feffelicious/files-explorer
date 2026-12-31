# What scripts that use the app have in common: looking at its window, and waiting for it.
Add-Type -AssemblyName System.Drawing, System.Windows.Forms, UIAutomationClient, UIAutomationTypes

# Waits until something is there, and gives it.
function Await([string]$What, [int]$Seconds, [scriptblock]$Look) {
    for ($i = 0; $i -lt $Seconds * 2; $i++) {
        $found = & $Look
        if ($found) { return $found }
        Start-Sleep -Milliseconds 500
    }
    Picture 'failed'
    throw "$What did not come"
}

function Picture([string]$Name) {
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = [System.Drawing.Bitmap]::new($screen.Width, $screen.Height)
    [System.Drawing.Graphics]::FromImage($picture).CopyFromScreen($screen.Location, [System.Drawing.Point]::Empty, $screen.Size)
    $stream = [System.IO.MemoryStream]::new()
    $picture.Save($stream, [System.Drawing.Imaging.ImageFormat]::Jpeg)
    Write-Host "::group::$Name"
    Write-Host "picture $Name $([Convert]::ToBase64String($stream.ToArray()))"
    Write-Host '::endgroup::'
}

# Something in the window that has a name like this. winit has a hidden window as well,
# which Windows can take for the main one at first, but which has no title.
function Named([string]$Pattern) {
    $null = [System.Windows.Automation.AutomationElement]::FocusedElement
    $app = Get-Process files-explorer -ErrorAction Ignore | Where-Object MainWindowTitle | Select-Object -First 1
    if (-not $app) { return }
    $window = [System.Windows.Automation.AutomationElement]::FromHandle($app.MainWindowHandle)
    $all = $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    $all | Where-Object { $_.Current.Name -match $Pattern } | Select-Object -First 1
}
