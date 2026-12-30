<#
.SYNOPSIS
    SXPC(三鈊電腦) FastHddClone (Zh-Tw) v1.0.0 — 繁體中文 WinPE 救援隨身碟 / ISO 一鍵打包工具。

.DESCRIPTION
    自動偵測 Windows ADK 與 WinPE Add-on，建立包含繁體中文 (zh-tw) 字型、WMI / 儲存支援元件、
    Intel VMD / NVMe / SATA RAID / USB3 / 網路卡驅動程式注入，以及 SXPC-FastHddClone.exe 自動啟動的
    客製化 WinPE ISO 或可開機 USB 隨身碟。

.EXAMPLE
    .\Build-SXPC-WinPE.ps1 -ExePath .\SXPC-FastHddClone.exe -DriversDir .\drivers -OutputIso C:\Temp\SXPC-WinPE.iso

.EXAMPLE
    .\Build-SXPC-WinPE.ps1 -VerifyOnly
#>

[CmdletBinding()]
param(
    [string]$ExePath = ".\SXPC-FastHddClone.exe",
    [string]$CliPath = ".\sxpc-clone-cli.exe",
    [string]$DriversDir = ".\drivers",
    [string]$WorkDir = "C:\SXPC_WinPE_Build",
    [string]$OutputIso = "",
    [string]$TargetUsbDrive = "",
    [string]$Locale = "zh-tw",
    [switch]$VerifyOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

Write-Host "================================================================" -ForegroundColor Cyan
Write-Host "  SXPC(三鈊電腦) FastHddClone (Zh-Tw) v1.0.0 WinPE 打包工具" -ForegroundColor Cyan
Write-Host "================================================================" -ForegroundColor Cyan

# 1. 偵測 Windows ADK 與 WinPE Add-on 安裝路徑
$adkCandidates = @(
    "${env:ProgramFiles(x86)}\Windows Kits\10\Assessment and Deployment Kit",
    "${env:ProgramFiles}\Windows Kits\10\Assessment and Deployment Kit"
)
$adkRoot = $adkCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $adkRoot) {
    if ($VerifyOnly) {
        Write-Warning "目前環境未安裝 Windows ADK（語法驗證模式正常結束）。"
        exit 0
    }
    throw "找不到 Windows ADK！請先安裝 Microsoft Windows ADK 以及 WinPE Add-on。"
}

$winpeRoot = Join-Path $adkRoot "Windows Preinstallation Environment"
$copype = Join-Path $winpeRoot "copype.cmd"
$makeMedia = Join-Path $winpeRoot "MakeWinPEMedia.cmd"
$ocsRoot = Join-Path $winpeRoot "amd64\WinPE_OCs"
$dismExe = Join-Path $adkRoot "Deployment Tools\amd64\DISM\dism.exe"
if (-not (Test-Path $dismExe)) {
    $dismExe = "dism.exe"
}

Write-Host "[偵測] ADK 路徑：$adkRoot"
Write-Host "[偵測] WinPE 路徑：$winpeRoot"
Write-Host "[偵測] DISM 工具：$dismExe"

if (-not (Test-Path $copype) -or -not (Test-Path $makeMedia)) {
    if ($VerifyOnly) {
        Write-Warning "已找到 ADK 但尚未安裝 WinPE Add-on（語法驗證模式正常結束）。"
        exit 0
    }
    throw "已偵測到 Windows ADK，但缺少 WinPE Add-on（copype.cmd / MakeWinPEMedia.cmd）。"
}

if ($VerifyOnly) {
    Write-Host "[VerifyOnly] ADK 與 WinPE Add-on 路徑檢查通過！" -ForegroundColor Green
    exit 0
}

# 2. 驗證管理員權限與來源執行檔
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "請以「系統管理員身分」執行 PowerShell 再進行 WinPE 映像掛載與驅動注入。"
}

$resolvedExe = (Resolve-Path $ExePath -ErrorAction Stop).Path
Write-Host "[來源] GUI 單檔：$resolvedExe"
$resolvedCli = $null
if ($CliPath -and (Test-Path $CliPath)) {
    $resolvedCli = (Resolve-Path $CliPath).Path
    Write-Host "[來源] CLI 引擎：$resolvedCli"
}

# 3. 複製基礎 amd64 WinPE 工作目錄
if (Test-Path $WorkDir) {
    Write-Host "[清理] 移除舊工作目錄：$WorkDir" -ForegroundColor Yellow
    Remove-Item -Path $WorkDir -Recurse -Force
}

$dandEnv = Join-Path $adkRoot "Deployment Tools\DandISetEnv.bat"
$copyCmd = "`"$dandEnv`" && `"$copype`" amd64 `"$WorkDir`""
Write-Host "[步驟 1/5] 建立 amd64 WinPE 基礎目錄..." -ForegroundColor Green
cmd.exe /c $copyCmd
if ($LASTEXITCODE -ne 0) {
    throw "copype.cmd 建立 WinPE 工作目錄失敗（ExitCode=$LASTEXITCODE）。"
}

$bootWim = Join-Path $WorkDir "media\sources\boot.wim"
$mountDir = Join-Path $WorkDir "mount"

try {
    # 4. 掛載 boot.wim (Index 1)
    Write-Host "[步驟 2/5] 掛載 boot.wim..." -ForegroundColor Green
    & $dismExe /Mount-Image /ImageFile:"$bootWim" /Index:1 /MountDir:"$mountDir"
    if ($LASTEXITCODE -ne 0) { throw "DISM 掛載 boot.wim 失敗。" }

    # 5. 加入繁體中文 (zh-tw) 語系、字型與常用維修元件 (WMI / Storage / PowerShell 選配)
    Write-Host "[步驟 3/5] 安裝繁體中文 ($Locale) 語系、字型與 WinPE 元件..." -ForegroundColor Green
    $packages = @(
        "WinPE-WMI.cab",
        "$Locale\WinPE-WMI_$Locale.cab",
        "WinPE-FontSupport-ZH-TW.cab",
        "WinPE-Scripting.cab",
        "$Locale\WinPE-Scripting_$Locale.cab",
        "WinPE-StorageWMI.cab",
        "$Locale\WinPE-StorageWMI_$Locale.cab",
        "WinPE-EnhancedStorage.cab",
        "$Locale\WinPE-EnhancedStorage_$Locale.cab"
    )
    foreach ($pkg in $packages) {
        $cabPath = Join-Path $ocsRoot $pkg
        if (Test-Path $cabPath) {
            Write-Host "  + 整合套件：$pkg"
            & $dismExe /Image:"$mountDir" /Add-Package /PackagePath:"$cabPath"
        } else {
            Write-Host "  - 略過（未找到套件）：$pkg" -ForegroundColor DarkGray
        }
    }

    & $dismExe /Image:"$mountDir" /Set-AllIntl:$Locale | Out-Null

    # 6. 遞迴注入驅動程式（Intel VMD / RST / NVMe / SATA RAID / USB3 / NIC）
    Write-Host "[步驟 4/5] 掃描並注入驅動程式..." -ForegroundColor Green
    if ($DriversDir -and (Test-Path $DriversDir)) {
        $infFiles = @(Get-ChildItem -Path $DriversDir -Filter "*.inf" -Recurse -ErrorAction SilentlyContinue)
        if ($infFiles.Count -gt 0) {
            Write-Host "  發現 $($infFiles.Count) 個 .inf 驅動描述檔，開始遞迴注入..."
            & $dismExe /Image:"$mountDir" /Add-Driver /Driver:"$((Resolve-Path $DriversDir).Path)" /Recurse /ForceUnsigned
            if ($LASTEXITCODE -ne 0) {
                Write-Warning "部分驅動注入回傳警告（ExitCode=$LASTEXITCODE），請確認驅動是否支援 x64 WinPE。"
            }
        } else {
            Write-Host "  $DriversDir 內未放置任何 .inf 驅動，略過驅動注入。" -ForegroundColor DarkGray
        }
    } else {
        Write-Host "  未指定驅動目錄或目錄不存在，略過驅動注入。" -ForegroundColor DarkGray
    }

    # 7. 複製 SXPC-FastHddClone 單檔程式與建立 startnet.cmd 自動啟動腳本
    Write-Host "[步驟 5/5] 植入 SXPC-FastHddClone 並設定開機自動啟動..." -ForegroundColor Green
    $sxpcDir = Join-Path $mountDir "Windows\System32\SXPC"
    New-Item -ItemType Directory -Force -Path $sxpcDir | Out-Null
    Copy-Item -Path $resolvedExe -Destination (Join-Path $sxpcDir "SXPC-FastHddClone.exe") -Force
    if ($resolvedCli) {
        Copy-Item -Path $resolvedCli -Destination (Join-Path $sxpcDir "sxpc-clone-cli.exe") -Force
    }

    $startnet = @"
@echo off
wpeinit
chcp 65001 >nul
echo.
echo ============================================================
echo   SXPC(三鈊電腦) FastHddClone (Zh-Tw) v1.0.0 WinPE 救援環境
echo   正在啟動圖形對烤工具，關閉視窗後將保留命令提示字元...
echo ============================================================
start "" "X:\Windows\System32\SXPC\SXPC-FastHddClone.exe"
"@
    $startnetPath = Join-Path $mountDir "Windows\System32\startnet.cmd"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($startnetPath, $startnet, $utf8NoBom)

    # 8. 儲存並卸載 boot.wim
    Write-Host "[提交] 寫入變更並卸載 boot.wim..." -ForegroundColor Green
    & $dismExe /Unmount-Image /MountDir:"$mountDir" /Commit
    if ($LASTEXITCODE -ne 0) { throw "DISM 提交卸載 boot.wim 失敗。" }
}
catch {
    Write-Warning "建置發生錯誤，正在執行 /Discard 安全卸載以免殘留掛載目錄..."
    & $dismExe /Unmount-Image /MountDir:"$mountDir" /Discard | Out-Null
    throw
}

# 9. 產生開機 ISO 或直接寫入 USB 隨身碟
if ($OutputIso) {
    $isoCmd = "`"$dandEnv`" && `"$makeMedia`" /ISO `"$WorkDir`" `"$OutputIso`""
    Write-Host "[封裝] 正在產生開機 ISO：$OutputIso" -ForegroundColor Cyan
    cmd.exe /c $isoCmd
    if ($LASTEXITCODE -ne 0) { throw "MakeWinPEMedia /ISO 失敗。" }
    Write-Host "WinPE ISO 建立完成：$OutputIso" -ForegroundColor Green
}

if ($TargetUsbDrive) {
    $drv = $TargetUsbDrive.TrimEnd('\')
    Write-Warning "即將格式化並寫入 USB 裝置 $drv，該隨身碟所有資料將被清除！"
    $usbCmd = "`"$dandEnv`" && `"$makeMedia`" /UFD `"$WorkDir`" $drv"
    cmd.exe /c $usbCmd
    if ($LASTEXITCODE -ne 0) { throw "MakeWinPEMedia /UFD 寫入隨身碟失敗。" }
    Write-Host "WinPE 救援隨身碟建立完成：$drv" -ForegroundColor Green
}

if (-not $OutputIso -and -not $TargetUsbDrive) {
    Write-Host "WinPE 工作目錄已建置完成（$WorkDir）。您可再指定 -OutputIso 或 -TargetUsbDrive 進行封裝。" -ForegroundColor Green
}
