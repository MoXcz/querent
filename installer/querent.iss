; Per-user Windows installer for Querent and querent-cli, built by the release job:
;   iscc -DAppVersion=0.9.1 -DSourceDir=dist -DOutputName=querent-v0.9.1-x86_64-windows-setup installer\querent.iss
; It needs no administrator rights: it installs into %LOCALAPPDATA%\Programs\Querent,
; which the app's own updater can write to, and adds that folder to the user's PATH.

#ifndef AppVersion
  #error Pass -DAppVersion=X.Y.Z
#endif
#ifndef SourceDir
  #define SourceDir "dist"
#endif
#ifndef OutputName
  #define OutputName "querent-setup"
#endif

[Setup]
; Never change AppId: Windows finds earlier installs by it.
AppId={{88B91515-54D5-42F0-A08B-EA6F7A32E21E}
AppName=Querent
AppVersion={#AppVersion}
AppPublisher=Querent
AppPublisherURL=https://github.com/MoXcz/querent
DefaultDirName={autopf}\Querent
DefaultGroupName=Querent
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesEnvironment=yes
LicenseFile={#SourceDir}\LICENSE
OutputDir=.
OutputBaseFilename={#OutputName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\crates\querent\assets\icon\querent.ico
UninstallDisplayIcon={app}\querent.exe
; A running copy would keep the old files; ask to close it first.
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Add querent-cli to PATH, so coding agents can run it"; GroupDescription: "Command line:"

[Files]
Source: "{#SourceDir}\querent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\querent-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\NOTICE.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Querent"; Filename: "{app}\querent.exe"
Name: "{autodesktop}\Querent"; Filename: "{app}\querent.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{code:PathWithApp}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
Filename: "{app}\querent.exe"; Description: "{cm:LaunchProgram,Querent}"; Flags: nowait postinstall skipifsilent

[Code]
function PathEntries(): String;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', Result) then
    Result := '';
end;

{ A folder as PATH comparisons see it: upper case, no trailing backslash. }
function Normalized(Dir: String): String;
begin
  Result := Uppercase(RemoveBackslashUnlessRoot(Trim(Dir)));
end;

{ Where Dir sits among the ';'-separated Entries, or -1. }
function EntryIndex(Entries: TStringList; Dir: String): Integer;
var
  I: Integer;
begin
  Result := -1;
  for I := 0 to Entries.Count - 1 do
    if Normalized(Entries[I]) = Normalized(Dir) then
    begin
      Result := I;
      exit;
    end;
end;

function SplitPath(Path: String): TStringList;
var
  At: Integer;
begin
  Result := TStringList.Create;
  At := Pos(';', Path);
  while At > 0 do
  begin
    Result.Add(Copy(Path, 1, At - 1));
    Delete(Path, 1, At);
    At := Pos(';', Path);
  end;
  Result.Add(Path);
end;

{ The user's PATH entries without blanks, joined by ';'. }
function JoinEntries(Entries: TStringList): String;
var
  I: Integer;
begin
  Result := '';
  for I := 0 to Entries.Count - 1 do
    if Trim(Entries[I]) <> '' then
    begin
      if Result <> '' then
        Result := Result + ';';
      Result := Result + Entries[I];
    end;
end;

function NeedsAddPath(Dir: String): Boolean;
var
  Entries: TStringList;
begin
  Entries := SplitPath(PathEntries());
  try
    Result := EntryIndex(Entries, Dir) < 0;
  finally
    Entries.Free;
  end;
end;

function PathWithApp(Param: String): String;
var
  Entries: TStringList;
begin
  Entries := SplitPath(PathEntries());
  try
    Entries.Add(ExpandConstant('{app}'));
    Result := JoinEntries(Entries);
  finally
    Entries.Free;
  end;
end;

{ Takes the install folder back out of the user's PATH on uninstall. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Entries: TStringList;
  Index: Integer;
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
  Entries := SplitPath(PathEntries());
  try
    Index := EntryIndex(Entries, ExpandConstant('{app}'));
    while Index >= 0 do
    begin
      Entries.Delete(Index);
      Index := EntryIndex(Entries, ExpandConstant('{app}'));
    end;
    if JoinEntries(Entries) = '' then
      RegDeleteValue(HKEY_CURRENT_USER, 'Environment', 'Path')
    else
      RegWriteExpandStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', JoinEntries(Entries));
  finally
    Entries.Free;
  end;
end;
