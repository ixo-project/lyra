; Lyra Windows Installer (Inno Setup 6)
;
; Designed for zero-friction first install AND 100% silent in-place auto-updates
; (no UAC prompt, no Next/Next/Next wizard):
;   lyra-setup-x86_64.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS /SP-

#ifndef MyAppVersion
  #define MyAppVersion "0.1.1"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\target\release"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif
#ifndef AppIconFile
  #define AppIconFile "lyra.ico"
#endif

[Setup]
AppId={{8D6B4F39-7E12-4A43-B44D-5F31C6D91F80}
AppName=Lyra
AppVersion={#MyAppVersion}
AppVerName=Lyra {#MyAppVersion}
AppPublisher=ixo-project
AppPublisherURL=https://github.com/ryhndastra/lyra
AppSupportURL=https://github.com/ryhndastra/lyra/issues
AppUpdatesURL=https://github.com/ryhndastra/lyra/releases
DefaultDirName={autopf}\Lyra
DefaultGroupName=Lyra
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=lyra-setup-x86_64
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
DisableProgramGroupPage=yes
DisableReadyPage=yes
DirExistsWarning=no
UsePreviousAppDir=yes
UsePreviousGroup=yes
UsePreviousTasks=yes
CloseApplications=force
RestartApplications=yes
UninstallDisplayIcon={app}\lyra.exe
UninstallDisplayName=Lyra
#ifdef AppIconFile
SetupIconFile={#AppIconFile}
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "remotefirewall"; Description: "Allow Local Wi-Fi Phone Remote through Windows Firewall (TCP port 39472, private networks)"; GroupDescription: "Optional Network Integration:"; Flags: unchecked; Check: IsAdminInstallMode

[Files]
Source: "{#SourceDir}\lyra.exe"; DestDir: "{app}"; Flags: ignoreversion restartreplace
Source: "{#SourceDir}\lyra-login.exe"; DestDir: "{app}"; Flags: ignoreversion restartreplace

[Icons]
Name: "{autoprograms}\Lyra"; Filename: "{app}\lyra.exe"; IconFilename: "{app}\lyra.exe"
Name: "{autodesktop}\Lyra"; Filename: "{app}\lyra.exe"; IconFilename: "{app}\lyra.exe"; Tasks: desktopicon

[Run]
; Optional Windows Firewall rule for Local Wi-Fi Phone Remote (only when installer runs elevated and user opts in).
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Lyra Phone Remote"""; Flags: runhidden; Tasks: remotefirewall; Check: IsAdminInstallMode
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Lyra Phone Remote"" dir=in action=allow protocol=TCP localport=39472 profile=private"; Flags: runhidden; Tasks: remotefirewall; Check: IsAdminInstallMode
; Interactive install: offer Launch Lyra checkbox on finish page.
Filename: "{app}\lyra.exe"; Description: "{cm:LaunchProgram,Lyra}"; Flags: nowait postinstall skipifsilent
; Silent auto-update: relaunch Lyra automatically without showing any wizard.
Filename: "{app}\lyra.exe"; Flags: nowait postinstall skipifnotsilent

[UninstallRun]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Lyra Phone Remote"""; RunOnceId: "RemoveLyraRemoteFirewall"; Flags: runhidden; Check: IsAdminInstallMode

[Code]
procedure SHChangeNotify(wEventId: Integer; uFlags: Cardinal; dwItem1: Cardinal; dwItem2: Cardinal);
  external 'SHChangeNotify@shell32.dll stdcall delayload';

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    // Flush Explorer/taskbar icon cache so updated full-bleed icons appear immediately after upgrade.
    SHChangeNotify($08000000, $0000, 0, 0);
  end;
end;
