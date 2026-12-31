# Uses the app with the keyboard only, and asks Windows after each key what a
# screen reader such as Narrator is told.
param([string]$App)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms, UIAutomationClient, UIAutomationTypes

$place = 'C:\fx reader'
$null = New-Item -ItemType Directory "$place\letters"
foreach ($file in @{ 'film.mp4' = 300MB; 'song.mp3' = 20MB; 'letters\old.docx' = 5MB }.GetEnumerator()) {
    $stream = [System.IO.File]::Create("$place\$($file.Key)")
    $stream.SetLength($file.Value)
    $stream.Close()
}

function Focused {
    $element = [System.Windows.Automation.AutomationElement]::FocusedElement
    if ($element.Current.ProcessId -ne $process.Id) { throw "The app lost the keyboard to $($element.Current.Name)" }
    $element
}

function Describe($Element) {
    "$($Element.Current.ControlType.ProgrammaticName -replace '^ControlType\.') `"$($Element.Current.Name)`""
}

# Presses a key and says where that leads.
function Press([string]$Key) {
    [System.Windows.Forms.SendKeys]::SendWait($Key)
    Start-Sleep 1
    $said = Describe (Focused)
    Write-Host ('{0,-8} {1}' -f $Key, $said)
    $said
}

function Expect([string]$Said, [string]$Pattern) {
    if ($Said -notmatch $Pattern) { throw "expected $Pattern, not $Said" }
}

function Pattern($Element, $Kind) {
    $Element.GetCurrentPattern($Kind::Pattern).Current
}

$process = Start-Process $App "`"$place`" --light" -PassThru
try {
    Start-Sleep 5
    # Only now does the app know that somebody asks.
    $null = [System.Windows.Automation.AutomationElement]::FocusedElement
    Start-Sleep 2

    Write-Host '::group::Keys'
    $null = Press '{DOWN}'
    Expect (Press '{DOWN}') '^TreeItem "film\.mp4, 300 MB"$'
    if (-not (Pattern (Focused) ([System.Windows.Automation.SelectionItemPattern])).IsSelected) { throw 'not selected' }
    Expect (Press '+{F10}') '^MenuItem "Open"$'
    Expect (Press '{ESC}') '^TreeItem "film\.mp4'
    $null = Press '{DOWN}'
    Expect (Press '{DOWN}') '^TreeItem "letters, 5'
    $open = { (Pattern (Focused) ([System.Windows.Automation.ExpandCollapsePattern])).ExpandCollapseState }
    if ((& $open) -ne 'Collapsed') { throw 'not collapsed' }
    $null = Press '{RIGHT}'
    if ((& $open) -ne 'Expanded') { throw 'not expanded' }
    Expect (Press '{RIGHT}{DOWN}') '^TreeItem "old\.docx'
    Expect (Press '{F6}') 'List "Colours in the map"'
    Expect (Press '{DOWN}') '^ListItem "'
    Write-Host '::endgroup::'

    Write-Host '::group::Every stop of the Tab key'
    Expect (Press '^f') '^Edit "Search"$'
    $stops = @()
    do {
        $stop = Press '{TAB}'
        if ($stop -match '""') { throw 'a stop without a name' }
        $again = $stops -contains $stop -and $stop -notmatch 'Resize'
        $stops += $stop
    } until ($again -or $stops.Count -ge 45)
    if (-not $again) { throw 'the Tab key does not come around' }
    if (-not ($stops -match '"Live"')) { throw 'changes in the folder do not show up by themselves' }
    Write-Host '::endgroup::'

    Write-Host '::group::Everything on the screen'
    $window = [System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
    $walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
    function Walk($Element, [int]$Depth) {
        Write-Host "$('  ' * $Depth)$(Describe $Element)"
        for ($child = $walker.GetFirstChild($Element); $child; $child = $walker.GetNextSibling($child)) {
            Walk $child ($Depth + 1)
        }
    }
    Walk $window 0
    Write-Host '::endgroup::'
} finally {
    if (-not $process.HasExited) { $null = $process.CloseMainWindow() }
    if (-not $process.WaitForExit(10000)) { $process.Kill() }
    Remove-Item -Recurse $place
}
