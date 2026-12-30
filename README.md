# SXPC(三鈊電腦) FastHddClone (Zh-Tw)

專為**電腦維修業同行**打造的開源極速硬碟對烤與磁碟整備工具（Windows 桌面版 + WinPE 開機救援碟免安裝單檔綠色版）。

> 授權條款：**GNU GPL-3.0-or-later**（詳見 `LICENSE` 與 `NOTICE`）。  
> 依 GPLv3 第 7 條 (b)、(c) 款，散布或修改衍生版本時請保留「**SXPC 三鈊電腦 / FastHddClone (Zh-Tw)**」署名與聲明。

---

## 目前進度：Milestone 3（M3 · v0.3.0）

### 核心特色
1. **極致單檔可攜（WinPE 友善）**：
   - 使用 **Rust + 原生 Win32/GDI 自繪介面**，不依賴 .NET、Edge WebView2、GDI+、DirectX/OpenGL 或 Visual C++ Runtime（靜態連結 `+crt-static`）。
   - 直接丟進微PE / 優啟通 / Ventoy / 自製 WinPE 隨身碟即可秒開。
2. **品牌視覺與名片整合**：
   - 頂部自繪雙硬碟對烤橫幅內嵌 **`LINE @sxpc` 25×25 高清晰二維條碼**（整數像素白底卡片，方便同行或客戶直接掃碼聯繫）。
   - 「關於 SXPC 三鈊電腦」內嵌三鈊電腦官方名片圖檔（純 Rust JPEG 解碼），修正視窗高度並加入**點擊直接開啟瀏覽器的 GitHub 超連結與一鍵「複製網址」按鈕**。
   - 主視窗硬碟卡片「系統碟」與各類徽章改採更清晰之 `Microsoft JhengHei UI` 13px 字型與高對比色塊，徹底改善「碟」字發糊問題。
3. **老電腦相容保證（支援至 Intel 第 4 代與更舊主機板）**：
   - 編譯基準嚴格維持 **x86_64 + SSE2**，僅在執行期偵測支援時才自動切換 **AVX2 向量加速**。
4. **繁體中文（Zh-Tw）安全設計**：
   - 內部統一 UTF-8，與 Windows API 一律走 `*W` (UTF-16LE) 寬字元介面，完整保護「鈊」（`U+920A`）與 Big5 邊界字元。

### 已完成功能（M1 + M2 + M3）
- **M1**：
  - 實體磁碟掃描與類 DiskGenius 分割區視覺條、MBR / EBR / GPT（含備份 GPT 自動回退）解析、4K / 1MiB 對齊燈號、S.M.A.R.T. 基礎預檢。
  - **1:1 極速逐扇區對烤引擎**（4K 對齊緩衝池、雙執行緒 Ring Buffer、安全全零寫入策略、壞軌單磁區重試補零並記錄 LBA、選配全碟 `xxHash3` 校驗）。
  - 桌面模式硬鎖禁止覆寫運作中系統碟（WinPE 模式解除並顯示警示）、寫入前自動鎖定與卸載目標磁碟區。
- **M2**：
  - **未格式化 / RAW 磁碟初始化**（GPT / MBR，清除首尾殘留簽章）、**強制 1MiB / 4K 對齊建立分割區**。
  - **三合一格式化引擎**：純 Rust FAT32（突破 **32 GiB** 上限，支援 **33 MiB – 2 TiB**）、Windows 原生 NTFS / exFAT（`fmifs.dll!FormatEx` + `format.com` 回退）。
  - **無損 MBR ↔ GPT 轉換**：轉換前安全預檢、VBR 偵測、自動 `xxh3` 回溯備份檔（`.sxpcbak`）與 `restore-pt` 一鍵還原。
- **M3（本次新增）**：
  - **唯讀檔案系統空間分析器**：解析 **NTFS `$Bitmap`（支援 Resident 與 Non-Resident Data Runs + USA Fixup 驗證）** 與 **FAT32 配置表**，精準統計已用空間、有效資料區間與尾端叢集邊界（`last_used_byte_end`）。
  - **智慧克隆 — 小容量烤到大容量**：跳過未配置空白大幅提速、**自動將尾端 WinRE 復原分割區平移至目標碟尾端（1MiB/4K 對齊）**、擴展目標分割區邊界並保留原 NTFS 檔案系統結構一致，完成後於 Windows 自動嘗試呼叫 `FSCTL_EXTEND_VOLUME` 延伸（避免離線修改 BPB 造成一致性錯誤）。
  - **智慧克隆 — 大容量烤到小容量**：嚴格雙重安全檢查（`實際已用 + 安全餘裕 <= 目標容量` **且** `尾端已配置叢集 <= 目標容量 - 備份 Boot Sector`），確認安全後更新 NTFS BPB 與尾端備份 Boot Sector；**絕不靜默截斷尾端資料**，遇阻擋會明確提示先執行 `FSCTL_SHRINK_VOLUME` / `diskpart shrink`。
  - **雙碟同機防衝突**：自動重配目標碟 GPT Disk GUID / Unique GUID 或 MBR Disk Signature（保留來源 MBR 開機碼）。
  - **一鍵開機引導修復（`修復開機引導`）**：自動辨識 GPT (UEFI ESP) 或 MBR (Active 系統保留區)，透過 RAII 暫掛代號呼叫 `bcdboot.exe` 重建開機檔並自動卸載。

---

## 下載與安全測試建議

1. 前往本倉庫的 **Actions** 頁面，點選最新的綠色成功建置，下載成品 **`SXPC-FastHddClone-Windows-x64-M3`**。
2. **實測提醒**：請務必先在 **VMware / VirtualBox / Hyper-V 虛擬機** 或 **空白／報廢測試硬碟** 測試，切勿直接對客戶重要資料硬碟操作！

### CLI 快速指令範例
```powershell
sxpc-clone-cli.exe version
sxpc-clone-cli.exe list
sxpc-clone-cli.exe inspect \\.\PhysicalDrive0
sxpc-clone-cli.exe analyze-usage \\.\PhysicalDrive0
sxpc-clone-cli.exe clone --source src.img --target dst.img --verify
sxpc-clone-cli.exe smart-clone --source src.img --target dst.img --mode small-to-large --target-size-mb 128
sxpc-clone-cli.exe smart-clone --source src.img --target dst.img --mode large-to-small --dry-run
sxpc-clone-cli.exe init --target disk.img --style gpt
sxpc-clone-cli.exe create-part --target disk.img --kind fat32 --label SXPC_DATA --format-fat32
sxpc-clone-cli.exe format-fat32 --target disk.img --label SXPC_FAT32
sxpc-clone-cli.exe convert --target disk.img --to mbr --backup backup.sxpcbak
sxpc-clone-cli.exe restore-pt --target disk.img --backup backup.sxpcbak
```

---

## 後續開發路線圖

- **M4**：Windows VSS 不重開機熱克隆、帶斷電保護日誌的離線無損 4K 對齊平移。
- **M5**：繁中 WinPE 救援隨身碟一鍵打包腳本（支援 Intel VMD / NVMe / RAID 驅動注入）與公開發布。
