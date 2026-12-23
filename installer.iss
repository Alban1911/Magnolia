; The installer of Magnolia, for Inno Setup 6. CONTRIBUTING.md says how to build it.

#ifndef Exe
  #define Exe "target\release\magnolia.exe"
#endif
#define Version GetStringFileInfo(Exe, "ProductVersion")
#define Url "https://github.com/Alban1911/Magnolia"

[Setup]
AppId={{FB46FD51-A9EA-4FD2-95FA-70ABF5FC3476}
AppName=Magnolia
AppVersion={#Version}
AppPublisher=Magnolia contributors
AppPublisherURL={#Url}
AppSupportURL={#Url}/issues
AppUpdatesURL={#Url}/releases
VersionInfoVersion={#Version}
; For the current user only: the window keeps its browser data beside the exe, which Program Files forbids.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Magnolia
DisableProgramGroupPage=yes
MinVersion=10.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Held by a running Magnolia (src/single_instance.rs): it must be closed first.
AppMutex=Global\MagnoliaModManager
SetupIconFile=assets\magnolia.ico
UninstallDisplayName=Magnolia
UninstallDisplayIcon={app}\magnolia.exe
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir=target\installer
OutputBaseFilename=Magnolia_Setup_{#Version}
; Signs the setup and the uninstaller: ISCC /DSign "/Ssign=<signing command> $f" installer.iss
#ifdef Sign
SignTool=sign
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "magnolia.exe"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Magnolia"; Filename: "{app}\magnolia.exe"
Name: "{autodesktop}\Magnolia"; Filename: "{app}\magnolia.exe"; Tasks: desktopicon

[Run]
; Magnolia updates itself (src/ui/update.rs): it starts again without a question.
Filename: "{app}\magnolia.exe"; Flags: nowait; Check: IsUpdate
Filename: "{app}\magnolia.exe"; Description: "{cm:LaunchProgram,Magnolia}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; The browser data of the window. The library and the settings in %LOCALAPPDATA%\Magnolia are kept.
Type: filesandordirs; Name: "{app}\magnolia.exe.WebView2"

[Code]
const
  WebView2 = 'Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function HasWebView2: Boolean;
var
  Version: String;
begin
  Result := (RegQueryStringValue(HKLM32, 'SOFTWARE\' + WebView2, 'pv', Version)
    or RegQueryStringValue(HKCU, 'Software\' + WebView2, 'pv', Version))
    and (Version <> '') and (Version <> '0.0.0.0');
end;

function IsUpdate: Boolean;
begin
  Result := ExpandConstant('{param:UPDATE|0}') = '1';
end;

function InitializeSetup: Boolean;
var
  Code, Waited: Integer;
begin
  Result := True;
  { The Magnolia that started this setup is just closing. }
  Waited := 0;
  while IsUpdate and (Waited < 30000) and CheckForMutexes('Global\MagnoliaModManager') do
  begin
    Sleep(100);
    Waited := Waited + 100;
  end;
  if not HasWebView2 then
    if SuppressibleMsgBox('Magnolia needs the Microsoft Edge WebView2 Runtime, which is missing on this PC.'
      + #13#10#13#10 + 'Open its download page?', mbConfirmation, MB_YESNO, IDNO) = IDYES then
      ShellExec('open', 'https://go.microsoft.com/fwlink/p/?LinkId=2124703', '', '', SW_SHOWNORMAL, ewNoWait, Code);
end;

{ While mods are in the game, only Magnolia can put the stock files back. }
function InitializeUninstall: Boolean;
begin
  Result := not FileExists(ExpandConstant('{%LOCALAPPDATA|{localappdata}}\Magnolia\active_state.json'))
    and not FileExists(ExpandConstant('{app}\.state\active_state.json'));
  if not Result then
    SuppressibleMsgBox('Your mods are still in the game. Open Magnolia, click "Patcher ON" if it says so, close it, '
      + 'then uninstall.', mbError, MB_OK, IDOK);
end;
