# SXPC(三鈊電腦) FastHddClone (Zh-Tw) — 繁體中文 WinPE 救援隨身碟製作與實戰指南

本工具為**純 Rust + 原生 Win32/GDI 單檔綠色版**（零 .NET / WebView2 / GDI+ / VCRUNTIME140.dll 依賴），在絕大多數 WinPE 環境都能直接秒開。以下提供兩種使用方式：

---

## 方式一：最快上手（直接放入既有救援隨身碟）

適用於：**微PE (WePE)**、**優啟通 (EasyU)**、**Ventoy**、**FirPE** 或您自己慣用的任何 x64 WinPE：

1. 將 `SXPC-FastHddClone.exe`（與選配的 `sxpc-clone-cli.exe`）直接複製到隨身碟資料區（例如 `U:\Tools\SXPC\`）。
2. 開機進入 WinPE 後雙擊 `SXPC-FastHddClone.exe` 即可啟動（會自動偵測 `MiniNT` 登錄機碼並顯示「**WinPE 救援模式**」）。
3. 繁體中文顯示：建議 WinPE 內建微軟正黑體（`msjh.ttc` / `WinPE-FontSupport-ZH-TW.cab`）以獲得最佳清晰度。

---

## 方式二：使用官方腳本製作專屬「SXPC 繁中救援隨身碟 / ISO」

### 事前準備
1. 安裝 **Microsoft Windows ADK**（勾選 *Deployment Tools*）。
2. 安裝對應版本的 **Windows PE Add-on for the Windows ADK**。
3. （強烈建議）至 Intel / AMD / 主機板官網下載並解壓縮 **x64 Pre-OS 驅動程式**，放進 `winpe\drivers\`：
   - **Intel VMD / RST 驅動**（11 代～最新 Intel CPU 筆電／桌機常因預設開啟 VMD 導致 WinPE 抓不到 NVMe SSD，常見 `.inf`：`iaStorVD.inf`、`iaStorAC.inf`）。
   - **AMD RAID / SATA 驅動**（常見：`rcraid.inf`、`rcbottom.inf`）。
   - 選配：USB 3.0 擴充卡、2.5G/1G 網卡驅動。

### 執行步驟（以系統管理員身分開啟 PowerShell）

```powershell
# 僅檢查本機是否已正確安裝 ADK 與 WinPE Add-on
.\winpe\Build-SXPC-WinPE.ps1 -VerifyOnly

# 打包為可開機 ISO（適合 Ventoy / VMware / VirtualBox 測試）
.\winpe\Build-SXPC-WinPE.ps1 `
    -ExePath .\SXPC-FastHddClone.exe `
    -CliPath .\sxpc-clone-cli.exe `
    -DriversDir .\winpe\drivers `
    -OutputIso C:\Temp\SXPC-FastHddClone-WinPE.iso

# 或直接製作可開機 USB 隨身碟（⚠️ 請務必確認磁碟機代號，例如 G:，資料會被清除！）
.\winpe\Build-SXPC-WinPE.ps1 `
    -ExePath .\SXPC-FastHddClone.exe `
    -CliPath .\sxpc-clone-cli.exe `
    -DriversDir .\winpe\drivers `
    -TargetUsbDrive G:
```

腳本會自動完成：
- 複製 amd64 WinPE 基底。
- 整合 `WinPE-FontSupport-ZH-TW.cab` 繁中字型與 `WinPE-WMI` / `WinPE-StorageWMI` 元件。
- 遞迴注入 `winpe\drivers\` 下所有 `.inf` 驅動。
- 植入 `SXPC-FastHddClone.exe` 與 `sxpc-clone-cli.exe` 並設定 `startnet.cmd` 開機自動啟動。

---

## 老電腦（Intel 第 4 代 Haswell / BIOS MBR）維修相容提醒

- 本軟體編譯基準嚴格維持 **x86_64 + SSE2**，即使遇到 Intel 第 4 代 Pentium / Celeron（無 AVX2）或更舊主機板也能正常啟動，不需額外安裝 Visual C++ Runtime。
- 若來源為舊款 **MBR 傳統硬碟**（常見起始 **LBA 63** 未 4K 對齊），對烤到 SSD 後建議使用：
  1. 工具列 **`[4K 對齊平移]`**（內建 WAL 斷電保護日誌與 `HiddenSectors` 自動同步），或
  2. 工具列 **`[MBR↔GPT 無損轉換]`** 搭配主機板 UEFI 開機與 **`[修復開機引導]`**。
- 若目標碟為 Windows 系統碟且同機連接雙碟，M3/M4 智慧克隆已自動重新產生 Disk GUID / MBR 簽章，防止離線簽章衝突。
- **提醒**：在 **WinPE 模式** 下不會自動啟用 VSS 熱克隆（因為系統碟已處於離線狀態，直接讀取更快速安全）；在 **Windows 桌面模式** 對運作中的系統碟備份時，則請勾選 **「VSS 不重開機熱克隆」**。

---

## 安全免責與實測建議
> 對烤、格式化、MBR↔GPT 轉換與 4K 平移皆屬高風險底層磁碟寫入操作。正式幫客戶施工前，請先於 **VMware / VirtualBox / Hyper-V 虛擬機** 或 **空白/備用測試硬碟** 完整驗證流程。
