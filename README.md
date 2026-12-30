# SXPC(三鈊電腦) FastHddClone (Zh-Tw)

專為**電腦維修業同行**打造的開源極速硬碟對烤與磁碟整備工具（Windows 桌面版 + WinPE 開機救援碟免安裝單檔綠色版）。

> 授權條款：**GNU GPL-3.0-or-later**（詳見 `LICENSE` 與 `NOTICE`）。  
> 依 GPLv3 第 7 條 (b)、(c) 款，散布或修改衍生版本時請保留「**SXPC 三鈊電腦 / FastHddClone (Zh-Tw)**」署名與聲明。

---

## 目前進度：Milestone 1（M1）

### 核心特色
1. **極致單檔可攜（WinPE 友善）**：
   - 使用 **Rust + 原生 Win32/GDI 自繪介面**，不依賴 .NET、Edge WebView2、DirectX/OpenGL 或 Visual C++ Runtime（靜態連結 `+crt-static`）。
   - 直接丟進微PE / 優啟通 / Ventoy / 自製 WinPE 隨身碟即可秒開。
2. **老電腦相容保證（支援至 Intel 第 4 代與更舊主機板）**：
   - 編譯基準嚴格維持 **x86_64 + SSE2**，絕不全域編入 AVX2 指令（避免第 4 代無 AVX2 的 Pentium/Celeron 或第 2/3 代老 CPU 發生 `STATUS_ILLEGAL_INSTRUCTION` 當機）。
   - 僅在執行期偵測支援時，才自動切換 **AVX2 向量加速** 進行全零區塊偵測。
3. **繁體中文（Zh-Tw）安全設計**：
   - 內部統一 UTF-8，與 Windows API 一律走 `*W` (UTF-16LE) 寬字元介面，安全處理「鈊」（`U+920A`）與 Big5 常見難字/邊界字元（如許功蓋）。
   - 內建 UTF-8 manifest (`activeCodePage=UTF-8`) 與主控台 Code Page 65001 初始化。
   - 字串表格對齊與截斷依東亞顯示寬度計算，絕不切半 UTF-8 字元導致閃退。
4. **M1 已完成功能**：
   - **實體磁碟掃描與視覺化**：型號、介面（NVMe/SATA/USB）、邏輯/實體磁區規格、S.M.A.R.T. 基礎健康預檢、系統碟警示標記。
   - **MBR（含 EBR 擴展/邏輯鏈）與 GPT 解析**：支援 GPT CRC32 雙重驗證、主表頭損壞時自動回退備份表頭、UTF-16LE 繁中分割區名稱解碼。
   - **4K / 1MiB 對齊燈號檢測**：一眼辨識傳統未對齊分割區（例如 LBA 63）。
   - **1:1 極速逐扇區對烤引擎**：
     - 4 KiB 對齊緩衝池 + 雙執行緒生產者-消費者管線（Direct Raw I/O `FILE_FLAG_NO_BUFFERING`）。
     - 目標碟寫入前自動鎖定並卸載所屬磁碟區（`FSCTL_LOCK_VOLUME` / `FSCTL_DISMOUNT_VOLUME`），結束後通知 Windows 重讀分割表。
     - **安全零塊策略**：預設仍會將來源全零區寫入目標 `0x00`（防止覆寫舊硬碟時殘留垃圾資料）；僅在勾選「目標為全新/已清零碟」時跳過全零寫入加速。
     - **壞軌救援**：遇讀取錯誤自動降級至單磁區重試、補零並精確記錄壞軌 LBA。
     - **xxHash3 全碟完整性校驗**（選配）。
   - **多層防誤寫安全防護**：桌面模式硬鎖禁止覆寫運作中系統碟（WinPE 模式解除並顯示警示）、禁止同碟對烤、禁止寫入唯讀裝置與 M1 容量不足目標碟。
   - **雙介面支援**：
     - `SXPC-FastHddClone.exe`：原生自繪硬碟主題橫幅與類 DiskGenius 分割區視覺條 GUI。
     - `sxpc-clone-cli.exe`：命令列工具（適合維修批次自動化腳本與 CI 測試）。

---

## 下載與安全測試建議

1. 前往本倉庫的 **Actions** 頁面，點選最新的綠色成功建置，下載成品 **`SXPC-FastHddClone-Windows-x64-M1`**。
2. 內含：
   - `SXPC-FastHddClone.exe`（圖形介面，需系統管理員身分）
   - `sxpc-clone-cli.exe`（命令列工具）
   - `SHA256SUMS.txt`、`LICENSE`、`NOTICE`
3. **實測提醒**：M1 初步測試請務必先在 **VMware / VirtualBox / Hyper-V 虛擬機** 或 **報廢測試硬碟** 進行，切勿直接對客戶重要資料硬碟測試！

### CLI 快速指令範例
```powershell
sxpc-clone-cli.exe version
sxpc-clone-cli.exe list
sxpc-clone-cli.exe inspect \\.\PhysicalDrive0
sxpc-clone-cli.exe bench-zero --size-mb 256
sxpc-clone-cli.exe clone --source src.img --target dst.img --verify
```

---

## 後續開發路線圖

- **M2**：未格式化 / RAW 磁碟初始化、4K 對齊建立分割區、格式化（NTFS / exFAT / **突破 32GB 限制之 FAT32**）、無損 MBR ↔ GPT 轉換（含系統碟 ESP + UEFI 引導重建）。
- **M3**：檔案系統感知智慧克隆（只複製已使用空間）、**小容量烤到大容量**（含自動後移尾端 WinRE 復原分割區）、**大容量烤到小容量**、克隆後 Disk GUID 衝突修復與 BCD 引導修復。
- **M4**：Windows VSS 不重開機熱克隆、帶斷電保護日誌的離線無損 4K 對齊平移。
- **M5**：繁中 WinPE 救援隨身碟一鍵打包腳本（支援 Intel VMD / NVMe / RAID 驅動注入）與完整公開發布。
