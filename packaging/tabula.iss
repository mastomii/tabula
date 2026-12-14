; Windows installer for Tabula, built with Inno Setup 6 (https://jrsoftware.org/isinfo.php).
; Normally run through packaging\package.ps1, which passes the version and paths:
;   ISCC.exe /DAppVersion=0.1.0 /DExe=..\target\release\tabula.exe /DOutDir=..\dist packaging\tabula.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Exe
  #define Exe "..\target\release\tabula.exe"
#endif
#ifndef OutDir
  #define OutDir "..\dist"
#endif

[Setup]
; Never change AppId: Windows uses it to recognise upgrades of the same app.
AppId={{1FD7493A-E86F-4994-9A1D-59F33597DECE}
AppName=Tabula
AppVersion={#AppVersion}
AppVerName=Tabula {#AppVersion}
AppPublisher=mastomii
AppPublisherURL=https://github.com/mastomii/tabula
AppSupportURL=https://github.com/mastomii/tabula/issues
AppUpdatesURL=https://github.com/mastomii/tabula/releases
DefaultDirName={autopf}\Tabula
DefaultGroupName=Tabula
DisableProgramGroupPage=yes
; Per-user by default (no admin prompt); the user may choose an all-users install instead.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile=..\LICENSE
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\tabula.exe
UninstallDisplayName=Tabula
OutputDir={#OutDir}
OutputBaseFilename=tabula-{#AppVersion}-setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked
Name: "assoc"; Description: "Open SQLite and DuckDB files (.sqlite, .sqlite3, .duckdb) with Tabula"; GroupDescription: "File types:"

[Files]
Source: "{#Exe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\assets\fonts\LICENSES.txt"; DestDir: "{app}"; DestName: "FONT-LICENSES.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Tabula"; Filename: "{app}\tabula.exe"
Name: "{autodesktop}\Tabula"; Filename: "{app}\tabula.exe"; Tasks: desktopicon

[Registry]
; File associations, written to HKCU or HKLM to match the install mode.
Root: HKA; Subkey: "Software\Classes\Tabula.Database"; ValueType: string; ValueData: "Database file"; Flags: uninsdeletekey; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\Tabula.Database\DefaultIcon"; ValueType: string; ValueData: "{app}\tabula.exe,0"; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\Tabula.Database\shell\open\command"; ValueType: string; ValueData: """{app}\tabula.exe"" ""%1"""; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\.sqlite\OpenWithProgids"; ValueType: string; ValueName: "Tabula.Database"; ValueData: ""; Flags: uninsdeletevalue; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\.sqlite3\OpenWithProgids"; ValueType: string; ValueName: "Tabula.Database"; ValueData: ""; Flags: uninsdeletevalue; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\.duckdb\OpenWithProgids"; ValueType: string; ValueName: "Tabula.Database"; ValueData: ""; Flags: uninsdeletevalue; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\Applications\tabula.exe\SupportedTypes"; ValueType: string; ValueName: ".sqlite"; ValueData: ""; Flags: uninsdeletekey; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\Applications\tabula.exe\SupportedTypes"; ValueType: string; ValueName: ".sqlite3"; ValueData: ""; Tasks: assoc
Root: HKA; Subkey: "Software\Classes\Applications\tabula.exe\SupportedTypes"; ValueType: string; ValueName: ".duckdb"; ValueData: ""; Tasks: assoc

[Run]
Filename: "{app}\tabula.exe"; Description: "Launch Tabula"; Flags: nowait postinstall skipifsilent
