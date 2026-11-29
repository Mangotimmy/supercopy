// Test-only translation unit: compiles the real MainWindow.cpp with access control relaxed so
// the layout/interaction harness can inspect private state. Production builds never see this.
#include <windows.h>
#include <shellapi.h>
#include <d2d1.h>
#include <dwrite.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cwchar>
#include <cwctype>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include <bcrypt.h>
#include <commctrl.h>
#include <shobjidl.h>
#include <windowsx.h>

#include "core/CopyEngine.h"
#include "core/JobItem.h"
#include "core/PathUtils.h"
#include "core/Settings.h"
#include "core/ShellIntegration.h"
#include "core/StateMachineHarness.h"
#include "core/Updater.h"
#include "ui/Renderer.h"
#include "ui/SettingsDialog.h"
#include "ui/Theme.h"
#include "ui/TrayIcon.h"

#define private public
#define protected public
#include "MainWindow.cpp"
#undef private
#undef protected
