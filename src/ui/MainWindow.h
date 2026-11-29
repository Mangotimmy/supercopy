#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <shellapi.h> // HDROP

#include <atomic>
#include <cstdint>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include "core/CopyEngine.h"
#include "core/JobItem.h"
#include "core/Settings.h"
#include "core/StateMachineHarness.h"
#include "core/Updater.h"
#include "Renderer.h"
#include "TrayIcon.h"

namespace supercopy {
namespace ui {

struct SourceEntry {
    std::wstring path;
    bool isDirectory = false;
    uint64_t size = 0;
    bool selected = false;
};

class MainWindow : public IRowSource {
public:
    MainWindow();
    ~MainWindow();

    MainWindow(const MainWindow&) = delete;
    MainWindow& operator=(const MainWindow&) = delete;

    bool Create(HINSTANCE instance, int showCommand);
    int RunMessageLoop();
    // Headless self-test: pumps the real window, exercises resize/re-create/DPI/close, and
    // (optionally) drives the real AddPaths/StartOperation copy path in-process, verifying the
    // destination with SHA-256. Returns false on any renderer/engine/quit failure.
    bool RunSelfTest(const std::wstring& copySource = std::wstring(),
                     const std::wstring& copyDestination = std::wstring());
    void Shutdown();

    // Test-only: makes the renderer fail every frame so the self-test harness itself can be
    // proven to exit non-zero. Unreachable unless --fail-render is passed with --selftest.
    void SetSelfTestRenderFailure(bool enabled);

    // Explorer / CLI entry point: pre-populates the list from --sources and (for --move) drives
    // the next transfer as a Move after the destination is chosen.
    void PreloadFromCommandLine(const std::vector<std::wstring>& sources, bool move);
    size_t EntryCountForTest() const { return m_entries.size(); }
    bool MoveModeForTest() const { return m_cliMoveRequested; }

    HWND Hwnd() const { return m_hwnd; }
    bool HasRenderError() const { return m_renderer.HasError(); }
    // Folds every failure flag into the process exit code (N5).
    bool ShutdownFailure() const;

    // IRowSource: virtualized list only asks for the rows that are visible.
    void GetRow(size_t index, RowView& out) const override;

private:
    // Native menu command ids (design contract 3.1). No other ids are used.
    static constexpr UINT kMenuFileAddFiles = 40001;
    static constexpr UINT kMenuFileAddFolder = 40002;
    static constexpr UINT kMenuFileRemove = 40003;
    static constexpr UINT kMenuFileClear = 40004;
    static constexpr UINT kMenuFileExit = 40005;
    static constexpr UINT kMenuToolsSettings = 40101;
    static constexpr UINT kMenuToolsInstallShell = 40102;
    static constexpr UINT kMenuToolsRemoveShell = 40103;
    static constexpr UINT kMenuHelpCheckUpdates = 40201;
    static constexpr UINT kMenuHelpAbout = 40202;

    struct EntryCounters {
        size_t queued = 0;
        size_t copying = 0;
        size_t paused = 0;
        size_t done = 0;
        size_t failed = 0;
        size_t skipped = 0;
        size_t cancelled = 0;
        size_t Total() const {
            return queued + copying + paused + done + failed + skipped + cancelled;
        }
    };
    static void AdjustEntryCounter(EntryCounters& counters, ItemState state, int delta);
    static ItemState AggregateEntry(const EntryCounters& counters);

    static constexpr wchar_t kClassName[] = L"SuperCopyMainWindowClass";

    static LRESULT CALLBACK WndProcThunk(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam);
    LRESULT WndProc(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam);

    bool OnCreate();
    void OnDestroy();
    void OnPaint();
    void OnSize(int widthPx, int heightPx);
    void OnDpiChanged(UINT newDpi, const RECT& suggestedRect);
    void OnClose();
    void OnDropFiles(HDROP drop);
    void OnEditDrop(HDROP drop);
    void OnLeftButtonDown(POINT pixel);
    void OnLeftButtonUp(POINT pixel);
    void OnMouseMove(POINT pixel);
    void OnMouseLeave();
    void OnMouseWheel(POINT pixel, int wheelDelta);
    void OnKeyDown(WPARAM key);
    void OnCommand(WORD id, WORD notification);
    void OnSettingChange();

    void OnSnapshotProgress();
    void OnSnapshotItem();
    void OnSnapshotState();
    void OnInitialLayout();
    void OnSnapshotRetryTimer();
    void OnMotionTimer();

    // Native tooltip for truncated text (t9 / contract 3.2, 3.8, 7 A2). TOOLTIPS_CLASS only;
    // no custom overlay, no new dependency.
    void CreateTooltip();
    void HideTooltip();
    void UpdateTooltip(POINT pixel);
    // Measures/shows the tooltip against the current layout (the caller has already checked
    // TooltipAllowed and recomputed the layout). Split out for deterministic layout tests.
    void UpdateTooltipForLayout(POINT pixel);
    void RefreshTooltip();
    bool TooltipAllowed() const;
    D2D1_RECT_F SummaryRectDip() const;

    // Native menu (contract 3.1).
    void CreateMenuBar();
    void UpdateMenuState();
    void OnMenuCommand(UINT command);
    void ShowAbout();
    void SetExplorerMenu(bool install);

    // Tray / settings / lifecycle (Phase 2 part 1).
    void OnTrayMessage(LPARAM lParam);
    void OnTrayMenuCommand(UINT command);
    void OpenSettings();
    void ApplySettingsToUi();
    void ShowFromTray();
    void HideToTray();
    void UpdateTrayText();
    int ShowCloseWhileRunningDialog();
    void ExitApplication();
    void OnTaskbarCreated();
    void BeginShellTransfer();
    void CheckForUpdates(bool manual);
    void OnUpdateResult();

    // Re-posts snapshot messages that previously failed to post (UI-2).
    void EnsureSnapshotPosts();
    // Dispatches already-queued messages without blocking (used by the bounded close wait).
    void PumpPendingMessages();

    // Layout / interaction (design contracts 3-5).
    void ComputeLayout();
    HitResult HitTest(POINT pixel) const;
    void UpdateEditPosition();
    void UpdateEditFont();
    void UpdateEditChrome();
    void RebuildEditBrush();
    void ReadEditDestination();
    void RefreshAccessibilitySettings();
    void RecomputeLayoutForCurrentDpi();

    int BuildFocusOrder(UiHit* out, int capacity) const;
    int FocusIndex(UiHit* order, int count, UiHit hit) const;
    void MoveFocus(bool forward);
    void FocusHit(UiHit hit);
    void ActivateHit(UiHit hit, int row, bool keyboard);
    void MoveListFocus(int row, bool extend);
    void EnsureFocusedRowVisible();
    void AdjustWorkers(int delta);
    void SetWorkers(int value);
    bool HandleShortcut(WPARAM key);
    bool OnEditKeyDown(WPARAM key);
    void OnEditFocusChanged(bool focused);
    static LRESULT CALLBACK EditSubclassProc(HWND hwnd, UINT message, WPARAM wParam,
                                             LPARAM lParam, UINT_PTR subclassId,
                                             DWORD_PTR refData);

    // Motion (contract 2.7): one 16 ms timer only while a scalar transition is active.
    void StartMotion(int durationMs);
    void StopMotion();
    float TargetProgress() const;
    void SnapProgress();

    // Status/summary strings (contracts 3.2/3.10).
    std::wstring SourceSummary() const;
    std::wstring SelectionSummary() const;
    std::wstring StateTextForModel() const;
    std::wstring ProgressDetailForModel(float stateWidth) const;
    std::wstring FormatBytesPair(bool compact) const;
    std::wstring FilesPair() const;
    uint64_t RunElapsedSeconds() const;

    void RecomputeEntryStates();
    void BuildEntryIndex();
    void ApplyItemStateToEntry(uint64_t id, ItemState previousState, ItemState newState);
    void Invalidate();
    bool AnySelected() const;

    // Model operations.
    void AddFilesDialog();
    void AddFolderDialog();
    void AddPaths(const std::vector<std::wstring>& paths);
    void RemoveSelected();
    void ClearEntries();
    bool BrowseDestination();
    void StartOperation(JobKind kind);
    void PauseOperation();
    void ResumeOperation();
    void CancelOperation();
    void SelectRow(int row, bool control, bool shift);
    // Cancels and joins the engine while pumping messages; returns false on timeout (the
    // caller must not destroy the engine under live workers).
    bool StopEngineBounded();
    void ScrollTo(int offset);
    void ScrollRailTo(float offset);
    void OnUnhandledException();

    void BuildUiModel(UiModel& model) const;
    ConflictPolicy CurrentPolicy() const;
    void ShowInfo(const wchar_t* message);

    // Worker -> UI bridge. These run on worker threads and must never touch HWND state or D2D.
    void PostProgress(const CopyProgress& progress);
    void PostItemState(uint64_t id, ItemState state);
    void PostEngineState(EngineState state);

    HINSTANCE m_instance = nullptr;
    HWND m_hwnd = nullptr;
    std::atomic<HWND> m_postTarget{ nullptr };
    HWND m_edit = nullptr;
    HFONT m_editFont = nullptr;
    HBRUSH m_editBrush = nullptr;
    bool m_editSubclassed = false;
    UINT m_dpi = 96;

    // Native menu bar (File / Tools / Help).
    HMENU m_menuBar = nullptr;

    Renderer m_renderer;
    Layout m_layout;

    // Interaction state (contract 3): hover/pressed/focus/hidden actions.
    UiHit m_hovered = UiHit::None;
    UiHit m_pressed = UiHit::None;
    UiHit m_focused = UiHit::AddFiles;
    bool m_focusVisible = false;
    int m_hoveredRow = -1;
    int m_focusedRow = -1;
    int m_modeIndex = 0; // 0 = copy, 1 = move (Transfer segmented control)
    bool m_mouseTracking = false;
    float m_railScrollOffset = 0.0f;

    // Native tooltip state (t9): one tracked TOOLTIPS_CLASS tool whose text follows the hovered
    // truncated row/summary/detail. The measurement cache avoids rebuilding a DirectWrite
    // layout on every mouse move.
    HWND m_tooltip = nullptr;
    bool m_tooltipToolAdded = false;
    bool m_tooltipVisible = false;
    POINT m_lastMousePixel{};
    std::wstring m_tooltipText;
    std::wstring m_tooltipMeasure;
    float m_tooltipAvailable = 0.0f;
    bool m_tooltipCaption = false;
    bool m_tooltipTruncated = false;
    bool m_tooltipMeasured = false;

    // Accessibility/theme + motion.
    bool m_highContrast = false;
    bool m_reducedMotion = false;
    float m_displayProgress = 0.0f;
    bool m_motionActive = false;
    ULONGLONG m_motionEndTick = 0;
    ULONGLONG m_runStartTick = 0;
    uint64_t m_lastElapsedSeconds = 0;

    std::vector<SourceEntry> m_entries;
    std::unordered_set<std::wstring> m_entryKeys;
    std::vector<std::vector<uint64_t>> m_entryItemIds;
    std::vector<ItemState> m_entryStates;
    std::map<uint64_t, ItemState> m_itemStates;

    // O(1) per-item state updates (UI-9): id -> entry index plus per-entry state counters.
    std::unordered_map<uint64_t, size_t> m_itemIdToEntry;
    std::vector<EntryCounters> m_entryCounters;

    CopyOptions m_options;
    std::wstring m_destination;
    int m_policyIndex = 0;   // 0 = overwrite, 1 = skip, 2 = rename
    int m_workerSetting = 0; // 0 = auto, otherwise 1..32
    bool m_destinationInvalid = false;
    std::wstring m_destinationError; // inline 12-DIP validation line (contract 3.4)
    int m_scrollOffset = 0;
    int m_selectionAnchor = -1;

    bool m_running = false;
    bool m_paused = false;
    JobKind m_currentKind = JobKind::Copy;
    EngineState m_engineState = EngineState::Idle;
    CopyProgress m_progress;
    bool m_hasProgress = false;
    std::wstring m_resultText;

    Settings m_settings;
    TrayIcon m_tray;
    HICON m_appIcon = nullptr;
    UINT m_taskbarCreatedMessage = 0; // RegisterWindowMessageW(L"TaskbarCreated")
    bool m_trayAvailable = false;
    bool m_trayHidden = false;
    bool m_exitRequested = false;
    bool m_settingsOpen = false;
    ULONGLONG m_lastTrayUpdateTick = 0;

    // Explorer/CLI startup and updater state.
    bool m_cliMoveRequested = false;
    bool m_shellAutoStartPending = false;
    JobKind m_pendingShellKind = JobKind::Copy;
    bool m_startupUpdateCheckDone = false;

    // Updater worker state. The worker only touches this shared object (never MainWindow), so a
    // timed-out shutdown can detach it safely without a UAF (PH2B-1).
    struct UpdateJob {
        std::mutex mutex;
        UpdaterCancel cancel;
        std::atomic<HWND> postTarget{ nullptr };
        bool done = false;
        bool consumed = false;
        bool ok = false;
        UpdateInfo info;
        std::wstring error;
    };
    std::thread m_updateThread;
    std::atomic<bool> m_updateRunning{ false };
    std::shared_ptr<UpdateJob> m_updateJob;
    bool m_updateManual = false;

    // Coalesced worker->UI snapshot (worker threads write under m_snapshotMutex).
    struct PendingItemState {
        uint64_t id = 0;
        ItemState state = ItemState::Pending;
        uint64_t generation = 0;
    };
    std::mutex m_snapshotMutex;
    CopyProgress m_pendingProgress;
    EngineState m_pendingState = EngineState::Idle;
    bool m_hasPendingProgress = false;
    bool m_hasPendingState = false;
    uint64_t m_pendingProgressGeneration = 0;
    uint64_t m_pendingStateGeneration = 0;
    std::vector<PendingItemState> m_pendingItems;
    std::atomic<bool> m_progressPosted{ false };
    std::atomic<bool> m_statePosted{ false };
    std::atomic<bool> m_itemsPosted{ false };
    // Set by worker-side Post* helpers when PostMessage fails. The UI thread owns the retry
    // timer: workers never call SetTimer/HWND APIs (N2).
    std::atomic<bool> m_snapshotRetryNeeded{ false };

    // Monotonic run id: stale snapshot payloads from an earlier run are discarded (UI-3).
    std::atomic<uint64_t> m_runGeneration{ 0 };

    // Post* gate: once the window is torn down no worker callback may touch UI state (UI-1).
    std::atomic<bool> m_tornDown{ false };
    bool m_shutdownTimedOut = false;
    bool m_uiException = false;
    HRESULT m_lastDrawResult = S_FALSE; // S_OK only after a fully successful frame

    int m_paintCount = 0;
    bool m_closing = false;
    bool m_selfTestMode = false; // headless: never show modal dialogs
    static constexpr UINT_PTR kSnapshotRetryTimerId = 1;
    static constexpr UINT_PTR kMotionTimerId = 2;

    // Declared LAST on purpose: the engine (and its joining destructor) is destroyed before
    // the snapshot mutex/UI state it can call back into (UI-1).
    std::unique_ptr<CopyEngine> m_engine;
};

} // namespace ui
} // namespace supercopy
