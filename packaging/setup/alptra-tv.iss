; Non-Store installer. Installs the same folder as the portable zip (target\package\AlptraTV).
; Compile via scripts/build-installer.ps1, which passes the version, architecture and folders:
;   ISCC /DAppVersion=1.2.3 /DArch=x64|arm64 /DSourceDir=<published folder> /DOutputDir=<folder> alptra-tv.iss

#ifndef AppVersion
  #error AppVersion is not defined (see scripts/build-installer.ps1)
#endif
#ifndef Arch
  #error Arch is not defined
#endif
#ifndef SourceDir
  #error SourceDir is not defined
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif

#define AppName "Alptra TV"
#define AppExe "alptra-tv-app.exe"
; 1.x executable, replaced in the same folder.
#define OldExe "Alptra.Tv.App.exe"

[Setup]
; Same AppId as the 1.x installer so this upgrades it. Unrelated to the MSIX identity.
AppId={{682AE779-21C3-4366-9B36-513391350C50}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=xacnio
AppPublisherURL=https://alptra.xacnio.dev
AppSupportURL=mailto:alptra@xacnio.dev
AppUpdatesURL=https://github.com/xacnio/alptra-tv-desktop/releases
AppCopyright=© 2026 Alperen Çetin
VersionInfoVersion={#AppVersion}.0
VersionInfoCompany=xacnio
VersionInfoDescription={#AppName} setup
VersionInfoProductName={#AppName}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
; Per-user by default (no admin prompt); the dialog offers an all-users install.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
MinVersion=10.0.19041
#if Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif
OutputDir={#OutputDir}
OutputBaseFilename=AlptraTV_{#AppVersion}_{#Arch}_setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
WizardImageFile=art\sidebar-164x314.png,art\sidebar-246x459.png,art\sidebar-328x628.png
WizardSmallImageFile=art\small-55.png,art\small-83.png,art\small-110.png
SetupIconFile=..\..\assets\alptra-icon.ico
; Close a running instance via Restart Manager before replacing files.
CloseApplications=yes
RestartApplications=no
DisableWelcomePage=no
ShowLanguageDialog=auto

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"

; User data lives outside the install folder and survives uninstall.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

; Remove 1.x files, only when the 1.x executable is present.
[InstallDelete]
Type: files; Name: "{app}\{#OldExe}"; Check: OldProgramThere
Type: files; Name: "{app}\RestartAgent.exe"; Check: OldProgramThere
Type: files; Name: "{app}\*.dll"; Check: OldProgramThere
Type: files; Name: "{app}\*.winmd"; Check: OldProgramThere
Type: files; Name: "{app}\*.pri"; Check: OldProgramThere
Type: files; Name: "{app}\*.json"; Check: OldProgramThere
Type: filesandordirs; Name: "{app}\Microsoft.UI.Xaml"; Check: OldProgramThere
Type: filesandordirs; Name: "{app}\ffmpeg"; Check: OldProgramThere
Type: filesandordirs; Name: "{app}\??-*"; Check: OldProgramThere
Type: filesandordirs; Name: "{app}\???-*"; Check: OldProgramThere

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

; Repoint an existing 1.x autostart entry at the new executable.
[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "AlptraTV"; ValueData: """{app}\{#AppExe}"" --background"; Check: RunEntryThere

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
; The in-app updater runs setup silently with /LAUNCH=1 and exits; setup relaunches the app.
Filename: "{app}\{#AppExe}"; Flags: nowait; Check: LaunchAfterSilentUpdate

[Code]
var
  OldThere: Integer;

{ Cached on first call, before [InstallDelete] removes the old executable. }
function OldProgramThere: Boolean;
begin
  if OldThere = 0 then
    if FileExists(ExpandConstant('{app}\{#OldExe}')) then OldThere := 1 else OldThere := 2;
  Result := OldThere = 1;
end;

function RunEntryThere: Boolean;
begin
  Result := RegValueExists(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'AlptraTV');
end;

function LaunchAfterSilentUpdate: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:LAUNCH|0}') = '1');
end;
