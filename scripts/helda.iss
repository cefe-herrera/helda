; Windows installer for Helda (Inno Setup 6): `just installer` builds
; target\installer\helda-setup-<version>.exe from the release build.
; Per user, no administrator: the app goes where `just install` puts it, so
; either one upgrades the other. Never near Herdr's own install or data.
; herdr-core (Apache-2.0) is an optional component: it goes in {app}\core,
; which Helda prefers to any other core. CoreDir is where its files are taken
; from (default: the core installed on the machine that builds this).

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Root
  #define Root ".."
#endif
#ifndef CoreDir
  #define CoreDir GetEnv("LOCALAPPDATA") + "\Programs\herdr-core"
#endif
#if !FileExists(CoreDir + "\herdr-core.exe")
  #error herdr-core.exe is not in CoreDir: pass /DCoreDir=<folder with herdr-core.exe, hc.exe, conpty and THIRD-PARTY-NOTICES>
#endif

[Setup]
AppId={{6F1C2B7E-4D3A-4E8B-9C51-3A7F0D2E8B64}
AppName=Helda
AppVersion={#AppVersion}
AppVerName=Helda {#AppVersion}
AppPublisher=Helda
VersionInfoVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\helda
DisableDirPage=auto
DefaultGroupName=Helda
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#Root}\target\installer
OutputBaseFilename=helda-setup-{#AppVersion}
SetupIconFile={#Root}\assets\icons\helda.ico
UninstallDisplayIcon={app}\helda.exe
UninstallDisplayName=Helda
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Helda must be closed to replace it; setup offers to close it.
CloseApplications=yes
RestartApplications=no
ChangesEnvironment=yes

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
es.PathTask=Agregar helda al PATH (para usar "helda" en la terminal)
en.PathTask=Add helda to PATH (to run "helda" from a terminal)
es.Extra=Opciones:
en.Extra=Options:
es.FullType=Helda con su propio herdr-core
en.FullType=Helda with its own herdr-core
es.AppType=Solo Helda (usa el herdr-core que ya esté instalado)
en.AppType=Helda only (uses the herdr-core already installed)
es.CustomType=Personalizada
en.CustomType=Custom
es.CoreComponent=herdr-core, el motor de terminales (solo para Helda, aparte del de Herdr)
en.CoreComponent=herdr-core, the terminal engine (Helda's own, apart from Herdr's)

[Types]
Name: "full"; Description: "{cm:FullType}"
Name: "app"; Description: "{cm:AppType}"
Name: "custom"; Description: "{cm:CustomType}"; Flags: iscustom

[Components]
Name: "app"; Description: "Helda"; Types: full app custom; Flags: fixed
Name: "core"; Description: "{cm:CoreComponent}"; Types: full

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "path"; Description: "{cm:PathTask}"; GroupDescription: "{cm:Extra}"

[Files]
Source: "{#Root}\target\release\helda.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\assets\icons\herdr-ui-icon-clean.svg"; DestDir: "{app}"; DestName: "helda.svg"; Flags: ignoreversion
Source: "{#CoreDir}\herdr-core.exe"; DestDir: "{app}\core"; Components: core; Flags: ignoreversion
Source: "{#CoreDir}\hc.exe"; DestDir: "{app}\core"; Components: core; Flags: ignoreversion
Source: "{#CoreDir}\conpty\*"; DestDir: "{app}\core\conpty"; Components: core; Flags: ignoreversion recursesubdirs
Source: "{#CoreDir}\THIRD-PARTY-NOTICES\*"; DestDir: "{app}\core\THIRD-PARTY-NOTICES"; Components: core; Flags: ignoreversion recursesubdirs

[InstallDelete]
; Without the core component, a core from an earlier install goes.
Type: filesandordirs; Name: "{app}\core"; Components: not core

[Icons]
Name: "{userprograms}\Helda"; Filename: "{app}\helda.exe"; WorkingDir: "{%USERPROFILE}"; Comment: "Terminals and coding agents that keep running"
Name: "{userdesktop}\Helda"; Filename: "{app}\helda.exe"; WorkingDir: "{%USERPROFILE}"; Tasks: desktopicon

[Run]
Filename: "{app}\helda.exe"; Description: "{cm:LaunchProgram,Helda}"; WorkingDir: "{%USERPROFILE}"; Flags: nowait postinstall skipifsilent

[Code]
const
  EnvKey = 'Environment';

function SameDir(A, B: String): Boolean;
begin
  Result := CompareText(RemoveBackslashUnlessRoot(Trim(A)), RemoveBackslashUnlessRoot(Trim(B))) = 0;
end;

{ The user's PATH without the given folder (other entries kept as written). }
function PathWithout(Path, Dir: String): String;
var
  Rest, Item: String;
  P: Integer;
begin
  Result := '';
  Rest := Path;
  while Rest <> '' do
  begin
    P := Pos(';', Rest);
    if P = 0 then
    begin
      Item := Rest;
      Rest := '';
    end else
    begin
      Item := Copy(Rest, 1, P - 1);
      Delete(Rest, 1, P);
    end;
    if (Trim(Item) <> '') and not SameDir(Item, Dir) then
    begin
      if Result <> '' then
        Result := Result + ';';
      Result := Result + Item;
    end;
  end;
end;

function PathHas(Path, Dir: String): Boolean;
begin
  Result := PathWithout(Path, Dir) <> PathWithout(Path, '');
end;

procedure AddToPath(Dir: String);
var
  Path: String;
begin
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', Path) then
    Path := '';
  if PathHas(Path, Dir) then
    Exit;
  if (Path <> '') and (Copy(Path, Length(Path), 1) <> ';') then
    Path := Path + ';';
  { REG_EXPAND_SZ keeps %VARIABLES% other entries use. }
  RegWriteExpandStringValue(HKCU, EnvKey, 'Path', Path + Dir);
end;

procedure RemoveFromPath(Dir: String);
var
  Path: String;
begin
  if RegQueryStringValue(HKCU, EnvKey, 'Path', Path) and PathHas(Path, Dir) then
    RegWriteExpandStringValue(HKCU, EnvKey, 'Path', PathWithout(Path, Dir));
end;

{ Stops Helda's core session when the app's own core runs it, so its files
  can be replaced; `server stop` parks kept terminals and the next start
  resumes them. A core from anywhere else is left alone. }
procedure StopOwnCore(App: String);
var
  Code: Integer;
  Script: String;
begin
  if not FileExists(App + '\core\hc.exe') then
    Exit;
  Script := '$d = ''' + App + '\core\''; ' +
    'if (Get-Process herdr-core, hc -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith($d, [StringComparison]::OrdinalIgnoreCase) }) { ' +
    '$env:HC_SESSION = ''helda''; & ($d + ''hc.exe'') server stop | Out-Null }';
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'), '-NoProfile -ExecutionPolicy Bypass -Command "' + Script + '"', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopOwnCore(ExpandConstant('{app}'));
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('path') then
    AddToPath(ExpandConstant('{app}'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  { Settings, layouts and mods in ~/.config/helda stay: they are the user's. }
  if CurUninstallStep = usUninstall then
    StopOwnCore(ExpandConstant('{app}'));
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}'));
end;
