# SXPC(三鈊電腦) FastHddClone (Zh-Tw)

專為**電腦維修業同行**打造的開源極速硬碟對烤與磁碟整備工具（Windows 桌面版 + WinPE 開機救援碟免安裝單檔綠色版）。

> 授權條款：**GNU GPL-3.0-or-later**（詳見 `LICENSE` 與 `NOTICE`）。  
> 依 GPLv3 第 7 條 (b)、(c) 款，散布或修改衍生版本時請保留「**SXPC 三鈊電腦 / FastHddClone (Zh-Tw)**」署名與聲明。

---

## 目前進度：Milestone 2（M2 · v0.2.0）

### 核心特色
1. **極致單檔可攜（WinPE 友善）**：
   - 使用 **Rust + 原生 Win32/GDI 自繪介面**，不依賴 .NET、Edge WebView2、GDI+、DirectX/OpenGL 或 Visual C++ Runtime（靜態連結 `+crt-static`）。
   - 直接丟進微PE / 優啟通 / Ventoy / 自製 WinPE 隨身碟即可秒開。
2. **品牌視覺與名片整合**：
   - 頂部自繪雙硬碟對烤橫幅內嵌 **`LINE @sxpc` 25×25 高清晰二維條碼**（整數像素白底卡片，方便同行或客戶直接掃碼聯繫）。
   - 「關於 SXPC 三鈊電腦」升級為**自繪模態視窗**，完整內嵌三鈊電腦官方名片圖檔（純 Rust JPEG 解碼，零外部依賴）。
   - 主視窗啟動時自動依系統 DPI 與螢幕工作區置中縮放，防止 125%/150% 高縮放螢幕截切右側徽章或按鈕。
3. **老電腦相容保證（支援至 Intel 第 4 代與更舊主機板）**：
   - 編譯基準嚴格維持 **x86_64 + SSE2**，僅在執行期偵測支援時才自動切換 **AVX2 向量加速**。
4. **繁體中文（Zh-Tw）安全設計**：
   - 內部統一 UTF-8，與 Windows API 一律走 `*W` (UTF-16LE) 寬字元介面，完整保護「鈊」（`U+920A`）與 Big5 邊界字元。

### 已完成功能（M1 + M2）
- **M1**：
  - 實體磁碟掃描與類 DiskGenius 分割區視覺條、MBR / EBR / GPT（含備份 GPT 自動回退）解析、4K / 1MiB 對齊燈號、S.M.A.R.T. 基礎預檢。
  - **1:1 極速逐扇區對烤引擎**（4K 對齊緩衝池、雙執行緒 Ring Buffer、安全全零寫入策略、壞軌單磁區重試補零並記錄 LBA、選配全碟 `xxHash3` 校驗）。
  - 桌面模式硬鎖禁止覆寫運作中系統碟（WinPE 模式解除並顯示警示）、寫入前自動鎖定與卸載目標磁碟區。
- **M2（本次新增）**：
  - **未格式化 / RAW 磁碟初始化**：一鍵初始化為 **GPT** 或 **MBR**，並清除首尾舊分割表殘留簽章。
  - **強制 1MiB / 4K 對齊建立分割區**：自動選擇最大未配置空間對齊建區（GPT 支援繁體中文分割區名稱）。
  - **三合一格式化引擎**：
    - **純 Rust FAT32 格式化**（突破 Windows 內建 **32 GiB** 上限，支援 **33 MiB – 2 TiB** 並強制資料區 4K 對齊）。
    - **Windows 原生 NTFS / exFAT 快速格式化**（動態呼叫 `fmifs.dll!FormatEx`，失敗時自動回退 `format.com`）。
  - **無損 MBR ↔ GPT 轉換**：
    - 轉換前執行完整安全預檢（檢查 LBA 34 首尾 GPT 保留區、重疊、MBR 4 槽位上限、2 TiB 上限、MSR 提醒）。
    - 透過 VBR 識別精準分辨 NTFS (`0x07`) 與 FAT32 (`0x0C`)；GPT→MBR 自動清零主/備份 GPT 殘留。
    - 轉換前自動於 `%TEMP%` 產生可驗證雜湊 (`xxh3`) 之 **Rollback 回溯備份檔**（`.sxpcbak`），支援 `restore-pt` 一鍵還原。
  - **UEFI 引導修復輔助**（`bcdboot` 封裝，待 M3 系統碟轉換精靈整合）。

---

## 下載與安全測試建議

1. 前往本倉庫的 **Actions** 頁面，點選最新的綠色成功建置，下載成品 **`SXPC-FastHddClone-Windows-x64-M2`**。
2. **實測提醒**：請務必先在 **VMware / VirtualBox / Hyper-V 虛擬機** 或 **空白／報廢測試硬碟** 測試，切勿直接對客戶重要資料硬碟操作！

### CLI 快速指令範例
```powershell
sxpc-clone-cli.exe version
sxpc-clone-cli.exe list
sxpc-clone-cli.exe inspect \\.\PhysicalDrive0
sxpc-clone-cli.exe clone --source src.img --target dst.img --verify
sxpc-clone-cli.exe init --target disk.img --style gpt
sxpc-clone-cli.exe create-part --target disk.img --kind fat32 --label SXPC_DATA --format-fat32
sxpc-clone-cli.exe format-fat32 --target disk.img --label SXPC_FAT32
sxpc-clone-cli.exe convert --target disk.img --to mbr --backup backup.sxpcbak
sxpc-clone-cli.exe restore-pt --target disk.img --backup backup.sxpcbak
```

---

## 後續開發路線圖

- **M3**：檔案系統感知智慧克隆（只複製已使用空間）、**小容量烤到大容量**（含自動後移尾端 WinRE 復原分割區）、**大容量烤到小容量**、克隆後 Disk GUID 衝突修復與 BCD 引導修復。
- **M4**：Windows VSS 不重開機熱克隆、帶斷電保護日誌的離線無損 4K 對齊平移。
- **M5**：繁中 WinPE 救援隨身碟一鍵打包腳本（支援 Intel VMD / NVMe / RAID 驅動注入）與公開發布。
