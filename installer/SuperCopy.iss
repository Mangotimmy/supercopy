; Inno Setup 6 Script for SuperCopy
; Builds a native, self-contained, 64-bit installer for Windows 7 SP1 through Windows 11.

#define MyAppName "SuperCopy"
#define MyAppVersion "1.0.30"
#define MyAppPublisher "SuperCopy Authors"
#define MyAppURL "https://github.com/supercopy/supercopy"
#define MyAppExeName "SuperCopy.exe"

[Setup]
AppId={{D37E84B1-6782-4C10-9E11-37E74389BA12}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=SuperCopy-Setup-{#MyAppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\{#MyAppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "contextmenu"; Description: "Add 'Copy with SuperCopy' to Windows Explorer context menu"; GroupDescription: "Shell Integration:"

[Files]
Source: "..\dist\SuperCopy.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: isreadme ignoreversion

[InstallDelete]
; Clean up any stale or duplicate shortcuts from previous per-user / per-machine / OneDrive installs
Type: files; Name: "{userdesktop}\SuperCopy*.lnk"
Type: files; Name: "{commondesktop}\SuperCopy*.lnk"
Type: files; Name: "{userprograms}\SuperCopy*.lnk"
Type: files; Name: "{commonprograms}\SuperCopy*.lnk"

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; AppUserModelID: "SuperCopy.Desktop"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon; AppUserModelID: "SuperCopy.Desktop"

[Registry]
; Explorer context menu integration
Root: HKCU; Subkey: "Software\Classes\*\shell\SuperCopy"; ValueType: string; ValueData: "Copy with SuperCopy"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKCU; Subkey: "Software\Classes\*\shell\SuperCopy"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"""; Tasks: contextmenu
Root: HKCU; Subkey: "Software\Classes\*\shell\SuperCopy\command"; ValueType: string; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SuperCopy"; ValueType: string; ValueData: "Copy with SuperCopy"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SuperCopy"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"""; Tasks: contextmenu
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SuperCopy\command"; ValueType: string; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu

[Run]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--show-tour"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
