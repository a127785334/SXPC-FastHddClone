//! `sxpc-clone-cli` — SXPC(三鈊電腦) FastHddClone (Zh-Tw) 命令列引擎介面。

use clap::{Parser, Subcommand};
use fast_hdd_clone_core::disk::file_device::FileBlockDevice;
use fast_hdd_clone_core::disk::{BlockDevice, DiskInfo};
use fast_hdd_clone_core::engine::{
    clone_1to1, execute_smart_clone, plan_smart_clone, validate_clone_safety, BadSectorPolicy,
    CloneOptions, ClonePhase, SmartCloneMode, SmartCloneOptions,
};
use fast_hdd_clone_core::fs::{analyze_disk_usage, format_fat32, Fat32FormatOptions};
use fast_hdd_clone_core::partition::align_shift::{
    execute_align_shift, plan_align_shift, resume_align_shift_from_journal, AlignShiftOptions,
};
use fast_hdd_clone_core::partition::convert::{
    check_gpt_to_mbr, check_mbr_to_gpt, convert_gpt_to_mbr, convert_mbr_to_gpt,
};
use fast_hdd_clone_core::partition::writer::{
    create_aligned_partition, initialize_disk, restore_partition_backup, NewPartitionKind,
    NewPartitionSpec,
};
use fast_hdd_clone_core::partition::{analyze_partition_table, PartitionStyle};
use fast_hdd_clone_core::simd::{detect_cpu_isa, is_all_zero};
use fast_hdd_clone_core::text_zhtw::{
    format_bytes_decimal, format_bytes_human, format_duration_zh, init_console_utf8,
    pad_right_display_width, truncate_display_width,
};
use fast_hdd_clone_core::{
    verify_brand_integrity, version_badge, APP_FULL_TITLE, COPYRIGHT, REPO_URL, TAGLINE,
};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "sxpc-clone-cli",
    about = "SXPC(三鈊電腦) FastHddClone (Zh-Tw) — 極速硬碟對烤與磁碟整備命令列工具",
    disable_version_flag = true
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 顯示品牌版本、CPU 指令集相容狀態與執行環境資訊
    Version,
    /// 列出實體磁碟（Windows）或指定的虛擬磁碟映像檔
    List {
        /// 以虛擬映像檔替代實體磁碟掃描（可重複指定）
        #[arg(long = "image")]
        images: Vec<PathBuf>,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 輸出 JSON 格式
        #[arg(long)]
        json: bool,
    },
    /// 檢視單一磁碟或映像檔的 MBR / GPT 分割表與 4K 對齊詳情
    Inspect {
        /// 目標裝置路徑（如 \\.\PhysicalDrive0）或虛擬映像檔路徑
        path: String,
        /// 虛擬映像檔邏輯磁區大小（實體磁碟會自動偵測）
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 輸出 JSON 格式
        #[arg(long)]
        json: bool,
    },
    /// 執行 M1 1:1 極速逐扇區對烤
    Clone {
        /// 來源硬碟裝置路徑或虛擬映像檔路徑
        #[arg(long)]
        source: String,
        /// 目標硬碟裝置路徑或虛擬映像檔路徑
        #[arg(long)]
        target: String,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 完成後讀回目標碟比對全碟 xxHash3 完整性雜湊
        #[arg(long)]
        verify: bool,
        /// 遇壞軌時降級單磁區重試並跳過補零（老硬碟救援推薦）
        #[arg(long)]
        skip_bad_sectors: bool,
        /// 確認目標碟為全新/已清零，可跳過全零區塊寫入以加速
        #[arg(long)]
        target_clean_zero: bool,
        /// [M4] 啟用 Windows VSS 不重開機熱克隆（對線上 NTFS 磁碟區建立快照）
        #[arg(long)]
        vss: bool,
        /// 單塊緩衝區大小 (MiB)
        #[arg(long, default_value_t = 4)]
        chunk_mb: usize,
        /// 略過互動式確認（自動化批次腳本 / 測試用）
        #[arg(long)]
        yes: bool,
        /// 輸出 JSON 結果報告
        #[arg(long)]
        json: bool,
    },
    /// 壓測執行期 SIMD 全零區塊偵測吞吐量（AVX2 / SSE2）
    BenchZero {
        /// 測試緩衝區資料量 (MiB)
        #[arg(long, default_value_t = 256)]
        size_mb: usize,
    },
    /// [M2] 初始化未格式化磁碟為 MBR 或 GPT（會清除首尾舊簽章）
    Init {
        /// 目標實體磁碟或映像檔路徑
        #[arg(long)]
        target: String,
        /// 目標分割表格式：mbr 或 gpt
        #[arg(long)]
        style: String,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
    },
    /// [M2] 在未配置空間建立 1MiB / 4K 對齊分割區（可一併執行 FAT32 >32GB 格式化）
    CreatePart {
        /// 目標實體磁碟或映像檔路徑
        #[arg(long)]
        target: String,
        /// 分割區類型：ntfs、fat32、efi、winre 或 linux
        #[arg(long, default_value = "ntfs")]
        kind: String,
        /// 分割區容量 (MiB)；省略則使用最大連續未配置空間
        #[arg(long)]
        size_mb: Option<u64>,
        /// 分割區名稱（GPT 支援繁體中文；FAT32 卷標會轉為 11 碼大寫英數）
        #[arg(long, default_value = "SXPC_DATA")]
        label: String,
        /// 建立後立即以純 Rust FAT32 (>32GB) 引擎格式化
        #[arg(long)]
        format_fat32: bool,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
    },
    /// [M2] 純 Rust FAT32 格式化（突破 Windows 32 GiB 限制，支援 33 MiB – 2 TiB）
    FormatFat32 {
        /// 目標實體磁碟或映像檔路徑
        #[arg(long)]
        target: String,
        /// 起始偏移（位元組；省略則格式化第一個分割區或整顆映像檔）
        #[arg(long)]
        offset_bytes: Option<u64>,
        /// 區間容量（位元組）
        #[arg(long)]
        size_bytes: Option<u64>,
        /// 磁碟區標籤（最多 11 碼 ASCII）
        #[arg(long, default_value = "SXPC_FAT32")]
        label: String,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
    },
    /// [M2] 無損 MBR ↔ GPT 分割表轉換（含轉換前安全預檢與回溯備份）
    Convert {
        /// 目標實體磁碟或映像檔路徑
        #[arg(long)]
        target: String,
        /// 目標格式：gpt 或 mbr
        #[arg(long)]
        to: String,
        /// 轉換前儲存回溯備份檔之 JSON 路徑
        #[arg(long)]
        backup: Option<PathBuf>,
        /// 僅執行可行性預檢，不寫入任何磁區
        #[arg(long)]
        dry_run: bool,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
    },
    /// [M2] 從回溯備份檔驗證雜湊並還原分割表關鍵磁區
    RestorePt {
        /// 目標實體磁碟或映像檔路徑
        #[arg(long)]
        target: String,
        /// 回溯備份檔路徑
        #[arg(long)]
        backup: PathBuf,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
    },
    /// [M3] 唯讀分析磁碟各分割區檔案系統（NTFS $Bitmap / FAT32）已用空間與尾端邊界
    AnalyzeUsage {
        /// 目標實體磁碟或映像檔路徑
        path: String,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 輸出 JSON 格式
        #[arg(long)]
        json: bool,
    },
    /// [M3] 智慧克隆（小烤大跳過空白+後移 WinRE 擴展 / 大烤小嚴格驗證已用與尾端邊界後縮容）
    SmartClone {
        /// 來源硬碟裝置路徑或虛擬映像檔路徑
        #[arg(long)]
        source: String,
        /// 目標硬碟裝置路徑或虛擬映像檔路徑
        #[arg(long)]
        target: String,
        /// 模式：auto、small-to-large 或 large-to-small
        #[arg(long, default_value = "auto")]
        mode: String,
        /// 目標容量不足或小於來源映像時，新建虛擬目標映像大小 (MiB)
        #[arg(long)]
        target_size_mb: Option<u64>,
        /// 保留來源 Disk GUID / MBR 簽章（預設會自動重配防衝突）
        #[arg(long)]
        keep_guid: bool,
        /// 不將尾端 WinRE 分割區平移至目標碟尾端
        #[arg(long)]
        no_move_winre: bool,
        /// 遇壞軌時降級單磁區重試並跳過補零
        #[arg(long)]
        skip_bad_sectors: bool,
        /// [M4] 啟用 Windows VSS 不重開機熱克隆（對線上 NTFS 磁碟區建立快照）
        #[arg(long)]
        vss: bool,
        /// 僅輸出前置規劃評估，不寫入任何資料
        #[arg(long)]
        dry_run: bool,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
        /// 輸出 JSON 格式報告
        #[arg(long)]
        json: bool,
    },
    /// [M4] 離線無損 4K / 1MiB 對齊平移（含斷電保護 WAL 日誌與 NTFS/FAT32 HiddenSectors 同步）
    #[command(name = "align-4k")]
    Align4k {
        /// 目標實體磁碟或映像檔路徑
        #[arg(long)]
        target: String,
        /// 指定分割區序號（1 起算）；省略則自動挑選第一個未 4K 對齊分割區
        #[arg(long)]
        partition: Option<u32>,
        /// 優先嘗試對齊至 1 MiB 邊界（空間不足時自動降級 4 KiB）
        #[arg(long)]
        prefer_1mib: bool,
        /// WAL 斷電保護日誌檔路徑
        #[arg(long)]
        journal: Option<PathBuf>,
        /// 僅執行前置規劃，不寫入磁碟
        #[arg(long)]
        dry_run: bool,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
        /// 輸出 JSON 格式報告
        #[arg(long)]
        json: bool,
    },
    /// [M4] 從 WAL 斷電保護日誌檔續傳未完成之 4K 對齊平移作業
    #[command(name = "resume-align-4k")]
    ResumeAlign4k {
        /// 目標實體磁碟或映像檔路徑
        #[arg(long)]
        target: String,
        /// WAL 日誌檔路徑
        #[arg(long)]
        journal: PathBuf,
        /// 虛擬映像檔邏輯磁區大小
        #[arg(long, default_value_t = 512)]
        sector_size: u32,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
        /// 輸出 JSON 格式報告
        #[arg(long)]
        json: bool,
    },
    /// [M5] 偵測本機免 ADK WinPE 製作環境（Winre.wim / ADK / 開機檔 / DISM）
    #[command(name = "winpe-probe")]
    WinpeProbe {
        /// 輸出 JSON 格式結果
        #[arg(long)]
        json: bool,
    },
    /// [M5] 免安裝 ADK 製作 UEFI + Legacy BIOS 雙開機繁中 WinPE ISO 映像檔
    #[command(name = "winpe-build-iso")]
    WinpeBuildIso {
        /// 輸出 ISO 映像檔路徑
        #[arg(long)]
        output: PathBuf,
        /// 指定 SXPC-FastHddClone.exe 路徑（預設同目錄）
        #[arg(long)]
        gui_exe: Option<PathBuf>,
        /// 指定 sxpc-clone-cli.exe 路徑（選配）
        #[arg(long)]
        cli_exe: Option<PathBuf>,
        /// 自訂基底 .wim 映像（省略時自動偵測本機 Winre.wim / ADK winpe.wim）
        #[arg(long)]
        base_wim: Option<PathBuf>,
        /// 選配 x64 驅動程式資料夾（遞迴注入 .inf）
        #[arg(long)]
        drivers: Option<PathBuf>,
        /// 停用開機自動啟動 GUI
        #[arg(long)]
        no_auto_launch: bool,
        /// 關閉程式後不保留 CMD
        #[arg(long)]
        no_keep_cmd: bool,
        /// ISO 卷標（預設 SXPC_WINPE）
        #[arg(long, default_value = "SXPC_WINPE")]
        label: String,
    },
    /// [M5] 免安裝 ADK 製作 UEFI + Legacy BIOS 雙開機繁中 WinPE USB 隨身碟
    #[command(name = "winpe-build-usb")]
    WinpeBuildUsb {
        /// 目標可移除式 USB 實體磁碟編號（非系統碟）
        #[arg(long)]
        disk: u32,
        /// 指定 SXPC-FastHddClone.exe 路徑（預設同目錄）
        #[arg(long)]
        gui_exe: Option<PathBuf>,
        /// 指定 sxpc-clone-cli.exe 路徑（選配）
        #[arg(long)]
        cli_exe: Option<PathBuf>,
        /// 自訂基底 .wim 映像（省略時自動偵測）
        #[arg(long)]
        base_wim: Option<PathBuf>,
        /// 選配 x64 驅動程式資料夾（遞迴注入 .inf）
        #[arg(long)]
        drivers: Option<PathBuf>,
        /// 停用開機自動啟動 GUI
        #[arg(long)]
        no_auto_launch: bool,
        /// 關閉程式後不保留 CMD
        #[arg(long)]
        no_keep_cmd: bool,
        /// 磁碟卷標（預設 SXPC_WINPE）
        #[arg(long, default_value = "SXPC_WINPE")]
        label: String,
        /// 略過互動確認
        #[arg(long)]
        yes: bool,
    },
    /// [M5] 非破壞性注入 SXPC-FastHddClone 至既有 WinPE 隨身碟或 boot.wim / WEPE64.WIM
    #[command(name = "winpe-inject")]
    WinpeInject {
        /// 既有 WinPE 隨身碟根目錄（如 E:\）或 .wim 檔案路徑
        #[arg(long)]
        target: PathBuf,
        /// 指定 SXPC-FastHddClone.exe 路徑（預設同目錄）
        #[arg(long)]
        gui_exe: Option<PathBuf>,
        /// 指定 sxpc-clone-cli.exe 路徑（選配）
        #[arg(long)]
        cli_exe: Option<PathBuf>,
        /// 選配 x64 驅動程式資料夾（遞迴注入 .inf）
        #[arg(long)]
        drivers: Option<PathBuf>,
        /// 合併 winpeshl.ini 以開機自動啟動（預設不修改既有外殼）
        #[arg(long)]
        auto_launch: bool,
        /// 不建立 .sxpc.bak 備份
        #[arg(long)]
        no_backup: bool,
    },
}

#[cfg(windows)]
fn is_windows_raw_path(p: &str) -> bool {
    p.starts_with(r"\\.\") || p.starts_with(r"\\?\")
}

#[cfg(windows)]
fn parse_physical_drive_num(p: &str) -> Option<u32> {
    let lower = p.to_ascii_lowercase();
    lower
        .strip_prefix(r"\\.\physicaldrive")
        .and_then(|s| s.parse::<u32>().ok())
}

fn detect_env_info() -> (bool, bool) {
    #[cfg(windows)]
    {
        use fast_hdd_clone_core::disk::windows_disk::{is_running_as_admin, is_winpe_environment};
        (is_winpe_environment(), is_running_as_admin())
    }
    #[cfg(not(windows))]
    {
        (false, false)
    }
}

fn print_banner() {
    println!("================================================================");
    println!("  {}  {}", APP_FULL_TITLE, version_badge());
    println!("  {}", TAGLINE);
    println!("================================================================");
}

fn run_version() -> Result<(), String> {
    let isa = detect_cpu_isa();
    let (is_winpe, is_admin) = detect_env_info();
    let brand_ok = verify_brand_integrity();

    print_banner();
    println!(
        "作業系統：{} ({})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!(
        "CPU 指令集：{} (SSE2={}, AVX2={})",
        isa.display_label, isa.has_sse2, isa.has_avx2
    );
    #[cfg(windows)]
    {
        println!(
            "執行模式：{}",
            if is_winpe {
                "WinPE 開機救援環境"
            } else {
                "Windows 桌面環境"
            }
        );
        println!("系統管理員權限：{}", if is_admin { "是" } else { "否" });
    }
    #[cfg(not(windows))]
    {
        let _ = (is_winpe, is_admin);
        println!("執行模式：跨平台核心/測試環境");
    }
    println!(
        "品牌來源完整性 (GPLv3 §7b)：{}",
        if brand_ok {
            "通過"
        } else {
            "異常（已遭修改）"
        }
    );
    println!("官方倉庫：{}", REPO_URL);
    println!("授權聲明：{}", COPYRIGHT);
    Ok(())
}

fn collect_disks(images: &[PathBuf], sector_size: u32) -> Result<Vec<DiskInfo>, String> {
    if !images.is_empty() {
        let mut out = Vec::new();
        for (i, p) in images.iter().enumerate() {
            let dev = FileBlockDevice::open_readonly(p, sector_size).map_err(|e| e.to_string())?;
            out.push(dev.to_disk_info(i as u32).map_err(|e| e.to_string())?);
        }
        return Ok(out);
    }

    #[cfg(windows)]
    {
        Ok(fast_hdd_clone_core::disk::windows_disk::enumerate_physical_disks())
    }
    #[cfg(not(windows))]
    {
        Err("非 Windows 環境請使用 --image <路徑> 指定虛擬磁碟映像檔。".to_string())
    }
}

fn print_disk_table(disks: &[DiskInfo]) {
    if disks.is_empty() {
        println!("目前未偵測到可用磁碟（Windows 請確認已使用系統管理員身分執行）。");
        return;
    }

    let hdr = format!(
        "{} {} {} {} {} {} {}",
        pad_right_display_width("編號", 6),
        pad_right_display_width("介面", 10),
        pad_right_display_width("型號", 26),
        pad_right_display_width("容量", 13),
        pad_right_display_width("格式", 10),
        pad_right_display_width("4K對齊", 14),
        "備註"
    );
    println!("{}", hdr);
    println!("{}", "-".repeat(95));

    for d in disks {
        let mut notes = Vec::new();
        if d.is_system_disk {
            notes.push("系統碟");
        }
        if d.is_readonly {
            notes.push("唯讀");
        }
        let smart = d.smart_health.label_zh();
        let note_str = if notes.is_empty() {
            format!("SMART:{}", smart)
        } else {
            format!("{} | SMART:{}", notes.join("/"), smart)
        };

        println!(
            "{} {} {} {} {} {} {}",
            pad_right_display_width(&format!("#{}", d.index), 6),
            pad_right_display_width(d.bus_type.label_zh(), 10),
            pad_right_display_width(&truncate_display_width(&d.model, 25), 26),
            pad_right_display_width(&format_bytes_human(d.size_bytes), 13),
            pad_right_display_width(d.partition_table.style.label_zh(), 10),
            pad_right_display_width(d.partition_table.overall_alignment_label_zh(), 14),
            note_str
        );
    }
}

fn run_list(images: Vec<PathBuf>, sector_size: u32, json: bool) -> Result<(), String> {
    let disks = collect_disks(&images, sector_size)?;
    if json {
        let s = serde_json::to_string_pretty(&disks).map_err(|e| e.to_string())?;
        println!("{}", s);
        return Ok(());
    }
    print_banner();
    print_disk_table(&disks);
    Ok(())
}

fn open_inspect_device(path: &str, sector_size: u32) -> Result<Box<dyn BlockDevice>, String> {
    #[cfg(windows)]
    if is_windows_raw_path(path) {
        let raw = fast_hdd_clone_core::disk::windows_disk::WindowsRawDisk::open_readonly(path)
            .map_err(|e| e.to_string())?;
        return Ok(Box::new(raw));
    }
    let f = FileBlockDevice::open_readonly(path, sector_size).map_err(|e| e.to_string())?;
    Ok(Box::new(f))
}

fn run_inspect(path: &str, sector_size: u32, json: bool) -> Result<(), String> {
    let dev = open_inspect_device(path, sector_size)?;
    let info = analyze_partition_table(dev.as_ref()).map_err(|e| e.to_string())?;
    if json {
        let s = serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?;
        println!("{}", s);
        return Ok(());
    }

    print_banner();
    println!("裝置路徑：{}", path);
    println!(
        "容量：{} ({})",
        format_bytes_human(dev.size_bytes()),
        format_bytes_decimal(dev.size_bytes())
    );
    println!(
        "磁區規格：邏輯 {}B / 實體 {}B",
        dev.logical_sector_size(),
        dev.physical_sector_size()
    );
    println!("分割表格式：{}", info.style.label_zh());
    if !info.disk_signature_or_guid.is_empty() {
        println!("磁碟簽章 / GUID：{}", info.disk_signature_or_guid);
    }
    println!();

    if info.partitions.is_empty() {
        println!("（未發現任何分割區）");
    } else {
        println!(
            "{} {} {} {} {} 4K 對齊",
            pad_right_display_width("#", 4),
            pad_right_display_width("名稱", 24),
            pad_right_display_width("類型", 24),
            pad_right_display_width("起始LBA", 12),
            pad_right_display_width("容量", 12)
        );
        println!("{}", "-".repeat(92));
        for p in &info.partitions {
            println!(
                "{} {} {} {} {} {}",
                pad_right_display_width(&p.index.to_string(), 4),
                pad_right_display_width(&truncate_display_width(&p.name, 23), 24),
                pad_right_display_width(&truncate_display_width(&p.type_label, 23), 24),
                pad_right_display_width(&p.start_lba.to_string(), 12),
                pad_right_display_width(&format_bytes_human(p.size_bytes), 12),
                p.alignment.label_zh()
            );
        }
    }

    if !info.warnings.is_empty() {
        println!("\n警示訊息：");
        for w in &info.warnings {
            println!("  [!] {}", w);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_clone(
    source: &str,
    target: &str,
    sector_size: u32,
    verify: bool,
    skip_bad_sectors: bool,
    target_clean_zero: bool,
    use_vss: bool,
    chunk_mb: usize,
    yes: bool,
    json: bool,
) -> Result<(), String> {
    let (is_winpe, _) = detect_env_info();

    let (src_info, src_dev, vss_notes): (DiskInfo, Arc<dyn BlockDevice>, Vec<String>) =
        open_source_for_clone(source, sector_size, use_vss)?;
    let (dst_info, dst_dev): (DiskInfo, Arc<dyn BlockDevice>) =
        open_target_for_clone(target, sector_size, src_dev.size_bytes())?;

    let safety =
        validate_clone_safety(&src_info, &dst_info, is_winpe, false).map_err(|e| e.to_string())?;

    if !json {
        print_banner();
        println!(
            "來源：{} ({})",
            src_info.model,
            format_bytes_human(src_info.size_bytes)
        );
        println!(
            "目標：{} ({})",
            dst_info.model,
            format_bytes_human(dst_info.size_bytes)
        );
        for n in &vss_notes {
            println!("  [VSS] {}", n);
        }
        for w in &safety.warnings {
            println!("  [警示] {}", w);
        }
        println!();
    }

    if !yes {
        print!(
            "⚠️ 警告：目標裝置 {} 上的所有資料將被永久覆寫！確定繼續嗎？(輸入 YES)：",
            target
        );
        io::stdout().flush().map_err(|e| e.to_string())?;
        let mut ans = String::new();
        io::stdin().read_line(&mut ans).map_err(|e| e.to_string())?;
        if ans.trim() != "YES" {
            return Err("使用者未確認，已安全取消對烤作業。".to_string());
        }
    }

    let options = CloneOptions {
        chunk_size: chunk_mb.clamp(1, 64) * 1024 * 1024,
        queue_depth: 4,
        target_is_clean_zeroed: target_clean_zero,
        bad_sector_policy: if skip_bad_sectors {
            BadSectorPolicy::SkipAndZero { max_retries: 2 }
        } else {
            BadSectorPolicy::Abort
        },
        verify_after_clone: verify,
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let mut last_phase: Option<ClonePhase> = None;

    let report = clone_1to1(src_dev, dst_dev, &options, cancel, |p| {
        if json {
            return;
        }
        let pct = if p.total_bytes > 0 {
            (p.bytes_processed as f64 / p.total_bytes as f64) * 100.0
        } else {
            100.0
        };
        let eta = p
            .eta_seconds
            .map(format_duration_zh)
            .unwrap_or_else(|| "--:--".to_string());
        if last_phase != Some(p.phase) {
            if last_phase.is_some() {
                println!();
            }
            last_phase = Some(p.phase);
        }
        print!(
            "\r[{}] {:5.1}% | {}/{} | 速度 {:.1} MB/s (平均 {:.1} MB/s) | 剩餘 {} | 壞軌 {}   ",
            p.phase.label_zh(),
            pct,
            format_bytes_human(p.bytes_processed),
            format_bytes_human(p.total_bytes),
            p.current_speed_mbps,
            p.average_speed_mbps,
            eta,
            p.bad_sector_count
        );
        let _ = io::stdout().flush();
    })
    .map_err(|e| e.to_string())?;

    if json {
        let s = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{}", s);
    } else {
        println!("\n");
        println!(
            "對烤完成！總耗時：{:.2} 秒 | 平均速度：{:.1} MB/s",
            report.elapsed_secs, report.avg_speed_mbps
        );
        println!(
            "實際寫入：{} | 偵測全零：{} | 略過全零寫入：{}",
            format_bytes_human(report.bytes_written),
            format_bytes_human(report.zero_bytes_detected),
            format_bytes_human(report.zero_bytes_skipped)
        );
        println!("壞軌總數：{}", report.bad_sectors.len());
        println!("來源 xxHash3：0x{:016X}", report.source_xxh3);
        if let Some(t) = report.target_xxh3 {
            println!(
                "目標 xxHash3：0x{:016X}（{}）",
                t,
                if report.verified_ok {
                    "驗證一致 ✓"
                } else {
                    "不一致 ✗"
                }
            );
        }
    }
    Ok(())
}

type SourceDeviceBundle = (DiskInfo, Arc<dyn BlockDevice>, Vec<String>);

fn open_source_for_clone(
    source: &str,
    sector_size: u32,
    use_vss: bool,
) -> Result<SourceDeviceBundle, String> {
    #[cfg(windows)]
    if is_windows_raw_path(source) {
        let target_num = parse_physical_drive_num(source);
        let disks = fast_hdd_clone_core::disk::windows_disk::enumerate_physical_disks();
        let info = disks
            .into_iter()
            .find(|d| {
                d.device_path.eq_ignore_ascii_case(source)
                    || (target_num.is_some() && Some(d.index) == target_num)
            })
            .ok_or_else(|| format!("找不到來源實體磁碟 {}", source))?;
        if use_vss {
            let vss_dev =
                fast_hdd_clone_core::engine::vss_hot_clone::VssHotSourceDevice::open_for_disk(
                    source, info.index,
                )
                .map_err(|e| e.to_string())?;
            let sum = vss_dev.summary();
            let mut notes = vec![format!(
                "已為磁碟 #{} 建立 {} 個 VSS 凍結快照",
                sum.disk_number,
                sum.snapshots.len()
            )];
            notes.extend(sum.skipped_notes.clone());
            return Ok((info, Arc::new(vss_dev), notes));
        }
        let dev = fast_hdd_clone_core::disk::windows_disk::WindowsRawDisk::open_readonly(source)
            .map_err(|e| e.to_string())?;
        return Ok((info, Arc::new(dev), Vec::new()));
    }
    if use_vss {
        return Err(
            "--vss 熱克隆僅支援 Windows 實體磁碟路徑（例如 \\\\.\\PhysicalDrive0）。".to_string(),
        );
    }
    let f = FileBlockDevice::open_readonly(source, sector_size).map_err(|e| e.to_string())?;
    let info = f.to_disk_info(0).map_err(|e| e.to_string())?;
    Ok((info, Arc::new(f), Vec::new()))
}

fn open_target_for_clone(
    target: &str,
    sector_size: u32,
    hint_size: u64,
) -> Result<(DiskInfo, Arc<dyn BlockDevice>), String> {
    #[cfg(windows)]
    if is_windows_raw_path(target) {
        let target_num = parse_physical_drive_num(target);
        let disks = fast_hdd_clone_core::disk::windows_disk::enumerate_physical_disks();
        let info = disks
            .into_iter()
            .find(|d| {
                d.device_path.eq_ignore_ascii_case(target)
                    || (target_num.is_some() && Some(d.index) == target_num)
            })
            .ok_or_else(|| format!("找不到目標實體磁碟 {}", target))?;
        // 安全性：在打開可寫控制代碼並卸載目標碟磁碟區之前先完成基本防護判斷
        let (is_winpe, _) = detect_env_info();
        if !is_winpe && info.is_system_disk {
            return Err("安全防護已攔截：禁止覆寫運作中之 Windows 系統碟！".to_string());
        }
        let dev = fast_hdd_clone_core::disk::windows_disk::WindowsRawDisk::open_readwrite_locked(
            target, target_num,
        )
        .map_err(|e| e.to_string())?;
        return Ok((info, Arc::new(dev)));
    }
    let p = std::path::Path::new(target);
    let f = if p.exists() {
        FileBlockDevice::open_readwrite(p, sector_size).map_err(|e| e.to_string())?
    } else {
        FileBlockDevice::create_sized(p, hint_size, sector_size).map_err(|e| e.to_string())?
    };
    let info = f.to_disk_info(1).map_err(|e| e.to_string())?;
    Ok((info, Arc::new(f)))
}

fn run_bench_zero(size_mb: usize) -> Result<(), String> {
    let isa = detect_cpu_isa();
    let total_bytes = size_mb.clamp(4, 1024) * 1024 * 1024;
    let buf = vec![0u8; total_bytes];

    let t0 = Instant::now();
    let all_zero = is_all_zero(&buf);
    let elapsed = t0.elapsed().as_secs_f64().max(0.000_001);
    let gbps = (total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) / elapsed;

    print_banner();
    println!("CPU 加速路徑：{}", isa.display_label);
    println!("掃描資料量：{} MiB", total_bytes / (1024 * 1024));
    println!(
        "判定結果：{}",
        if all_zero {
            "全零 (正確)"
        } else {
            "非全零"
        }
    );
    println!("耗時：{:.4} 秒 | 吞吐量：{:.2} GiB/s", elapsed, gbps);
    Ok(())
}

fn is_standalone_console() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::GetConsoleProcessList;
        let mut pids = [0u32; 4];
        GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) == 1
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn open_rw_target_checked(target: &str, sector_size: u32) -> Result<Box<dyn BlockDevice>, String> {
    #[cfg(windows)]
    if is_windows_raw_path(target) {
        let target_num = parse_physical_drive_num(target);
        let disks = fast_hdd_clone_core::disk::windows_disk::enumerate_physical_disks();
        let info = disks
            .into_iter()
            .find(|d| {
                d.device_path.eq_ignore_ascii_case(target)
                    || (target_num.is_some() && Some(d.index) == target_num)
            })
            .ok_or_else(|| format!("找不到目標實體磁碟 {}", target))?;
        let (is_winpe, _) = detect_env_info();
        if !is_winpe && info.is_system_disk {
            return Err(
                "安全防護已攔截：桌面模式禁止直接修改運作中之 Windows 系統碟分割表！".to_string(),
            );
        }
        let dev = fast_hdd_clone_core::disk::windows_disk::WindowsRawDisk::open_readwrite_locked(
            target, target_num,
        )
        .map_err(|e| e.to_string())?;
        return Ok(Box::new(dev));
    }
    let f = FileBlockDevice::open_readwrite(target, sector_size).map_err(|e| e.to_string())?;
    Ok(Box::new(f))
}

fn confirm_destructive(target: &str, action: &str, yes: bool) -> Result<(), String> {
    if yes {
        return Ok(());
    }
    print!(
        "⚠️ 即將對 {} 執行「{}」，確定繼續嗎？(輸入 YES)：",
        target, action
    );
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut ans = String::new();
    io::stdin().read_line(&mut ans).map_err(|e| e.to_string())?;
    if ans.trim() != "YES" {
        return Err("使用者未確認，已安全取消作業。".to_string());
    }
    Ok(())
}

fn run_init(target: &str, style_str: &str, sector_size: u32, yes: bool) -> Result<(), String> {
    let style = match style_str.to_ascii_lowercase().as_str() {
        "mbr" => PartitionStyle::Mbr,
        "gpt" => PartitionStyle::Gpt,
        other => {
            return Err(format!(
                "不支援的分割表格式「{}」，請使用 mbr 或 gpt。",
                other
            ))
        }
    };
    confirm_destructive(target, &format!("初始化為 {}", style.label_zh()), yes)?;
    let dev = open_rw_target_checked(target, sector_size)?;
    let table = initialize_disk(dev.as_ref(), style).map_err(|e| e.to_string())?;
    print_banner();
    println!(
        "初始化完成！格式：{} | 簽章/GUID：{}",
        table.style.label_zh(),
        table.disk_signature_or_guid
    );
    Ok(())
}

fn run_create_part(
    target: &str,
    kind_str: &str,
    size_mb: Option<u64>,
    label: &str,
    do_format_fat32: bool,
    sector_size: u32,
    yes: bool,
) -> Result<(), String> {
    let kind = match kind_str.to_ascii_lowercase().as_str() {
        "ntfs" | "exfat" => NewPartitionKind::NtfsOrExfat,
        "fat32" => NewPartitionKind::Fat32,
        "efi" | "esp" => NewPartitionKind::EfiSystem,
        "winre" => NewPartitionKind::WinRe,
        "linux" => NewPartitionKind::Linux,
        other => return Err(format!("不支援的分割區類型「{}」。", other)),
    };
    confirm_destructive(target, &format!("建立 4K 對齊 {} 分割區", kind_str), yes)?;
    let dev = open_rw_target_checked(target, sector_size)?;
    let spec = NewPartitionSpec {
        kind,
        label: label.to_string(),
        start_bytes: None,
        size_bytes: size_mb.map(|m| m.saturating_mul(1024 * 1024)),
        bootable: matches!(kind, NewPartitionKind::EfiSystem),
    };
    let part = create_aligned_partition(dev.as_ref(), &spec).map_err(|e| e.to_string())?;
    print_banner();
    println!(
        "已建立分割區 #{}：{} | 容量 {} | 起始 LBA {} | {}",
        part.index,
        part.name,
        format_bytes_human(part.size_bytes),
        part.start_lba,
        part.alignment.label_zh()
    );
    if do_format_fat32 {
        let rep = format_fat32(
            dev.as_ref(),
            part.start_bytes,
            part.size_bytes,
            &Fat32FormatOptions {
                volume_label: label.to_string(),
                cluster_size_bytes: None,
            },
        )
        .map_err(|e| e.to_string())?;
        println!(
            "已完成 FAT32 格式化！叢集 {} B | 總叢集 {} | 資料區 4K 對齊：{} | 卷標：{}",
            rep.layout.cluster_size_bytes,
            rep.layout.total_clusters,
            if rep.layout.data_is_4k_aligned {
                "是"
            } else {
                "否"
            },
            rep.volume_label_ascii
        );
    }
    Ok(())
}

fn run_format_fat32(
    target: &str,
    offset_bytes: Option<u64>,
    size_bytes: Option<u64>,
    label: &str,
    sector_size: u32,
    yes: bool,
) -> Result<(), String> {
    confirm_destructive(target, "FAT32 快速格式化", yes)?;
    let dev = open_rw_target_checked(target, sector_size)?;
    let (start, size) = match (offset_bytes, size_bytes) {
        (Some(s), Some(sz)) => (s, sz),
        _ => {
            let table = analyze_partition_table(dev.as_ref()).map_err(|e| e.to_string())?;
            if let Some(p) = table.partitions.first() {
                (p.start_bytes, p.size_bytes)
            } else {
                (0, dev.size_bytes())
            }
        }
    };
    let rep = format_fat32(
        dev.as_ref(),
        start,
        size,
        &Fat32FormatOptions {
            volume_label: label.to_string(),
            cluster_size_bytes: None,
        },
    )
    .map_err(|e| e.to_string())?;
    print_banner();
    println!(
        "FAT32 格式化完成！區間 {} ({}) | 叢集 {} B | 總叢集 {} | 資料區 4K 對齊：{} | 卷標：{}",
        start,
        format_bytes_human(size),
        rep.layout.cluster_size_bytes,
        rep.layout.total_clusters,
        if rep.layout.data_is_4k_aligned {
            "是"
        } else {
            "否"
        },
        rep.volume_label_ascii
    );
    Ok(())
}

fn run_convert(
    target: &str,
    to_str: &str,
    backup: Option<&Path>,
    dry_run: bool,
    sector_size: u32,
    yes: bool,
) -> Result<(), String> {
    let to_gpt = match to_str.to_ascii_lowercase().as_str() {
        "gpt" => true,
        "mbr" => false,
        other => {
            return Err(format!(
                "不支援的目標格式「{}」，請使用 gpt 或 mbr。",
                other
            ))
        }
    };

    if dry_run {
        let dev = open_inspect_device(target, sector_size)?;
        let rep = if to_gpt {
            check_mbr_to_gpt(dev.as_ref()).map_err(|e| e.to_string())?
        } else {
            check_gpt_to_mbr(dev.as_ref()).map_err(|e| e.to_string())?
        };
        print_banner();
        println!(
            "預檢結果：{} → {} | 可無損轉換：{}",
            rep.from.label_zh(),
            rep.to.label_zh(),
            if rep.eligible { "是 ✓" } else { "否 ✗" }
        );
        for b in &rep.blocking_reasons {
            println!("  [阻礙] {}", b);
        }
        for w in &rep.warnings {
            println!("  [警示] {}", w);
        }
        return if rep.eligible {
            Ok(())
        } else {
            Err("未通過無損轉換預檢。".to_string())
        };
    }

    confirm_destructive(
        target,
        if to_gpt {
            "無損轉換 MBR → GPT"
        } else {
            "無損轉換 GPT → MBR"
        },
        yes,
    )?;
    let dev = open_rw_target_checked(target, sector_size)?;
    let (updated, saved_path) = if to_gpt {
        convert_mbr_to_gpt(dev.as_ref(), backup).map_err(|e| e.to_string())?
    } else {
        convert_gpt_to_mbr(dev.as_ref(), backup).map_err(|e| e.to_string())?
    };
    print_banner();
    println!(
        "無損轉換完成！目前格式：{} | 保留分割區數：{} | 簽章/GUID：{}",
        updated.style.label_zh(),
        updated.partitions.len(),
        updated.disk_signature_or_guid
    );
    if let Some(p) = saved_path {
        println!("已儲存回溯備份：{}", p.display());
    }
    Ok(())
}

fn run_restore_pt(target: &str, backup: &Path, sector_size: u32, yes: bool) -> Result<(), String> {
    confirm_destructive(target, "由回溯備份還原分割表", yes)?;
    let dev = open_rw_target_checked(target, sector_size)?;
    let table = restore_partition_backup(dev.as_ref(), backup).map_err(|e| e.to_string())?;
    print_banner();
    println!(
        "分割表還原完成！格式：{} | 分割區數：{} | 簽章/GUID：{}",
        table.style.label_zh(),
        table.partitions.len(),
        table.disk_signature_or_guid
    );
    Ok(())
}

fn run_analyze_usage(path: &str, sector_size: u32, json: bool) -> Result<(), String> {
    let dev = open_inspect_device(path, sector_size)?;
    let report = analyze_disk_usage(dev.as_ref()).map_err(|e| e.to_string())?;
    if json {
        let s = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{}", s);
        return Ok(());
    }

    print_banner();
    println!("裝置路徑：{}", path);
    println!(
        "總容量：{} | 分割表：{} | 估計已用總量：{} | 建議最小目標容量：{}",
        format_bytes_human(report.disk_size_bytes),
        report.style.label_zh(),
        format_bytes_human(report.total_used_bytes),
        format_bytes_human(report.min_target_bytes_estimate)
    );
    println!();
    if report.partitions.is_empty() {
        println!("（未發現任何可用分割區）");
        return Ok(());
    }
    println!(
        "{} {} {} {} {} {} 可縮容",
        pad_right_display_width("#", 4),
        pad_right_display_width("名稱", 18),
        pad_right_display_width("檔案系統", 12),
        pad_right_display_width("分割區大小", 12),
        pad_right_display_width("實際已用", 12),
        pad_right_display_width("尾端邊界", 12),
    );
    println!("{}", "-".repeat(92));
    for rep in &report.partitions {
        let used_s = rep
            .used_bytes
            .map(format_bytes_human)
            .unwrap_or_else(|| "未知/全拷".to_string());
        let tail_s = rep
            .last_used_byte_end
            .map(format_bytes_human)
            .unwrap_or_else(|| "--".to_string());
        println!(
            "{} {} {} {} {} {} {}",
            pad_right_display_width(&rep.partition.index.to_string(), 4),
            pad_right_display_width(&truncate_display_width(&rep.partition.name, 17), 18),
            pad_right_display_width(rep.fs_kind.label_zh(), 12),
            pad_right_display_width(&format_bytes_human(rep.partition.size_bytes), 12),
            pad_right_display_width(&used_s, 12),
            pad_right_display_width(&tail_s, 12),
            if rep.shrinkable_directly {
                "是 ✓"
            } else {
                "否"
            }
        );
        println!("    └─ {}", rep.note);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_smart_clone(
    source: &str,
    target: &str,
    mode_str: &str,
    target_size_mb: Option<u64>,
    keep_guid: bool,
    no_move_winre: bool,
    skip_bad_sectors: bool,
    use_vss: bool,
    dry_run: bool,
    sector_size: u32,
    yes: bool,
    json: bool,
) -> Result<(), String> {
    let mode = match mode_str.to_ascii_lowercase().as_str() {
        "auto" => SmartCloneMode::Auto,
        "small-to-large" | "s2l" => SmartCloneMode::SmallToLarge,
        "large-to-small" | "l2s" => SmartCloneMode::LargeToSmall,
        other => {
            return Err(format!(
                "不支援的智慧克隆模式「{}」，請使用 auto、small-to-large 或 large-to-small。",
                other
            ))
        }
    };

    let (is_winpe, _) = detect_env_info();
    let (src_info, src_dev, vss_notes) = open_source_for_clone(source, sector_size, use_vss)?;
    if !json {
        for n in &vss_notes {
            println!("  [VSS] {}", n);
        }
    }
    let hint_size = target_size_mb
        .map(|m| m.saturating_mul(1024 * 1024))
        .unwrap_or_else(|| src_dev.size_bytes());

    let opts = SmartCloneOptions {
        mode,
        relocate_trailing_winre: !no_move_winre,
        regenerate_target_disk_guid: !keep_guid,
        chunk_size: 4 * 1024 * 1024,
        bad_sector_policy: if skip_bad_sectors {
            BadSectorPolicy::SkipAndZero { max_retries: 2 }
        } else {
            BadSectorPolicy::Abort
        },
        repair_windows_boot: false,
    };

    if dry_run {
        let dst_size = {
            let p = Path::new(target);
            if p.exists() {
                open_inspect_device(target, sector_size)?.size_bytes()
            } else {
                hint_size
            }
        };
        let plan = plan_smart_clone(src_dev.as_ref(), dst_size, sector_size, &opts)
            .map_err(|e| e.to_string())?;
        if json {
            let s = serde_json::to_string_pretty(&plan).map_err(|e| e.to_string())?;
            println!("{}", s);
        } else {
            print_banner();
            println!(
                "智慧克隆預檢：{} | 可行性：{}",
                plan.effective_mode.label_zh(),
                if plan.eligible {
                    "通過 ✓"
                } else {
                    "阻擋 ✗"
                }
            );
            println!(
                "來源：{} → 目標：{} | 預計寫入：{} | 預計跳過空白：{}",
                format_bytes_human(plan.source_size),
                format_bytes_human(plan.target_size),
                format_bytes_human(plan.estimated_copy_bytes),
                format_bytes_human(plan.estimated_skip_bytes)
            );
            for t in &plan.transfers {
                println!(
                    "  • #{} {}：{} → {} (@{}B) [{}]",
                    t.source.index,
                    t.source.name,
                    format_bytes_human(t.source.size_bytes),
                    format_bytes_human(t.dst_size_bytes),
                    t.dst_start_bytes,
                    t.action_label
                );
            }
            for w in &plan.warnings {
                println!("  [警示] {}", w);
            }
            for b in &plan.blocking_reasons {
                println!("  [阻礙] {}", b);
            }
        }
        return if plan.eligible {
            Ok(())
        } else {
            Err("未通過智慧克隆安全預檢。".to_string())
        };
    }

    let (dst_info, dst_dev) = open_target_for_clone(target, sector_size, hint_size)?;
    validate_clone_safety(&src_info, &dst_info, is_winpe, true).map_err(|e| e.to_string())?;

    let plan = plan_smart_clone(
        src_dev.as_ref(),
        dst_dev.size_bytes(),
        dst_dev.logical_sector_size(),
        &opts,
    )
    .map_err(|e| e.to_string())?;
    if !plan.eligible {
        return Err(format!(
            "智慧克隆安全攔截：\n{}",
            plan.blocking_reasons.join("\n")
        ));
    }

    if !json {
        print_banner();
        println!("模式：{}", plan.effective_mode.label_zh());
        println!(
            "來源：{} ({}) → 目標：{} ({})",
            src_info.model,
            format_bytes_human(src_info.size_bytes),
            dst_info.model,
            format_bytes_human(dst_info.size_bytes)
        );
        for t in &plan.transfers {
            println!(
                "  • #{} {}：{} → {} [{}]",
                t.source.index,
                t.source.name,
                format_bytes_human(t.source.size_bytes),
                format_bytes_human(t.dst_size_bytes),
                t.action_label
            );
        }
        for w in &plan.warnings {
            println!("  [警示] {}", w);
        }
        println!();
    }

    confirm_destructive(target, plan.effective_mode.label_zh(), yes)?;

    let dst_lss = dst_dev.logical_sector_size().max(512) as u64;
    let cancel = Arc::new(AtomicBool::new(false));
    let report = execute_smart_clone(src_dev, Arc::clone(&dst_dev), &opts, cancel, |p| {
        if json {
            return;
        }
        let pct = if p.total_bytes > 0 {
            (p.bytes_processed as f64 / p.total_bytes as f64) * 100.0
        } else {
            100.0
        };
        let eta = p
            .eta_seconds
            .map(format_duration_zh)
            .unwrap_or_else(|| "--:--".to_string());
        print!(
            "\r[{}] {:5.1}% | {} | 速度 {:.1} MB/s | 剩餘 {} | 跳過空白 {}   ",
            p.phase.label_zh(),
            pct,
            truncate_display_width(&p.current_partition, 26),
            p.average_speed_mbps,
            eta,
            format_bytes_human(p.free_bytes_skipped)
        );
        let _ = io::stdout().flush();
    })
    .map_err(|e| e.to_string())?;
    drop(dst_dev);

    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut extend_notes: Vec<String> = Vec::new();
    #[cfg(windows)]
    if is_windows_raw_path(target) {
        if let Some(dno) = parse_physical_drive_num(target) {
            for &(p_start, p_size) in &report.expanded_ntfs_partitions {
                let new_secs = (p_size / dst_lss).saturating_sub(1);
                match fast_hdd_clone_core::engine::windows_boot::extend_ntfs_volume_windows(
                    dno, p_start, new_secs,
                ) {
                    Ok(msg) => extend_notes.push(msg),
                    Err(e) => extend_notes.push(format!(
                        "提醒：分割區邊界已擴展且原 NTFS 結構完整保留，但線上延伸回傳「{}」（可於磁碟管理或 diskpart 執行 extend filesystem 完成）。",
                        e
                    )),
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = dst_lss;

    if json {
        let s = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{}", s);
    } else {
        println!("\n");
        println!(
            "智慧克隆完成！模式：{} | 耗時：{:.2} 秒 | 平均速度：{:.1} MB/s",
            report.effective_mode.label_zh(),
            report.elapsed_secs,
            report.avg_speed_mbps
        );
        println!(
            "實際寫入：{} | 跳過空白：{} | 壞軌：{}",
            format_bytes_human(report.bytes_written),
            format_bytes_human(report.free_bytes_skipped),
            report.bad_sectors.len()
        );
        println!("目標磁碟新簽章 / GUID：{}", report.target_disk_id);
        for note in &extend_notes {
            println!("{}", note);
        }
        if extend_notes.is_empty() && !report.expanded_ntfs_partitions.is_empty() {
            println!("提示：GPT/MBR 分割區邊界已擴展並保留原 NTFS 檔案系統結構一致；Windows 端可自動呼叫 FSCTL_EXTEND_VOLUME，或於磁碟管理 / diskpart 執行 extend filesystem 完成延伸。");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_align_4k(
    target: &str,
    partition: Option<u32>,
    prefer_1mib: bool,
    journal: Option<PathBuf>,
    dry_run: bool,
    sector_size: u32,
    yes: bool,
    json: bool,
) -> Result<(), String> {
    let opts = AlignShiftOptions {
        partition_index: partition,
        prefer_1mib,
        block_size: 4 * 1024 * 1024,
        journal_path: journal,
    };

    if dry_run {
        let dev = open_inspect_device(target, sector_size)?;
        let plan = plan_align_shift(dev.as_ref(), &opts).map_err(|e| e.to_string())?;
        if json {
            let s = serde_json::to_string_pretty(&plan).map_err(|e| e.to_string())?;
            println!("{}", s);
        } else {
            print_banner();
            println!(
                "4K 對齊平移預檢：分割區 #{} ({}) | 檔案系統：{} | 可執行：{}",
                plan.partition.index,
                plan.partition.name,
                plan.fs_kind.label_zh(),
                if plan.eligible { "是 ✓" } else { "否 ✗" }
            );
            if plan.already_aligned {
                println!(
                    "此分割區已達目標對齊邊界（偏移 {} B），無需平移。",
                    plan.old_start_bytes
                );
            } else {
                println!(
                    "起始偏移：{} B → {} B（差值 {} B / {} / {} 區塊）",
                    plan.old_start_bytes,
                    plan.new_start_bytes,
                    plan.delta_bytes,
                    plan.direction.label_zh(),
                    plan.total_blocks
                );
            }
            for w in &plan.warnings {
                println!("  [警示] {}", w);
            }
            for b in &plan.blocking_reasons {
                println!("  [阻礙] {}", b);
            }
        }
        return if plan.eligible {
            Ok(())
        } else {
            Err("未通過 4K 對齊平移安全預檢。".to_string())
        };
    }

    let dev = open_rw_target_checked(target, sector_size)?;
    let plan = plan_align_shift(dev.as_ref(), &opts).map_err(|e| e.to_string())?;
    if !plan.eligible {
        return Err(format!(
            "4K 對齊平移安全攔截：\n{}",
            plan.blocking_reasons.join("\n")
        ));
    }
    if plan.already_aligned {
        if json {
            let rep = execute_align_shift(
                dev.as_ref(),
                &opts,
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .map_err(|e| e.to_string())?;
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            print_banner();
            println!(
                "分割區 #{} 已對齊（偏移 {} B），無需平移。",
                plan.partition.index, plan.old_start_bytes
            );
        }
        return Ok(());
    }

    confirm_destructive(
        target,
        &format!(
            "離線無損 4K 平移分割區 #{} ({} → {})",
            plan.partition.index, plan.old_start_bytes, plan.new_start_bytes
        ),
        yes,
    )?;

    let cancel = Arc::new(AtomicBool::new(false));
    let rep = execute_align_shift(dev.as_ref(), &opts, cancel, |p| {
        if json {
            return;
        }
        let pct = if p.total_bytes > 0 {
            (p.bytes_moved as f64 / p.total_bytes as f64) * 100.0
        } else {
            100.0
        };
        print!(
            "\r[4K 平移] {:5.1}% | 區塊 {}/{} | {:.1} MB/s   ",
            pct, p.completed_blocks, p.total_blocks, p.speed_mbps
        );
        let _ = io::stdout().flush();
    })
    .map_err(|e| e.to_string())?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!("\n");
        println!(
            "4K 對齊平移完成！分割區 #{}：{} B → {} B（{}）",
            rep.partition_index,
            rep.old_start_bytes,
            rep.new_start_bytes,
            rep.direction.label_zh()
        );
        println!(
            "HiddenSectors 同步：{} | WAL 日誌：{} | 耗時：{:.2} 秒",
            if rep.hidden_sectors_updated {
                "已更新 ✓"
            } else {
                "不適用/略過"
            },
            rep.journal_path.display(),
            rep.elapsed_secs
        );
    }
    Ok(())
}

fn run_resume_align_4k(
    target: &str,
    journal: &Path,
    sector_size: u32,
    yes: bool,
    json: bool,
) -> Result<(), String> {
    confirm_destructive(
        target,
        &format!("從 WAL 日誌續傳 4K 平移 ({})", journal.display()),
        yes,
    )?;
    let dev = open_rw_target_checked(target, sector_size)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let rep = resume_align_shift_from_journal(dev.as_ref(), journal, cancel, |p| {
        if json {
            return;
        }
        let pct = if p.total_bytes > 0 {
            (p.bytes_moved as f64 / p.total_bytes as f64) * 100.0
        } else {
            100.0
        };
        print!(
            "\r[續傳 4K 平移] {:5.1}% | 區塊 {}/{} | {:.1} MB/s   ",
            pct, p.completed_blocks, p.total_blocks, p.speed_mbps
        );
        let _ = io::stdout().flush();
    })
    .map_err(|e| e.to_string())?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!("\n");
        println!(
            "續傳 4K 對齊平移完成！自區塊 #{} 續傳至完成（{} B → {} B）",
            rep.resumed_from_block, rep.old_start_bytes, rep.new_start_bytes
        );
    }
    Ok(())
}

fn default_gui_exe_path(override_path: Option<PathBuf>) -> PathBuf {
    if let Some(p) = override_path {
        return p;
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let cand = dir.join("SXPC-FastHddClone.exe");
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from("SXPC-FastHddClone.exe")
}

fn default_cli_exe_path(override_path: Option<PathBuf>) -> Option<PathBuf> {
    if override_path.is_some() {
        return override_path;
    }
    std::env::current_exe().ok().filter(|p| p.is_file())
}

fn run_winpe_probe(json: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        let info = fast_hdd_clone_core::winpe::windows_builder::probe_winpe_environment();
        if json {
            let s = serde_json::to_string_pretty(&info)
                .map_err(|e| format!("JSON 序列化失敗：{}", e))?;
            println!("{}", s);
        } else {
            print_banner();
            println!("=== WinPE 免 ADK 製作環境偵測 ===");
            println!(
                "目前環境：{}",
                if info.is_winpe {
                    "WinPE 離線救援模式"
                } else {
                    "Windows 桌面系統"
                }
            );
            println!(
                "本機 Winre.wim：{}",
                info.winre_wim_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "未偵測到".to_string())
            );
            println!(
                "ADK winpe.wim：{}",
                info.adk_winpe_wim_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "未安裝".to_string())
            );
            println!(
                "BIOS bootmgr：{}  |  etfsboot.com：{}",
                info.bootmgr_bios_path.is_some(),
                info.etfsboot_path.is_some()
            );
            println!(
                "UEFI bootmgfw.efi：{}  |  boot.sdi：{}",
                info.bootmgfw_efi_path.is_some(),
                info.boot_sdi_path.is_some()
            );
            println!(
                "系統工具：DISM={}  |  bcdedit={}  |  bootsect={}",
                info.dism_available,
                info.bcdedit_available,
                info.bootsect_path.is_some()
            );
            println!("可免裝 ADK 獨立製作：{}", info.can_build_standalone());
            for n in &info.notes {
                println!("• {}", n);
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if json {
            println!("{{\"platform\":\"non-windows\",\"can_build_standalone\":false}}");
        } else {
            println!("目前為非 Windows 平台；請於 Windows 主機執行 winpe-probe 偵測 Winre.wim 與開機檔。");
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn run_winpe_build_iso(
    output: PathBuf,
    gui_exe: Option<PathBuf>,
    cli_exe: Option<PathBuf>,
    base_wim: Option<PathBuf>,
    drivers: Option<PathBuf>,
    no_auto_launch: bool,
    no_keep_cmd: bool,
    label: String,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        use fast_hdd_clone_core::winpe::windows_builder::execute_winpe_build;
        use fast_hdd_clone_core::winpe::{WinPeBaseSource, WinPeBuildOptions, WinPeOperationMode};
        let opts = WinPeBuildOptions {
            mode: WinPeOperationMode::CreateIso,
            base_source: base_wim
                .map(WinPeBaseSource::CustomWim)
                .unwrap_or(WinPeBaseSource::AutoDetect),
            target_usb_disk_index: None,
            output_iso_path: Some(output),
            existing_wim_or_drive: None,
            gui_exe_path: default_gui_exe_path(gui_exe),
            cli_exe_path: default_cli_exe_path(cli_exe),
            drivers_dir: drivers,
            auto_launch_gui: !no_auto_launch,
            keep_cmd_after_exit: !no_keep_cmd,
            backup_existing_wim: false,
            volume_label: label,
        };
        let rep = execute_winpe_build(&opts, |p| {
            println!(
                "[{}/{}] {:3.0}% {}",
                p.step_index, p.total_steps, p.percent, p.message
            );
        })
        .map_err(|e| e.to_string())?;
        println!(
            "完成！ISO：{}（UEFI={} / BIOS={}，耗時 {:.1} 秒）",
            rep.output_target, rep.uefi_bootable, rep.bios_bootable, rep.elapsed_secs
        );
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (
            default_gui_exe_path(gui_exe),
            default_cli_exe_path(cli_exe),
            output,
            base_wim,
            drivers,
            no_auto_launch,
            no_keep_cmd,
            label,
        );
        Err(
            "製作 WinPE ISO 僅支援在 Windows 環境執行（需要 DISM / bcdedit / 系統開機檔）。"
                .to_string(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn run_winpe_build_usb(
    disk: u32,
    gui_exe: Option<PathBuf>,
    cli_exe: Option<PathBuf>,
    base_wim: Option<PathBuf>,
    drivers: Option<PathBuf>,
    no_auto_launch: bool,
    no_keep_cmd: bool,
    label: String,
    yes: bool,
) -> Result<(), String> {
    confirm_destructive(
        &format!("USB 磁碟 #{}", disk),
        "清除並重新分割以製作 UEFI + Legacy BIOS 雙開機 WinPE 隨身碟",
        yes,
    )?;
    #[cfg(windows)]
    {
        use fast_hdd_clone_core::winpe::windows_builder::execute_winpe_build;
        use fast_hdd_clone_core::winpe::{WinPeBaseSource, WinPeBuildOptions, WinPeOperationMode};
        let opts = WinPeBuildOptions {
            mode: WinPeOperationMode::CreateUsb,
            base_source: base_wim
                .map(WinPeBaseSource::CustomWim)
                .unwrap_or(WinPeBaseSource::AutoDetect),
            target_usb_disk_index: Some(disk),
            output_iso_path: None,
            existing_wim_or_drive: None,
            gui_exe_path: default_gui_exe_path(gui_exe),
            cli_exe_path: default_cli_exe_path(cli_exe),
            drivers_dir: drivers,
            auto_launch_gui: !no_auto_launch,
            keep_cmd_after_exit: !no_keep_cmd,
            backup_existing_wim: false,
            volume_label: label,
        };
        let rep = execute_winpe_build(&opts, |p| {
            println!(
                "[{}/{}] {:3.0}% {}",
                p.step_index, p.total_steps, p.percent, p.message
            );
        })
        .map_err(|e| e.to_string())?;
        println!(
            "完成！USB 隨身碟：{}（UEFI={} / BIOS={}，耗時 {:.1} 秒）",
            rep.output_target, rep.uefi_bootable, rep.bios_bootable, rep.elapsed_secs
        );
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (
            default_gui_exe_path(gui_exe),
            default_cli_exe_path(cli_exe),
            disk,
            base_wim,
            drivers,
            no_auto_launch,
            no_keep_cmd,
            label,
        );
        Err(
            "製作 WinPE USB 隨身碟僅支援在 Windows 環境執行（需要 diskpart / DISM / bcdedit）。"
                .to_string(),
        )
    }
}

fn run_winpe_inject(
    target: PathBuf,
    gui_exe: Option<PathBuf>,
    cli_exe: Option<PathBuf>,
    drivers: Option<PathBuf>,
    auto_launch: bool,
    no_backup: bool,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        use fast_hdd_clone_core::winpe::windows_builder::execute_winpe_build;
        use fast_hdd_clone_core::winpe::{WinPeBaseSource, WinPeBuildOptions, WinPeOperationMode};
        let opts = WinPeBuildOptions {
            mode: WinPeOperationMode::InjectExisting,
            base_source: WinPeBaseSource::AutoDetect,
            target_usb_disk_index: None,
            output_iso_path: None,
            existing_wim_or_drive: Some(target),
            gui_exe_path: default_gui_exe_path(gui_exe),
            cli_exe_path: default_cli_exe_path(cli_exe),
            drivers_dir: drivers,
            auto_launch_gui: auto_launch,
            keep_cmd_after_exit: true,
            backup_existing_wim: !no_backup,
            volume_label: "SXPC_WINPE".to_string(),
        };
        let rep = execute_winpe_build(&opts, |p| {
            println!(
                "[{}/{}] {:3.0}% {}",
                p.step_index, p.total_steps, p.percent, p.message
            );
        })
        .map_err(|e| e.to_string())?;
        println!(
            "完成！已注入 {}（備份：{:?}，驅動數：{}，耗時 {:.1} 秒）",
            rep.base_wim_used, rep.backup_path, rep.drivers_injected, rep.elapsed_secs
        );
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (
            default_gui_exe_path(gui_exe),
            default_cli_exe_path(cli_exe),
            target,
            drivers,
            auto_launch,
            no_backup,
        );
        Err("注入既有 WinPE WIM 僅支援在 Windows 環境執行（需要 DISM）。".to_string())
    }
}

fn print_no_arg_guide() {
    print_banner();
    println!("這是命令列引擎工具 (CLI)。常用指令：");
    println!("  sxpc-clone-cli version              顯示版本與 CPU 指令集狀態");
    println!("  sxpc-clone-cli list                 列出本機實體磁碟與 4K 對齊狀態");
    println!("  sxpc-clone-cli inspect <裝置路徑>   檢視 MBR / GPT 分割表細節");
    println!("  sxpc-clone-cli analyze-usage <路徑> 分析 NTFS $Bitmap / FAT32 已用空間與尾端邊界");
    println!("  sxpc-clone-cli clone --source ... --target ... [--vss] [--verify]");
    println!("  sxpc-clone-cli smart-clone --source ... --target ... [--mode auto|small-to-large|large-to-small] [--vss]");
    println!(
        "  sxpc-clone-cli align-4k --target ... [--partition N] [--prefer-1mib] [--journal ...]"
    );
    println!("  sxpc-clone-cli resume-align-4k --target ... --journal ...");
    println!("  sxpc-clone-cli winpe-probe          偵測免 ADK WinPE 製作環境");
    println!("  sxpc-clone-cli winpe-build-iso --output SXPC-WinPE.iso [--drivers ...]");
    println!("  sxpc-clone-cli winpe-build-usb --disk N [--drivers ...] [--yes]");
    println!("  sxpc-clone-cli winpe-inject --target <E:\\ 或 boot.wim> [--drivers ...]");
    println!("  sxpc-clone-cli init --target ... --style <mbr|gpt>");
    println!("  sxpc-clone-cli create-part --target ... --kind fat32 --format-fat32");
    println!("  sxpc-clone-cli format-fat32 --target ... --label SXPC_FAT32");
    println!("  sxpc-clone-cli convert --target ... --to <gpt|mbr> [--backup ...]");
    println!("  sxpc-clone-cli restore-pt --target ... --backup ...");
    println!("  sxpc-clone-cli bench-zero           壓測 SIMD 全零偵測吞吐量");
    println!();
    println!("提示：若要使用圖形介面，請直接執行 SXPC-FastHddClone.exe");
}

fn main() -> ExitCode {
    init_console_utf8();
    if std::env::args_os().len() <= 1 {
        print_no_arg_guide();
        if is_standalone_console() {
            print!("\n按 Enter 鍵關閉視窗...");
            let _ = io::stdout().flush();
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line);
        }
        return ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    let res = match cli.command {
        Commands::Version => run_version(),
        Commands::List {
            images,
            sector_size,
            json,
        } => run_list(images, sector_size, json),
        Commands::Inspect {
            path,
            sector_size,
            json,
        } => run_inspect(&path, sector_size, json),
        Commands::Clone {
            source,
            target,
            sector_size,
            verify,
            skip_bad_sectors,
            target_clean_zero,
            vss,
            chunk_mb,
            yes,
            json,
        } => run_clone(
            &source,
            &target,
            sector_size,
            verify,
            skip_bad_sectors,
            target_clean_zero,
            vss,
            chunk_mb,
            yes,
            json,
        ),
        Commands::BenchZero { size_mb } => run_bench_zero(size_mb),
        Commands::Init {
            target,
            style,
            sector_size,
            yes,
        } => run_init(&target, &style, sector_size, yes),
        Commands::CreatePart {
            target,
            kind,
            size_mb,
            label,
            format_fat32,
            sector_size,
            yes,
        } => run_create_part(
            &target,
            &kind,
            size_mb,
            &label,
            format_fat32,
            sector_size,
            yes,
        ),
        Commands::FormatFat32 {
            target,
            offset_bytes,
            size_bytes,
            label,
            sector_size,
            yes,
        } => run_format_fat32(&target, offset_bytes, size_bytes, &label, sector_size, yes),
        Commands::Convert {
            target,
            to,
            backup,
            dry_run,
            sector_size,
            yes,
        } => run_convert(&target, &to, backup.as_deref(), dry_run, sector_size, yes),
        Commands::RestorePt {
            target,
            backup,
            sector_size,
            yes,
        } => run_restore_pt(&target, &backup, sector_size, yes),
        Commands::AnalyzeUsage {
            path,
            sector_size,
            json,
        } => run_analyze_usage(&path, sector_size, json),
        Commands::SmartClone {
            source,
            target,
            mode,
            target_size_mb,
            keep_guid,
            no_move_winre,
            skip_bad_sectors,
            vss,
            dry_run,
            sector_size,
            yes,
            json,
        } => run_smart_clone(
            &source,
            &target,
            &mode,
            target_size_mb,
            keep_guid,
            no_move_winre,
            skip_bad_sectors,
            vss,
            dry_run,
            sector_size,
            yes,
            json,
        ),
        Commands::Align4k {
            target,
            partition,
            prefer_1mib,
            journal,
            dry_run,
            sector_size,
            yes,
            json,
        } => run_align_4k(
            &target,
            partition,
            prefer_1mib,
            journal,
            dry_run,
            sector_size,
            yes,
            json,
        ),
        Commands::ResumeAlign4k {
            target,
            journal,
            sector_size,
            yes,
            json,
        } => run_resume_align_4k(&target, &journal, sector_size, yes, json),
        Commands::WinpeProbe { json } => run_winpe_probe(json),
        Commands::WinpeBuildIso {
            output,
            gui_exe,
            cli_exe,
            base_wim,
            drivers,
            no_auto_launch,
            no_keep_cmd,
            label,
        } => run_winpe_build_iso(
            output,
            gui_exe,
            cli_exe,
            base_wim,
            drivers,
            no_auto_launch,
            no_keep_cmd,
            label,
        ),
        Commands::WinpeBuildUsb {
            disk,
            gui_exe,
            cli_exe,
            base_wim,
            drivers,
            no_auto_launch,
            no_keep_cmd,
            label,
            yes,
        } => run_winpe_build_usb(
            disk,
            gui_exe,
            cli_exe,
            base_wim,
            drivers,
            no_auto_launch,
            no_keep_cmd,
            label,
            yes,
        ),
        Commands::WinpeInject {
            target,
            gui_exe,
            cli_exe,
            drivers,
            auto_launch,
            no_backup,
        } => run_winpe_inject(target, gui_exe, cli_exe, drivers, auto_launch, no_backup),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("錯誤：{}", msg);
            ExitCode::FAILURE
        }
    }
}
