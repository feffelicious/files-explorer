; The installer, for Inno Setup 6. Use build.ps1, which finds the icon.
#define Program "..\target\release\files-explorer.exe"
; The version comes from Cargo.toml, through the program.
#define Version GetStringFileInfo(Program, "ProductVersion")
#define Page "https://github.com/feffelicious/files-explorer"

[Setup]
; Never change this one. Windows knows the app by it when there is a newer version.
AppId={{5C0E7D0B-6B1B-4B0E-9E63-2F6D3A1C84F7}
AppName=Files Explorer
AppVersion={#Version}
AppVerName=Files Explorer {#Version}
AppPublisher=The Files Explorer contributors
AppPublisherURL={#Page}
AppSupportURL={#Page}/issues
VersionInfoVersion={#Version}
; Only administrators can change what is in Program Files. The app asks for their
; rights each time, so nobody else may be able to put another program in its place.
PrivilegesRequired=admin
DefaultDirName={autopf}\Files Explorer
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19045
DisableProgramGroupPage=yes
; Asks the app to close first. The helper has no window to ask, but ends with the app.
CloseApplications=force
RestartApplications=no
; What the uninstaller deletes is of whoever runs it, which is meant.
UsedUserAreasWarning=no
SetupIconFile={#Icon}
UninstallDisplayIcon={app}\files-explorer.exe
WizardStyle=modern dynamic
SolidCompression=yes
Compression=lzma2/max
OutputDir=..\target\installer
OutputBaseFilename=files-explorer-setup

[Tasks]
Name: desktop; Description: "Put an icon on the desktop"; Flags: unchecked

[Files]
Source: "{#Program}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "Licence.txt"; Flags: ignoreversion
Source: "Licences.txt"; DestDir: "{app}"; DestName: "Licences of others.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Files Explorer"; Filename: "{app}\files-explorer.exe"
Name: "{autodesktop}\Files Explorer"; Filename: "{app}\files-explorer.exe"; Tasks: desktop

[Run]
; As the user and not as the administrator that installs it.
Filename: "{app}\files-explorer.exe"; Description: "Open Files Explorer"; Flags: nowait postinstall skipifsilent runasoriginaluser
; The app has started this installer to update itself, and wants to be open again.
Filename: "{app}\files-explorer.exe"; Parameters: "--updated"; Flags: nowait runasoriginaluser; Check: IsUpdate

[UninstallDelete]
; The settings, and the lists of the files on each drive.
Type: filesandordirs; Name: "{localappdata}\Files Explorer"

[Code]
function IsUpdate: Boolean;
begin
  Result := ExpandConstant('{param:update|no}') = 'yes';
end;
