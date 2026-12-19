; Inno Setup 6 installer script for dmap — Disk Space Analyzer
; Build with: iscc /DMyAppVersion=0.1.3 packaging\dmap.iss
; (the release workflow passes the version taken from the git tag)

#define MyAppName "dmap"
#define MyAppDisplayName "dmap — Disk Space Analyzer"
#ifndef MyAppVersion
  #define MyAppVersion "0.1.3"
#endif
#define MyAppPublisher "RavenCorp"
#define MyAppURL "https://github.com/TheRaven815/dmap"
#define MyAppExeName "dmap-gui.exe"

[Setup]
AppId={{7D5F42B6-8E6A-4F92-9A2E-1C4A7E2D8901}
AppName={#MyAppDisplayName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppDisplayName}
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\dist
OutputBaseFilename=dmap-{#MyAppVersion}-x64-setup
SetupIconFile=..\assets\dmap.ico
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
ChangesEnvironment=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "assocdmap"; Description: "Associate .dmap snapshot files with dmap"; GroupDescription: "File Associations:"
Name: "contextmenu"; Description: "Add 'Analyze with dmap' to Explorer folder context menu"; GroupDescription: "Shell Integration:"; Flags: unchecked
Name: "addpath"; Description: "Add dmap-cli to user PATH"; GroupDescription: "CLI Integration:"

[Files]
Source: "..\target\release\dmap-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\dmap-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppDisplayName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppDisplayName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; Associate .dmap binary snapshots
Root: HKA; Subkey: "Software\Classes\.dmap"; ValueType: string; ValueName: ""; ValueData: "dmap.Snapshot"; Flags: uninsdeletevalue; Tasks: assocdmap
Root: HKA; Subkey: "Software\Classes\dmap.Snapshot"; ValueType: string; ValueName: ""; ValueData: "dmap Disk Scan Snapshot"; Flags: uninsdeletekey; Tasks: assocdmap
Root: HKA; Subkey: "Software\Classes\dmap.Snapshot\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#MyAppExeName},0"; Tasks: assocdmap
Root: HKA; Subkey: "Software\Classes\dmap.Snapshot\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" --open ""%1"""; Tasks: assocdmap

; Optional Explorer context menu on folders and drives
Root: HKA; Subkey: "Software\Classes\Directory\shell\dmap"; ValueType: string; ValueName: ""; ValueData: "Analyze with dmap"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\dmap"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExeName},0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\dmap\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" --scan ""%1"""; Tasks: contextmenu

Root: HKA; Subkey: "Software\Classes\Drive\shell\dmap"; ValueType: string; ValueName: ""; ValueData: "Analyze with dmap"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\dmap"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExeName},0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\dmap\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" --scan ""%1"""; Tasks: contextmenu

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppDisplayName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
; In-app updates run this installer with /SILENT /RELAUNCH=1: start dmap again when done.
Filename: "{app}\{#MyAppExeName}"; Flags: nowait runasoriginaluser; Check: ShouldRelaunch

[Code]
function ShouldRelaunch: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;
