; TurboDL's Windows installer (Inno Setup 6): per user, no administrator rights, into %LOCALAPPDATA%\Programs\TurboDL.
; Build: ISCC.exe /DAppVersion=<x.y.z> /DPackageDir=<folder with the files> /DOutputDir=<folder> turbodl.iss
;
; Over the Electron TurboDL (0.13.0 and older, electron-builder's NSIS in %LOCALAPPDATA%\Programs\@turbodldesktop):
; before any file or shortcut is written, its processes are stopped and its own uninstaller is run silently, keeping
; its data (%APPDATA%\TurboDL), which the new app takes over at its first start. That uninstaller deletes the Start
; Menu TurboDL.lnk and unregisters the AppUserModelID com.turbodl.app, the names this installer then creates.
; Its exe was TurboDL.exe, the same name as the new command line turbodl.exe on NTFS: hence the new folder.
;
; Uninstalling keeps the data folder (as the Electron app's uninstaller did) and the browsers' native-host keys.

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
; Inno keeps its uninstall entry under ...\Uninstall\{C4F91083-...}_is1, apart from the Electron app's key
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
; a running TurboDL is stopped by PrepareToInstall (by its path), not by Restart Manager: the app doesn't answer
; Windows' end-session messages yet
CloseApplications=no
SetupLogging=yes

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[InstallDelete]
; the extension is copied whole: files a newer version dropped must not stay behind
Type: filesandordirs; Name: "{app}\extension"

[Files]
Source: "{#PackageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; the AppUserModelID the Electron app's shortcut had: notifications and taskbar pins keep their identity
Name: "{autoprograms}\TurboDL"; Filename: "{app}\turbodl-app.exe"; AppUserModelID: "com.turbodl.app"
Name: "{autodesktop}\TurboDL"; Filename: "{app}\turbodl-app.exe"; AppUserModelID: "com.turbodl.app"; Tasks: desktopicon
; over the Electron app, whose uninstaller removed its desktop shortcut: the new one takes its place
Name: "{autodesktop}\TurboDL"; Filename: "{app}\turbodl-app.exe"; AppUserModelID: "com.turbodl.app"; Check: ReplacedElectron

[Run]
; the first start takes over an Electron install's data, points the browsers and the command at this app: it runs
; after a silent install too (to the tray), so the extension can start TurboDL again without a manual first start
Filename: "{app}\turbodl-app.exe"; Description: "Start TurboDL"; Flags: nowait postinstall skipifsilent
Filename: "{app}\turbodl-app.exe"; Parameters: "--hidden"; Flags: nowait runasoriginaluser; Check: WizardSilent

[Code]
const
  // electron-builder's id for appId com.turbodl.app (UUIDv5): its uninstall key and its own key are named after it
  ElectronGuid = 'f67a3020-5c30-52e0-9f65-f2281b3c0783';
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

var
  // set by RemoveElectron once it removed an Electron install
  ElectronRemoved: Boolean;

// [Icons]: the Electron app's desktop shortcut is made again for the new app.
function ReplacedElectron(): Boolean;
begin
  Result := ElectronRemoved;
end;

// Stops the processes named Names (comma separated, without .exe) whose program lies in Dir, and only those: the
// Electron app's TurboDL.exe and the new turbodl.exe share a name. False when PowerShell couldn't run it (blocked
// by policy, say).
function StopProcessesIn(const Dir, Names: String): Boolean;
var
  Quoted, Script: String;
  Code: Integer;
begin
  Quoted := AddBackslash(Dir);
  StringChangeEx(Quoted, '''', '''''', True);
  Script := 'Get-Process -Name ' + Names + ' -ErrorAction SilentlyContinue | ' +
    'Where-Object { $_.Path -and $_.Path.StartsWith(''' + Quoted + ''', [StringComparison]::OrdinalIgnoreCase) } | ' +
    'ForEach-Object { $_ | Stop-Process -Force; $_.WaitForExit(10000) | Out-Null }';
  Log('Stopping ' + Names + ' in ' + Dir);
  Result := Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "' + Script + '"', '', SW_HIDE,
    ewWaitUntilTerminated, Code) and (Code = 0);
  if not Result then
    Log(Format('PowerShell could not stop %s (%d)', [Names, Code]));
end;

// This installation's programs: by path, or, when PowerShell can't run, by name (the app's name, turbodl-app.exe,
// is no other program's; the command's turbodl.exe would also be the Electron app's TurboDL.exe, so it is left).
procedure StopThisApp();
var
  Code: Integer;
begin
  if not StopProcessesIn(ExpandConstant('{app}'), 'turbodl-app,turbodl') then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM turbodl-app.exe /FI "USERNAME eq ' + GetUserNameString() + '"',
      '', SW_HIDE, ewWaitUntilTerminated, Code);
    Log(Format('taskkill turbodl-app.exe: %d', [Code]));
    Sleep(1000);
  end;
end;

// The Electron TurboDL's folder, when one is installed for this user: its InstallLocation, or the folder of its
// uninstaller; only a folder that holds an Electron TurboDL (TurboDL.exe and resources\app.asar), never Own.
function ElectronDirBeside(const Own: String): String;
var
  Location, Uninstall: String;
begin
  Result := '';
  if RegQueryStringValue(HKCU, 'Software\' + ElectronGuid, 'InstallLocation', Location) and (Location <> '') then
    Result := RemoveBackslashUnlessRoot(Location)
  else if RegQueryStringValue(HKCU, UninstallKey + ElectronGuid, 'UninstallString', Uninstall) then
  begin
    // "C:\...\Uninstall TurboDL.exe" /currentuser
    if (Length(Uninstall) > 0) and (Uninstall[1] = '"') then
    begin
      Delete(Uninstall, 1, 1);
      Uninstall := Copy(Uninstall, 1, Pos('"', Uninstall) - 1);
    end;
    Result := ExtractFileDir(Uninstall);
  end;
  if Result = '' then
    exit;
  if CompareText(Result, Own) = 0 then
    Result := ''
  else if not (FileExists(Result + '\TurboDL.exe') and FileExists(Result + '\resources\app.asar')) then
  begin
    Log('Not an Electron TurboDL, left alone: ' + Result);
    Result := '';
  end;
end;

// Runs the Electron app's uninstaller the way electron-builder removes an old version: a copy from the temp folder,
// silent, its data kept, waited for (_?= keeps an NSIS uninstaller from returning at once). Never --delete-app-data.
function RemoveElectron(): String;
var
  Dir, Copied: String;
  Code, Attempt: Integer;
begin
  Result := '';
  Dir := ElectronDirBeside(ExpandConstant('{app}'));
  if Dir = '' then
    exit;
  Log('Removing the Electron TurboDL in ' + Dir);
  if not StopProcessesIn(Dir, 'TurboDL') then
    Log('The old TurboDL may still run: its uninstaller stops it');
  Copied := ExpandConstant('{tmp}\electron-uninstall.exe');
  if not FileCopy(Dir + '\Uninstall TurboDL.exe', Copied, False) then
  begin
    Result := 'Could not copy the old TurboDL''s uninstaller (' + Dir + '\Uninstall TurboDL.exe).';
    exit;
  end;
  Code := -1;
  for Attempt := 1 to 3 do
  begin
    if Exec(Copied, '/S /KEEP_APP_DATA /currentuser _?=' + Dir, '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0) then
      break;
    Log(Format('The old TurboDL''s uninstaller ended with %d (attempt %d)', [Code, Attempt]));
    if not StopProcessesIn(Dir, 'TurboDL') then
      Log('Could not stop the old TurboDL before trying again');
    Sleep(1000);
  end;
  if Code <> 0 then
  begin
    Result := Format('The old TurboDL could not be removed (its uninstaller ended with %d). Close TurboDL and try again.', [Code]);
    exit;
  end;
  // the uninstaller run with _?= leaves itself (and whatever else is left) in the folder
  if not DelTree(Dir, True, True, True) then
    Log('Could not delete what is left of ' + Dir);
  ElectronRemoved := True;
  Log('Removed the Electron TurboDL');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  // an update over this app: its programs hold their files
  StopThisApp();
  Result := RemoveElectron();
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Value: String;
begin
  if CurUninstallStep <> usUninstall then
    exit;
  StopThisApp();
  // "Start TurboDL when the computer starts": only this installation's value
  if RegQueryStringValue(HKCU, RunKey, 'TurboDL', Value) and
    (Pos(Lowercase(AddBackslash(ExpandConstant('{app}'))), Lowercase(Value)) > 0) then
    RegDeleteValue(HKCU, RunKey, 'TurboDL');
end;
