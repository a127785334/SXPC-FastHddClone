# SXPC(三鈊電腦) FastHddClone (Zh-Tw)

專為**電腦維修業同行**打造的開源極速硬碟對烤與磁碟整備工具（Windows 桌面版 + WinPE 開機救援碟免安裝單檔綠色版）。

> 授權條款：**GNU GPL-3.0-or-later**（詳見 [LICENSE](LICENSE) 與 [NOTICE](NOTICE)）。  
> 依 GPLv3 第 7 條 (b)、(c) 款，散布或修改衍生版本時請保留「**SXPC 三鈊電腦 / FastHddClone (Zh-Tw)**」署名與聲明。

---

## 目前版本：**v1.0.0（M1 – M5 正式開源版）**

### 核心特色
1. **極致單檔可攜（WinPE 友善）**：
   - 使用 **Rust + 原生 Win32/GDI 自繪介面**，零 .NET、Edge WebView2、GDI+、DirectX/OpenGL 或 Visual C++ Runtime 依賴（`+crt-static`）。
   - 直接丟進微PE / 優啟通 / Ventoy / 自製 WinPE 隨身碟即可秒開。
2. **品牌視覺與名片整合**：
   - 頂部自繪雙硬碟對烤橫幅內嵌 **`LINE @sxpc` 25×25 高清晰二維條碼**。
   - 「關於 SXPC 三鈊電腦」內嵌官方名片圖檔（純 Rust JPEG 解碼），提供**點擊開啟預設瀏覽器的 GitHub 超連結**與一鍵 **`[複製網址]`** 按鈕。
   - 清晰高對比之繁體中文徽章與類 DiskGenius 分割區視覺條。
3. **老電腦相容保證（支援至 Intel 第 4 代與更舊主機板）**：
   - 編譯基準嚴格維持 **x86_64 + SSE2**，僅在執行期偵測支援時才自動切換 **AVX2 向量加速**。
4. **繁體中文（Zh-Tw）安全設計**：
   - 內部統一 UTF-8，與 Windows API 一律走 `*W` (UTF-16LE) 寬字元介面，完整保護「鈊」（`U+920A`）與 Big5 邊界字元。

---

## 全功能一覽（M1 – M5）

| 階段 | 功能模組 |
| --- | --- |
| **M1** | 實體磁碟掃描與分割區條狀視覺圖、MBR/EBR/GPT（含備份回退）解析、4K 對齊燈號、S.M.A.R.T. 預檢、**1:1 極速逐扇區對烤**（雙執行緒 Ring Buffer / 壞軌單磁區重試補零 / `xxHash3` 校驗）、系統碟桌面硬鎖與 WinPE 自動偵測 |
| **M2** | **磁碟初始化**（MBR / GPT）、**4K/1MiB 對齊建區**、**純 Rust FAT32（突破 32 GiB 上限，支援 33 MiB – 2 TiB）**與 Windows NTFS/exFAT 格式化、**無損 MBR ↔ GPT 轉換**（含預檢與 `xxh3` `.sxpcbak` 回溯備份/還原） |
| **M3** | 唯讀 **NTFS `$Bitmap` / FAT32 空間分析器**、**智慧克隆：小烤大**（跳過空白 + 後移 WinRE + `FSCTL_EXTEND_VOLUME`）、**智慧克隆：大烤小**（雙重邊界安全檢查，拒絕靜默截斷尾端資料）、**Disk GUID / MBR 簽章防衝突重配**、一鍵 **UEFI/MBR `bcdboot` 開機引導修復** |
| **M4** | **Windows VSS 不重開機熱克隆**（`OverlayBlockDevice` + `Win32_ShadowCopy`，結束自動回收快照）、**離線無損 4K / 1MiB 對齊平移**（WAL 斷電保護日誌 + `xxh3` 暫存校驗 + 中斷續傳 + NTFS/FAT32 `HiddenSectors` 自動同步） |
| **M5** | **內建免 ADK「WinPE 隨身碟 / ISO 製作與注入器」**（GUI 彈窗 + CLI `winpe-probe` / `winpe-build-iso` / `winpe-build-usb` / `winpe-inject`）：純 Rust ISO 9660/Joliet/El Torito 雙開機引擎、用本機 `Winre.wim` 一鍵做 UEFI+BIOS 雙開機碟/ISO、非破壞性注入既有 PE（微PE `WEPE64.WIM` / `boot.wim`）與 Intel VMD 驅動；另附 [`winpe/Build-SXPC-WinPE.ps1`](winpe/Build-SXPC-WinPE.ps1) 與 [`docs/WINPE_GUIDE.md`](docs/WINPE_GUIDE.md) |

---

## 下載與安全測試建議

1. 前往本倉庫 **[Releases 正式發布頁](https://github.com/a127785334/SXPC-FastHddClone/releases/latest)**（免登入 GitHub 即可直接下載）取得 **`SXPC-FastHddClone-Windows-x64-v1.0.0.zip`** 或單檔 **`SXPC-FastHddClone.exe`** / **`sxpc-clone-cli.exe`** 與 **`SHA256SUMS.txt`**。
2. **實測提醒**：請先在 **VMware / VirtualBox / Hyper-V 虛擬機** 或 **空白／備用測試硬碟** 驗證操作流程，切勿直接對重要資料硬碟測試！

### CLI 快速指令範例
```powershell
sxpc-clone-cli.exe version
sxpc-clone-cli.exe list
sxpc-clone-cli.exe inspect \\.\PhysicalDrive0
sxpc-clone-cli.exe analyze-usage \\.\PhysicalDrive0
sxpc-clone-cli.exe clone --source \\.\PhysicalDrive0 --target \\.\PhysicalDrive1 --vss --verify
sxpc-clone-cli.exe smart-clone --source src.img --target dst.img --mode small-to-large --target-size-mb 128
sxpc-clone-cli.exe smart-clone --source \\.\PhysicalDrive0 --target \\.\PhysicalDrive1 --mode large-to-small --vss
sxpc-clone-cli.exe align-4k --target disk.img --dry-run
sxpc-clone-cli.exe align-4k --target disk.img --journal align.journal.json
sxpc-clone-cli.exe resume-align-4k --target disk.img --journal align.journal.json
sxpc-clone-cli.exe winpe-probe
sxpc-clone-cli.exe winpe-build-iso --output C:\Temp\SXPC-WinPE.iso --drivers .\winpe\drivers
sxpc-clone-cli.exe winpe-build-usb --disk 2 --drivers .\winpe\drivers
sxpc-clone-cli.exe winpe-inject --target E:\ --drivers .\winpe\drivers
sxpc-clone-cli.exe init --target disk.img --style gpt
sxpc-clone-cli.exe create-part --target disk.img --kind fat32 --label SXPC_DATA --format-fat32
sxpc-clone-cli.exe format-fat32 --target disk.img --label SXPC_FAT32
sxpc-clone-cli.exe convert --target disk.img --to mbr --backup backup.sxpcbak
sxpc-clone-cli.exe restore-pt --target disk.img --backup backup.sxpcbak
```

更多 WinPE 製作與 Intel VMD/NVMe 驅動注入教學，請參閱 **[`docs/WINPE_GUIDE.md`](docs/WINPE_GUIDE.md)**，版本歷程請參閱 **[`CHANGELOG.md`](CHANGELOG.md)**。
