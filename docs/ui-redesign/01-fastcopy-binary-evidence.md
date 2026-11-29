# 01 — FastCopy 5.12.0 binary evidence (UI archaeology)

Status: evidence dossier for the SuperCopy UI redesign. Scope is the shipped Windows UI only.
The copy engine, license logic, updater and Defender logic were not reversed or modified.
Every table below is generated from the binary resources or from Ghidra 12.1.4 output; the
generator and commands are listed in section 12 and in docs/ui-redesign/tools/.

Reference binary: C:\Users\Atszl\Desktop\supercopy\FastCopy\FastCopy.exe
Resource language used for "EN": 1033. Japanese (1041) and Simplified Chinese (2052) resources
exist for most dialogs and strings; only EN is tabulated here. The resource IDs are language-neutral.

## 1. PE identity and toolchain

| Property | Value | Evidence |
|---|---|---|
| File | FastCopy.exe | FastCopy/FastCopy.exe |
| Product version | 5.12.0 | readme_eng.txt:2; RT_VERSION 16/1 |
| Size | 1,275,192 bytes | PE file size |
| SHA-256 | EAD35F350F8DA6F43BC1D93F8CF72D5D1D0BBA47D2120087101FFDEAF21659D4 | Get-FileHash |
| MD5 (Ghidra) | 78F165F5119FF8928D0104DD272986A2 | fc_ghidra_confirm.txt:1 |
| Machine | 0x8664 (x64) | PE FILE_HEADER.Machine |
| Subsystem | 2 (Windows GUI) | PE OptionalHeader.Subsystem |
| Image base / entry | 0x140000000 / 0x9C0D0 (in .text) | PE headers |
| Link timestamp | 1787030983 = 2026-08-18 05:29:43 UTC | PE FILE_HEADER.TimeDateStamp |
| Checksum | 0x0013CBFD | PE OptionalHeader.CheckSum |
| DllCharacteristics | 0xC160 (DYNAMIC_BASE, HIGH_ENTROPY_VA, NX_COMPAT, GUARD_CF, TERMINAL_SERVER_AWARE) | PE OptionalHeader |
| Authenticode | present, 15,672-byte PKCS#7 in the overlay; security directory RVA 0x133800, size 0x3D38 | PE security directory; first bytes 30 82 ... 06 09 2A 86 48 86 F7 0D 01 07 02 |
| Overlay beyond sections | 15,672 bytes, entirely the certificate | .reloc raw end vs file size |

### 1.1 Sections and packing check

| Section | Virtual address | Virtual size | Raw size | Entropy |
|---|---:|---:|---:|---:|
| .text | 0x1000 | 800,220 | 800,256 | 6.513 |
| .rdata | 0xC5000 | 242,236 | 242,688 | 5.539 |
| .data | 0x101000 | 383,428 | 14,848 | 6.419 |
| .pdata | 0x15F000 | 34,296 | 34,304 | 6.015 |
| .didat | 0x168000 | 2,208 | 2,560 | 3.321 |
| .fptable | 0x169000 | 256 | 512 | 0.000 |
| .rsrc | 0x16A000 | 152,992 | 153,088 | 5.065 |
| .reloc | 0x190000 | 9,920 | 10,240 | 5.415 |

Not packed. Standard section names and layout, entry point inside .text, complete import and
resource directories, entropy in the normal 5.0-6.6 range for compiler output, and the overlay is
a structured Authenticode certificate rather than compressed data. No packer stub or unusual
section flags were found.

### 1.2 Imports

Direct imports (3 DLLs, 209 symbols): KERNEL32.dll 197, OLEAUT32.dll 9, VERSION.dll 3.

Delay imports (18 DLLs, 258 symbols): USER32.dll 130, GDI32.dll 18, COMDLG32.dll 3,
ADVAPI32.dll 31, SHELL32.dll 17, ole32.dll 9, bcrypt.dll 8, WINMM.dll 1, MPR.dll 1,
MSIMG32.dll 1, IPHLPAPI.DLL 3, WININET.dll 10, dbghelp.dll 5, WINTRUST.dll 1,
gdiplus.dll 16, CRYPT32.dll 1, SHLWAPI.dll 2, COMCTL32.dll 1.

Consequences for the redesign:
- FastCopy's UI is classic Win32/GDI. It imports USER32/GDI32/COMCTL32/GDI+/SHELL32/SHLWAPI and
  MSIMG32 (one GradientFill import), but no Direct2D/DirectWrite. SuperCopy keeps Direct2D 1.0 and
  DirectWrite; FastCopy is the information-architecture reference, not a rendering reference.
- MSIMG32 is delay-loaded; the traced gradient helper is FUN_140058B80, and two small wrappers at
  0x140058CA0/0x140059BB0 reference the same import. SuperCopy must not add an msimg32 or GDI+
  dependency; the equivalent is an ID2D1LinearGradientBrush.
- COMCTL32 is delay-loaded and only one symbol is imported; FastCopy does not use a modern control
  stack either. Any Fluent-like visual work has to be drawn by SuperCopy itself.

### 1.3 Toolchain and reproducibility

- pefile 2024.8.26 on Python 3.14.6 (resource walk, imports, sections, entropy, dialog/menu/string parsing).
- hh.exe (Windows HTML Help) to decompile FastCopy.chm into a temp directory.
- Ghidra 12.1.4 PUBLIC (C:\ghidra_12.1.4_PUBLIC), analyzeHeadless.bat, project
  C:\Users\Atszl\AppData\Local\Temp\ghidra_fc\fcproj, script Confirm.java.
- dumpbin was not on PATH; pefile produced the same PE facts and is scriptable. Ghidra supplies the
  runtime/UI behavior; static resources supply the exact IA and geometry.

## 2. Resource inventory (file offsets)

| Type | IDs (EN unless noted) | Notes |
|---|---|---|
| RT_MENU (4) | 9500 (lang 1033 offset 0x12B208, 1,340 B; 1041 offset 0x118C50) | Only menu template in the binary. |
| RT_DIALOG (5) | 511, 512, 513, 601-614, 2331, 2332, 2333, 2360, 2361, 2370, 2373, 2376, 2379, 2380, 2381, 2383, 2384 | 30 dialog resources across EN/JA/ZH. |
| RT_STRING (6) | blocks 1-13, 44, 45, 70-73, 76 | 167 non-empty EN strings tabulated in section 7. |
| RT_ICON / GROUP_ICON | icons 1, 3/1-3/27; group 1/28 | App and dialog icons. |
| Custom | GIF/900 | Custom GIF resource; its runtime use was not traced. |
| RT_ACCELERATOR (9) | 20000 | Keyboard accelerators. |
| RT_VERSION (16) | 1 | Version resource. |
| RT_MANIFEST (24) | 1 | Common Controls v6 + DPI awareness. |

Main dialog/resource offsets used below:

| Resource | Lang | File offset | Size |
|---|---:|---:|---:|
| Menu 9500 | 1033 | 0x12B208 | 1,340 |
| Dialog 2331 (main window) | 1033 | 0x1242C8 | 2,124 |
| Dialog 2333 (Main Settings shell) | 1033 | 0x1241C8 | 252 |
| Dialog 512 (Filter Editor) | 1033 | 0x124048 | 378 |
| Dialog 2332 (New Directory) | 1033 | 0x124B18 | 216 |
| Dialog 2361 (Execute Copy) | 1033 | 0x124E58 | 406 |
| Dialog 2373 (Delete All) | 1033 | 0x124FF0 | 332 |
| Dialog 2376 (Job Register) | 1033 | 0x125140 | 816 |
| Dialog 2380 (Post-Process) | 1033 | 0x125538 | 2,710 |
| Dialog 2370 (About) | 1033 | 0x124BF0 | 340 |
| Dialog 2379 (message box) | 1033 | 0x125470 | 196 |
| Dialog 2360 (Error Occurred) | 1033 | 0x124D48 | 272 |
| Pages 601-614 | 1033 | 0x125FD0 ... 0x129C38 | 246-1,750 each |
| String blocks | 1033 | 0x12E4E8 ... 0x130CA8 | see section 7 |

## 3. Menu 9500 (EN 1033, offset 0x12B208, 1,340 bytes)

The menu is a standard RT_MENU template with four top-level popups. States are the
GetMenuState values observed through LoadMenuW/GetMenuStringW; 0x803 is a separator,
0x4000 marks a help item, and the popup state bits are not relevant to IA.

| depth | node | command ID | state | text |
|---:|---|---:|---|---|
| 0 | POPUP | -- | `0xd10` | &File |
| 1 | ITEM | `0x7565` (30053) | `0x0` | Launch &New FastCopy |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x754B` (30027) | `0x0` | &Open Log |
| 1 | ITEM | `0x754F` (30031) | `0x0` | Open &LastFileLog |
| 1 | POPUP | -- | `0x110` | FileLog History |
| 2 | ITEM | `0x2328` (9000) | `0x0` | (none) |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x7539` (30009) | `0x0` | Open &FastCopy Dir |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x7547` (30023) | `0x0` | Save as Init &Pos |
| 1 | ITEM | `0x7548` (30024) | `0x0` | Save as Init &Size |
| 1 | ITEM | `0x7559` (30041) | `0x0` | Always &Top Most |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x7533` (30003) | `0x0` | &Close |
| 0 | POPUP | -- | `0x410` | &JobMng |
| 1 | ITEM | `0x753D` (30013) | `0x0` | Add/Modify/Del &Job... |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x7554` (30036) | `0x0` | Open Windows TaskScheduler |
| 0 | POPUP | -- | `0xb10` | &Option |
| 1 | ITEM | `0x7534` (30004) | `0x0` | &Main Settings |
| 1 | POPUP | -- | `0x210` | &Post-Process |
| 2 | SEP | `0x0` (0) | `0x803` |  |
| 2 | ITEM | `0x754A` (30026) | `0x0` | &Add/Modify/Del... |
| 1 | POPUP | -- | `0x210` | Font Se&ttings |
| 2 | ITEM | `0x7550` (30032) | `0x0` | &Change Main Font |
| 2 | ITEM | `0x7551` (30033) | `0x0` | &Reset Main Font |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | POPUP | -- | `0x310` | HDD mode |
| 2 | ITEM | `0x7540` (30016) | `0x0` | &Auto HDD mode |
| 2 | ITEM | `0x7541` (30017) | `0x0` | &Same HDD mode |
| 2 | ITEM | `0x7542` (30018) | `0x0` | &Diff HDD mode |
| 1 | ITEM | `0x7568` (30056) | `0x0` | Exclusion MS Defender (Elevate) |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x754C` (30028) | `0x0` | Show Extended &Filter |
| 1 | ITEM | `0x7546` (30022) | `0x0` | S&wap Source<->DestDir |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x7538` (30008) | `0x0` | &License Manager |
| 0 | POPUP | -- | `0x910` | &Help |
| 1 | ITEM | `0x7536` (30006) | `0x4000` | &Help |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x755C` (30044) | `0x0` | &Check Update |
| 1 | ITEM | `0x753A` (30010) | `0x0` | &Latest Version |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x753B` (30011) | `0x0` | &Support Forum |
| 1 | ITEM | `0x753C` (30012) | `0x0` | &Opinions/impressions |
| 1 | SEP | `0x0` (0) | `0x803` |  |
| 1 | ITEM | `0x7537` (30007) | `0x0` | &About FastCopy |


Important: command 0x7545 (&Elevate) is not in the static template. FUN_14004C160 inserts it at
menu position 4 with InsertMenuW(hMenu,4,0x4400,0x7545,lpNewItem) only when the process is not
already elevated; FUN_140046070 / FUN_140044C80 then call EnableMenuItem(hMenu,0x7545,3) when
IsUserAnAdmin() is false and enable it with 0 otherwise. This is a runtime permission command, not
part of the File menu tree stored in the resource.

FileLog History is a popup whose initial child is command 9000 with the text "(none)"; the runtime
fills that submenu from the file-log directory (population code was not traced). Post-Process starts with a separator and then
command 0x754A (Add/Modify/Del...). Font Settings has Change Main Font 0x7550 and Reset Main Font
0x7551. HDD mode has Auto 0x7540, Same 0x7541, Diff 0x7542.

![FastCopy Help menu](evidence/fastcopy_help_menu.png)

![FastCopy Option menu](evidence/fastcopy_option_menu.png)

## 4. Main window: dialog 2331

### 4.1 Header

DIALOG 2331, lang 1033, file offset 0x1242C8, 2,124 B. Template version 1 (DIALOGEX),
helpID 0, exStyle 0x00000010 (WS_EX_ACCEPTFILES), style 0x88CF0040, rect 0,0,231,319 DLU,
menu ordinal 9500, no explicit window class (default dialog class), title "FastCopy", title font
MS Shell Dlg 2, 8 pt, weight 400, charset 0, 45 controls.

Style bits: WS_POPUP (0x80000000), the template's 0x08000000 bit (WS_DISABLED at template time),
WS_CAPTION (0x00C00000), WS_SYSMENU (0x00080000), WS_THICKFRAME (0x00040000),
WS_MINIMIZEBOX/WS_MAXIMIZEBOX (0x00030000) and DS_SETFONT (0x00000040). The runtime frame is
therefore a resizable top-level dialog with the 9500 menu bar; WS_EX_ACCEPTFILES makes the whole
window a drop target. Treat the 0x08000000 bit as creation-time only and do not copy the disabled
state into the redesign.

The 231 x 319 DLU client is extremely dense: 45 controls in about 231 x 305 usable DLU.
Use MapDialogRect with the stated 8-pt MS Shell Dlg 2 font and the target DPI for exact pixels;
do not infer pixel geometry from a screenshot. The window is resizable and FastCopy saves the
initial position/size through File > Save as Init Pos/Size (0x7547/0x7548).

### 4.2 Full control table

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 189,149,37,14 | `0x50010001` | `0x0` | Execute |
| 3000 | BUTTON | 4,3,33,14 | `0x50010000` | `0x0` | Source |
| 3046 | EDIT | 40,4,185,20 | `0x50a310c4` | `0x0` | -- |
| 3388 | BUTTON | 12,18,13,9 | `0x50010040` | `0x0` | -- |
| 3387 | BUTTON | 27,18,9,9 | `0x50010040` | `0x0` | -- |
| 3001 | BUTTON | 4,29,33,14 | `0x50010000` | `0x0` | DestDir |
| 3003 | COMBOBOX | 40,29,185,156 | `0x50210142` | `0x0` | -- |
| 3446 | BUTTON | 147,47,82,16 | `0x50010000` | `0x0` | Command |
| 3103 | msctls_trackbar32 | 186,79,45,16 | `0x50010025` | `0x0` | -- |
| 3012 | BUTTON | 155,100,40,10 | `0x50010003` | `0x0` | NonStop |
| 3079 | BUTTON | 155,113,61,10 | `0x50010003` | `0x0` | Verify |
| 3063 | BUTTON | 155,125,40,10 | `0x50010003` | `0x0` | Estimate |
| 3074 | BUTTON | 5,135,138,13 | `0x40010000` | `0x0` | Start at once (Now, waiting) |
| 3072 | BUTTON | 55,153,49,10 | `0x50010003` | `0x0` | AltStream |
| 3068 | BUTTON | 196,171,29,10 | `0x50030c03` | `0x0` | Filter |
| 3065 | COMBOBOX | 33,167,147,78 | `0x58210142` | `0x0` | -- |
| 3450 | BUTTON | 182,167,11,13 | `0x50010000` | `0x0` | ... |
| 3067 | COMBOBOX | 33,182,147,78 | `0x58210142` | `0x0` | -- |
| 3451 | BUTTON | 182,182,11,13 | `0x50010000` | `0x0` | ... |
| 3154 | COMBOBOX | 5,207,53,56 | `0x50210142` | `0x0` | -- |
| 3151 | COMBOBOX | 61,207,53,56 | `0x50210142` | `0x0` | -- |
| 3155 | COMBOBOX | 118,207,53,56 | `0x50210142` | `0x0` | -- |
| 3152 | COMBOBOX | 174,207,53,56 | `0x50210142` | `0x0` | -- |
| 3075 | BUTTON | 152,149,35,14 | `0x50012000` | `0x0` | Listing |
| 3021 | RICHEDIT50W | 4,223,223,36 | `0x503008c4` | `0x20000` | -- |
| 3023 | RICHEDIT50W | 4,274,223,41 | `0x503008c4` | `0x20000` | -- |
| 3017 | RICHEDIT50W | 4,48,140,84 | `0x502008c4` | `0x20000` | -- |
| 3031 | STATIC | 4,263,36,8 | `0x50020000` | `0x0` | Error Log |
| 3032 | STATIC | 44,263,140,8 | `0x50020000` | `0x0` | (ErrFiles : 0 / ErrDirs : 0) |
| 3077 | STATIC | 6,169,25,8 | `0x50020000` | `0x0` | Include |
| 3078 | STATIC | 5,184,26,8 | `0x50020000` | `0x0` | Exclude |
| 3150 | STATIC | 73,198,32,8 | `0x50020000` | `0x0` | ToDate |
| 3149 | STATIC | 14,198,37,8 | `0x50020000` | `0x0` | FromDate |
| 3156 | STATIC | 187,198,33,8 | `0x50020000` | `0x0` | MaxSize |
| 3153 | STATIC | 132,198,32,8 | `0x50020000` | `0x0` | MinSize |
| 3386 | BUTTON | 210,182,11,11 | `0x40018f00` | `0x0` | ? |
| 3020 | STATIC | 152,136,73,11 | `0x50020001` | `0x20000` | -- |
| 3085 | STATIC | 207,126,8,9 | `0x48020000` | `0x200` | -- |
| 3076 | STATIC | 154,67,35,10 | `0x50020001` | `0x0` | Buffer(MB) |
| 3071 | BUTTON | 15,153,33,10 | `0x50010003` | `0x0` | ACL |
| 3073 | BUTTON | 14,153,62,10 | `0x50010003` | `0x0` | Wipe && Delete |
| 3009 | STATIC | 193,66,26,12 | `0x50021301` | `0x20000` | 256 |
| 3099 | BUTTON | 156,149,28,14 | `0x40012040` | `0x0` | PauseL |
| 3081 | BUTTON | 193,149,28,14 | `0x40012040` | `0x0` | PauseO |
| 3088 | STATIC | 147,86,39,9 | `0x50021101` | `0x0` | Full Speed |


Class ordinals: 128 BUTTON, 129 EDIT, 130 STATIC, 131 LISTBOX, 132 SCROLLBAR, 133 COMBOBOX.
"RICHEDIT50W" and "msctls_trackbar32" are explicit window classes. Style values are the raw
DLGTEMPLATEEX values; exStyle 0x20000 is WS_EX_CLIENTEDGE unless noted.

### 4.3 Regions and exact DLU geometry

| Region | DLU extent | Controls (id: DLU x,y,cx,cy) | IA consequence |
|---|---|---|---|
| Menu bar | menu 9500 | File, JobMng, Option, Help + dynamic Elevate 0x7545 | Four fixed top-level menus; commands are grouped by object (file/job/options/help), not by workflow. |
| Source row | x 4-225, y 3-24 | 3000 Source button 4,3,33,14; 3046 multiline edit 40,4,185,20; 3388 history arrow 12,18,13,9; 3387 source-history arrow 27,18,9,9 | Source is a multiline edit (style 0x50A310C4: ES_MULTILINE/ES_AUTOVSCROLL/WS_TABSTOP), not a single path field. The two 9-13 DLU arrow buttons under the button are history pickers. |
| DestDir row | x 4-225, y 29-185 | 3001 DestDir button 4,29,33,14; 3003 combo 40,29,185,156 | The destination is a combo with a 156-DLU drop height; the edit part is one line, the list preserves destination history. |
| Left info pane | x 4-144, y 48-132 | 3017 RICHEDIT50W 4,48,140,84 | This is the behavior hint / mode explanation area. In the screenshot it carries the DestDir backslash rule. |
| Right options rail | x 147-225, y 47-145 | 3446 "Command" 147,47,82,16; 3076 "Buffer(MB)" 154,67,35,10; 3009 static 193,66,26,12 "256"; 3103 trackbar 186,79,45,16; 3088 "Full Speed" 147,86,39,9; 3012 NonStop 155,100,40,10; 3079 Verify 155,113,61,10; 3063 Estimate 155,125,40,10; 3020 static 152,136,73,11; 3085 static 207,126,8,9; 3074 "Start at once" 5,135,138,13 | One compact rail: mode button, buffer value static (click opens I/O settings; CHM §5.3), speed slider with a live label, three option checkboxes and a conditional "Start at once" button. Command is a BUTTON (class 128, style 0x50010000) that opens the mode list at runtime; it is not a label. |
| Action cluster | x 152-226, y 149-163 | 3075 Listing 152,149,35,14; 1 Execute 189,149,37,14; 3099 PauseL 156,149,28,14; 3081 PauseO 193,149,28,14 | Four buttons occupy two overlapping slots. Listing and Execute are the idle pair; PauseL overlaps Listing and PauseO overlaps Execute, so the same space toggles between start/list and pause. Execute is BS_DEFPUSHBUTTON. |
| Include/Exclude | x 5-193, y 167-198 | 3077 Include label 6,169,25,8; 3065 combo 33,167,147,78; 3450 "..." 182,167,11,13; 3078 Exclude label 5,184,26,8; 3067 combo 33,182,147,78; 3451 "..." 182,182,11,13; 3068 Filter checkbox 196,171,29,10; 3386 "?" 210,182,11,11 | Filter fields are always visible but disabled until the Filter checkbox is on; each combo has a 78-DLU drop list and an editor button. |
| Extended filter | x 5-227, y 198-263 | 3149 FromDate 14,198,37,8; 3150 ToDate 73,198,32,8; 3153 MinSize 132,198,32,8; 3156 MaxSize 187,198,33,8; 3154 combo 5,207,53,56; 3151 combo 61,207,53,56; 3155 combo 118,207,53,56; 3152 combo 174,207,53,56 | Four 53x56 combos with 8-DLU labels above; hidden unless Option > Show Extended Filter (0x754C) is on. |
| Bottom log/status | x 4-227, y 223-315 | 3031 "Error Log" 4,263,36,8; 3032 counts 44,263,140,8; 3021 RICHEDIT50W 4,223,223,36; 3023 RICHEDIT50W 4,274,223,41 | Two stacked RichEdit panes and an error counter line. The main window doubles as a log viewer. |
| Alternates | x 14-76, y 153-163 | 3071 ACL 15,153,33,10; 3073 "Wipe && Delete" 14,153,62,10; 3072 AltStream 55,153,49,10 | ACL and Wipe&Delete share the same origin; AltStream overlaps both. Only one is shown at a time depending on mode. |

Geometry lessons:
- The primary action pair is at the right edge of the options rail, not in a bottom command
  bar. The bottom area is reserved for logs.
- Source and DestDir are top-aligned and equal width (185 DLU); the destination combo is tall
  because it is a history dropdown, not because it is a multiline field. The 26x12 buffer value is a
  static with SS_RIGHT/WS_EX_CLIENTEDGE (clickable), not an edit field.
- The 231-DLU width is split roughly 140 DLU (left information) + 82 DLU (right controls).
  The action cluster sits inside the right 82-DLU column.
- The Include/Exclude editors and the four extended-filter combos are separate sub-forms that
  consume the full width below the top form.

![FastCopy Main Settings](evidence/fastcopy_main_settings.png)

## 5. Settings: dialog 2333 and pages 601-614

### 5.1 Shell dialog 2333

DIALOG 2333, lang 1033, file offset 0x1241C8, 252 B, style 0x80C800C0, exStyle 0,
rect 0,0,294,238 DLU, title "Main Settings", font MS Shell Dlg 2 9 pt, 4 controls.

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 5,169,68,14 | `0x50010001` | `0x0` | OK |
| 9 | BUTTON | 5,188,68,13 | `0x50010000` | `0x0` | Apply |
| 2 | BUTTON | 5,205,68,14 | `0x50010000` | `0x0` | Cancel |
| 2263 | LISTBOX | 5,4,70,146 | `0x50a10101` | `0x200` | -- |


The shell is a fixed 294x238-DLU dialog: a 70x146-DLU list-box navigation pane at the left
and a 208-219-DLU-wide page area at the right. OK/Apply/Cancel are stacked under the navigation
pane (5,169 / 5,188 / 5,205), not under the page. The navigation list has style 0x50A10101
(WS_CHILD|WS_VISIBLE|WS_TABSTOP|WS_BORDER|WS_VSCROLL|LBS_NOTIFY|LBS_NOINTEGRALHEIGHT). Pages are
separate dialog templates, not tab pages; the shell creates the selected page into the right pane.

### 5.2 Page map

| Page | Title in Help | EN size (DLU) | Controls | Offset |
|---|---:|---:|---:|---:|
| 601 | Defaults | 208 x 216 | 16 | 0x125FD0 |
| 602 | I/O Settings | 208 x 238 | 23 | 0x126458 |
| 603 | Drive Settings | 208 x 164 | 10 | 0x126B30 |
| 604 | Parallel running | 208 x 147 | 7 | 0x126F28 |
| 605 | Copy Options | 208 x 216 | 13 | 0x1273B0 |
| 606 | Delete Options | 208 x 147 | 4 | 0x127890 |
| 607 | Log Settings | 208 x 159 | 16 | 0x127A70 |
| 608 | Shell Extension | 209 x 221 | 25 | 0x127FA0 |
| 609 | At minimized | 211 x 215 | 5 | 0x1287C8 |
| 610 | Misc Settings | 208 x 245 | 20 | 0x128B28 |
| 611 | Verify options | 208 x 230 | 16 | 0x1291D0 |
| 612 | Move/Sync options | 208 x 216 | 9 | 0x129808 |
| 613 | CPU Settings | 219 x 213 | 4 | 0x129B40 |
| 614 | Mode customize | 208 x 216 | 11 | 0x129C38 |

All pages are borderless child dialogs (style 0x40010040) with no title and a 9-pt MS Shell Dlg 2
font; section headers are static group boxes with WS_GROUP/WS_EX_TRANSPARENT, not modern cards.
The page controls below are the complete EN tables.

### Page 601

DIALOG 601, lang 1033, file offset 0x125fd0, size 1158 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,216] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 16 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3063 | BUTTON | 11,19,78,10 | `0x50010003` | `0x0` | Estimate FinishTime |
| 3012 | BUTTON | 11,34,105,10 | `0x50010003` | `0x0` | NonStop (Ignore Errs) |
| 3079 | BUTTON | 95,19,35,10 | `0x50010003` | `0x0` | Verify |
| 3071 | BUTTON | 135,19,34,10 | `0x50010003` | `0x0` | ACL |
| 3072 | BUTTON | 135,34,59,10 | `0x50010003` | `0x0` | AltStream |
| 3103 | msctls_trackbar32 | 59,50,47,14 | `0x50010025` | `0x0` | -- |
| 3073 | BUTTON | 10,75,187,10 | `0x50010003` | `0x0` | Wipe && Delete (for delete mode. slower than normal) |
| 3083 | BUTTON | 10,93,159,10 | `0x50012003` | `0x0` | Always show extended filter. (date/size filter) |
| 3088 | STATIC | 107,54,40,9 | `0x50021001` | `0x0` | Full Speed |
| 4294967295 | STATIC | 10,56,49,9 | `0x50020000` | `0x0` | Speed Control |
| 4294967295 | BUTTON | 3,2,201,118 | `0x50000007` | `0x0` | Default parameters for Main Window |
| 4294967295 | BUTTON | 2,126,78,42 | `0x50000007` | `0x0` | Language |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 3454 | COMBOBOX | 9,138,62,61 | `0x50210003` | `0x0` | -- |
| 4294967295 | STATIC | 13,154,59,10 | `0x50020000` | `0x0` | (need to restart) |
| 3494 | SysLink | 159,106,43,11 | `0x50010000` | `0x0` | <a>Related item</a> |


### Page 602

DIALOG 602, lang 1033, file offset 0x126458, size 1750 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,238] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 23 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3009 | EDIT | 68,15,24,12 | `0x50810080` | `0x0` | -- |
| 3406 | EDIT | 71,37,19,12 | `0x50810080` | `0x0` | -- |
| 3407 | EDIT | 71,55,19,12 | `0x50810080` | `0x0` | -- |
| 3050 | EDIT | 148,55,19,12 | `0x50810880` | `0x0` | -- |
| 3114 | BUTTON | 12,73,188,10 | `0x50010003` | `0x0` | Always use Low IO (slow && prioritize other apps) |
| 3119 | BUTTON | 12,89,187,15 | `0x50012003` | `0x0` | For SD cards, don't use OverLap I/O.\n (Due to problems with some SD cards) |
| 3110 | BUTTON | 10,131,191,10 | `0x50010003` | `0x0` | Use OS buffer for reading (OS is likely to be slow) |
| 4294967295 | STATIC | 13,149,171,17 | `0x50020000` | `0x0` | Use OS buffer for writing, if a file is smaller than specified size(KB). |
| 3005 | EDIT | 54,169,37,12 | `0x50810080` | `0x0` | -- |
| 3006 | EDIT | 135,169,37,12 | `0x50810080` | `0x0` | -- |
| 3112 | BUTTON | 12,206,181,9 | `0x50012003` | `0x0` | Enable Large fetch mode (Win7 or later only) |
| 4294967295 | STATIC | 10,56,59,8 | `0x50020000` | `0x0` | OverLap I/O Num |
| 4294967295 | STATIC | 24,171,29,10 | `0x50020000` | `0x0` | on NTFS |
| 4294967295 | STATIC | 109,171,25,9 | `0x50020000` | `0x0` | on FAT |
| 4294967295 | STATIC | 11,39,60,9 | `0x50020000` | `0x0` | I/O unit (MB) |
| 4294967295 | BUTTON | 3,117,201,72 | `0x50000007` | `0x0` | OS Cache settings |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 3,2,201,109 | `0x50000007` | `0x0` | I/O Settings |
| 4294967295 | BUTTON | 2,193,201,30 | `0x50000007` | `0x0` | Directory Fetch |
| 4294967295 | STATIC | 93,57,52,8 | `0x50020000` | `0x0` |  = Max I/O size |
| 4294967295 | STATIC | 171,57,11,8 | `0x50020000` | `0x0` | MB |
| 4294967295 | STATIC | 98,19,81,31 | `0x50020000` | `0x20000` | Recommend number:\n I/O unit: 2MB\n OverLap I/O num: 8 |
| 4294967295 | STATIC | 11,17,49,8 | `0x50020000` | `0x0` | Buffer Size(MB) |


### Page 603

DIALOG 603, lang 1033, file offset 0x126b30, size 1016 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,164] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 10 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3160 | EDIT | 11,13,132,13 | `0x50810080` | `0x0` | -- |
| 3158 | EDIT | 12,63,105,13 | `0x50810080` | `0x0` | -- |
| 3385 | COMBOBOX | 10,113,184,82 | `0x50210003` | `0x0` | -- |
| 4294967295 | STATIC | 9,80,193,8 | `0x50020000` | `0x0` | ex) if C:D: are same HDD and E:F: are same HDD, "CD,EF" |
| 4294967295 | BUTTON | 3,100,201,32 | `0x50000007` | `0x0` | Physical drive group decision policy of network drive. |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 3,49,201,45 | `0x50000007` | `0x0` | Manual settings of physical drive group. |
| 4294967295 | STATIC | 5,136,196,20 | `0x50020001` | `0x20000` | These settings are used by the determination\nof Same/Diff HDD mode. |
| 4294967295 | STATIC | 15,30,184,8 | `0x50020000` | `0x0` | (If C: and E: are SSD-RAID, write "CE") |
| 4294967295 | BUTTON | 2,0,201,45 | `0x50000007` | `0x0` | Drives that are always run in parallel (e.g. SSD-RAID) |


### Page 604

DIALOG 604, lang 1033, file offset 0x126f28, size 1154 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,147] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 7 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3383 | EDIT | 144,15,28,13 | `0x50810080` | `0x0` | -- |
| 3093 | BUTTON | 10,86,166,24 | `0x50012003` | `0x0` | (Ignore the above settings, )\nDon't wait for other running FastCopy to finish |
| 4294967295 | STATIC | 8,17,131,8 | `0x50020000` | `0x0` | Max number of running FastCopy procs. |
| 4294967295 | STATIC | 9,32,187,35 | `0x50020000` | `0x20000` | If another running FastCopy uses the same HDDs,\n (even if the number of running FastCopy procs is\n under than "Max number of running FastCopy procs"),\nit will be waited for termination of running FastCopy. |
| 4294967295 | STATIC | 9,68,187,20 | `0x50020000` | `0x20000` | If you want to change the policy of drive group decision, see "Drive Settings". |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 3,2,201,114 | `0x50000007` | `0x0` | Parallel running Settings |


### Page 605

DIALOG 605, lang 1033, file offset 0x1273b0, size 1242 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,216] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 13 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3092 | BUTTON | 8,19,177,10 | `0x50012003` | `0x0` | Don't create empty directory, if "Filter" is checked. |
| 3064 | BUTTON | 8,34,191,10 | `0x50032003` | `0x0` | Use a modified name, if destdir same as src's parent. |
| 3104 | BUTTON | 8,49,195,10 | `0x50012003` | `0x0` | Copy Junction/Symlink as Junction/Symlink (not target) |
| 3102 | BUTTON | 8,65,189,10 | `0x50012003` | `0x0` | Shared open Dest on Copy/Move (a little dangerous) |
| 3108 | BUTTON | 8,81,194,10 | `0x50012003` | `0x0` | Reproduce Hardlink (need more memory and little slow) |
| 3390 | EDIT | 143,105,34,13 | `0x50810082` | `0x0` | -- |
| 3401 | COMBOBOX | 56,123,138,70 | `0x50210003` | `0x0` | -- |
| 3419 | BUTTON | 7,143,196,11 | `0x50012003` | `0x0` | PreAllocate for speed (Admin and Local drive only) |
| 4294967295 | STATIC | 9,107,130,8 | `0x50020000` | `0x0` | Tolerance at the timestamp comparison |
| 4294967295 | BUTTON | 3,0,201,165 | `0x50000007` | `0x0` | Copy Options |
| 4294967295 | STATIC | 181,107,18,8 | `0x50020000` | `0x0` | msec |
| 4294967295 | STATIC | 11,125,39,8 | `0x50020000` | `0x0` | DST mode |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |


### Page 606

DIALOG 606, lang 1033, file offset 0x127890, size 476 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,147] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 4 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3084 | BUTTON | 9,16,176,15 | `0x50012003` | `0x0` | Try to delete directory, even if "Filter" is checked. |
| 3095 | BUTTON | 9,35,194,17 | `0x50012003` | `0x0` | Use NSA method for Wipe && Delete option (3-pass overwrite, very slow) |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 3,2,201,61 | `0x50000007` | `0x0` | Delete Options |


### Page 607

DIALOG 607, lang 1033, file offset 0x127a70, size 1324 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,159] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 16 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3010 | EDIT | 145,14,21,13 | `0x50810080` | `0x0` | -- |
| 3008 | BUTTON | 10,38,123,10 | `0x50010003` | `0x0` | Write to Error Log (FastCopy.log) |
| 2265 | BUTTON | 10,53,112,10 | `0x50010003` | `0x0` | Write ACL errors to Error Log |
| 2264 | BUTTON | 10,67,131,10 | `0x50010003` | `0x0` | Write AltStream errors to Error Log |
| 3014 | BUTTON | 10,81,123,10 | `0x50010003` | `0x0` | Write to File Log (Log\DATE.log) |
| 3475 | BUTTON | 143,78,58,14 | `0x50010000` | `0x0` | Open FileLog Dir |
| 3476 | EDIT | 131,96,26,13 | `0x50810080` | `0x0` | -- |
| 3474 | EDIT | 100,110,22,13 | `0x50810080` | `0x0` | -- |
| 4294967295 | STATIC | 8,12,135,17 | `0x50020000` | `0x0` | Number of history items for\n Execution/Src/DestDir (need to restart) |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 3,2,201,145 | `0x50000007` | `0x0` | Log Settings |
| 4294967295 | STATIC | 18,98,110,8 | `0x50020000` | `0x0` | If the number of File Logs exceeds |
| 4294967295 | STATIC | 161,98,24,8 | `0x50020000` | `0x0` | files, |
| 4294967295 | STATIC | 24,113,75,8 | `0x50020000` | `0x0` | any File Logs older than |
| 4294967295 | STATIC | 125,113,76,8 | `0x50020000` | `0x0` | months will be deleted  |
| 4294967295 | STATIC | 24,127,176,8 | `0x50020000` | `0x0` | when FastCopy is closed. (0 month means not deleted) |


### Page 608

DIALOG 608, lang 1033, file offset 0x127fa0, size 2086 B, style `0x40010040`, exStyle `0x0`, rect [0,0,209,221] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 25 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3417 | BUTTON | 13,14,35,10 | `0x50010003` | `0x0` | Enable |
| 3059 | BUTTON | 15,69,31,10 | `0x50010003` | `0x0` | Copy |
| 3060 | BUTTON | 15,83,37,10 | `0x50010003` | `0x0` | Delete |
| 3066 | BUTTON | 15,97,33,10 | `0x50010003` | `0x0` | Paste |
| 3061 | BUTTON | 15,111,58,10 | `0x50010003` | `0x0` | Use sub menu |
| 3041 | BUTTON | 91,67,31,10 | `0x50010003` | `0x0` | Copy |
| 3042 | BUTTON | 91,78,33,10 | `0x50010003` | `0x0` | Move |
| 3062 | BUTTON | 91,89,57,10 | `0x50010003` | `0x0` | Use sub menu |
| 3600 | BUTTON | 91,101,70,10 | `0x50010003` | `0x0` | Hook default D&&D |
| 3601 | BUTTON | 97,112,74,10 | `0x50010003` | `0x0` | Confirm every time |
| 3602 | SysLink | 165,101,25,10 | `0x50010000` | `0x0` | <a>Limits?</a> |
| 3045 | BUTTON | 9,132,85,10 | `0x50010003` | `0x0` | Auto close, if no error |
| 3116 | BUTTON | 97,132,109,10 | `0x50010003` | `0x0` | Don't confirm Delete(danger) |
| 3118 | BUTTON | 9,147,192,10 | `0x50010003` | `0x0` | Don't confirm in Copy(drag&&drop) / Move / Paste |
| 3120 | BUTTON | 9,161,144,10 | `0x50012003` | `0x0` | Don't display in top level menu for Win11 |
| 3477 | BUTTON | 9,177,186,10 | `0x50010003` | `0x0` | "Move" uses "Move (No overwrite)"  (Pro only) |
| 3047 | BUTTON | 9,192,62,10 | `0x50010003` | `0x0` | Run in tasktray |
| 3415 | BUTTON | 10,57,67,70 | `0x50000007` | `0x0` | Right click Menu |
| 3416 | BUTTON | 85,57,114,70 | `0x50000007` | `0x0` | Drag/Drop Menu |
| 3413 | STATIC | 19,28,176,21 | `0x40020001` | `0x20000` | Shell extension for all users.\n(For current user, open this setting as non-admin) |
| 3412 | STATIC | 21,28,171,21 | `0x50020001` | `0x20000` | For the current user.\n(For all users, open this setting as admin) |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 3414 | STATIC | 37,28,137,22 | `0x40020001` | `0x20000` | Shell extension dll can't be\nloaded, so it can't install shell extension |
| 4294967295 | BUTTON | 3,2,201,206 | `0x50000007` | `0x0` | Shell Extension |
| 3494 | SysLink | 158,194,42,11 | `0x50010000` | `0x0` | <a>Related item</a> |


### Page 609

DIALOG 609, lang 1033, file offset 0x1287c8, size 860 B, style `0x40010040`, exStyle `0x0`, rect [0,0,211,215] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 5 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3409 | STATIC | 13,30,184,60 | `0x50020000` | `0x20000` | If the FastCopy icon in the task tray (task notification area) is hidden, it is also displayed on the task bar.\nBy following the operation below, you can change the icon to be always displayed.\n(The icon is temporarily displayed in the task tray now) |
| 3410 | BUTTON | 69,166,18,13 | `0x50010040` | `0x0` | Play |
| 2266 | BUTTON | 8,17,147,9 | `0x50010003` | `0x0` | Use taskbar instead of tasktray at minimizing |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 3,2,201,184 | `0x50000007` | `0x0` | At minimized |


### Page 610

DIALOG 610, lang 1033, file offset 0x128b28, size 1702 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,245] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 20 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3051 | BUTTON | 10,18,132,10 | `0x50010003` | `0x0` | Auto update at startup |
| 3049 | BUTTON | 10,35,114,10 | `0x50010003` | `0x0` | Confirm before executing |
| 3159 | BUTTON | 10,51,127,10 | `0x50010003` | `0x0` | Use MB/s instead of MiB/s notation |
| 3161 | BUTTON | 11,67,189,11 | `0x50010003` | `0x0` | TransRate includes the verify speed |
| 4294967295 | STATIC | 9,86,190,8 | `0x50020000` | `0x0` | Shows current speed in TransRate. (Includes verify speed) |
| 2284 | BUTTON | 17,99,47,10 | `0x50010003` | `0x0` | Src speed |
| 2285 | BUTTON | 68,99,51,10 | `0x50010003` | `0x0` | Dest speed |
| 2286 | BUTTON | 121,99,66,10 | `0x50010003` | `0x0` | Src+Dest speed |
| 3054 | BUTTON | 5,221,191,10 | `0x50010003` | `0x0` | Default action of "Source" button is Dir selection |
| 4294967295 | STATIC | 11,117,58,8 | `0x50020000` | `0x0` | Info Update Span |
| 2280 | BUTTON | 79,117,34,10 | `0x50020009` | `0x0` | 250ms |
| 2281 | BUTTON | 117,117,34,10 | `0x50000009` | `0x0` | 500ms |
| 2282 | BUTTON | 157,117,37,10 | `0x50000009` | `0x0` | 1000ms |
| 2271 | BUTTON | 10,133,188,13 | `0x50012003` | `0x0` | Balloon Notification at Finish (if minimized) |
| 2272 | BUTTON | 10,151,168,9 | `0x50012403` | `0x0` | Prevent auto sleep during copying |
| 3405 | BUTTON | 10,166,191,11 | `0x50010003` | `0x0` | "Execute" with the Ctrl key to show confirm dialog |
| 3404 | BUTTON | 10,184,188,9 | `0x50010003` | `0x0` | Add test creation mode (experiment/need to restart) |
| 4294967295 | BUTTON | 3,0,201,202 | `0x50000007` | `0x0` | Misc Settings |
| 3426 | BUTTON | 146,11,33,13 | `0x50010000` | `0x0` | Console |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |


### Page 611

DIALOG 611, lang 1033, file offset 0x1291d0, size 1592 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,230] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 16 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3402 | COMBOBOX | 48,14,134,70 | `0x50210003` | `0x0` | -- |
| 3400 | COMBOBOX | 58,49,69,70 | `0x50210003` | `0x0` | -- |
| 3403 | COMBOBOX | 58,68,138,70 | `0x50210003` | `0x0` | -- |
| 3458 | BUTTON | 9,88,192,13 | `0x50010003` | `0x0` | Set timestamp to 1980-01-02 until verification completes. |
| 3459 | BUTTON | 16,103,185,20 | `0x50012003` | `0x0` | Files dated 1980-01-02 will be resumed from verification (Size/Date or Newer, and Perfect verify only) |
| 3473 | BUTTON | 10,125,186,12 | `0x50010003` | `0x0` | Verify every 30 secs (instead of batching at the end) |
| 3101 | BUTTON | 9,164,184,12 | `0x50012003` | `0x0` | Add verifyInfo. (AltStream(:fc_verify) with hashinfo) |
| 3117 | BUTTON | 9,198,190,12 | `0x50012003` | `0x0` | If not verifying, record the src hash value in the file log |
| 4294967295 | BUTTON | 3,0,200,144 | `0x50000007` | `0x0` | Verify Options |
| 4294967295 | STATIC | 15,51,38,8 | `0x50020000` | `0x0` | Hash mode |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | STATIC | 15,180,183,13 | `0x50020080` | `0x20000` | Used for "FC verify info Check(Pro only)" etc. See "?" |
| 4294967295 | STATIC | 8,70,47,8 | `0x50020000` | `0x0` | At Verify Error, |
| 4294967295 | STATIC | 7,16,39,8 | `0x50020000` | `0x0` | Verify mode |
| 4294967295 | STATIC | 19,32,169,12 | `0x50020080` | `0x20000` | Perfect verify is supported only in the Pro version. |
| 4294967295 | BUTTON | 3,151,200,67 | `0x50000007` | `0x0` | Verify Information |


### Page 612

DIALOG 612, lang 1033, file offset 0x129808, size 822 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,216] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 9 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3080 | BUTTON | 8,12,177,12 | `0x50012003` | `0x0` | Change "Move(Overwrite)" to "Move(Size/Date)" |
| 3100 | BUTTON | 8,27,72,10 | `0x50012003` | `0x0` | Move one by one |
| 3106 | BUTTON | 8,43,99,10 | `0x50012003` | `0x0` | Move one by one (verify) |
| 3488 | SysLink | 158,49,42,11 | `0x50010000` | `0x0` | <a>Related item</a> |
| 3115 | BUTTON | 11,78,100,10 | `0x50012003` | `0x0` | Delete before copying |
| 3026 | BUTTON | 185,10,13,13 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 3,0,201,63 | `0x50000007` | `0x0` | Move Options |
| 4294967295 | BUTTON | 3,64,201,54 | `0x50000007` | `0x0` | Sync Options |
| 4294967295 | STATIC | 13,93,183,21 | `0x50020000` | `0x20000` | Directory search is done twice, so a large number of files will be slower |


### Page 613

DIALOG 613, lang 1033, file offset 0x129b40, size 246 B, style `0x40010040`, exStyle `0x0`, rect [0,0,219,213] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 4 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 4294967295 | BUTTON | 2,0,200,51 | `0x50000007` | `0x0` | CPU Settings |
| 4294967295 | STATIC | 15,17,113,10 | `0x50020000` | `0x0` | CPU Affinity |
| 3424 | COMBOBOX | 15,31,167,82 | `0x50210003` | `0x0` | -- |
| 3026 | BUTTON | 185,8,13,13 | `0x50010000` | `0x0` | ? |


### Page 614

DIALOG 614, lang 1033, file offset 0x129c38, size 866 B, style `0x40010040`, exStyle `0x0`, rect [0,0,208,216] DLU, menu null, class null, title null, font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 11 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 4294967295 | BUTTON | 0,0,93,203 | `0x50000007` | `0x0` | Item to show |
| 3455 | LISTBOX | 8,12,77,147 | `0x50a10109` | `0x0` | -- |
| 4294967295 | STATIC | 6,163,85,36 | `0x50020000` | `0x0` | Regardless of the above settings, all items will be displayed in the pull-down view with the Ctrl key. |
| 3026 | BUTTON | 185,9,13,14 | `0x50010000` | `0x0` | ? |
| 4294967295 | BUTTON | 97,25,100,39 | `0x50000007` | `0x0` | Default mode at startup |
| 3462 | COMBOBOX | 103,39,89,143 | `0x50210003` | `0x0` | -- |
| 4294967295 | BUTTON | 97,70,100,39 | `0x50000007` | `0x0` | Shell right click "Copy" |
| 3463 | COMBOBOX | 103,85,89,143 | `0x50210003` | `0x0` | -- |
| 4294967295 | BUTTON | 99,117,100,39 | `0x50000007` | `0x0` | Shell right drag "Copy" |
| 3464 | COMBOBOX | 105,131,89,143 | `0x50210003` | `0x0` | -- |
| 4294967295 | STATIC | 100,160,107,12 | `0x50020000` | `0x0` | Default value is "Diff (Size/Date)" |



### 5.3 Settings IA observations

- The navigation is a vertical list of 14 text labels, one per page. There is no search, no
  categories, no icon column and no description pane.
- Apply is a real button (not a disabled placeholder): settings can be applied without closing.
- Page 601 (Defaults) is the only page mirrored directly into the main window (Estimate,
  NonStop, Verify, ACL, AltStream, Speed Control, Wipe&Delete, extended-filter default, Language).
- Page 602 is a separate I/O-engineering page; page 603/604/613 are hardware/concurrency pages;
  605/606/611/612 are transfer-policy pages; 607 is logging; 608/609 are shell/tray; 610/614 are
  miscellaneous and mode customization. The grouping is by subsystem, not by user task.
- This is the strongest IA pattern to borrow: a stable left navigation with one page per concern,
  OK/Apply/Cancel outside the page. It is also the pattern SuperCopy currently lacks.

## 6. Other dialogs

Dialog 2361 (Execute Copy) is the confirmation/summary dialog for a pending run: two read-only
edits (source 162x40 and destination 162x24) and Execute/Cancel plus a "?" help button. Dialog 2373
is the Delete All confirmation (171x71) with a Wipe&Delete checkbox. Dialog 2376 is Job
Register/Modify & Delete (189x126), with a job list, Register/Modify and Delete buttons and a
Task Scheduler shortcut. Dialog 2380 is Post-Process (369x241, 39 controls), the largest
non-settings dialog. Dialog 2370 is About (235x99); 2379 is a generic OK/Cancel message box
(157x49); 2360 is Error Occurred (135x70) with Continue / Always Cont. / Stop. Dialog 512 is the
Filter Editor (249x138) with a 237x98 multiline edit. Dialog 2332 is New Directory (119x38).

### Dialog 512

DIALOG 512, lang 1033, file offset 0x124048, size 378 B, style `0x80cc0048`, exStyle `0x0`, rect [0,0,249,138] DLU, menu null, class null, title "Filter Editor", font {"pt":8,"weight":400,"italic":0,"charset":1,"face":"MS Shell Dlg 2"}, 5 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 99,120,50,14 | `0x50010001` | `0x0` | OK |
| 3452 | EDIT | 6,18,237,98 | `0x50a11084` | `0x0` | -- |
| 2 | BUTTON | 193,120,50,14 | `0x50010000` | `0x0` | Cancel |
| 4294967295 | STATIC | 6,4,168,11 | `0x50020000` | `0x0` | Describe the path for the filter, one line at a time |
| 3026 | BUTTON | 228,2,15,14 | `0x50010000` | `0x0` | ? |


### Dialog 2332

DIALOG 2332, lang 1033, file offset 0x124b18, size 216 B, style `0x80c800c8`, exStyle `0x0`, rect [0,0,119,38] DLU, menu null, class null, title "New Directory", font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 3 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3013 | EDIT | 7,4,104,13 | `0x50810080` | `0x0` | -- |
| 1 | BUTTON | 18,20,44,14 | `0x50010001` | `0x0` | Create |
| 2 | BUTTON | 73,20,32,14 | `0x50010000` | `0x0` | Cancel |


### Dialog 2361

DIALOG 2361, lang 1033, file offset 0x124e58, size 406 B, style `0x80cf0048`, exStyle `0x0`, rect [0,0,167,117] DLU, menu null, class null, title "Execute Copy", font {"pt":9,"weight":0,"italic":0,"charset":1,"face":"MS Shell Dlg 2"}, 8 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 63,99,39,14 | `0x50010001` | `0x0` | Execute |
| 2 | BUTTON | 110,99,34,14 | `0x50010000` | `0x0` | Cancel |
| 3105 | BUTTON | 154,99,10,14 | `0x40010040` | `0x0` | -- |
| 3046 | EDIT | 2,15,162,40 | `0x50a00804` | `0x0` | -- |
| 3048 | EDIT | 2,70,162,24 | `0x50a00804` | `0x0` | -- |
| 4294967295 | STATIC | 3,4,27,10 | `0x50020000` | `0x0` | Source |
| 3157 | STATIC | 2,59,26,9 | `0x50020000` | `0x0` | DestDir |
| 3069 | BUTTON | 4,100,12,12 | `0x40010000` | `0x20000` | ? |


### Dialog 2373

DIALOG 2373, lang 1033, file offset 0x124ff0, size 332 B, style `0x80cf0048`, exStyle `0x0`, rect [0,0,171,71] DLU, menu null, class null, title "Delete All Files/Dirs", font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 5 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 64,55,39,14 | `0x50010001` | `0x0` | Execute |
| 2 | BUTTON | 112,55,34,14 | `0x50010000` | `0x0` | Cancel |
| 3105 | BUTTON | 157,55,10,14 | `0x40010040` | `0x0` | -- |
| 3046 | EDIT | 2,2,166,48 | `0x50a00804` | `0x0` | -- |
| 3073 | BUTTON | 4,51,47,18 | `0x50012003` | `0x0` | Wipe\n && Delete |


### Dialog 2376

DIALOG 2376, lang 1033, file offset 0x125140, size 816 B, style `0x80c800c0`, exStyle `0x0`, rect [0,0,189,126] DLU, menu null, class null, title "Job Register/Modify & Delete", font {"pt":9,"weight":400,"italic":0,"charset":128,"face":"MS Shell Dlg 2"}, 9 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3123 | COMBOBOX | 38,5,122,104 | `0x50210042` | `0x0` | -- |
| 1 | BUTTON | 108,24,65,16 | `0x50010001` | `0x0` | Register/Modify |
| 3086 | STATIC | 22,22,79,20 | `0x50021001` | `0x0` | Register/Modify Job in main window params |
| 4294967295 | STATIC | 22,46,79,16 | `0x50021001` | `0x0` | Delete selected jobs |
| 3087 | BUTTON | 108,46,64,15 | `0x50010000` | `0x0` | Delete |
| 3026 | BUTTON | 165,4,13,12 | `0x50010000` | `0x0` | ? |
| 4294967295 | STATIC | 3,6,31,8 | `0x50020000` | `0x0` | JobName |
| 3391 | BUTTON | 15,70,148,15 | `0x50012000` | `0x0` | Open "Windows Task Scheduler" |
| 4294967295 | STATIC | 11,89,168,26 | `0x50020000` | `0x20000` | Only shortcut.\nFastCopy doesn't have any function for windows task scheduler. |


### Dialog 2380

DIALOG 2380, lang 1033, file offset 0x125538, size 2710 B, style `0x80c800c0`, exStyle `0x0`, rect [0,0,369,241] DLU, menu null, class null, title "Post-Process", font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 39 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 3123 | COMBOBOX | 48,3,107,99 | `0x50210002` | `0x0` | -- |
| 3132 | BUTTON | 160,2,61,14 | `0x50010001` | `0x0` | Register/Update |
| 3124 | BUTTON | 224,2,29,14 | `0x50010000` | `0x0` | Delete |
| 3126 | BUTTON | 13,32,26,13 | `0x50010000` | `0x0` | File... |
| 3125 | EDIT | 41,32,166,12 | `0x50810080` | `0x0` | -- |
| 3135 | BUTTON | 16,48,111,12 | `0x50010003` | `0x0` | Only play, if error occurred. |
| 3144 | BUTTON | 171,48,29,13 | `0x50010000` | `0x0` | Play |
| 3139 | BUTTON | 15,81,72,11 | `0x50010003` | `0x0` | Close when finished |
| 3140 | BUTTON | 128,81,80,11 | `0x50010003` | `0x0` | Force close on error |
| 3128 | BUTTON | 13,200,26,13 | `0x50010000` | `0x0` | File... |
| 3127 | EDIT | 41,201,166,12 | `0x50810080` | `0x0` | -- |
| 3382 | COMBOBOX | 61,218,56,88 | `0x50210103` | `0x0` | -- |
| 3136 | BUTTON | 127,219,57,9 | `0x50010003` | `0x0` | Wait for Finish |
| 3142 | BUTTON | 15,114,38,10 | `0x50010003` | `0x0` | Standby |
| 3143 | BUTTON | 57,114,46,10 | `0x50010003` | `0x0` | Hibernation |
| 3129 | BUTTON | 107,114,46,10 | `0x50010003` | `0x0` | Shutdown |
| 3130 | EDIT | 169,129,20,14 | `0x50812086` | `0x0` | -- |
| 3141 | BUTTON | 158,114,49,10 | `0x50010003` | `0x0` | Force mode |
| 3134 | BUTTON | 14,131,82,10 | `0x50010003` | `0x0` | Don't execute on error |
| 4294967295 | STATIC | 191,131,12,11 | `0x50020000` | `0x0` | sec |
| 4294967295 | STATIC | 145,131,20,11 | `0x50020000` | `0x0` | Grace |
| 4294967295 | BUTTON | 4,19,208,48 | `0x50000007` | `0x0` | Play Sound |
| 4294967295 | BUTTON | 4,152,208,84 | `0x50000007` | `0x0` | Execute command (separator is ';' ) |
| 4294967295 | BUTTON | 4,103,208,46 | `0x50000007` | `0x0` | Shutdown/Standby |
| 4294967295 | STATIC | 7,4,40,8 | `0x50020000` | `0x0` | ActionName |
| 4294967295 | STATIC | 19,164,190,33 | `0x50020000` | `0x0` | If there are spaces within the Path, it is required to wrap the Path with "". Multiple commands can be specified using semicolon as separators.\n ex) "C:\a b\c.exe" -x; C:\d\e.exe |
| 4294967295 | STATIC | 16,220,40,8 | `0x50020000` | `0x0` | Execute at |
| 3026 | BUTTON | 356,1,13,12 | `0x50010000` | `0x0` | ? |
| 3138 | BUTTON | 232,28,94,13 | `0x50010003` | `0x0` | Run WebHook notification |
| 3137 | BUTTON | 240,41,94,13 | `0x50010003` | `0x0` | Only run, if error occurred. |
| 3421 | EDIT | 225,93,133,31 | `0x50a11044` | `0x0` | -- |
| 3422 | EDIT | 225,147,134,41 | `0x50a11044` | `0x0` | -- |
| 3145 | BUTTON | 326,190,33,15 | `0x50010000` | `0x0` | Test |
| 4294967295 | STATIC | 226,83,126,8 | `0x50020000` | `0x0` | WebHook URL (https://...) |
| 4294967295 | STATIC | 226,127,127,18 | `0x50020000` | `0x0` | Post Data ("$(body)" will be replaced with the actual log) |
| 4294967295 | BUTTON | 218,19,147,39 | `0x50000007` | `0x0` | WebHook Notification (Notify to Slack or etc) |
| 3423 | EDIT | 225,191,97,14 | `0x50a00844` | `0x0` | -- |
| 4294967295 | BUTTON | 217,64,148,149 | `0x50000007` | `0x201` | Parameters for WebHook (common) |
| 4294967295 | BUTTON | 4,70,208,28 | `0x50000007` | `0x0` | Close |


### Dialog 2370

DIALOG 2370, lang 1033, file offset 0x124bf0, size 340 B, style `0x80c800c0`, exStyle `0x0`, rect [0,0,235,99] DLU, menu null, class null, title "About FastCopy", font {"pt":9,"weight":400,"italic":0,"charset":128,"face":"MS Shell Dlg 2"}, 5 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 88,80,54,14 | `0x50010001` | `0x0` | OK |
| 3034 | BUTTON | 151,80,77,14 | `0x50010000` | `0x0` | https://fastcopy.jp |
| 4294967295 | STATIC | 5,5,20,20 | `0x50000003` | `0x0` | ord,400 |
| 3094 | STATIC | 27,6,203,35 | `0x50021001` | `0x0` | %s ver%s%s\n\n%s |
| 3097 | STATIC | 28,46,200,28 | `0x50021000` | `0x0` | %s |


### Dialog 2379

DIALOG 2379, lang 1033, file offset 0x125470, size 196 B, style `0x80cc0048`, exStyle `0x0`, rect [0,0,157,49] DLU, menu null, class null, title "FastCopy", font {"pt":9,"weight":0,"italic":0,"charset":0,"face":"MS Shell Dlg 2"}, 3 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 27,32,47,14 | `0x50010001` | `0x0` | OK |
| 2 | BUTTON | 79,32,48,14 | `0x50010000` | `0x0` | Cancel |
| 3029 | EDIT | 2,3,152,24 | `0x50210805` | `0x0` | -- |


### Dialog 2360

DIALOG 2360, lang 1033, file offset 0x124d48, size 272 B, style `0x80c80048`, exStyle `0x0`, rect [0,0,135,70] DLU, menu null, class null, title "Error Occurred", font {"pt":9,"weight":400,"italic":0,"charset":128,"face":"MS Shell Dlg 2"}, 4 controls

| id | class | x,y,cx,cy (DLU) | style | exStyle | text |
|---:|---|---|---|---|---|
| 1 | BUTTON | 2,54,39,14 | `0x50010001` | `0x0` | Continue |
| 5 | BUTTON | 46,54,47,14 | `0x50010000` | `0x0` | Always Cont. |
| 2 | BUTTON | 99,54,34,14 | `0x50010000` | `0x0` | Stop |
| 3029 | EDIT | 2,2,131,47 | `0x50200804` | `0x201` | -- |



![Explorer conflict reference, not FastCopy](evidence/explorer_conflict_win7.png)

![Windows 11 Explorer copy progress reference, not FastCopy](evidence/fastcopy_progress.png)

The provided progress screenshot (evidence/fastcopy_progress.png) is Windows 11 Explorer's copy
dialog, not a FastCopy resource; FastCopy draws progress in the main window status fields (2331
controls 3020/3085; FastCopy_eng.htm:206-207) and has
no separate progress dialog in its 30 dialog resources. Use it only as an external reference for
what a modern progress surface can show (speed, items remaining, time remaining, details).

The provided conflict-dialog screenshot (evidence/explorer_conflict_win7.png) is Windows
Explorer's "Copy File" conflict UI, not a FastCopy resource. FastCopy's only conflict-shaped dialog
in this binary is 2379, a three-control OK/Cancel message box. Do not attribute Explorer's
three-option design to FastCopy; use it only as an external reference for SuperCopy's conflict
dialog (DESIGN.md §9).

## 7. String table EN 1033

The table below lists every non-empty EN string in RT_STRING. IDs are the LoadString IDs
(block*16 + index). Use it as the canonical label inventory: it contains the mode names, button
labels, status text and error prompts. The strings were extracted from the PE resource, not
translated or normalized.

| block | ID | file offset | string |
|---:|---:|---|---|
| 1 | 17 | 0x12e4e8 | Create |
| 1 | 18 | 0x12e4e8 | Delete |
| 1 | 19 | 0x12e4e8 | Select source directory\n (OK with Ctrl-Key for addition) |
| 1 | 20 | 0x12e4e8 | Select destination directory |
| 1 | 21 | 0x12e4e8 | Same HDD mode |
| 1 | 22 | 0x12e4e8 | Diff HDD mode |
| 1 | 23 | 0x12e4e8 | Fix Same HDD |
| 1 | 24 | 0x12e4e8 | Fix Diff HDD |
| 1 | 26 | 0x12e4e8 | Diff (No overwrite) |
| 1 | 27 | 0x12e4e8 | Diff (Size/Date) |
| 1 | 28 | 0x12e4e8 | Diff (Newer) |
| 1 | 29 | 0x12e4e8 | Copy (Overwrite) |
| 1 | 30 | 0x12e4e8 | Exist (Size/Date) |
| 1 | 31 | 0x12e4e8 | Exist (Newer) |
| 2 | 33 | 0x12e6e8 | Gather (Newer) |
| 2 | 34 | 0x12e6e8 | Sync (No overwrite) |
| 2 | 35 | 0x12e6e8 | Sync (Size/Date) |
| 2 | 36 | 0x12e6e8 | Sync (Newer) |
| 2 | 37 | 0x12e6e8 | Sync (Overwrite) |
| 2 | 38 | 0x12e6e8 | Move (No overwrite) |
| 2 | 39 | 0x12e6e8 | Move (Size/Date) |
| 2 | 40 | 0x12e6e8 | Move (Newer) |
| 2 | 41 | 0x12e6e8 | Move (Overwrite) |
| 2 | 42 | 0x12e6e8 | Delete all |
| 2 | 43 | 0x12e6e8 | Sync (MutualNew) |
| 2 | 44 | 0x12e6e8 | Test Write |
| 2 | 45 | 0x12e6e8 | Verify |
| 2 | 46 | 0x12e6e8 | FC Verify Info Disp |
| 2 | 47 | 0x12e6e8 | FC Verify Info Check |
| 3 | 48 | 0x12e8c8 | --- |
| 3 | 49 | 0x12e8c8 | (Show all modes) |
| 3 | 50 | 0x12e8c8 | (customize) |
| 3 | 57 | 0x12e8c8 | Execute |
| 3 | 58 | 0x12e8c8 | Cancel... |
| 3 | 59 | 0x12e8c8 | Behavior changes depending on whether or not there is \ at the end of DestDir specification.\n(See Help for details) |
| 3 | 61 | 0x12e8c8 | To select\nFiles ... |
| 3 | 62 | 0x12e8c8 | To select Directory ... |
| 3 | 63 | 0x12e8c8 | Source and DestDir are identical. |
| 4 | 64 | 0x12eac8 | Can not move parent directory to child directory |
| 4 | 65 | 0x12eac8 | Moving |
| 4 | 70 | 0x12eac8 | https://fastcopy.jp |
| 4 | 71 | 0x12eac8 | doc\fastcopy.chm::/fastcopy_eng.htm |
| 4 | 72 | 0x12eac8 | An exception occured.\nThe exception info saved to \n %s\n %s.\n\nPlease send these files (with occurrence situation) to exp@fastcopy.jp.\n\nDo you want to send the exception dump to the developer?\n (Select 'YES' to send to https://api.fastcopy.jp) |
| 4 | 73 | 0x12eac8 | Synchronizing |
| 4 | 74 | 0x12eac8 | Resume |
| 4 | 75 | 0x12eac8 | Pause |
| 4 | 76 | 0x12eac8 | '\' is missing after ':'. If you want to copy the contents of SourceDir to DestDir, append '*' to the end of SourceDir |
| 4 | 77 | 0x12eac8 | Can not continue |
| 4 | 78 | 0x12eac8 | Do you want to force application termination? |
| 4 | 79 | 0x12eac8 | Do you want to stop copying? |
| 5 | 80 | 0x12f480 | Do you want to stop deleting? |
| 5 | 81 | 0x12f480 | Deleting |
| 5 | 82 | 0x12f480 | Create duplicated files |
| 5 | 84 | 0x12f480 | Do you want to stop listing? |
| 5 | 85 | 0x12f480 | JobName: <%s> |
| 5 | 86 | 0x12f480 | Specified Job can not be found |
| 5 | 87 | 0x12f480 | Listing |
| 5 | 88 | 0x12f480 | Administrator Privilege (Elevate) is required. |
| 5 | 89 | 0x12f480 | Do you want to save the current window position? |
| 5 | 90 | 0x12f480 | Do you want to save the current window size? |
| 5 | 94 | 0x12f480 | &Elevate |
| 5 | 95 | 0x12f480 | Shutting down\n |
| 6 | 96 | 0x12ef80 | Entering hibernation mode.\n |
| 6 | 97 | 0x12ef80 | Entering standby mode.\n |
| 6 | 98 | 0x12ef80 | (Waiting for another running FastCopy...) |
| 6 | 99 | 0x12ef80 | (Auto executing will be done in %2dsec) |
| 6 | 103 | 0x12ef80 | Illegal date format.\nYYYYMMDD [HHMMSS] ex) 20160926\n-numberW\|D\|h\|m\|s     ex) -52W, -1D |
| 6 | 104 | 0x12ef80 | Illegal size format.\n number[K\|M\|G\|T]  ex) 100, 1K, 100M |
| 6 | 105 | 0x12ef80 | Number of running FastCopy procs are limit.\nPlease wait for finish...\n\n(The limit value can be changed in "settings" -> "parallel running") |
| 6 | 106 | 0x12ef80 | Another running fastcopy uses the same physical HDD\nPlease wait for finish... |
| 6 | 107 | 0x12ef80 | https://github.com/FastCopyLab/FastCopy/issues |
| 6 | 108 | 0x12ef80 | https://forms.gle/JF8XFDQd7WvxSwGj7 |
| 6 | 109 | 0x12ef80 | https://forms.gle/4LfKw2VD5WMv9NMs7 |
| 6 | 111 | 0x12ef80 | Opinions |
| 7 | 113 | 0x12f9d8 | Same UNC_share are same physical drive group |
| 7 | 114 | 0x12f9d8 | Same UNC_server are same physical drive group |
| 7 | 115 | 0x12f9d8 | All UNC_share are same physical drive group |
| 7 | 116 | 0x12f9d8 | &Undo |
| 7 | 117 | 0x12f9d8 | Cu&t |
| 7 | 118 | 0x12f9d8 | &Copy |
| 7 | 119 | 0x12f9d8 | &Paste |
| 7 | 120 | 0x12f9d8 | &Delete |
| 7 | 121 | 0x12f9d8 | Select &All |
| 7 | 122 | 0x12f9d8 | None |
| 7 | 123 | 0x12f9d8 | Assign R/W to one logical CPU |
| 7 | 124 | 0x12f9d8 | Assign R/W to separate logical CPU |
| 8 | 136 | 0x12fbd8 | Always |
| 8 | 137 | 0x12fbd8 | no error |
| 8 | 138 | 0x12fbd8 | error |
| 9 | 146 | 0x12f6f8 | Consolas |
| 9 | 147 | 0x12f6f8 | 90 |
| 9 | 148 | 0x12f6f8 | Courier New |
| 9 | 149 | 0x12f6f8 | 80 |
| 9 | 156 | 0x12f6f8 | Post-Process Name: <%s> |
| 9 | 157 | 0x12f6f8 | Post-Process (%s) |
| 9 | 158 | 0x12f6f8 | Normal |
| 9 | 159 | 0x12f6f8 | Standby |
| 10 | 160 | 0x12f7b0 | Hibernate |
| 10 | 161 | 0x12f7b0 | Shutdown |
| 10 | 166 | 0x12f7b0 | Value is too small. |
| 10 | 167 | 0x12f7b0 | Value is too big. |
| 10 | 168 | 0x12f7b0 | The Buffer size is required more than twice value of Max I/O Size (%dMB or more) |
| 10 | 169 | 0x12f7b0 | Max I/O Size is required less than half of the Buffer size. |
| 10 | 171 | 0x12f7b0 | Drive group format is illegal. |
| 10 | 172 | 0x12f7b0 | RAID Drive group format is illegal. |
| 11 | 176 | 0x1303c0 | Always disallow DST grace time |
| 11 | 177 | 0x1303c0 | Allow DST grace time(60min) with FAT |
| 11 | 178 | 0x1303c0 | Always allow DST grace time(60min) |
| 11 | 179 | 0x1303c0 | Speed Control (the left end is suspend) |
| 11 | 180 | 0x1303c0 | Confirm the execution contents beforehand. |
| 11 | 181 | 0x1303c0 | Confirm the execution contents beforehand and Compare files to be skipped. |
| 11 | 182 | 0x1303c0 | Main window always in front |
| 11 | 183 | 0x1303c0 | New version (v%s) was found.\nUpdate Now? |
| 11 | 184 | 0x1303c0 | New version (v%s) was found.\n(It can't update due to running) |
| 11 | 185 | 0x1303c0 | No need to update\n(%s -> %s) |
| 11 | 186 | 0x1303c0 | Select |
| 11 | 187 | 0x1303c0 | Click to display the I/O settings. |
| 11 | 188 | 0x1303c0 | When executed while pressing the Shift key, it will be recorded in the file log |
| 11 | 189 | 0x1303c0 | Shift key to open File Explorer |
| 11 | 190 | 0x1303c0 | Execution history |
| 11 | 191 | 0x1303c0 | Source history |
| 12 | 192 | 0x130888 | \n **** Start a console ***\n  If you want to close it, push 'Console' button again.\n(Please don't use x button... It will terminate FastCopy process).\n\n |
| 12 | 193 | 0x130888 | rename to .fc_verify_err |
| 12 | 194 | 0x130888 | delete the dest file |
| 12 | 195 | 0x130888 | change the timestamp to 1980-01-01 |
| 12 | 196 | 0x130888 | no action |
| 12 | 197 | 0x130888 | Conventional Verify (Check Dest Only) |
| 12 | 198 | 0x130888 | Perfect Verify (Check Src/Dest both) |
| 12 | 199 | 0x130888 | Deactivate the activation and release the license. \nYou will no longer be able to use Pro functions on this machine. |
| 12 | 200 | 0x130888 | Authenticated |
| 12 | 201 | 0x130888 | Expired |
| 12 | 202 | 0x130888 | Disabled |
| 12 | 203 | 0x130888 | Unauthorised |
| 12 | 204 | 0x130888 | Expire |
| 12 | 205 | 0x130888 | Permanent License |
| 12 | 206 | 0x130888 | Verify |
| 12 | 207 | 0x130888 | Perfect Verify |
| 13 | 208 | 0x130ca8 | (Please purchase a Pro license if you are using this at your workplace.) |
| 13 | 209 | 0x130ca8 | Include Filter Editor |
| 13 | 210 | 0x130ca8 | Exclude Filter Editor |
| 13 | 211 | 0x130ca8 | System/Auto |
| 13 | 212 | 0x130ca8 | 日本語 |
| 13 | 213 | 0x130ca8 | English |
| 13 | 214 | 0x130ca8 | 简体中文 |
| 13 | 215 | 0x130ca8 | Sorry, a Pro version license key is required. |
| 13 | 216 | 0x130ca8 | Succeeded! |
| 13 | 217 | 0x130ca8 | Sorry, conversion failed.\nYou can use the software as it is, but to convert to the new format,\nplease activate it again after releasing the license in the offline mode. |
| 44 | 717 | 0x12fc20 | Defaults |
| 44 | 718 | 0x12fc20 | I/O Settings |
| 44 | 719 | 0x12fc20 | Drive Settings |
| 45 | 720 | 0x12fc88 | Parallel running |
| 45 | 721 | 0x12fc88 | Copy Options |
| 45 | 722 | 0x12fc88 | Delete Options |
| 45 | 723 | 0x12fc88 | Log Settings |
| 45 | 724 | 0x12fc88 | Shell Extension |
| 45 | 725 | 0x12fc88 | At minimized |
| 45 | 726 | 0x12fc88 | Misc Settings |
| 45 | 727 | 0x12fc88 | Verify options |
| 45 | 728 | 0x12fc88 | Move/Sync options |
| 45 | 729 | 0x12fc88 | CPU Settings |
| 45 | 730 | 0x12fc88 | Mode customize |
| 76 | 1217 | 0x12fdd8 | Full Speed |
| 76 | 1218 | 0x12fdd8 | Auto Slow |
| 76 | 1219 | 0x12fdd8 | Suspend |
| 76 | 1220 | 0x12fdd8 | %d%% |
| 76 | 1222 | 0x12fdd8 | The following are not replaced and use the standard Explorer operation:\n- Moves within the same drive (volume), since a rename is sufficient\n- Drag & drop from other applications (WinSCP, 7-Zip, etc.)\n- Alt+drag (create shortcut)\n\nAlso, copy/move operations executed by FastCopy are not added to Explorer's Undo (Ctrl+Z) history. (Pressing Ctrl+Z right afterwards may undo an unrelated operation.)\n\nFastCopy does not show a confirmation dialog even when files are overwritten. |
| 76 | 1223 | 0x12fdd8 | Explorer may still have an older shell extension DLL (without D&D hook support) loaded.\nIn that case, "Hook default D&D" will not take effect until Explorer is restarted.\n\nRestart Explorer now?\n(Open folder windows will be closed.) |

String groups that matter for the redesign:
- Modes (IDs 17-47): Create, Delete, Same/Diff HDD mode, Diff (No overwrite/Size-Date/Newer),
  Copy (Overwrite), Exist, Sync, Move, Delete all, Verify, FC Verify Info.
- Main-window labels (IDs 57-63, 74-75, 87): Execute, Cancel..., Listing, Resume, Pause,
  To select Files/Directory, Source and DestDir are identical.
- Status/error prompts (IDs 64-90, 96-106): moving parent to child, stop copying/deleting/listing,
  JobName, job not found, Administrator Privilege required, waiting for another FastCopy, auto
  execution countdown, illegal date/size format, parallel-run limit, same-HDD wait.
- Speed labels (block 76): Full Speed, Auto Slow, Suspend, %d%%.
- Settings labels (blocks 44/45, 9, 11): Defaults, I/O Settings, Drive Settings, Parallel running,
  Copy/Delete/Log/Shell/Misc/Verify/Move options, CPU Settings, Mode customize, Consolas and
  Courier New font names, speed-control help, top-most, update prompts.

## 8. CHM documentation (FastCopy_eng.htm)

The help was decompiled with:

    hh.exe -decompile C:\Users\Atszl\AppData\Local\Temp\fc_chm FastCopy\doc\FastCopy.chm

FastCopy_eng.htm is 98,716 bytes; the plain-text conversion used for reading is
C:\Users\Atszl\AppData\Local\Temp\fc_chm\FastCopy_eng.txt. Line references below are the HTML
line numbers in FastCopy_eng.htm.

| Help section | HTML line | What it documents | Redesign use |
|---|---:|---|---|
| Usage & Main Window | 284 | Main window, Source/DestDir, drag-drop, Ctrl/Shift behavior | Adapt the two-field source/destination form; reject the multiline path syntax as primary UI. |
| Operation mode | 320 | 15 modes: Diff/Copy/Exist/Sync/Move/Delete/Verify | Reject all but Copy and Move; expose them as a mode switch, not a 15-item combo. |
| Buttons & Options | 367 | Execute, Listing, Buffer(MB), Speed Control, Nonstop, Verify, Estimate, Start at once, ACL, AltStream, Wipe&Delete | Adopt the action/status rail; adapt Verify and overwrite policy; reject speed control and Estimate. |
| Filter Options | 423 | Include/Exclude, wildcard, extended date/size filters | Reject for v1 (out of scope per task mapping); keep a single optional include/exclude only if scope changes. |
| Menu items | 585 | File/Help menu semantics, Elevate | Adapt File/Option/Help; reject JobMng, License, Defender and Font Settings. |
| Main Settings | 626 | Defaults, I/O, Verify, Drive, Parallel, CPU, Copy, Move/Sync, Delete, Log, Shell, Minimized, Mode, Misc | Adopt the left-nav settings shell and the per-page grouping; reject hardware-specific pages. |
| Post-Process | 980 | Sound, close, shutdown, command, WebHook | Reject entirely (no sound; no command execution in v1). |
| JobMng | 1051 | Register/restore named jobs; Task Scheduler shortcut | Reject (no job database in v1). |
| Extended filter / swap | 1038/1043 | Show Extended Filter; Swap Source<->DestDir | Reject extended filters; the swap command is a cheap, useful adapt if it fits the menu. |
| Font settings | 1025 | User-selectable main font | Reject; SuperCopy uses design tokens and one UI font. |

## 8A. FastCopy2.ini corroboration

FastCopy2.ini (2,789 bytes) is the shipped settings file, not a UI resource. It corroborates
which main-window values are persisted and therefore which controls need a persistent model in
the redesign. The keys that map to visible UI state are:

| INI key (line) | Value | UI consequence |
|---|---|---|
| bufsize (3) | 512 | Main-window Buffer(MB) value (2331 control 3009, a clickable static) persists here. |
| max_runnum (4), max_ovlnum3 (5), max_ovlsize2 (6) | 5 / 8 / 2 | I/O and parallel-run pages 602/604. |
| def_copy_mode (13) | diff | Command button 3446 restores the last mode. |
| skip_empty_dir (17), ignore_error (18), estimate_mode (19) | 1 / 1 / 0 | Copy Options, NonStop and Estimate defaults. |
| disk_mode (19), netdrv_mode (20) | 0 / 0 | HDD mode menu state (Auto/Same/Diff). |
| is_toplevel (21) | 0 | Always Top Most menu 0x7559. |
| is_errlog (22), filelog_mode (23), filelog_flags (24) | 1 / 1 / 3 | Log Settings page 607. |
| acl (38), stream (39), verify (40) | 0 / 0 / 0 | Main-window ACL/AltStream/Verify checkboxes. |
| speed_level (35) | 11 | Speed trackbar 3103; 11 = Full Speed. |
| extend_filter (58) | 0 | Option > Show Extended Filter 0x754C; extended row 3154/3151/3155/3152. |
| taskbarMode (59), finish_notify (60), prevent_sleep (61), ctrl_confirm (62) | 0 / 1 / 1 / 1 | At minimized / Misc Settings pages 609/610. |
| infoSpan2 (69), infoRate (70) | 1 / 0 | Misc Settings Info Update Span. |
| win_pos (74) | -10000,-10000,-10000,-10000 | File > Save as Init Pos 0x7547 / Size 0x7548. |
| status_font2 (77), status_fontsize (78) | "" / 0 | Font Settings; empty means the 8-pt template default. |

The [src_history], [dst_history], [del_history], [include_history], [exclude_history],
[fromdate_history], [todate_history], [minsize_history] and [maxsize_history] sections each hold
20 string slots (FastCopy2.ini:80-277). This is why the main dialog uses combo boxes for DestDir
(3003), Include (3065), Exclude (3067) and the four extended-filter fields: they are history-backed
editors, not plain text fields. SuperCopy currently persists one destination string and no source
history, so the redesign should decide explicitly whether history is in scope (recommended: a
small MRU for Source and DestDir, not nine separate histories).

## 9. Ghidra runtime evidence

Program: FastCopy.exe, MD5 78F165F5119FF8928D0104DD272986A2, image base 0x140000000.
Project: C:\Users\Atszl\AppData\Local\Temp\ghidra_fc\fcproj. The earlier broad scripts
FcUiDump.java and DumpSelected.java are in C:\Users\Atszl\AppData\Local\Temp\ghidra_scripts;
Confirm.java is the focused script used here. The focused decompilation output is
C:\Users\Atszl\AppData\Local\Temp\fc_ghidra_confirm.txt (the earlier broad dump is
fc_ghidra_dump.txt and the selected-functions dump is fc_ghidra_selected.txt). All addresses are
VA offsets; function names are Ghidra auto-names.

| Claim | Function / address | Evidence in decompilation |
|---|---|---|
| TDlg/TWin C++ framework | FUN_140085200, FUN_140082850 | FUN_140082850 assigns TWin::vftable; FUN_140085200 calls it, stores the dialog ID at +0x80 and assigns TDlg::vftable. |
| Main window is a TDlg built from dialog 0x91B | FUN_14003EFA0 | FUN_140085200(param_1,0x91B,0); then overwrites the vftable with PTR_FUN_1400E7400 (the FastCopy main-window subclass). 0x91B = 2331. |
| CreateDialogParamW uses a generic dialog proc | FUN_140085290 | CreateDialogParamW(hInstance, *(uint*)(this+0x80), parent, FUN_140086A20, param); a second CreateDialogParamW for the fallback dialog ID at +0x84 uses the same proc. |
| Generic dialog proc | FUN_140086A20 | Looks up the TDlg instance from the HWND, dispatches the virtual message handler, tracks a small stack of dialog/message state, and posts WM_QUIT on WM_DESTROY of the main dialog. |
| WM_CTLCOLOR handler (0x138) uses COLOR_WINDOW | FUN_140050180 | If message == 0x138 and control == this+0x17908: GetSysColor(5) (COLOR_WINDOW), SetBkColor(hdc,color), return the cached DAT_14015CCA8 solid brush. The brush is created lazily under a thread-safe init guard. |
| Custom gradient drawing | FUN_140058B80 | Builds two TRIVERTEX values, calls GradientFill(hdc,...,1,1); the top color is 0xDDDD/0xFFFF/0xDDDD and the bottom color words are 0xCF F6 CC / 0x6CCC. Uses msimg32.dll (delay import). |
| Font from the 8-pt template but user-overridable | FUN_140040250, FUN_1400405E0 | FUN_140040250 deletes the old HFONT, builds a LOGFONTW from this+0x3007, selects the default face from resource IDs 0x82/0x83/0x84/0x85 (Consolas/Courier New at 90/80), then CreateFontIndirectW and assigns it to the control at this+0x2F26. FUN_1400405E0 fills a CHOOSEFONTW and calls ChooseFontW, then calls FUN_140040250 with the chosen LOGFONT. |
| Speed label formatting | FUN_14005D180 | Sets trackbar 0xC1F (3103) position; chooses resource IDs 0x4B1/0x4B2/0x4B3/0x4B4 for level 11/10/0/other; formats with FUN_140013380 (percent value iVar3*10) and sets static 0xC10 (3088). Resource block 76 has "Full Speed", "Auto Slow", "Suspend", "%d%%". |
| Action-button toggling | FUN_140047100 | Queries engine state (FUN_1400431A0), chooses a label ID (0xA4/0xA5 and a state-dependent 0x47 prefix), and sets the text of control this+0x2F59. Called at the end of FUN_140046070 (run finished) and FUN_140044C80. |
| Execute flow creates 0x939/0x945 | FUN_140044C80 | At the modal confirmation point it calls FUN_140085200(local_258,0x939,param_1); if the mode field at +0x1D74 is 7 it uses 0x945 instead. 0x939 = 2361 (Execute Copy), 0x945 = 2373 (Delete All). |
| Menu 0x7545 disabled unless admin | FUN_140046070 and FUN_140044C80 | If IsUserAnAdmin() is false: GetMenu(hwnd); EnableMenuItem(hMenu,0x7545,3); DrawMenuBar(hwnd). When admin/elevated the same path uses 0 (enabled). FUN_14004C160 inserts the item dynamically; the resource menu 9500 does not contain 0x7545. |
| Dynamic Elevate item | FUN_14004C160 | InsertMenuW(GetMenu(hwnd),4,0x4400,0x7545,lpNewItem) when the process is not elevated; the text is loaded with FUN_140074D30(0x4E) and the item is inserted after Help (position 4). |

Boundaries: the decompilation was used only to identify UI lifecycle, drawing helpers and
command routing. No copy-engine function, hashing, scheduling, update or license logic was
analyzed. FastCopy's resource templates are the source of truth for the IA; Ghidra is used to
confirm how the templates are instantiated and how the custom drawing/status labels work.

## 10. FastCopy IA -> SuperCopy mapping

Decision key: ADOPT = take the IA/pattern; ADAPT = keep the function but redesign the surface;
REJECT = out of scope for SuperCopy v1, do not add UI for it.

| FastCopy region / feature | FastCopy evidence | SuperCopy today | Decision | Design consequence |
|---|---|---|---|---|
| Menu bar File/JobMng/Option/Help | Menu 9500; CHM §5.6 | No menu at all; plain WS_OVERLAPPEDWINDOW | ADAPT | Add a conventional menu bar: File (Add files/folder, Open log, Exit), Tools/Option (Settings, shell integration), Help (Help, Check update, About). No JobMng, no License, no Defender, no Font. |
| Source + DestDir top form | Dialog 2331 controls 3000/3046/3001/3003; CHM §5.1 | Source list + destination edit at bottom | ADAPT | Move destination next to the source picker at the top; keep the list below; Source is a multi-line drop/paste target, destination is a single-line path with Browse and history. |
| Right options rail | 3446 Command, 3076/3009 Buffer, 3103 speed, 3012/3079/3063, 3074 Start at once | Advanced panel (Verify/timestamps/attributes/ACL/policy/workers) | ADAPT | Keep a compact right-side rail: mode (Copy/Move), overwrite policy, Verify, Buffer/Workers. Drop the speed trackbar, Estimate, Start-at-once and HDD mode. |
| Action cluster Listing/Execute/Pause | 3075/1/3099/3081; CHM §5.3 | Copy/Move buttons, Pause/Resume/Cancel in status strip | ADAPT | One primary action plus a secondary mode; while running the primary becomes Pause/Resume and a danger Cancel. Do not duplicate the same action in two places. |
| Log pane(s) | 3017/3021/3023 + Error Log 3031/3032 | No log pane; only a one-line status | ADAPT | One collapsible log/status pane below the list, with per-file lines and an error count. Do not reproduce two stacked RichEdit panes plus a separate error line. |
| Settings nav + pages | 2333 + 601-614; CHM §6 | Flat 720x430 custom dialog; two columns | ADAPT | Left navigation (General, Transfer, Behavior, Integration, Updates, Logs, Advanced) with one scrollable page; OK/Apply/Cancel fixed in the footer. |
| Include/Exclude + Filter Editor | 3065/3067/3450/3451, dialog 512; CHM §5.4 | None | REJECT | Out of scope for v1. Do not add a disabled filter field. |
| Extended date/size filter | 3154/3151/3155/3152; Option 0x754C | None | REJECT | No hidden advanced filter row. |
| Diff/Sync/Exist/Move variants | String IDs 21-47; CHM §5.2 | Copy and Move only | REJECT | Keep Copy/Move as the only job kinds; expose overwrite policy separately. |
| JobMng / Task Scheduler | 0x753D/0x7554; dialog 2376; CHM §5.6 | None | REJECT | No job database, no scheduler shortcut. |
| Post-Process | 0x754A, dialog 2380; CHM §6.2 | None | REJECT | No sound, commands, shutdown, WebHook. |
| License Manager / Defender | 0x7538/0x7568; dialogs 511/513/2381/2383 | None | REJECT | No license or elevation UI. |
| Font Settings | 0x7550/0x7551; FUN_1400405E0 | Design tokens | REJECT | One UI font; no user-selectable font. |
| Conflict dialog | Dialog 2379 is only OK/Cancel; provided screenshot is Explorer | No conflict dialog; engine callback is null | ADAPT | Implement DESIGN §9's modern conflict surface (Overwrite/Skip/Rename + apply-to-all) with target size/date; do not copy Explorer's 2009 layout or FastCopy's 2379 stub. |
| Progress window | Provided screenshot is Explorer's copy progress, not FastCopy | In-window status strip | ADAPT | Use the in-window status strip (progress, speed, ETA, files) and the tray for background; do not add a second top-level progress window. |
| Tray / minimized | 0x7533 Close, tray behavior in CHM §6.9; current SuperCopy has tray | Existing tray + close guard | ADAPT | Keep tray lifecycle, TaskbarCreated, no-sound balloons; add a tray menu entry for Settings/About. |

## 11. What this evidence does not prove

- It does not prove the semantics of every command ID; command routing was sampled, not fully
  reversed. The labels and IDs are exact; behavior claims are limited to the functions cited.
- It does not prove the runtime pixel layout at a particular DPI. DLU rectangles are exact; use
  MapDialogRect with the stated font and target DPI to derive pixels.
- It does not cover the Japanese/Chinese translations beyond their existence; only EN 1033 is
  tabulated.
- It does not cover FastCopy's copy engine, I/O scheduler, hashing or updater.

## 12. Reproducibility

1. Verify the reference binary:

    Get-FileHash FastCopy\FastCopy.exe -Algorithm SHA256
    # EAD35F350F8DA6F43BC1D93F8CF72D5D1D0BBA47D2120087101FFDEAF21659D4

2. Re-extract resources (writes only to a temp directory):

    python docs\ui-redesign\tools\extract_fc_resources.py

   The script defaults to the FastCopy path and C:\Users\Atszl\AppData\Local\Temp\fc_resources.
   It emits resources.json (all languages) and summary.txt (menu, dialogs, strings). The table
   fragments in this document were produced from resources.json with the same field ordering.

3. Re-run Ghidra confirmation:

    C:\ghidra_12.1.4_PUBLIC\support\analyzeHeadless.bat ^
      C:\Users\Atszl\AppData\Local\Temp\ghidra_fc fcproj ^
      -process FastCopy.exe -noanalysis ^
      -scriptPath C:\Users\Atszl\AppData\Local\Temp\ghidra_scripts ^
      -postScript Confirm.java

4. Re-decompile the CHM:

    hh.exe -decompile C:\Users\Atszl\AppData\Local\Temp\fc_chm FastCopy\doc\FastCopy.chm

5. Evidence images are in docs/ui-redesign/evidence/. Their SHA-256 values are listed in
   01-audit.md so a later reviewer can verify the captures were not altered.

No source file, build output, test or FastCopy installation file was modified for this dossier.
