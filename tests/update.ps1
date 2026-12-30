# Installs one version and lets it change itself to version 99.0.0, which a server on
# this PC offers as GitHub would. Before that, it offers a file that is not the right one.
# The old version has to be built with FX_RELEASES=http://127.0.0.1:8123/releases.
# It adds a user and turns the question for administrator rights off, so it runs only
# on machines that are thrown away afterwards.
param([string]$Old, [string]$New)
$ErrorActionPreference = 'Stop'
if (-not $env:CI) { throw 'this changes the settings of the PC' }
Add-Type -AssemblyName System.Drawing, System.Windows.Forms, UIAutomationClient, UIAutomationTypes
Add-Type @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
public static class Rights {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Startup {
        public int Size; public string Reserved, Desktop, Title;
        public int X, Y, Width, Height, Columns, Rows, Fill, Flags;
        public short Show, More; public IntPtr Data, In, Out, Error;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Started { public IntPtr Process, Thread; public int ProcessId, ThreadId; }
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcessWithLogonW(string user, string domain, string password, int logon,
        string program, StringBuilder line, int flags, IntPtr environment, string folder,
        ref Startup startup, out Started started);
    // Starts a program as if this user were signed in.
    public static void StartAs(string user, string password, string program) {
        var startup = new Startup();
        startup.Size = Marshal.SizeOf(startup);
        if (!CreateProcessWithLogonW(user, ".", password, 1, program, null, 0, IntPtr.Zero, "C:\\", ref startup, out _))
            throw new Win32Exception();
    }
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool OpenProcessToken(IntPtr process, int access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool GetTokenInformation(IntPtr token, int what, out int result, int length, out int needed);
    // Whether a program runs with administrator rights.
    public static bool Has(Process process) {
        if (!OpenProcessToken(process.Handle, 8, out var token)) throw new Win32Exception();
        if (!GetTokenInformation(token, 20, out var elevated, 4, out _)) throw new Win32Exception();
        return elevated != 0;
    }
}
'@
$program = "$env:ProgramFiles\Files Explorer\files-explorer.exe"
$user = 'Anna'
$fetched = "$env:SystemDrive\Users\$user\AppData\Local\Files Explorer\update"
$list = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*'
$right = (Get-FileHash $New).Hash.ToLower()

function Offer([string]$Hash) {
    $file = @{
        name = 'files-explorer-99.0.0-setup.exe'; size = (Get-Item $New).Length
        digest = "sha256:$Hash"; browser_download_url = 'http://127.0.0.1:8123/setup.exe'
    }
    $all = @(@{ tag_name = 'v99.0.0'; draft = $false; prerelease = $true; assets = @($file) })
    ConvertTo-Json -InputObject $all -Depth 5 | Set-Content "$site\releases"
}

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

# Opens the app and presses the button.
function Update {
    [Rights]::StartAs($user, $password, $program)
    $app = Await 'the app' 30 { Get-Process files-explorer -ErrorAction Ignore | Where-Object MainWindowTitle }
    $button = Await 'the button' 60 { Named '^Update to 99\.0\.0$' }
    Picture 'offer'
    $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $app
}

# Somebody who may have administrator rights, but whose programs run without them until
# Windows is asked. Here everything has them, also Explorer.
$password = "Fx-$([Guid]::NewGuid())"
$null = New-LocalUser $user -Password (ConvertTo-SecureString $password -AsPlainText -Force)
Add-LocalGroupMember Administrators $user
$policy = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Policies\System'
Get-ItemProperty $policy | Format-List EnableLUA, ConsentPromptBehaviorAdmin, FilterAdministratorToken
# Windows gives the rights without a question, as nobody is there to answer.
Set-ItemProperty $policy ConsentPromptBehaviorAdmin 0
# To look at the programs of somebody else.
[System.Diagnostics.Process]::EnterDebugMode()

$site = New-Item -ItemType Directory "$env:TEMP\fx site"
Copy-Item $New "$site\setup.exe"
$server = Start-Process python '-m', 'http.server', '8123', '--bind', '127.0.0.1', '--directory', "`"$site`"" -PassThru -RedirectStandardError "$env:TEMP\fx server.txt"
try {
    Start-Process $Old '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait
    $before = (Get-Item $program).VersionInfo.ProductVersion

    Offer ('0' * 64)
    $app = Update
    $why = Await 'the refusal' 30 { Named 'could not be fetched' }
    Write-Host "With a wrong file: $($why.Current.Name)"
    if (Get-ChildItem $fetched -ErrorAction Ignore) { throw 'the wrong file was kept' }
    if ((Get-Item $program).VersionInfo.ProductVersion -ne $before) { throw 'the wrong file was installed' }
    $null = $app.CloseMainWindow()
    if (-not $app.WaitForExit(10000)) { Picture 'failed'; throw 'the app did not close' }

    Offer $right
    $app = Update
    $rights = [Rights]::Has($app)
    $time = Measure-Command { if (-not $app.WaitForExit(90000)) { Picture 'failed'; throw 'the app stayed open' } }
    Write-Host ('The old version closed after {0:n1} s' -f $time.TotalSeconds)
    $said = Await 'the new version' 60 { Named 'is now version' }
    Write-Host $said.Current.Name
    Picture 'updated'
    if ($said.Current.Name -notmatch 'version 99\.0\.0') { throw 'that is another version' }
    $entries = @(Get-ItemProperty $list | Where-Object DisplayName -like 'Files Explorer*')
    Write-Host "Windows lists $($entries.DisplayName -join ', ')"
    if ($entries.Count -ne 1 -or $entries[0].DisplayVersion -ne '99.0.0') { throw 'it is not installed as it should' }
    $app = Get-Process files-explorer | Where-Object MainWindowTitle
    if ($app.Path -ne $program) { throw "it runs from $($app.Path)" }
    Write-Host "With administrator rights: $rights before, $([Rights]::Has($app)) after"
    if ($rights) { throw 'the app had administrator rights from the start, so this does not show much' }
    if ([Rights]::Has($app)) { throw 'the installer passed its rights on to the app' }
    $null = Await 'the end of the old installer' 20 { -not (Test-Path $fetched) }
    if (Named '^Update to') { throw 'it offers what it has' }
    $null = $app.CloseMainWindow()
    if (-not $app.WaitForExit(10000)) { throw 'the new version did not close' }
    Write-Host 'Updated.'
} finally {
    $server | Stop-Process
    Get-Content "$env:TEMP\fx server.txt"
}
