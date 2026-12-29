; Builds target\release\UMTRecorder-Setup.exe from the release build of the program.
#define Exe "target\release\UMTRecorder.exe"

[Setup]
; Never change AppId: updates and the uninstaller find the program by it.
AppId=UMTRecorder
AppName=UMT Recorder
AppVersion={#GetStringFileInfo(Exe, PRODUCT_VERSION)}
AppPublisher=umutlab
AppPublisherURL=https://github.com/umutlab/UMTRecorder
VersionInfoVersion={#GetVersionNumbersString(Exe)}
DefaultDirName={autopf}\UMTRecorder
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
; The mutex from src/ui.rs: asks to close the program instead of cutting off a recording.
AppMutex=Local\UMTRecorder
CloseApplications=no
DisableProgramGroupPage=yes
ShowLanguageDialog=no
WizardStyle=modern dynamic
SetupIconFile=assets\icon.ico
UninstallDisplayIcon={app}\UMTRecorder.exe
OutputDir=target\release
OutputBaseFilename=UMTRecorder-Setup

[Languages]
Name: en; MessagesFile: "compiler:Default.isl"
Name: tr; MessagesFile: "compiler:Languages\Turkish.isl"

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"

[Files]
Source: "{#Exe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"

[Icons]
Name: "{autoprograms}\UMT Recorder"; Filename: "{app}\UMTRecorder.exe"
Name: "{autodesktop}\UMT Recorder"; Filename: "{app}\UMTRecorder.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\UMTRecorder.exe"; Description: "{cm:LaunchProgram,UMT Recorder}"; Flags: nowait postinstall skipifsilent
