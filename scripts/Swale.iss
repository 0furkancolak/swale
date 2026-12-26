; The installer, for Inno Setup 6. scripts/bundle.ps1 gives the version and the folder. Nobody has run it yet.
; It installs for this user only, so it never asks for an administrator.

[Setup]
; Never change it: Windows finds the installed Swale by it.
AppId={{451298EF-DD77-4CBD-BBA1-9E7706785EA6}
AppName=Swale
AppVersion={#Version}
DefaultDirName={autopf}\Swale
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
OutputDir={#Release}
OutputBaseFilename=Swale-{#Version}-setup
CloseApplications=yes

[Files]
Source: "{#Release}\swale.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Swale"; Filename: "{app}\swale.exe"

[Run]
Filename: "{app}\swale.exe"; Description: "Start Swale"; Flags: nowait postinstall skipifsilent
