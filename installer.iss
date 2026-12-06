; Inno Setup script for WWM MIDI Player.
;
; Build with build-installer.ps1, which compiles the Rust app (src-tauri, release)
; and runs ISCC.exe with /DMyAppVersion=<version from src-tauri/Cargo.toml>,
; producing Output\wwm-player-setup.exe (the asset name the in-app updater looks for).
;
; The app's exe carries a requireAdministrator manifest (src-tauri/app.manifest),
; so Windows prompts for elevation when it starts. The installer needs admin rights
; too, since it writes to Program Files.
;
; Upgrading from the Python versions (<= 3.0.1): same AppId, folder and exe name,
; so it installs over them. Their settings and keybindings lived in
; _internal\src\input; after installing they're moved beside the exe (where the
; Rust app keeps them) and the old Python runtime in _internal is removed.
; Playlists were already in {app}\playlists.

#define MyAppName "WWM MIDI Player"
#ifndef MyAppVersion
  #error Build with build-installer.ps1 (it passes /DMyAppVersion from src-tauri/Cargo.toml)
#endif
#define MyAppPublisher "KrapFey"
#define MyAppURL "https://github.com/KrapFey/wwm-midi-player"
#define MyAppExeName "WWM MIDI Player.exe"
#define MyBuildExe "src-tauri\target\release\wwm-player.exe"

[Setup]
AppId={{C9C1F6E0-6C2A-4B7B-9C1E-6B6D6E1A2F3D}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=Output
OutputBaseFilename=wwm-player-setup
SetupIconFile=src-tauri\icons\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
LicenseFile=LICENSE
; An in-app update starts this installer and then quits the player; close it
; anyway if it's still shutting down.
CloseApplications=force

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#MyBuildExe}"; DestDir: "{app}"; DestName: "{#MyAppExeName}"; Flags: ignoreversion
Source: "TOH.sf2"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
; shellexec: the exe requires admin (manifest), and Inno's default CreateProcess
; can't elevate ("CreateProcess failed; code 740"); ShellExecuteEx does.
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent shellexec

[Code]
{ Move a file from the Python app's settings folder beside the exe, unless the
  Rust app already has its own (a re-install must not overwrite newer settings). }
procedure MigrateLegacyFile(const Name: String);
var
  Legacy, Current: String;
begin
  Legacy := ExpandConstant('{app}\_internal\src\input\') + Name;
  Current := ExpandConstant('{app}\') + Name;
  if FileExists(Legacy) and not FileExists(Current) then
    FileCopy(Legacy, Current, True);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    MigrateLegacyFile('settings.json');
    MigrateLegacyFile('keybindings.json');
    { The Python runtime (~600MB): nothing of the Rust app lives here. }
    if DirExists(ExpandConstant('{app}\_internal')) then
      DelTree(ExpandConstant('{app}\_internal'), True, True, True);
  end;
end;
