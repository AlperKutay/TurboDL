; TurboDL's Windows installer (Inno Setup 6), per user, no administrator rights.
; Draft from the packaging spike (cutover Task 6); Task 7 adds removing the Electron app first.
; Build: ISCC.exe /DAppVersion=<x.y.z> /DPackageDir=<folder with the files> /DOutputDir=<folder> turbodl.iss

#ifndef AppVersion
  #error Pass /DAppVersion=<x.y.z>
#endif
#ifndef PackageDir
  #error Pass /DPackageDir=<folder holding turbodl-app.exe and the rest of the package>
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif

[Setup]
; a new id: Inno keeps its uninstall entry under ...\Uninstall\{C4F91083-...}_is1, apart from the Electron app's key
AppId={{C4F91083-3F3C-4B14-B64B-5D1E2CBC9C32}
AppName=TurboDL
AppVersion={#AppVersion}
AppVerName=TurboDL {#AppVersion}
AppPublisher=AlperKutay
AppPublisherURL=https://github.com/AlperKutay/TurboDL
DefaultDirName={localappdata}\Programs\TurboDL
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=TurboDL-Setup-{#AppVersion}
SetupIconFile={#SourcePath}\..\..\crates\app\assets\turbodl.ico
UninstallDisplayIcon={app}\turbodl-app.exe
UninstallDisplayName=TurboDL
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; a running TurboDL holds its exe: Restart Manager closes it
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "{#PackageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; the AppUserModelID the Electron app's shortcut had: notifications and taskbar pins keep their identity
Name: "{autoprograms}\TurboDL"; Filename: "{app}\turbodl-app.exe"; AppUserModelID: "com.turbodl.app"
Name: "{autodesktop}\TurboDL"; Filename: "{app}\turbodl-app.exe"; AppUserModelID: "com.turbodl.app"; Tasks: desktopicon

[Run]
Filename: "{app}\turbodl-app.exe"; Description: "Start TurboDL"; Flags: nowait postinstall skipifsilent
