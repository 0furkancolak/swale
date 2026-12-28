; The setup program for Windows, built with Inno Setup 6 by packaging/installers.sh.
; It installs for the current user, so Windows does not ask for an administrator.
#define Version GetEnv("APP_VERSION")
#define Folder GetEnv("APP_FOLDER")

[Setup]
; Never change it: Windows finds the installed app by it.
AppId={{451298EF-DD77-4CBD-BBA1-9E7706785EA6}
AppName=Swale
AppVersion={#Version}
AppPublisher=Nafru
AppPublisherURL=https://swale.nafru.com/en/
AppSupportURL=https://github.com/0furkancolak/swale/issues
SourceDir=..\..
OutputDir=dist
OutputBaseFilename={#Folder}-setup
DefaultDirName={autopf}\Swale
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
LicenseFile=LICENSE
SetupIconFile=packaging\windows\icon.ico
UninstallDisplayIcon={app}\swale.exe
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
CloseApplications=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"

[Files]
Source: "dist\{#Folder}\*"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion

[Icons]
Name: "{autoprograms}\Swale"; Filename: "{app}\swale.exe"

[Run]
Filename: "{app}\swale.exe"; Description: "{cm:LaunchProgram,Swale}"; Flags: nowait postinstall skipifsilent
; Only an update from inside the program asks for this.
Filename: "{app}\swale.exe"; Flags: nowait; Check: StartsAgain

[Code]
{ True for an update that the running program started. }
function StartsAgain(): Boolean;
begin
  Result := ExpandConstant('{param:startagain|no}') = 'yes';
end;
