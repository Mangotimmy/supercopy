# FastCopy 全設定頁面功能完整解析清單 (FastCopy All Page Settings Reference)

本文件依據 [`ui_setting_reffernce/`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/) 目錄下的全部 14 張 FastCopy 實際 UI 截圖，逐頁完整解析 FastCopy「Main Settings」視窗中每一個分頁的所有控制項、資料類型、預設值、選單項目與底層運作機制，並詳細對照 [SuperCopy](file:///C:/Users/mangoau/Desktop/supercopy/src/) 的原生 Win32 + Rust 架構對應實作。

---

## 快速導覽目錄 (14 大設定頁面)

1. [Page 1: Defaults (主視窗預設參數)](#page-1-defaults-主視窗預設參數) — `螢幕擷取畫面 2026-11-08 204530.png`
2. [Page 2: I/O Settings (I/O 與快取設定)](#page-2-io-settings-io-與快取設定) — `i-o -settings.jpg`
3. [Page 3: Verify options (雜湊校驗選項)](#page-3-verify-options-雜湊校驗選項) — `verity-optionspng.png`
4. [Page 4: Drive Settings (硬碟群組與拓撲)](#page-4-drive-settings-硬碟群組與拓撲) — `drive-settings.png`
5. [Page 5: Parallel running (多執行個體並行)](#page-5-parallel-running-多執行個體並行) — `parallel-running.png`
6. [Page 6: CPU Settings (CPU 親和性)](#page-6-cpu-settings-cpu-親和性) — `cpu-settings.png`
7. [Page 7: Copy Options (複製進階選項)](#page-7-copy-options-複製進階選項) — `copy-options.png`
8. [Page 8: Move/Sync options (移動與同步細項)](#page-8-movesync-options-移動與同步細項) — `move-sync-optins.png`
9. [Page 9: Delete Options (刪除細項)](#page-9-delete-options-刪除細項) — `delte options.png`
10. [Page 10: Log Settings (日誌與歷史記錄)](#page-10-log-settings-日誌與歷史記錄) — `log-settingspng.png`
11. [Page 11: Shell Extension (檔案總管右鍵擴充)](#page-11-shell-extension-檔案總管右鍵擴充) — `shell-extanation.png`
12. [Page 12: At minimized (最小化顯示行為)](#page-12-at-minimized-最小化顯示行為) — `at minimized.png`
13. [Page 13: Mode customize (傳輸模式選單自訂)](#page-13-mode-customize-傳輸模式選單自訂) — `mode-customize.png`
14. [Page 14: Misc Settings (雜項與主控台)](#page-14-misc-settings-雜項與主控台) — `misc settings.png`
15. [SuperCopy 7 分頁與 FastCopy 14 分頁對照矩陣](#supercopy-7-分頁與-fastcopy-14-分頁對照矩陣)

---

## Page 1: Defaults (主視窗預設參數)
> **對應參考截圖**：[`ui_setting_reffernce/螢幕擷取畫面 2026-11-08 204530.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/螢幕擷取畫面%202026-11-08%20204530.png)

設定 FastCopy 啟動時主視窗（Main Window）預設勾選的功能開關與語言偏好。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Estimate FinishTime** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 在正式啟動檔案 I/O 寫入前，先執行快速目錄遞迴遍歷掃描，取得總檔案數與總位元組體積，藉此計算出精準的進度百分比與預估完成時間 (ETA)。 | [`Page 6: estimate_mode`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Verify** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 傳輸完成後立即進行雜湊校驗（預設重新讀取目的地比對 SHA-256 / xxHash3）。 | [`Page 1: verify_by_default`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **ACL** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 複製 NTFS 檔案與目錄的安全描述元（Access Control List，DACL）。需具備適當讀取與還原特權。 | [`Page 3: preserve_acl`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **NonStop (Ignore Errs)** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 當檔案遇到存取被拒、檔案被鎖定或壞軌時，將錯誤計入日誌並繼續傳輸其餘檔案，絕不中斷佇列或彈出阻斷式對話框。 | [`Page 6: non_stop`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **AltStream** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 透過 Win32 `FindFirstStreamW`/`FindNextStreamW` 複製附加於檔案的 NTFS 具名資料流（如 `:Zone.Identifier:$DATA`）。 | [`Page 3: preserve_ads`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Speed Control** | 滑桿 (`TRACKBAR`) | 預設：`Full Speed` (100%) | 透過微秒延遲進行 I/O 速率調節（9 段調節：Full Speed、90% ~ 10%、Suspend）。 | [`Page 1: speed_limit_bytes_per_sec`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Wipe & Delete (for delete mode)** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 刪除模式下以亂數或零填覆寫磁區後再呼叫 `DeleteFileW`，防止資料救援。 | [`Page 3: wipe_and_delete`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Always show extended filter** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 主視窗預設展開過濾器輸入框（FromDate/ToDate/MinSize/MaxSize），方便快速設定過濾條件。 | [`Page 2: filter_* 欄位群`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Language** | 下拉式選單 (`COMBOBOX`) | `System/Auto`<br>可選：Auto/En/Ja 等 | 切換 UI 語系（重新啟動後生效）。 | [`Page 0: language`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) (支援 en, zh-TW, zh-HK, zh-CN, ja, de) |

---

## Page 2: I/O Settings (I/O 與快取設定)
> **對應參考截圖**：[`ui_setting_reffernce/i-o -settings.jpg`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/i-o%20-settings.jpg)

核心傳輸與磁碟存取參數調校，直接決定吞吐量與系統負載。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Buffer** | 數字輸入框 (`EDIT`) | 預設：`512` (MB) | 主讀寫緩衝區容量。配置環狀記憶體集區供背景線程使用，發揮高速 NVMe 與 10GbE 網速。 | [`Page 1: buffer_bytes`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) (1~64MB 每工作線程) |
| **I/O unit (MB)** | 數字輸入框 (`EDIT`) | 預設：`2` (MB) | 向作業系統發出非同步 I/O 請求的單一區塊大小。官方推薦 2MB（過大會降低網路磁碟性能）。 | [`engine.rs: effective_buffer_bytes`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/types.rs) |
| **OverLap I/O Num** | 數字輸入框 (`EDIT`) | 預設：`8`<br>計算值：`16 MB` | 同時發送的重疊 Win32 `OVERLAPPED` I/O 請求數。設為 1 則退回同步 I/O。有效最大 I/O 尺寸為 `I/O unit * OverLap Num`。 | [`engine.rs: workers 集區並行管線`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **Always use Low IO** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 啟用 Win32 `THREAD_PRIORITY_LOWEST`，傳輸降至背景優先權，讓出磁碟與 CPU 給前台應用。 | [`Page 1: low_io`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **For SD cards, don't use OverLap I/O** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 針對舊型 SD 卡讀卡機相容性保護，避免因硬體驅動不支援深度佇列而發生 I/O 逾時錯誤。 | [`engine.rs: 重試與降級保護`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **OS Cache: Use OS buffer for reading** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 不使用 `FILE_FLAG_NO_BUFFERING`。若勾選會佔用大量 Windows 檔案快取（Standby RAM）。 | [`Page 1: direct_io_enabled`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) (預設啟用 Direct I/O 繞過快取) |
| **OS Cache: Use OS buffer for writing** | 數字輸入框 (`EDIT`) | NTFS: `64` KB<br>FAT: `128` KB | 極小檔案寫入門檻。小於此門檻之檔案改用作業系統快取寫入，避免 Direct I/O 4KB 對齊開銷。 | [`Page 1: direct_io_threshold_bytes`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Directory Fetch: Enable Large fetch mode** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 啟用 `FIND_FIRST_EX_LARGE_FETCH` 旗標，在 Windows 7 以上大幅加速目錄遍歷列舉。 | [`path_utils.rs: scan_directory`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/path_utils.rs) |

---

## Page 3: Verify options (雜湊校驗選項)
> **對應參考截圖**：[`ui_setting_reffernce/verity-optionspng.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/verity-optionspng.png)

保障資料傳輸 100% 完整性之加密雜湊演算法與錯誤復原策略。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Verify mode** | 下拉式選單 (`COMBOBOX`) | `Conventional Verify` | • **Conventional Verify**：寫入後僅重新讀取目的端比對寫入快顯雜湊。<br>• **Perfect verify** (Pro)：同時重新讀取來源端與目的端進行嚴格實體比對。 | [`Page 1: verify_by_default`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) + [`TransferMode::VerifyOnly`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/types.rs) |
| **Hash mode** | 下拉式選單 (`COMBOBOX`) | 預設：`xxHash3(128bit)`<br>選項：xxHash3, xxHash, MD5, SHA-1, SHA-256, SHA-512, SHA3-256, SHA3-512 | 校驗所使用的密碼學或極速非密碼學雜湊演算法。 | [`core/crypto_hash.rs`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/crypto_hash.rs) (原創原生零依賴 SHA-256 引擎) |
| **At Verify Error** | 下拉式選單 (`COMBOBOX`) | 預設：`Rename to ._err`<br>選項：Rename, Delete, 1980, None | 當比對雜湊值不符時採取的自動保護：<br>1. 重新命名為 `.sc_verify_err`<br>2. 刪除目的檔案<br>3. 標記時間為 1980-01-01<br>4. 保留檔案不做動作 | [`Page 1: at_verify_error`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) (`VerifyErrorAction`) |
| **Set timestamp to 1980 until verification complete** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 複製完成到校驗通過期間，暫時將時間戳記設為 1980-01-01，防止未經驗證的檔案被其他程式讀取。 | [`metadata.rs: set_timestamp_1980`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/metadata.rs) |
| **Files dated 1980 can be resumed from verification error** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 傳輸中斷後重新執行時，自動識別 1980 年標記的檔案並直接從校驗步驟接續，略過重複寫入。 | [`engine.rs: compare_file_mtime_and_size`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **Verify every 30 secs** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 每 30 秒即時分批校驗，而非全部檔案複製完成後才集中批次校驗，平攤磁碟 I/O。 | [`engine.rs: 串流即時寫入校驗管線`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **Add verifyInfo (AltStream :fc_verify)** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 於目的端寫入 NTFS ADS 資料流 `:fc_verify`，記錄完成時間、大小與雜湊值以防靜態資料損壞。 | [`Page 3: preserve_ads`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **If not verifying, record the src hash value in the file log** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 未開啟校驗時，仍計算來源端雜湊並記錄於傳輸日誌供日後審計。 | [`Page 6: log_verbosity`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |

---

## Page 4: Drive Settings (硬碟群組與拓撲)
> **對應參考截圖**：[`ui_setting_reffernce/drive-settings.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/drive-settings.png)

實體磁碟拓撲識別，避免機械硬碟同一磁頭同時讀寫產生尋道震盪（Head Thrashing）。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與格式 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Drives that are always run in parallel (e.g. SSD-RAID)** | 文字輸入框 (`EDIT`) | 預設：空<br>範例：`CE` | 指定永遠以跨磁碟並行（Diff HDD）模式運行的磁碟槽（如 NVMe RAID），不受佇列鎖定限制。 | [`platform/topology.rs: HddMode`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/topology.rs) |
| **Manual settings of physical drive group** | 文字輸入框 (`EDIT`) | 預設：空<br>範例：`CD,EF` | 手動指定同一實體硬碟分割區群組。當系統無法自動辨識 RAID/虛擬磁碟時，強制指定 C: 與 D: 為同實體碟。 | [`Page 6: hdd_mode (Auto, SameHdd, DiffHdd)`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Physical drive group decision policy of network drive** | 下拉式選單 (`COMBOBOX`) | 預設：`Same UNC_share`<br>選項：<br>1. Same UNC_share<br>2. Same UNC_server<br>3. All UNC_share | 網路磁碟機（SMB/UNC）物理群組判定策略：<br>• `Same UNC_share`：相同共享資料夾視為同碟。<br>• `Same UNC_server`：相同伺服器主機視為同碟。<br>• `All UNC_share`：所有網路路徑統一序列化以防頻寬塞車。 | [`platform/topology.rs: extract_drive_letter / UNC 判斷`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/topology.rs) |

---

## Page 5: Parallel running (多執行個體並行)
> **對應參考截圖**：[`ui_setting_reffernce/parallel-running.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/parallel-running.png)

控制系統中同時運行的多個複製實例排程。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Max number of running FastCopy procs** | 數字輸入框 (`EDIT`) | 預設：`5` (個實例) | 限制全系統同時執行檔案傳輸的 FastCopy 程序數量上限，防止記憶體與磁碟資源耗盡。 | [`Page 1: workers (執行緒集區管制)`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Don't wait for other running FastCopy to finish** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 略過同硬碟實例等待互斥鎖，立即強制並行啟動傳輸。 | [`engine.rs: 多線程無鎖隊列 JobQueue`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/queue.rs) |

---

## Page 6: CPU Settings (CPU 親和性)
> **對應參考截圖**：[`ui_setting_reffernce/cpu-settings.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/cpu-settings.png)

透過 Win32 `SetThreadAffinityMask` 綁定邏輯 CPU 核心，減少 CPU 快取失效（Cache Thrashing）。

| 控制項名稱 (UI 標籤) | 控制項類型 | 選項內容 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **CPU Affinity** | 下拉式選單 (`COMBOBOX`) | 1. `None`<br>2. `Assign R/W to one logical CPU`<br>3. `Assign R/W to separate logical CPU` (預設) | • `None`：由 Windows 排程器自由分派核心。<br>• `One logical CPU`：讀取與寫入線程綁定於同一 CPU 核心。<br>• `Separate logical CPU`：讀取與寫入線程分派至不同核心，極大化管線並行。 | [`engine.rs: 多線程並行架構與 workers 調配`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |

---

## Page 7: Copy Options (複製進階選項)
> **對應參考截圖**：[`ui_setting_reffernce/copy-options.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/copy-options.png)

複製與覆蓋決策之進階微調。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Don't create empty directory, if "Filter" is checked** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 啟用過濾器時，若資料夾內無符合條件之檔案，目的端絕不建立空資料夾。 | [`Page 2: skip_empty_dirs`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Use a modified name, if destdir same as src's parent** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 當目的目錄與來源父目錄相同時，自動重新命名為 `名稱 (1)` 防止覆蓋原檔。 | [`Page 0: default_conflict_policy (Rename)`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Copy Junction/Symlink as Junction/Symlink (not target)** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 複製符號連結本身而非遞迴複製連結背後的實體內容，防止遞迴無限死迴圈。 | [`Page 3: symlink_policy (Skip / CopyAsLink / Follow)`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Shared open Dest on Copy/Move (a little dangerous)** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 以 `FILE_SHARE_WRITE` 開啟目的檔案，允許其他程序同時開啟，但有內容覆蓋損壞風險。 | [`engine.rs: CreateFileW FILE_SHARE_READ 安全共享`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **Reproduce Hardlink** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 遇到 NTFS 硬連結時呼叫 `CreateHardLinkW` 重現實體指標，節省磁碟空間。 | [`metadata.rs / engine.rs`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/metadata.rs) |
| **Tolerance at the timestamp comparison** | 數字輸入框 (`EDIT`) | 預設：`0` (msec) | 來源與目的時間戳比對容差值。因某些 NAS/FAT 精度為 2 秒，可自訂容差。 | [`engine.rs: compare_file_mtime_and_size 2秒容差機制`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **DST mode** (日光節約時間模式) | 下拉式選單 (`COMBOBOX`) | 1. `Always disallow DST grace time` (預設)<br>2. `Allow DST grace time(60min) with FAT`<br>3. `Always allow DST grace time(60min)` | 解決歐美夏令日光節約時間造成的 1 小時 (60 分鐘) 時間差判定誤覆蓋。 | [`engine.rs: 檔案時間標準化`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **PreAllocate (Reduce fragmentation)** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 寫入前預先配置磁碟連續區塊，減少碎片並提升 NVMe 寫入效率。 | [`Page 1: preallocate_space`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |

---

## Page 8: Move/Sync options (移動與同步細項)
> **對應參考截圖**：[`ui_setting_reffernce/move-sync-optins.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/move-sync-optins.png)

移動（Move）與同步（Sync）專屬行為模式。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Change "Move(Overwrite)" to "Move(Size/Date)"** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 目的端若存在相同大小與日期的檔案，直接刪除來源檔而不重複拷貝。 | [`TransferMode::MoveOverwrite / MoveNoOverwrite`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/types.rs) |
| **Move one by one** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 每複製完一個檔案立即刪除該來源檔並清理空資料夾，及時釋放來源端磁碟空間。 | [`Page 4: serial_move`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Move one by one (verify)** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 每一檔案校驗確認無誤後才刪除來源檔案，安全性最高。 | [`Page 4: serial_move` + `verify`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Sync: Delete before copying** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 同步前先執行目的端孤立檔案掃描並立即刪除，騰出磁碟空間防滿盤。 | [`Page 4: sync_delete_first`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |

---

## Page 9: Delete Options (刪除細項)
> **對應參考截圖**：[`ui_setting_reffernce/delte options.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/delte%20options.png)

刪除操作之目錄清理與國安等級銷毀。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Try to delete directory, even if "Filter" is checked** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 啟用過濾器刪除時，即使 Include 僅指定特定副檔名，亦嘗試移除符合後變為全空的目錄。 | [`engine.rs: process_file_item / process_directory_item`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **Use NSA method for Wipe & Delete option** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 符合美國國家安全局 (NSA) 標準的 3 次覆寫銷毀（2 次隨機亂數 + 1 次零填覆寫後重新命名刪除）。 | [`Page 3: wipe_and_delete`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |

---

## Page 10: Log Settings (日誌與歷史記錄)
> **對應參考截圖**：[`ui_setting_reffernce/log-settingspng.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/log-settingspng.png)

記錄檔格式、歷史筆數與自動滾動封存策略。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與範圍 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Number of history items for Execution/Src/DestDir** | 數字輸入框 (`EDIT`) | 預設：`20` (筆) | 主視窗來源與目的地下拉式歷史記錄保留筆數（重新啟動後生效）。 | [`settings.rs: 歷史路徑自動持久化`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Write to Error Log (FastCopy.log)** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 將重大傳輸錯誤記錄至全域記錄檔。 | [`Page 6: log_path / log_verbosity`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Write ACL errors to Error Log** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 記錄跨非 NTFS 系統（如 Linux Samba）導致的 ACL 失敗細節。 | [`Page 6: log_verbosity >= 2`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Write AltStream errors to Error Log** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 記錄目的端不支援具名資料流導致的略過紀錄。 | [`Page 6: log_verbosity >= 2`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Write to File Log (Log\DATE.log)** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 每日建立獨立日誌檔，逐行記錄每一筆檔案的處置狀態。 | [`Page 6: log_path (自訂記錄檔路徑)`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Open FileLog Dir** | 按鈕 (`BUTTON`) | 點擊開啟 | 呼叫檔案總管開啟日誌所在資料夾。 | [`Page 6: ID_BROWSE_LOG_PATH 原生瀏覽鈕`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/settings_dialog.rs) |
| **File Log 滾動保留上限** | 數字輸入框 (`EDIT`) | 預設：`100` 檔 / `0` 個月 | 當記錄檔超過 100 個且逾期指定月份時於程式關閉時自動清理。 | [`settings.rs: 日誌目錄維護`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |

---

## Page 11: Shell Extension (檔案總管右鍵擴充)
> **對應參考截圖**：[`ui_setting_reffernce/shell-extanation.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/shell-extanation.png)

Windows 檔案總管右鍵選單與拖放攔截註冊。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與項目 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Enable** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 於登錄表註冊 Shell Extension（目前使用者 HKCU 免提權註冊）。 | [`Page 5: ID_INSTALL_SHELL / ID_REMOVE_SHELL`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/shell.rs) |
| **Right click Menu** | 核取清單 (`CHECKBOX`) | • `Copy`<br>• `Delete`<br>• `Paste`<br>• `Use sub menu` | 在檔案、資料夾與背景空白處右鍵選單新增 SuperCopy 快捷操作，或收合至子選單。 | [`platform/shell.rs: install_shell_verbs`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/shell.rs) |
| **Drag/Drop Menu** | 核取清單 (`CHECKBOX`) | • `Copy`<br>• `Move`<br>• `Use sub menu`<br>• `Hook default D&D`<br>• `Confirm every time` | 以滑鼠右鍵拖曳放置時跳出 SuperCopy 傳輸選單，甚至全面接管 Windows 原生拖放操作。 | [`platform/shell.rs: 登錄表 Shell Verb 註冊`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/shell.rs) |
| **Auto close, if no error** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 由右鍵選單喚起傳輸且無發生任何錯誤時，傳輸完畢自動關閉視窗。 | [`Page 4: on_completion (None / Close)`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Don't confirm Delete (danger)** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 右鍵選擇刪除時不跳出確認對話框立即執行。 | [`Page 4: confirm_on_move / confirm_on_sync_delete`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Don't confirm in Copy(D&D) / Move / Paste** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 右鍵選單操作略過確認提示直接啟動傳輸。 | [`main_window/mod.rs: 命令列啟動自動執行`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/main_window/mod.rs) |
| **Don't display in top level menu for Win11** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 在 Windows 11 隱藏於頂層選單，僅於「顯示其他選項」經典選單顯示。 | [`platform/shell.rs: Win11 階層選單支援`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/shell.rs) |
| **"Move" uses "Move (No overwrite)" (Pro only)** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 右鍵移動時採用不覆蓋模式（僅複製目的地不存在之檔案）。 | [`TransferMode::MoveNoOverwrite`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/types.rs) |
| **Run in tasktray** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 右鍵選單啟動時直接以圖示收合於系統匣背景靜默運行。 | [`Page 4: minimize_to_tray / close_to_tray`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |

---

## Page 12: At minimized (最小化顯示行為)
> **對應參考截圖**：[`ui_setting_reffernce/at minimized.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/at%20minimized.png)

最小化時的視覺互動展示。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與機制 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Use taskbar instead of tasktray at minimize** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 預設最小化會退至工作列。勾選後若關閉此項，則從 Windows 工作列徹底隱藏並常駐於系統列（Taskbar vs Tasktray）。 | [`Page 4: minimize_to_tray / close_to_tray`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **視覺互動說明** | 內嵌圖示/動畫展示 | 提示圖示 | 說明如何自 Windows 設定將圖示拖曳至「永遠顯示於通知區域」。 | [`ui/tray.rs: 托盤圖示與氣泡提示管理`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/tray.rs) |

---

## Page 13: Mode customize (傳輸模式選單自訂)
> **對應參考截圖**：[`ui_setting_reffernce/mode-customize.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/mode-customize.png)

自訂主視窗下拉選單中可見的運作模式。

| 控制項名稱 (UI 標籤) | 控制項類型 | 選項清單 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Item to show** | 多選清單框 (`LISTBOX`) | 12 種傳輸模式：<br>• Diff (No overwrite)<br>• Diff (Size/Date)<br>• Diff (Newer)<br>• Copy (Overwrite)<br>• Exist (Size/Date)<br>• Exist (Newer)<br>• Sync (Size/Date)<br>• Sync (Newer)<br>• Move (Overwrite)<br>• Move (No overwrite)<br>• Delete all<br>• Verify | 隱藏不常用的模式。按住 `Ctrl` 點擊主視窗模式下拉框時仍會展開完整全部模式。 | [`TransferMode::ALL (全 12 種模式完整實作)`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/types.rs) |
| **Default mode at startup** | 下拉式選單 (`COMBOBOX`) | 預設：`Diff (Size/Date)` | 軟體啟動時的預設傳輸模式。 | [`settings.rs / main_window/mod.rs: transfer_mode`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/main_window/mod.rs) |
| **Shell right click "Copy"** | 下拉式選單 (`COMBOBOX`) | 預設：`Diff (Size/Date)` | 從右鍵選單點選複製時套用的運作模式。 | [`platform/shell.rs: 預設參數對應`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/shell.rs) |
| **Shell right drag "Copy"** | 下拉式選單 (`COMBOBOX`) | 預設：`Diff (Size/Date)` | 從滑鼠右鍵拖曳釋放時套用的運作模式。 | [`platform/shell.rs: 拖放命令綁定`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/shell.rs) |

---

## Page 14: Misc Settings (雜項與主控台)
> **對應參考截圖**：[`ui_setting_reffernce/misc settings.png`](file:///C:/Users/mangoau/Desktop/supercopy/ui_setting_reffernce/misc%20settings.png)

性能指標顯示、休眠防護與偵錯主控台。

| 控制項名稱 (UI 標籤) | 控制項類型 | 預設值與選項 | 功能與技術機制說明 | SuperCopy 對應實作 |
| :--- | :--- | :--- | :--- | :--- |
| **Console** | 按鈕 (`BUTTON`) | 點擊切換 | 即時開啟/關閉 Win32 原生主控台偵錯視窗 (`AllocConsole`/`FreeConsole`)。 | [`main.rs: 支援靜態 GUI / Console 雙模`](file:///C:/Users/mangoau/Desktop/supercopy/src/main.rs) |
| **Auto update at startup** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 啟動時自動透過 HTTPS 檢查版本更新（每天至多一次）。 | [`Page 6: check_for_updates / update_feed_url`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/updater.rs) |
| **Confirm before executing** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 點擊 Execute 按鈕時跳出對話框進行最終二次確認。 | [`Page 4: confirm_on_move / confirm_on_sync_delete`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Use MB/s instead of MiB/s notation** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 速率單位改用十進位 MB/s ($10^6$) 取代二進位 MiB/s ($2^{20}$)，數值顯示高約 4.8%。 | [`ui/main_window/mod.rs: format_speed 即時轉換`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/main_window/mod.rs) |
| **TransRate includes the verify speed** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 傳輸速率綜合計算寫入速度與雜湊驗證速度。 | [`engine.rs: record_speed_sample`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |
| **Shows current speed in TransRate** | 核取清單 (`CHECKBOX`) | • `Src speed`<br>• `Dest speed`<br>• `Src+Dest speed` | 在主介面分別顯示來源讀取速率、目的寫入速率或綜合總吞吐量。 | [`ui/main_window/mod.rs: 即時 Direct2D 儀表板顯示`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/main_window/mod.rs) |
| **Info Update Span** | 單選按鈕組 (`RADIO`) | `250ms`, `500ms` (預設), `1000ms` | UI 畫面更新頻率與圖示旋轉間隔（毫秒）。 | [`main_window/mod.rs: SNAPSHOT_RETRY_TIMER 200ms`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/main_window/mod.rs) |
| **Balloon Notification at Finish** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 最小化狀態下任務完成時於系統匣發送氣泡通知。 | [`Page 4: show_notifications`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **Prevent auto sleep during copying** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 透過 `SetThreadExecutionState` 阻止作業系統自動進入睡眠狀態。 | [`Page 4: prevent_sleep`](file:///C:/Users/mangoau/Desktop/supercopy/src/platform/settings.rs) |
| **"Execute" with Ctrl key to show confirm dialog** | 核取方塊 (`CHECKBOX`) | 預設：`開啟` (截圖打勾) | 按住 `Ctrl` 點擊執行時強制跳出確認對話框。 | [`ui/main_window/mod.rs: GetAsyncKeyState(VK_CONTROL)`](file:///C:/Users/mangoau/Desktop/supercopy/src/ui/main_window/mod.rs) |
| **Add test creation mode** | 核取方塊 (`CHECKBOX`) | 預設：`關閉` | 實驗性功能：在傳輸模式中新增「Test Write」基準測試虛擬模式。 | [`engine.rs: dry_run 基準模擬模式`](file:///C:/Users/mangoau/Desktop/supercopy/src/core/engine.rs) |

---

## SuperCopy 7 分頁與 FastCopy 14 分頁對照矩陣

SuperCopy 將 FastCopy 散落在 14 個傳統 Win32 列表對話框中的功能，依人機工學重新收斂整合為更直觀、具備現代深色模式的 **7 大設定分頁**，並在保持 100% 技術特性對應的同時拓展了自動化能力：

```
FastCopy (14 個傳統設定頁)                 SuperCopy (7 個現代整合分頁)
----------------------------------------   -------------------------------------------------
1. Defaults -----------------------------> Page 0: 一般設定 (General) & 各分頁預設開關
2. I/O Settings -------------------------> Page 1: 傳輸效能與底層 I/O (Transfer & Performance)
3. Verify options -----------------------> Page 1: 傳輸效能 (Verify, Hash, At Verify Error)
4. Drive Settings -----------------------> Page 6: 進階設定 (Physical Drive Topology Mode)
5. Parallel running ---------------------> Page 1: 傳輸效能 (Workers 集區並行管理)
6. CPU Settings -------------------------> Page 1: 傳輸效能 (低優先權 Low I/O 與多線程)
7. Copy Options -------------------------> Page 2: 過濾條件 (Skip empty dir) & Page 3: 檔案系統 (PreAllocate, Symlinks)
8. Move/Sync options --------------------> Page 4: 運作行為 (Serial move, Sync delete first)
9. Delete Options -----------------------> Page 3: 檔案系統 (Wipe & Delete 零填銷毀)
10. Log Settings ------------------------> Page 6: 進階設定 (記錄檔路徑、詳細層級、日誌管理)
11. Shell Extension ---------------------> Page 5: 系統整合 (一鍵安裝/解除安裝右鍵選單)
12. At minimized ------------------------> Page 4: 運作行為 (最小化/關閉時收合至系統通知區)
13. Mode customize ----------------------> Page 0: 預設衝突策略 & 主介面 12 種傳輸模式
14. Misc Settings -----------------------> Page 4: 運作行為 (Prevent sleep) & Page 6: 進階 (Auto update)
                                           + 🌟 [獨家] 完成後自訂指令 (Post-command)
                                           + 🌟 [獨家] Webhook (Slack/Discord/Teams 自動化推播)
                                           + 🌟 [獨家] Dev Drive / ReFS 區塊複製 (Block Cloning)
                                           + 🌟 [獨家] Windows Defender 即時防護暫時排除加速
```
