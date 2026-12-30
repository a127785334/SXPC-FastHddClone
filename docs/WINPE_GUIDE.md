# SXPC(三鈊電腦) FastHddClone (Zh-Tw) — 繁體中文 WinPE 救援隨身碟製作與注入指南

本工具為**純 Rust + 原生 Win32/GDI 單檔綠色版**（零 .NET / WebView2 / GDI+ / VCRUNTIME140.dll / COMDLG32 依賴），除了可以直接放入既有 WinPE 秒開外，現已**內建圖形化「WinPE 隨身碟 / ISO 製作與注入器」**，**免安裝數 GB 的 Windows ADK** 就能直接用本機繁中 `Winre.wim` 製作 **UEFI + Legacy BIOS 雙開機**（Intel 第 4 代老主機板亦支援）的救援隨身碟或 ISO！

---

## 方式一（最推薦）：使用軟體內建「WinPE 隨身碟/ISO」一鍵製作與注入器

以**系統管理員身分**開啟 `SXPC-FastHddClone.exe`，點擊上方工具列的 **`[WinPE 隨身碟/ISO]`** 按鈕，提供三種模式：

1. **製作 SXPC 繁中 WinPE 開機隨身碟（UEFI + Legacy BIOS 雙開機，免裝 ADK）**
   - 自動取用本機繁體中文 `Winre.wim`（透過 `reagentc /info`）與系統開機檔（`bootmgr`、`bootmgfw.efi`、`boot.sdi`、`Boot\Fonts`）。
   - 只列出**可移除式 USB 非系統磁碟**，避免誤清空本機硬碟（容量 > 128 GiB 會二次警告）。
   - ≤ 32 GiB 建立單一 FAT32 活動開機區；> 32 GiB 自動建立 **8 GiB FAT32 雙開機區 (`SXPC_WINPE`) + 剩餘 NTFS 資料區 (`SXPC_DATA`)**。
   - 開機自動進入 `SXPC-FastHddClone.exe`（可選關閉後保留 CMD 方便檢修），桌面亦放置快速啟動捷徑。
2. **製作 SXPC 繁中 WinPE 開機 ISO 映像檔（免裝 ADK）**
   - 採用**純 Rust ISO 9660 + Joliet (繁體中文長檔名) + El Torito (UEFI + Legacy BIOS 雙開機) 引擎**與自建 `efisys.bin` FAT16 ESP 映像，免安裝 `oscdimg.exe` / ADK。
   - 產生的 ISO 可直接丟進 **Ventoy**、用 **Rufus** 寫入，或掛載至 **VMware / VirtualBox / Hyper-V** 測試。
3. **注入現有 WinPE 隨身碟 / `boot.wim`**
   - 支援**微PE (`WEPE\WEPE64.WIM`)**、**優啟通**、**FirPE** 或標準 `sources\boot.wim` / `boot\boot.wim`（明確拒絕不可寫入的 `.esd`）。
   - 預設先建立 **`.sxpc.bak`** 備份，並將 `SXPC-FastHddClone.exe` 與桌面捷徑注入 WIM（預設保留既有 PE 桌面外殼；若手動勾選自動啟動亦採**非破壞性合併** `winpeshl.ini`）。
   - 可選配指定 **x64 Pre-OS 驅動程式資料夾**（如 Intel VMD `iaStorVD.inf` / AMD RAID），遞迴注入至映像內。

### CLI 對應指令範例

```powershell
# 偵測本機是否具備免 ADK 製作所需之 Winre.wim 與開機檔
sxpc-clone-cli.exe winpe-probe

# 免裝 ADK 製作雙開機 ISO（支援選配 --drivers）
sxpc-clone-cli.exe winpe-build-iso --output C:\Temp\SXPC-WinPE.iso --drivers .\winpe\drivers

# 免裝 ADK 製作雙開機 USB 隨身碟（⚠️ 請先確認磁碟編號，資料會被清除！）
sxpc-clone-cli.exe winpe-build-usb --disk 2 --drivers .\winpe\drivers

# 非破壞性注入既有 WinPE 隨身碟或 boot.wim / WEPE64.WIM
sxpc-clone-cli.exe winpe-inject --target E:\ --drivers .\winpe\drivers
```

---

## 方式二：直接複製至既有救援隨身碟（最快免修改映像）

適用於 **微PE (WePE)**、**優啟通 (EasyU)**、**Ventoy** 或其他現成 x64 WinPE：
1. 將 `SXPC-FastHddClone.exe`（與選配的 `sxpc-clone-cli.exe`）複製到隨身碟資料區（例如 `U:\Tools\SXPC\`）。
2. 進入 WinPE 後雙擊啟動即可（會自動偵測 `MiniNT` 並顯示「**WinPE 救援模式**」）。

---

## 方式三：使用 Windows ADK 自動化腳本打包

若工作室環境已安裝 **Microsoft Windows ADK** + **WinPE Add-on**，亦可繼續使用 [`winpe/Build-SXPC-WinPE.ps1`](../winpe/Build-SXPC-WinPE.ps1)：

```powershell
.\winpe\Build-SXPC-WinPE.ps1 -VerifyOnly
.\winpe\Build-SXPC-WinPE.ps1 -ExePath .\SXPC-FastHddClone.exe -CliPath .\sxpc-clone-cli.exe -DriversDir .\winpe\drivers -OutputIso C:\Temp\SXPC-WinPE.iso
```

---

## 常見驅動建議（`winpe\drivers\`）
- **Intel VMD / RST 驅動**（11 代～最新 Intel 筆電／桌機必備，避免 WinPE 看不到 NVMe SSD）：`iaStorVD.inf`、`iaStorAC.inf`。
- **AMD RAID / SATA 驅動**：`rcraid.inf`、`rcbottom.inf`。
- **選配**：USB 3.0 擴充卡、有線網卡驅動。

## 老電腦（Intel 第 4 代 Haswell / BIOS MBR）相容提醒
- 本軟體編譯基準維持 **x86_64 + SSE2**，無 AVX2 的第 4 代 Pentium / Celeron 也能直接啟動。
- Legacy BIOS 舊機使用本工具製作的 USB / ISO 可直接開機；若原碟為 MBR **LBA 63** 未對齊，克隆後可搭配工具列 **`[4K 對齊平移]`** 或 **`[MBR↔GPT 無損轉換]`** + **`[修復開機引導]`**。
- 在 **WinPE 模式** 下不會啟用 VSS 熱克隆（系統碟已離線，直接讀取更快更安全）；在 **Windows 桌面模式** 對運作中系統碟對烤時請勾選 **「VSS 不重開機熱克隆」**。

> 對烤、格式化、WinPE 隨身碟寫入、MBR↔GPT 轉換與 4K 平移皆屬底層磁碟寫入操作。正式對客戶碟施工前，請務必先在**虛擬機（VM）或備用測試隨身碟／硬碟**完成驗證。
