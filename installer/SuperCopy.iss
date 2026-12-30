; Inno Setup 6 Script for SuperCopy
; Builds a native, self-contained, 64-bit installer for Windows 7 SP1 through Windows 11.

#define MyAppName "SuperCopy"
#ifndef MyAppVersion
  #define MyAppVersion "1.0.39"
#endif
#define MyAppPublisher "SuperCopy Authors"
#define MyAppURL "https://mangotimmy.github.io/supercopy/"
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
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
ChangesAssociations=yes
UninstallDisplayIcon={app}\{#MyAppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "contextmenu"; Description: "Add 'Copy with SuperCopy' to Windows Explorer context menu"; GroupDescription: "Shell Integration:"
Name: "rightdrag"; Description: "Install the Explorer right-drag menu (Shell DLL)"; GroupDescription: "Shell Integration:"; Flags: unchecked
Name: "autostart"; Description: "Launch SuperCopy automatically when Windows starts"; GroupDescription: "Startup:"; Flags: unchecked

[Files]
Source: "..\dist\SuperCopy.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\SuperCopyShell.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace uninsrestartdelete; Tasks: rightdrag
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
; Explorer context menu integration (HKA matches per-user or elevated machine-wide installs)
Root: HKA; Subkey: "Software\Classes\*\shell\SuperCopy"; ValueType: string; ValueData: "Copy with SuperCopy"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\*\shell\SuperCopy"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\*\shell\SuperCopy\command"; ValueType: string; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\SuperCopy"; ValueType: string; ValueData: "Copy with SuperCopy"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\SuperCopy"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\SuperCopy\command"; ValueType: string; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu

Root: HKA; Subkey: "Software\Classes\CLSID\{{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}"; Flags: uninsdeletekey; Tasks: rightdrag
Root: HKA; Subkey: "Software\Classes\CLSID\{{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}\InprocServer32"; ValueType: string; ValueData: "{app}\SuperCopyShell.dll"; Tasks: rightdrag
Root: HKA; Subkey: "Software\Classes\CLSID\{{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}\InprocServer32"; ValueType: string; ValueName: "ThreadingModel"; ValueData: "Apartment"; Tasks: rightdrag
Root: HKA; Subkey: "Software\Classes\Directory\shellex\DragDropHandlers\SuperCopy"; ValueType: string; ValueData: "{{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}"; Flags: uninsdeletekey; Tasks: rightdrag
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "SuperCopy"; ValueData: """{app}\{#MyAppExeName}"" --tray"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--show-tour"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
