# SuperCopy 設定選項完整解析清單 (Settings Guide)

本手冊針對 **SuperCopy**（原生 Win32 + Rust 架構）設定視窗（[`SettingsDialog`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/settings_dialog.rs)）所屬的全部 **7 個分頁**、底層 [`Settings`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) 資料結構以及複製引擎執行邏輯（[`CopyEngine`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs)）進行逐項完整解析，並對照 FastCopy 全部設定頁面（I/O 緩衝、Low I/O、預先配置磁碟、Drive 拓撲、NonStop、Direct I/O、ACL/ADS、Wipe & Delete、Serial Move、Sync Delete First、校驗失敗處置與完成後 Webhook 自動化）。

---

## 快速導覽目錄

1. [Page 0: 一般設定 (General)](#page-0-一般設定-general)
2. [Page 1: 傳輸效能與底層 I/O (Transfer & Performance)](#page-1-傳輸效能與底層-io-transfer--performance)
3. [Page 2: 過濾條件與規則 (Filters & Rules)](#page-2-過濾條件與規則-filters--rules)
4. [Page 3: 檔案系統與 NTFS 特性 (Filesystem & NTFS)](#page-3-檔案系統與-ntfs-特性-filesystem--ntfs)
5. [Page 4: 運作行為與自動化 (Behavior & Automation)](#page-4-運作行為與自動化-behavior--automation)
6. [Page 5: 系統整合 (Integration & Shell)](#page-5-系統整合-integration--shell)
7. [Page 6: 進階設定與安全性 (Advanced & Diagnostics)](#page-6-進階設定與安全性-advanced--diagnostics)
8. [SuperCopy 與 FastCopy 對應矩陣](#supercopy-與-fastcopy-對應矩陣)

---

## Page 0: 一般設定 (General)

本分頁設定應用程式的語言與預設的檔案衝突處理策略。

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- | :--- |
| **介面語言**<br>`Language` | `language` | 下拉式選單 (`COMBOBOX`)<br>`ID_LANGUAGE` | 預設系統語言<br>選單：`en`, `zh-TW`, `zh-HK`, `zh-CN`, `ja`, `de` | 切換 SuperCopy 全域 UI 語言。變更後即時載入對應語言字典（[`i18n.rs`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/i18n.rs)），涵蓋主視窗、右側邊欄、對話框、選單與系統列工具提示。 |
| **預設衝突策略**<br>`Default conflict policy` | `default_conflict_policy` | 下拉式選單 (`COMBOBOX`)<br>`ID_POLICY` | 預設：`Overwrite` (覆蓋)<br>選單：<br>1. 覆蓋 (`Overwrite`)<br>2. 略過 (`Skip`)<br>3. 自動重新命名 (`Rename`) | 當目的地已存在同名檔案時的預設處置策略：<br>• **覆蓋**：直接覆寫目的檔。<br>• **略過**：保留目的檔，不執行寫入。<br>• **自動重新命名**：在主檔名後自動附加 ` (1)`, ` (2)` 序列編號，完整保留雙方版本。 |

---

## Page 1: 傳輸效能與底層 I/O (Transfer & Performance)

針對多執行緒並行數、記憶體緩衝區、小檔案快取、Direct I/O 繞過作業系統分頁機制、Low I/O 優先權降低、磁碟空間預先配置以及校驗失敗動作進行調校。

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- | :--- |
| **工作線程數**<br>`Workers (0 = Auto)` | `workers` | 數值拖曳下拉框<br>`ID_WORKERS` | 預設：`0 (Auto)`<br>範圍：`0` ~ `32`<br>預設預選值：0, 1, 2, 4, 8, 16, 24, 32 | 控制背景傳輸工作執行緒集區（ThreadPool）數量。<br>• `0` (自動)：自動檢測 CPU 邏輯核心數，預設上限為 $\min(\text{LogicalCores}, 8)$。<br>• 手動數值：高並行 NVMe / SSD 跨碟傳輸可設定較高值；單一機械硬碟（HDD）建議維持 1~2 以避免磁頭尋道劇烈抖動。 |
| **緩衝區大小**<br>`Buffer size (MiB)` | `buffer_bytes` | 數值拖曳下拉框<br>`ID_BUFFER` | 預設：`1` MiB<br>範圍：`1` ~ `64` MiB<br>預選值：1, 2, 4, 8, 16, 32, 64 | 串流傳輸單次 I/O 記憶體環狀緩衝區（Ring Buffer）區塊大小。<br>對應 FastCopy 中的 I/O Buffer。大緩衝區可最大化 10GbE 網路芳鄰或 NVMe 順序讀寫輸送量；小緩衝區節省記憶體開銷。 |
| **小檔案臨界值**<br>`Small-file threshold (KiB)` | `small_file_bytes` | 數值拖曳下拉框<br>`ID_SMALL_FILE` | 預設：`256` KiB<br>範圍：`0` ~ `16384` KiB<br>預選值：0 (關閉), 64, 128, 256, 512, 1024, 2048, 4096, 8192 | **小檔案極速直通路徑**：檔案小於此門檻時，引擎改用單次 `ReadFile`/`WriteFile` 載入記憶體直寫，略過多區塊切割與重試迴圈開銷，處理大量原始碼、網頁小圖時可提升數倍速度。 |
| **重試次數**<br>`Retry count` | `retry_count` | 數值拖曳下拉框<br>`ID_RETRY` | 預設：`3`<br>範圍：`0` ~ `100`<br>預選值：0, 1, 3, 5, 10 | 遇到暫時性 Windows 檔案鎖定（如 `ERROR_SHARING_VIOLATION`、防毒軟體即時鎖定或網路瞬間斷線）時的自動重試次數。 |
| **網路超時**<br>`Network timeout (seconds)` | `network_timeout_ms` | 數值拖曳下拉框<br>`ID_TIMEOUT` | 預設：`30` 秒<br>範圍：`1` ~ `3600` 秒<br>預選值：5, 10, 15, 30, 60, 120, 300 | 針對 SMB 網路共用路徑與 FTP 連線設定的逾時中斷保護，避免因伺服器無響應導致整個佇列無限期卡死。 |
| **複製後驗證**<br>`Verify after copy (SHA-256)` | `verify_by_default` | 核取方塊 (`CHECKBOX`)<br>`ID_VERIFY` | 預設：`關閉` (`false`) | 檔案複製完成後，自動對來源與目的檔案計算並比對 SHA-256 加密雜湊值。完全一致才標記成功，若不符則觸發校驗失敗處置。確保 100% 資料真實性。 |
| **Direct I/O (繞過系統快取)**<br>`Direct I/O (Bypass OS Cache)` | `direct_io_enabled` | 核取方塊 (`CHECKBOX`)<br>`ID_DIRECT_IO` | 預設：`關閉` (`false`) | 啟用 Win32 `FILE_FLAG_NO_BUFFERING` 旗標。<br>直接在使用者記憶體與硬碟磁區之間進行 DMA 傳輸，**不佔用 Windows 系統檔案快取（Standby RAM）**。傳輸數十 GB 甚至數 TB 的大型檔案時，能防止 Windows 系統快取耗盡導致前台軟體卡頓。 |
| **Direct I/O 門檻值**<br>`Direct I/O threshold (MiB)` | `direct_io_threshold_bytes` | 數值拖曳下拉框<br>`ID_DIRECT_IO_THRESH` | 預設：`16` MiB<br>範圍：`1` ~ `1024` MiB<br>預選值：4, 8, 16, 32, 64, 128 | 因為 Direct I/O 要求嚴格的磁區對齊（Sector Alignment，4KB 對齊），大於此門檻的檔案才會自動啟用 Direct I/O。 |
| **Write-Through (即時寫入實體碟)**<br>`Write-Through (Immediate flush)` | `write_through` | 核取方塊 (`CHECKBOX`)<br>`ID_WRITE_THROUGH` | 預設：`關閉` (`false`) | 啟用 Win32 `FILE_FLAG_WRITE_THROUGH` 旗標。<br>強制要求磁碟控制器略過硬碟內部寫入快取，直接寫入非揮發性實體磁碟。 |
| **傳輸速度限制**<br>`Speed limit (MB/s, 0 = unlimited)` | `speed_limit_bytes_per_sec` | 數值拖曳下拉框<br>`ID_SPEED_LIMIT` | 預設：`0 (無限制)`<br>範圍：`0` ~ `10000` MB/s<br>預選值：0, 10, 25, 50, 100, 250, 500 | 頻寬節流調節器（Bandwidth Throttle）。在串流迴圈中動態計算微秒級延遲，將寫入速率壓制在設定上限內。 |
| **低 I/O 優先權 (不干擾前台)**<br>`Low I/O (Prioritize other apps)` | `low_io` | 核取方塊 (`CHECKBOX`)<br>`ID_LOW_IO` | 預設：`關閉` (`false`) | **對應 FastCopy 的 Low I/O 選項**：<br>透過 Win32 `SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST)`，將傳輸工作執行緒優先權降至最低，避免在大規模複製或校驗時搶佔 CPU 與 I/O，確保前台遊戲、辦公軟體絕對順暢。 |
| **預先配置磁碟空間 (減少磁碟破碎)**<br>`Pre-allocate space (reduce fragmentation)` | `preallocate_space` | 核取方塊 (`CHECKBOX`)<br>`ID_PREALLOCATE_SPACE` | 預設：`開啟` (`true`) | **對應 FastCopy 的 PreAllocate 選項**：<br>在向目的地寫入前，先呼叫 Win32 `SetFilePointerEx` 與 `SetEndOfFile` 預先向 NTFS 檔案系統分配連續叢集空間，大幅降低大檔案磁碟破碎率，並能及早發現磁碟空間不足（`ERROR_DISK_FULL`）。 |
| **校驗錯誤處置動作**<br>`Action on verify error` | `at_verify_error` | 下拉式選單 (`COMBOBOX`)<br>`ID_AT_VERIFY_ERROR` | 預設：`重新命名錯誤檔案` (`Rename`)<br>選單：<br>1. 重新命名錯誤檔案 (`rename`)<br>2. 刪除目的檔案 (`delete`)<br>3. 標記時間為 1980 年 (`timestamp1980`)<br>4. 保留檔案無動作 (`none`) | **對應 FastCopy 的 At Verify Error 設定**：<br>當 SHA-256 校驗發現來源與目的地雜湊值不一致時採取的保護動作：<br>• `rename`：將目的檔自動重新命名為 `.sc_verify_err`，方便手動比對。<br>• `delete`：立即安全刪除壞檔。<br>• `timestamp1980`：將檔案日期設定為 1980-01-01（FastCopy 經典標記法），以便批次篩選重新傳輸。<br>• `none`：保留損壞檔不做變更。 |

---

## Page 2: 過濾條件與規則 (Filters & Rules)

強大的萬用字元與屬性過濾引擎，可精準挑選要備份或排除的檔案與目錄。

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 控制項類型 | 預設值與格式 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- | :--- |
| **包含檔案**<br>`Include files` | `filter_include_files` | 單行文字框 (`EDIT`)<br>`ID_FILTER_INCLUDE` | 預設：`*` (全部包含)<br>格式範例：`*.jpg;*.png;*.doc*` | 白名單規則。使用分號（`;`）分隔的多個副檔名或萬用字元（`*`、`?`）。只有檔名符合至少一項條件者才會加入傳輸清單。 |
| **排除檔案**<br>`Exclude files` | `filter_exclude_files` | 單行文字框 (`EDIT`)<br>`ID_FILTER_EXCLUDE` | 預設：空字串 (不排除)<br>格式範例：`*.tmp;*.bak;Thumbs.db` | 黑名單規則。優先權高於包含清單。只要符合排除條件（如暫存檔、縮圖資料庫）一律直接略過。 |
| **排除資料夾**<br>`Exclude folders` | `filter_exclude_folders` | 單行文字框 (`EDIT`)<br>`ID_FILTER_EXCLUDE_FOLDERS` | 預設：空字串<br>格式範例：`.git;node_modules;$RECYCLE.BIN` | 資料夾黑名單。目錄掃描器（`scan_directory`）在遇到符合名稱的目錄時，**完全不進入遍歷**（Prune Subtree），節省大量遞迴掃描百萬小檔案的時間。 |
| **最小檔案大小**<br>`Min file size (KiB, 0 = none)` | `filter_min_size_bytes` | 數值下拉框<br>`ID_FILTER_MIN_SIZE` | 預設：`0` (不設限)<br>單位：KiB | 體積下限過濾。小於指定位元組大小的檔案自動忽略（例如過濾 0 Byte 空檔）。 |
| **最大檔案大小**<br>`Max file size (MiB, 0 = none)` | `filter_max_size_bytes` | 數值下拉框<br>`ID_FILTER_MAX_SIZE` | 預設：`0` (不設限)<br>單位：MiB | 體積上限過濾。大於指定位元組大小的檔案自動忽略（例如避免備份過大 ISO/VHD 映象檔）。 |
| **起始修改日期**<br>`From date` | `filter_from_date` | 單行文字框 (`EDIT`)<br>`ID_FILTER_FROM_DATE` | 預設：空字串<br>格式：`YYYY-MM-DD` 或 `YYYY-MM-DD HH:MM:SS` | 時間下限過濾。僅傳輸最後修改時間（LastWriteTime）在該時間點**之後**的檔案。 |
| **截止修改日期**<br>`To date` | `filter_to_date` | 單行文字框 (`EDIT`)<br>`ID_FILTER_TO_DATE` | 預設：空字串<br>格式：`YYYY-MM-DD` 或 `YYYY-MM-DD HH:MM:SS` | 時間上限過濾。僅傳輸最後修改時間在該時間點**之前**的檔案。 |
| **略過空資料夾**<br>`Skip empty directories` | `skip_empty_dirs` | 核取方塊 (`CHECKBOX`)<br>`ID_SKIP_EMPTY_DIRS` | 預設：`關閉` (`false`) | **對應 FastCopy 的 Skip Empty Dir 選項**：<br>當啟用過濾條件或掃描目錄樹時，若來源資料夾不包含任何合格檔案（或子目錄皆為空），則在目的端**絕不建立空的殘留資料夾**，保持目的端結構乾淨。 |

---

## Page 3: 檔案系統與 NTFS 特性 (Filesystem & NTFS)

深入 Windows 檔案系統底層特性的設定，包括時間戳記、隱藏/系統/唯讀屬性、NTFS 安全描述元 ACL、串流資料流 ADS、符號連結以及軍規覆寫清除。

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- | :--- |
| **保留時間戳記**<br>`Preserve timestamps` | `preserve_timestamps` | 核取方塊 (`CHECKBOX`)<br>`ID_TIMESTAMPS` | 預設：`開啟` (`true`) | 檔案複製完成後，呼叫 Win32 `SetFileTime` 將來源檔案的「建立時間 (CreationTime)」、「最後存取時間 (LastAccessTime)」與「最後修改時間 (LastWriteTime)」精確還原至目的端。 |
| **保留檔案屬性**<br>`Preserve attributes` | `preserve_attributes` | 核取方塊 (`CHECKBOX`)<br>`ID_ATTRIBUTES` | 預設：`開啟` (`true`) | 呼叫 Win32 `SetFileAttributesW` 保留檔案的 `READONLY`、`HIDDEN`、`SYSTEM`、`ARCHIVE` 等旗標。 |
| **強制覆蓋唯讀檔**<br>`Force overwrite read-only files` | `force_overwrite_readonly` | 核取方塊 (`CHECKBOX`)<br>`ID_FORCE_READONLY` | 預設：`開啟` (`true`) | 若目的端檔案具有 `FILE_ATTRIBUTE_READONLY`（唯讀屬性），標準覆蓋會觸發存取被拒（Access Denied）。開啟此選項後，SuperCopy 會在寫入前暫時清除唯讀屬性，完成寫入後再還原。 |
| **保留 NTFS 額外資料流**<br>`Preserve NTFS Alternate Data Streams (ADS)` | `preserve_ads` | 核取方塊 (`CHECKBOX`)<br>`ID_PRESERVE_ADS` | 預設：`關閉` (`false`) | 對應 FastCopy 的 `AltStream` 選項。透過 `FindFirstStreamW`/`FindNextStreamW` 列舉並複製附加在檔案上的 NTFS 具名資料流（例如網路下載安全標記 `:Zone.Identifier:$DATA`、檔案自定義元資料標籤）。 |
| **複製存取控制清單 (ACL)**<br>`Copy Access Control Lists (ACL)` | `preserve_acl` | 核取方塊 (`CHECKBOX`)<br>`ID_ACL` | 預設：`關閉` (`false`) | 透過 Win32 `GetNamedSecurityInfoW` 與 `SetNamedSecurityInfoW` 讀取並複製 NTFS 安全描述元（DACL，存取控制與使用者權限）。適用於企業網域檔案伺服器遷移。需要適當權限。 |
| **複製檔案擁有者**<br>`Copy file owner` | `preserve_owner` | 核取方塊 (`CHECKBOX`)<br>`ID_OWNER` | 預設：`關閉` (`false`) | 複製檔案擁有者與主要群組 SID（`OWNER_SECURITY_INFORMATION`）。在 Windows 上必須擁有系統管理員權限與 `SeRestorePrivilege` 特權。 |
| **符號連結與連接點處置**<br>`Symlinks / Junctions` | `symlink_policy` | 下拉式選單 (`COMBOBOX`)<br>`ID_SYMLINK_POLICY` | 預設：`略過` (`Skip`)<br>選單：<br>1. 略過 (`Skip`)<br>2. 複製為連結 (`Copy as link`)<br>3. 追蹤連結複製內容 (`Follow link`) | 處理 NTFS 符號連結（Symlink）與目錄連接點（Directory Junction / Reparse Point）：<br>• **略過**：防止遞迴死迴圈（如目錄連結指向父目錄）。<br>• **複製為連結**：在目的端建立相同的符號連結指標。<br>• **追蹤連結**：將連結背後真實實體檔案與資料夾複製至目的端。 |
| **安全抹除後刪除 (零填抹寫)**<br>`Wipe & Delete (Overwrite with zeros)` | `wipe_and_delete` | 核取方塊 (`CHECKBOX`)<br>`ID_WIPE_AND_DELETE` | 預設：`關閉` (`false`) | **對應 FastCopy 的 Wipe & Delete 選項**：<br>在執行刪除模式（DeleteAll）、同步孤立檔案清理或跨磁碟移動來源刪除時，先以 `0x00` 完整覆寫所有位元組並呼叫 `FlushFileBuffers` 強制刷回實體磁碟，最後才呼叫 `DeleteFileW`，防止任何資料救援軟體（Data Recovery）還原敏感檔案。 |

---

## Page 4: 運作行為與自動化 (Behavior & Automation)

設定視窗互動行為、背景託管、休眠防止、循序移動、同步優先刪除以及任務完成後觸發命令與 Webhook 通知。

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- | :--- |
| **最小化至系統通知區**<br>`Minimize to notification area` | `minimize_to_tray` | 核取方塊 (`CHECKBOX`)<br>`ID_MINIMIZE` | 預設：`關閉` (`false`) | 當使用者點擊主視窗右上角的最小化按鈕時，主視窗會從 Windows 工作列隱藏，並以圖示縮入右下角系統匣（System Tray）。 |
| **關閉按鈕最小化至通知區**<br>`Close button hides to notification area` | `close_to_tray` | 核取方塊 (`CHECKBOX`)<br>`ID_CLOSE_TO_TRAY` | 預設：`關閉` (`false`) | 點擊主視窗 [X] 關閉按鈕時，不會終止程序，而是自動轉入系統匣持續在背景執行，防止長達數小時的批次備份被誤按中斷。 |
| **顯示系統通知訊息**<br>`Show notifications` | `show_notifications` | 核取方塊 (`CHECKBOX`)<br>`ID_NOTIFICATIONS` | 預設：`開啟` (`true`) | 任務完成或發生致命錯誤時，在 Windows 右下角發出無干擾氣泡/橫幅通知（遵守無音效 Invariant 原則）。 |
| **完成時自動動作**<br>`Action on completion` | `on_completion` | 下拉式選單 (`COMBOBOX`)<br>`ID_ON_COMPLETION` | 預設：`無動作` (`None`)<br>選單：<br>1. 無動作 (`None`)<br>2. 顯示通知 (`Show notification`)<br>3. 電腦睡眠 (`Sleep`)<br>4. 電腦關機 (`Shutdown`) | 適用於無人值守夜間巨量備份任務。佇列全部執行完成後，自動執行休眠（`SetSuspendState`）或調用 Windows API 執行優雅關機。 |
| **移動前確認提示**<br>`Confirm before Move` | `confirm_on_move` | 核取方塊 (`CHECKBOX`)<br>`ID_CONFIRM_MOVE` | 預設：`開啟` (`true`) | 由於「移動」模式會永久刪除來源端的檔案，此選項會在啟動移動前跳出二次確認對話框，防範誤操作。 |
| **同步刪除前確認提示**<br>`Confirm before Sync deletion` | `confirm_on_sync_delete` | 核取方塊 (`CHECKBOX`)<br>`ID_CONFIRM_SYNC_DELETE` | 預設：`開啟` (`true`) | 「同步」模式會清理目的端存在但來源端已刪除的孤立檔案。此選項在清理前會提示將刪除的檔案清單，確保重要舊資料不被誤刪。 |
| **傳輸期間阻止系統睡眠**<br>`Prevent sleep during copy` | `prevent_sleep` | 核取方塊 (`CHECKBOX`)<br>`ID_PREVENT_SLEEP` | 預設：`開啟` (`true`) | **對應 FastCopy 的 Prevent Standby 選項**：<br>傳輸開始時自動調用 Win32 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`，防止 Windows 進入睡眠或待命模式導致傳輸中斷；任務結束或取消後自動恢復預設電源狀態。 |
| **循序移動 (及時釋放來源空間)**<br>`Serial move (delete source immediately)` | `serial_move` | 核取方塊 (`CHECKBOX`)<br>`ID_SERIAL_MOVE` | 預設：`關閉` (`false`) | **對應 FastCopy 的 Serial Move 選項**：<br>在移動模式下，每當單一檔案成功複製並驗證完成，立即刪除該來源檔案並清理已清空的父目錄，無需等待全體目錄樹傳輸完畢才批次刪除，大幅降低移動期間所需的雙倍硬碟空間。 |
| **同步前先刪除孤立檔案**<br>`Sync delete first (free space before copy)` | `sync_delete_first` | 核取方塊 (`CHECKBOX`)<br>`ID_SYNC_DELETE_FIRST` | 預設：`關閉` (`false`) | **對應 FastCopy 的 Sync Delete First 選項**：<br>在同步模式（Sync）開始拷貝新檔案前，先對目的端進行掃描並立即刪除多餘的孤立舊檔案，及早釋放目的磁碟空間，避免因磁碟空間不足導致後續複製失敗。 |
| **傳輸完成執行命令**<br>`Post-command` | `post_command` | 單行文字框 (`EDIT`)<br>`ID_POST_COMMAND` | 預設：空字串<br>格式範例：`powershell -File backup_done.ps1` | **對應 FastCopy 的 Post-Process Command**：<br>傳輸任務 100% 成功完成後，由 SuperCopy 在背景非同步啟動自訂腳本、批次檔（.bat/.ps1）或指令。 |
| **完成通知 Webhook URL**<br>`Webhook URL (HTTP POST notification)` | `webhook_url` | 單行文字框 (`EDIT`)<br>`ID_WEBHOOK_URL` | 預設：空字串<br>格式範例：`https://discord.com/api/webhooks/...` | **進階雲端自動化通知**：<br>任務完成時以 HTTP POST 發送 JSON 負載（含 `event`, `files`, `bytes`），無縫串接 Slack、Discord、Microsoft Teams 或自建 NAS 監控系統。 |

---

## Page 5: 系統整合 (Integration & Shell)

管理與 Windows 檔案總管（File Explorer）右鍵選單的無縫掛載與移除。

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 控制項類型 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- |
| **安裝檔案總管右鍵功能表**<br>`Install shell extension` | `ID_INSTALL_SHELL` | 按鈕 (`BUTTON`) | 於 Windows 登錄表（Registry）`HKCU\Software\Classes\` 下，為檔案、資料夾、背景空白處與磁碟機註冊右鍵快顯功能表項目：<br>• `用 SuperCopy 複製到...`<br>• `用 SuperCopy 移動到...`<br>支援多選項目作為參數傳入，純使用者等級（不需管理者權限）。 |
| **解除安裝檔案總管右鍵功能表**<br>`Uninstall shell extension` | `ID_REMOVE_SHELL` | 按鈕 (`BUTTON`) | 乾淨卸載並刪除登錄表中由 SuperCopy 新增的所有 Shell Verb 鍵值，零殘留。 |
| **右鍵選單安裝狀態**<br>`Status label` | `shell_status` | 靜態文字 (`STATIC`) | 即時檢測當前系統登錄表中 SuperCopy 擴充功能表的安裝狀態（顯示 `已安裝` 或 `未安裝`）。 |

---

## Page 6: 進階設定與安全性 (Advanced & Diagnostics)

包含實體硬碟拓撲自動識別、NonStop 錯誤跳過、預估總量、防毒軟體干擾排除、日誌路徑與記錄層級。

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- | :--- |
| **記錄檔路徑**<br>`Log file path` | `log_path` | 文字框 + 瀏覽按鈕<br>`ID_LOG_PATH`, `ID_BROWSE_LOG_PATH` | 預設：`%LOCALAPPDATA%\SuperCopy\logs\supercopy.log` | 指定傳輸日誌的儲存檔案位置。點擊「瀏覽」按鈕可開啟原生資料夾選擇器。若留空則自動使用上述標準 AppData 路徑。 |
| **記錄詳細層級**<br>`Log verbosity` | `log_verbosity` | 下拉式選單 (`COMBOBOX`)<br>`ID_LOG_VERBOSITY` | 預設：`1` (摘要)<br>範圍：`0` ~ `3`<br>0: 僅記錄錯誤 (`Errors only`)<br>1: 傳輸摘要 (`Summary`)<br>2: 記錄所有檔案 (`All transfers`)<br>3: 詳細偵錯 (`Verbose`) | 控制日誌輸出量：<br>• `0`：僅發生 I/O 失敗時才寫入。<br>• `1`：任務結束時寫入總檔案數、傳輸位元組、費時、平均速率。<br>• `2`：逐筆記錄每個檔案與目錄的處置（複製/略過/刪除）。<br>• `3`：包含重試時間戳記、雜湊值比對細節。 |
| **自動檢查更新**<br>`Check for updates on startup` | `check_for_updates` | 核取方塊 (`CHECKBOX`)<br>`ID_CHECK_UPDATES` | 預設：`開啟` (`true`) | 軟體啟動時於背景以 HTTPS 讀取更新資訊清單（Manifest JSON），檢測是否有相容的全新版本發佈。 |
| **更新來源 URL**<br>`Update feed URL` | `update_feed_url` | 單行文字框 (`EDIT`)<br>`ID_FEED_URL` | 預設 GitHub / 官方更新端點 | 自訂軟體更新檢查的 API 端點或伺服器 URL。 |
| **主視窗一律置頂**<br>`Keep main window always on top` | `always_on_top` | 核取方塊 (`CHECKBOX`)<br>`ID_ALWAYS_ON_TOP` | 預設：`關閉` (`false`) | 呼叫 Win32 `SetWindowPos(HWND_TOPMOST)`，使 SuperCopy 主進度視窗永遠浮動於其他視窗最上層，方便監控傳輸速率與剩餘時間。 |
| **NonStop 模式 (遇錯自動跳過不中斷)**<br>`NonStop (continue on errors without aborting)` | `non_stop` | 核取方塊 (`CHECKBOX`)<br>`ID_NON_STOP` | 預設：`關閉` (`false`) | **對應 FastCopy 中的 `NonStop (Ignore Errs)`**：<br>當隊列中某些檔案遇到無法讀取（如壞軌、獨占鎖定、權限不足）時，引擎會將該檔案標記為失敗並記錄至日誌，**絕不彈出錯誤對話框暫停或中止整個任務**，而是繼續傳輸後續檔案。適合無人值守複製。 |
| **預先掃描評估總量**<br>`Pre-scan estimation before copying` | `estimate_mode` | 核取方塊 (`CHECKBOX`)<br>`ID_ESTIMATE_MODE` | 預設：`關閉` (`false`) | **對應 FastCopy 中的 `Estimate FinishTime`**：<br>在正式複製位元組前，先以極速目錄遍歷掃描來源樹所有檔案大小與數量，藉此計算出精準的進度條百分比與剩餘時間（ETA）。若檔案數達數百萬且追求即點即傳，可將此項關閉以節省預先掃描耗時。 |
| **排除 Windows Defender 監控**<br>`Windows Defender exclusion during transfer` | `defender_bypass` | 核取方塊 (`CHECKBOX`)<br>`ID_DEFENDER_BYPASS` | 預設：`關閉` (`false`) | **高階防毒加速機制 (需系統管理員權限)**：<br>在傳輸進行期間，呼叫 Windows Defender API 將傳輸路徑暫時加入即時監控排除清單，防止 `MsMpEng.exe` (Antimalware Service Executable) 在每次磁區寫入時重複掃描導致 CPU 100% 滿載，大幅提升巨量檔案複製速度。傳輸完成後自動復原。 |
| **實體硬碟拓撲模式**<br>`Physical Drive Topology Mode` | `hdd_mode` | 下拉式選單 (`COMBOBOX`)<br>`ID_HDD_MODE` | 預設：`Auto`<br>選單：<br>1. `Auto` (自動偵測)<br>2. `Same HDD` (同磁碟循序乒乓)<br>3. `Diff HDD` (跨磁碟非同步管線) | **對應 FastCopy 核心物理架構 (Same HDD vs Diff HDD)**：<br>透過 Win32 `IOCTL_STORAGE_GET_DEVICE_NUMBER` 查詢來源端與目的端磁區的實體硬碟編號（Physical Drive ID）：<br>• **Same HDD (同實體硬碟)**：機械硬碟同一磁頭同時讀寫會導致頻繁尋道卡死（Head Thrashing）。此模式會先大區塊讀入記憶體，再連續寫入，大幅降低磁頭移動耗時。<br>• **Diff HDD (不同實體硬碟 / SSD)**：讀取與寫入可完全非同步並行，發揮磁碟匯流排最高傳輸極限。 |

---

## SuperCopy 與 FastCopy 對應矩陣

以下總結 FastCopy 的全部核心設定在 SuperCopy 中的對應實作與技術特性：

| FastCopy 設定項目 | SuperCopy 對應設定與分頁位置 | 實作機制與優勢 |
| :--- | :--- | :--- |
| **Buffer (I/O Unit / 緩衝區)** | **Page 1: 緩衝區大小 (`buffer_bytes`)** | 支援 1~64MB 環狀緩衝區，配合多執行緒集區發揮 NVMe/SSD 線速。 |
| **Low I/O (優先權調降)** | **Page 1: 低 I/O 優先權 (`low_io`)** | `SetThreadPriority(THREAD_PRIORITY_LOWEST)` 確保前台完全不卡頓。 |
| **PreAllocate (預先配置)** | **Page 1: 預先配置磁碟空間 (`preallocate_space`)** | `SetFilePointerEx` + `SetEndOfFile` 消除 NTFS 磁區破碎。 |
| **At Verify Error (校驗失敗處置)** | **Page 1: 校驗錯誤處置動作 (`at_verify_error`)** | 支援重新命名 `.sc_verify_err`、安全刪除、標記 1980 年時間戳或保留。 |
| **Direct I/O / OS Cache settings** | **Page 1: Direct I/O (`direct_io_enabled`)**<br>+ **門檻值 (`direct_io_threshold_bytes`)** | `FILE_FLAG_NO_BUFFERING` 繞過 Windows 系統快取，防爆 RAM。 |
| **Skip Empty Dir (略過空目錄)** | **Page 2: 略過空資料夾 (`skip_empty_dirs`)** | 掃描時自動略過無合格內容之空資料夾，目的端零空目錄殘留。 |
| **AltStream (NTFS 串流資料流)** | **Page 3: 保留 NTFS 額外資料流 (`preserve_ads`)** | 複製 NTFS 具名資料流（如 `:Zone.Identifier:$DATA` 與檔案元資料）。 |
| **ACL (存取控制權限)** | **Page 3: 複製存取控制清單 (`preserve_acl`)** | 完整複製 NTFS DACL 安全描述元權限。 |
| **Wipe & Delete (零填抹除)** | **Page 3: 安全抹除後刪除 (`wipe_and_delete`)** | 刪除前以 `0x00` 完整覆寫所有位元組並刷盤，防資料救援還原。 |
| **Prevent Standby (防止休眠)** | **Page 4: 傳輸期間阻止系統睡眠 (`prevent_sleep`)** | `SetThreadExecutionState` 確保背景長任務不被 Windows 睡眠中斷。 |
| **Serial Move (循序移動)** | **Page 4: 循序移動 (`serial_move`)** | 每拷貝一檔立即刪除來源並清空母夾，大幅減少磁碟暫存空間。 |
| **Sync Delete First (優先清理)** | **Page 4: 同步前先刪除孤立檔案 (`sync_delete_first`)** | 拷貝新檔前優先清理目的端舊孤立檔，騰出磁碟空間防滿盤。 |
| **Post-Process Command** | **Page 4: 傳輸完成執行命令 (`post_command`)** | 100% 成功完成後自動執行自訂腳本或指令。 |
| **Webhook Notification** | **Page 4: 完成通知 Webhook URL (`webhook_url`)** | 完成時非同步 HTTP POST 發送 JSON 負載至 Slack/Discord/Teams。 |
| **Shell Extension (右鍵選單)** | **Page 5: 系統整合 (`ID_INSTALL_SHELL`)** | 一鍵於登錄表註冊/反註冊 Windows 檔案總管右鍵功能表。 |
| **NonStop (Ignore Errs)** | **Page 6: NonStop 模式 (`non_stop`)** | 遇錯自動計入 `failed_files` 並記錄詳細日誌，傳輸佇列不中斷。 |
| **Estimate FinishTime** | **Page 6: 預先掃描評估總量 (`estimate_mode`)** | 預先遞迴統計檔案數量與位元組總量，提供精確進度條與 ETA 估算。 |
| **Drive Topology (Same/Diff HDD)** | **Page 6: 實體硬碟拓撲模式 (`hdd_mode`)** | `IOCTL_STORAGE_GET_DEVICE_NUMBER` 智慧判斷同碟尋道與跨碟並行管線。 |

---

## P2P 區網與外網串流傳輸 (`lan_transport_mode`)

| 控制項名稱 (UI 標籤) | 內部欄位名稱 | 預設值與選項 | 功能與技術機制說明 |
| :--- | :--- | :--- | :--- |
| **傳輸協定模式**<br>`Transport protocol mode` | `lan_transport_mode` (`lanTransportMode`) | 預設：`duplex`<br>選單：`duplex`、`auto`、`udp`、`tcp` | • `duplex`（**單一全雙工串流，預設**）：WAN 與 LAN 皆透過單一 TCP Socket 進行雙向多工串流（控制、檔案與剪貼簿共享同連線），雙方可同時互傳並自動對舊版降級相容。<br>• `auto`：區網優先使用 UDP RUDP，阻擋時降級 TCP。<br>• `udp`：區網 RUDP 滑動視窗模式。<br>• `tcp`：傳統多執行緒多連線 TCP（WAN `SCW2`）。<br>詳見 [p2p-streaming-protocol.md](p2p-streaming-protocol.md)。 |

