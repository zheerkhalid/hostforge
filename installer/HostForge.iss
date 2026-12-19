; HostForge installer (Inno Setup 6). Installs for the current user; no administrator rights needed.
; No file associations, services or startup entries are registered.

#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
; Where cargo put the build (scripts\package.ps1 passes CARGO_TARGET_DIR when it is set).
#ifndef TargetDir
  #define TargetDir "..\target"
#endif

[Setup]
AppId={{2A201666-789C-43F9-A172-95F8AB486A77}
AppName=HostForge
AppVersion={#AppVersion}
AppVerName=HostForge {#AppVersion}
AppPublisher=Zheer Khalid
AppPublisherURL=https://zheer.dev
AppSupportURL=https://github.com/zheerkhalid/hostforge
AppUpdatesURL=https://github.com/zheerkhalid/hostforge/releases
DefaultDirName={autopf}\HostForge
DefaultGroupName=HostForge
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=HostForge-Setup
SetupIconFile={#TargetDir}\hostforge.ico
UninstallDisplayIcon={app}\HostForge.exe
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
LicenseFile=..\LICENSE
VersionInfoVersion={#AppVersion}
VersionInfoCompany=Zheer Khalid (zheer.dev)
VersionInfoDescription=HostForge Setup

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#TargetDir}\release\HostForge.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\HostForge"; Filename: "{app}\HostForge.exe"
Name: "{group}\Uninstall HostForge"; Filename: "{uninstallexe}"
Name: "{autodesktop}\HostForge"; Filename: "{app}\HostForge.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\HostForge.exe"; Description: "{cm:LaunchProgram,HostForge}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; %APPDATA%\HostForge (hosts, the encrypted keychain, known hosts, settings) is deliberately
; left in place so a reinstall keeps your servers. Delete that folder to remove them.
