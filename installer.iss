; The installer of Magnolia, for Inno Setup 6. CONTRIBUTING.md says how to build it.

#ifndef Exe
  #define Exe "target\release\magnolia.exe"
#endif
#ifndef ClientDll
  #define ClientDll "target\release\magnolia_client.dll"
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
Source: "{#ClientDll}"; DestDir: "{app}"; DestName: "magnolia_client.dll"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Magnolia"; Filename: "{app}\magnolia.exe"
Name: "{autodesktop}\Magnolia"; Filename: "{app}\magnolia.exe"; Tasks: desktopicon

[Run]
; Magnolia updates itself (src/ui/update.rs): it starts again without a question.
Filename: "{app}\magnolia.exe"; Flags: nowait; Check: IsUpdate
Filename: "{app}\magnolia.exe"; Description: "{cm:LaunchProgram,Magnolia}"; Flags: nowait postinstall skipifsilent

[InstallDelete]
; From an earlier update, see MakeWay.
Type: files; Name: "{app}\magnolia_client.dll.*.old"

[UninstallDelete]
Type: files; Name: "{app}\magnolia_client.dll.*.old"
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

{ A League client that is open still has the old DLL in it: it can't be replaced then, only renamed. }
procedure MakeWay;
var
  Dll: String;
  N: Integer;
begin
  Dll := ExpandConstant('{app}\magnolia_client.dll');
  N := 1;
  while FileExists(Dll) and not DeleteFile(Dll) and (N < 100) do
  begin
    RenameFile(Dll, Dll + '.' + IntToStr(N) + '.old');
    N := N + 1;
  end;
end;

procedure CurStepChanged(Step: TSetupStep);
begin
  if Step = ssInstall then
    MakeWay;
end;

{ While mods are in the game, only Magnolia can put the stock files back. }
function InitializeUninstall: Boolean;
var
  Debugger: String;
  Code: Integer;
begin
  Result := not FileExists(ExpandConstant('{%LOCALAPPDATA|{localappdata}}\Magnolia\active_state.json'))
    and not FileExists(ExpandConstant('{app}\.state\active_state.json'));
  if not Result then
  begin
    SuppressibleMsgBox('Your mods are still in the game. Open Magnolia, click "Patcher ON" if it says so, close it, '
      + 'then uninstall.', mbError, MB_OK, IDOK);
    Exit;
  end;
  { After a power cut magnolia_client.dll can still be registered for the League client, which would not start
    without it. }
  if RegQueryStringValue(
    HKLM64,
    'SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\LeagueClientUx.exe',
    'Debugger',
    Debugger
  ) then
  begin
    if (Pos('magnolia_client.dll', Lowercase(Debugger)) > 0)
      and (Pos('_bootstrapentry', Lowercase(Debugger)) > 0) then
    begin
      ShellExec('runas', ExpandConstant('{app}\magnolia.exe'), '--client-hook-disable', '', SW_HIDE, ewWaitUntilTerminated, Code);
      if RegQueryStringValue(
        HKLM64,
        'SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\LeagueClientUx.exe',
        'Debugger',
        Debugger
      ) and (Pos('magnolia_client.dll', Lowercase(Debugger)) > 0) then
      begin
        SuppressibleMsgBox('Magnolia is still registered for the League client, which would not start without it. '
          + 'Uninstall again, and allow the change when Windows asks.', mbError, MB_OK, IDOK);
        Result := False;
        Exit;
      end;
    end;
  end;
end;
