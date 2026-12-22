# SuperCopy Explorer extension

The x64 installers bundle the DLL. Select **Install right-drag menu (Shell DLL)** in
SuperCopy Setup or the right-drag task in Inno Setup to register it.

For manual installation, place `SuperCopyShell.dll` beside `SuperCopy.exe` in a stable
directory, then use the x64 `regsvr32.exe "<absolute path>\SuperCopyShell.dll"`.
Right-drag files or folders into an Explorer folder and choose **Copy here with
SuperCopy**. SuperCopy opens to confirm the transfer. Explorer keeps its Windows
left-drag behavior.

Unregister with `regsvr32.exe /u "<absolute path>\SuperCopyShell.dll"` before moving
or removing the DLL. Close and reopen Explorer if it retains the loaded DLL.
The portable SuperCopy executable runs independently of this extension.
