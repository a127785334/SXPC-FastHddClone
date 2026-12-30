# Changelog — SXPC(三鈊電腦) FastHddClone (Zh-Tw)

本專案遵循語意化版本控制，授權條款為 **GNU GPL-3.0-or-later**。

## [1.0.0] - 2026-12-30（M4 + M5 完整候選版）
### 新增
- **Windows VSS 不重開機熱克隆 (`--vss` / GUI 勾選框)**：
  - 新增跨平台 `OverlayBlockDevice` 抽象層，將底層實體磁碟與凍結的 `Win32_ShadowCopy` 快照磁碟區無縫疊加，支援 **1:1 對烤與智慧克隆**。
  - 零新增靜態 DLL 依賴（透過 Windows 內建 CIM/PowerShell 建立並以 RAII 守衛確保先關控制代碼再清除快照），維持 WinPE 精簡環境完全相容。
- **離線無損 4K / 1MiB 對齊平移 (`align-4k` / `resume-align-4k` / GUI 按鈕)**：
  - 自動判斷安全搬移方向（向左前向 / 向右反向），絕不覆寫尚未讀取之資料。
  - 內建 **Write-Ahead Logging (WAL) 斷電保護日誌與 `xxh3` 暫存區塊校驗**，支援中途取消或斷電後一鍵續傳恢復。
  - 平移完成後自動同步 **GPT / MBR 起始 LBA** 與 **NTFS / FAT32 主備份 Boot Sector `HiddenSectors`**。
- **內建免 ADK「WinPE 開機隨身碟 / ISO 製作與注入器」（GUI `[WinPE 隨身碟/ISO]` + CLI `winpe-*`）**：
  - 純 Rust **ISO 9660 + Joliet (繁體中文長檔名) + El Torito (UEFI + Legacy BIOS 雙開機)** 與 FAT16 `efisys.bin` 串流產生器（零外部 `oscdimg` / ADK 依賴）。
  - 免安裝 Windows ADK，直接取用本機繁中 `Winre.wim` + 系統開機檔一鍵製作 **UEFI + Legacy BIOS 雙開機隨身碟 / ISO**（>32 GiB 自動切 8 GiB FAT32 + NTFS 資料區）。
  - 支援**非破壞性注入既有 WinPE 隨身碟或 `boot.wim` / 微PE `WEPE64.WIM`**（自動 `.sxpc.bak` 備份、保留既有外殼、遞迴注入 Intel VMD / NVMe / RAID `.inf` 驅動）。
  - 動態載入 `comdlg32.dll` / `shell32.dll` / `ole32.dll`，維持 **零新增靜態 DLL 依賴**。
- **繁體中文 WinPE 救援隨身碟 / ISO ADK 打包腳本與文件（M5）**：
  - 新增 `winpe/Build-SXPC-WinPE.ps1`（UTF-8 with BOM）、`winpe/drivers/README.txt` 與 `docs/WINPE_GUIDE.md`。
- **發布準備**：
  - 版本號升級至 `1.0.0`（`v1.0.0-Release`），更新 `CHANGELOG.md` 與完整 `README.md` 手冊，GitHub Actions 自動打包執行檔、說明文件、`winpe/` 腳本與 `SHA256SUMS.txt`。

## [0.3.0] - 2026-12-30（Milestone 3）
### 新增
- 唯讀 **NTFS `$Bitmap` 解析器**（同時支援 Resident 與 Non-Resident Data Runs + USA Fixup 驗證）與 **FAT32 FAT1 配置表掃描器**。
- **智慧克隆 — 小烤大**：跳過空白區塊提速、自動後移尾端 **WinRE 復原分割區**至 1MiB/4K 對齊尾端、擴展主分割區邊界並保留原 NTFS 一致性，Windows 端自動嘗試呼叫 `FSCTL_EXTEND_VOLUME`。
- **智慧克隆 — 大烤小**：雙重安全檢查（`已用空間 + 餘裕` 與 `尾端已配置叢集 + 備份 Boot Sector`），嚴禁靜默截斷尾端資料。
- **雙碟防衝突與一鍵開機引導修復**：自動重配 GPT Disk GUID / Unique GUID 或 MBR 簽章（保留開機碼）；工具列新增 `[修復開機引導]` 呼叫 `bcdboot.exe`。
- CLI 新增 `analyze-usage` 與 `smart-clone`。
### 修正
- 修正「關於 SXPC 三鈊電腦」視窗底部文字與按鈕重疊，新增**點擊開啟預設瀏覽器的 GitHub 超連結**與 **`[複製網址]`** 按鈕。
- 改善主視窗「系統碟」紅底白字徽章字型清晰度（`13px` `FW_NORMAL` `Microsoft JhengHei UI` + 加寬徽章）。

## [0.2.0] - 2026-12-30（Milestone 2）
### 新增
- 未格式化磁碟初始化（MBR / GPT）、強制 1MiB / 4K 對齊建區、三合一格式化（純 Rust FAT32 突破 **32 GiB** 上限至 2 TiB + Windows `fmifs.dll!FormatEx` NTFS/exFAT）。
- 無損 **MBR ↔ GPT 轉換**（轉換前安全預檢、VBR 偵測、`xxh3` `.sxpcbak` 回溯備份與 `restore-pt` 還原）。
- 內嵌官方名片 JPEG 自繪關於視窗（純 Rust 解碼）與橫幅 **`LINE @sxpc` 25×25 QR 碼**。
- CLI 新增 `init`、`create-part`、`format-fat32`、`convert`、`restore-pt`。

## [0.1.0] - 2026-12-30（Milestone 1）
### 新增
- Rust + 原生 Win32/GDI 自繪介面（`+crt-static` 零執行期依賴），支援至 Intel 第 4 代與更舊 CPU（x86_64 SSE2 基準 + 執行期 AVX2 偵測）。
- 類 DiskGenius 分割區條狀視覺圖、MBR/EBR/GPT（含備份回退）解析、4K 對齊燈號、S.M.A.R.T. 基礎預檢。
- 1:1 極速逐扇區對烤引擎（雙執行緒 Ring Buffer、壞軌單磁區重試補零、`xxHash3` 校驗）、桌面模式系統碟硬鎖與 WinPE 自動偵測。
- 修正初始啟動 `RefCell` 重入閃退並加入全域 panic hook 與 Windows GUI `--smoke-test` CI 稽核。
