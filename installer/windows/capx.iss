#ifndef MyAppVersion
  #define MyAppVersion "0.6.2"
#endif

[Setup]
AppId={{7D8A3F21-9A4B-4E1C-B3E2-8C4F5A6E1234}
AppName=CapX
AppVersion={#MyAppVersion}
AppVerName=CapX {#MyAppVersion}
AppPublisher=MyDay
AppPublisherURL=https://www.myday.io.vn/
AppSupportURL=https://github.com/tanmle/capx/issues
AppUpdatesURL=https://github.com/tanmle/capx/releases
DefaultDirName={localappdata}\Programs\CapX
DefaultGroupName=CapX
AllowNoIcons=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=Output
OutputBaseFilename=CapX-windows-x64-setup
SetupIconFile=..\..\crates\capx-app\assets\capx.ico
UninstallDisplayIcon={app}\capx.exe
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "Launch CapX automatically when Windows starts"; GroupDescription: "Startup:"; Flags: checkedonce

[Files]
Source: "..\..\target\release\capx.exe"; DestDir: "{app}"; DestName: "capx.exe"; Flags: ignoreversion

[Icons]
Name: "{group}\CapX"; Filename: "{app}\capx.exe"; IconFilename: "{app}\capx.exe"
Name: "{group}\CapX Settings"; Filename: "{app}\capx.exe"; Parameters: "settings"; IconFilename: "{app}\capx.exe"
Name: "{group}\Uninstall CapX"; Filename: "{uninstallexe}"
Name: "{autodesktop}\CapX"; Filename: "{app}\capx.exe"; IconFilename: "{app}\capx.exe"; Tasks: desktopicon

[Registry]
; Launch at login (per-user, matches capx-app autostart key)
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "CapX"; ValueData: """{app}\capx.exe"""; Flags: uninsdeletevalue; Tasks: autostart
; capx:// custom URL protocol
Root: HKCU; Subkey: "Software\Classes\capx"; ValueType: string; ValueData: "URL:CapX Protocol"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\capx"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\capx\shell\open\command"; ValueType: string; ValueData: """{app}\capx.exe"" open-url ""%1"""
; "Drop to CapX" in Explorer's right-click menu (matches capx-app shell_drop.rs)
Root: HKCU; Subkey: "Software\Classes\*\shell\CapXDrop"; ValueType: string; ValueData: "Drop to CapX"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\*\shell\CapXDrop"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\capx.exe"",0"
Root: HKCU; Subkey: "Software\Classes\*\shell\CapXDrop\command"; ValueType: string; ValueData: """{app}\capx.exe"" drop-file ""%1"""

[Run]
Filename: "{app}\capx.exe"; Description: "{cm:LaunchProgram,CapX}"; Flags: nowait postinstall skipifsilent

[Code]
procedure KillRunningCapX();
var
  ResultCode: Integer;
begin
  Exec('taskkill.exe', '/F /IM capx.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(250);
end;

function InitializeSetup(): Boolean;
begin
  KillRunningCapX();
  Result := True;
end;

function InitializeUninstall(): Boolean;
begin
  KillRunningCapX();
  Result := True;
end;
