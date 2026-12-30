SXPC(三鈊電腦) FastHddClone (Zh-Tw) — WinPE 驅動程式放置目錄
================================================================

請將解壓縮後包含 .inf / .sys / .cat 的 **x64** 驅動程式資料夾直接放入本目錄（支援子資料夾遞迴掃描），
再執行上層的 Build-SXPC-WinPE.ps1，腳本會自動將所有驅動注入 boot.wim。

常見建議注入驅動（依維修現場需求選放）：
1. Intel VMD / RST (第 11/12/13/14 代筆電與桌機必備，避免 WinPE 看不到 NVMe SSD)
   - 請至 Intel 或主機板官網下載「F6 VMD Floppy / Pre-OS Driver」並解壓縮。
   - 常見 .inf 名稱：iaStorVD.inf、iaStorAC.inf
2. AMD RAID / NVMe 驅動（如 rcbottom.inf / rcraid.inf）
3. 特定 USB 3.0 / 3.1 控制晶片驅動（老舊主機板如 Intel 4 代 / 7 代若使用第三方擴充卡）
4. 網卡驅動（若需搭配網路共用磁碟或遠端維護）

詳細操作說明請參閱 docs\WINPE_GUIDE.md。
