; Inno Setup script for the my-pdf-utils Windows installer.
;
; Built by packaging/windows/build-windows.ps1 with:
;   MPDFU_VERSION, MPDFU_STAGE (staged app tree), MPDFU_DIST (output dir)
; Everything is bundled: OCR helper and English data, printer scripts, offline
; docs, licenses, notices and SBOM. The installer performs no downloads and the
; product has no auto-updater.

#define MyVersion GetEnv("MPDFU_VERSION")
#define MyStage GetEnv("MPDFU_STAGE")
#define MyDist GetEnv("MPDFU_DIST")

[Setup]
AppId={{6C1F5A54-9B57-4C64-8F0E-3D2A7B9E4C11}
AppName=my-pdf-utils
AppVersion={#MyVersion}
AppVerName=my-pdf-utils {#MyVersion}
AppPublisher=my-pdf-utils contributors
AppPublisherURL=https://github.com/usmananwar/my-pdf-utils
AppSupportURL=https://github.com/usmananwar/my-pdf-utils/issues
AppUpdatesURL=https://github.com/usmananwar/my-pdf-utils/releases
DefaultDirName={autopf}\my-pdf-utils
DefaultGroupName=my-pdf-utils
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#MyDist}
OutputBaseFilename=my-pdf-utils-{#MyVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes
UninstallDisplayName=my-pdf-utils {#MyVersion}
UninstallDisplayIcon={app}\bin\my-pdf-utils.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "{#MyStage}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\my-pdf-utils"; Filename: "{app}\bin\my-pdf-utils.exe"
Name: "{group}\Offline documentation"; Filename: "{app}\docs"
Name: "{group}\Uninstall my-pdf-utils"; Filename: "{uninstallexe}"
Name: "{autodesktop}\my-pdf-utils"; Filename: "{app}\bin\my-pdf-utils.exe"; Tasks: desktopicon

[Registry]
; Put the bundled OCR helper on PATH so the CLI and GUI find it without any
; per-user configuration. Removed again on uninstall (see [Code]).
Root: HKLM; Subkey: "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}\ocr"; Check: NeedsAddPath('{app}\ocr'); Flags: preservestringtype

[Run]
Filename: "{app}\bin\my-pdf-utils.exe"; Description: "Launch my-pdf-utils"; Flags: nowait postinstall skipifsilent

[Code]
const
  EnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  MPDFU_WM_SETTINGCHANGE = $001A;
  MPDFU_SMTO_ABORTIFHUNG = $0002;
  MPDFU_HWND_BROADCAST = $FFFF;

function SendMessageTimeout(hWnd: Longint; Msg: Longint; wParam: Longint;
  lParam: Longint; fuFlags: Longint; uTimeout: Longint;
  var lpdwResult: Longint): Longint;
  external 'SendMessageTimeoutA@user32.dll stdcall';

function NeedsAddPath(Param: string): Boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_LOCAL_MACHINE, EnvironmentKey, 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Param) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;

procedure BroadcastEnvironmentChange();
var
  ResultCode: Longint;
begin
  SendMessageTimeout(MPDFU_HWND_BROADCAST, MPDFU_WM_SETTINGCHANGE, 0, 0,
    MPDFU_SMTO_ABORTIFHUNG, 5000, ResultCode);
end;

procedure RemoveFromPath(Param: string);
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_LOCAL_MACHINE, EnvironmentKey, 'Path', OrigPath) then
    exit;
  StringChangeEx(OrigPath, ';' + Param, '', True);
  StringChangeEx(OrigPath, Param + ';', '', True);
  if OrigPath = Param then
    OrigPath := '';
  RegWriteExpandStringValue(HKEY_LOCAL_MACHINE, EnvironmentKey, 'Path', OrigPath);
  BroadcastEnvironmentChange();
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}\ocr'));
end;
