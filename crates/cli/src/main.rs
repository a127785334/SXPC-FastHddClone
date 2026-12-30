//! `sxpc-clone-cli` — SXPC(三鈊電腦) FastHddClone (Zh-Tw) 命令列引擎介面。

use clap::{Parser, Subcommand};
use fast_hdd_clone_core::disk::file_device::FileBlockDevice;
use fast_hdd_clone_core::disk::{BlockDevice, DiskInfo};
use fast_hdd_clone_core::engine::{
    clone_1to1, validate_clone_safety, BadSectorPolicy, CloneOptions, ClonePhase,
};
use fast_hdd_clone_core::partition::analyze_partition_table;
use fast_hdd_clone_core::simd::{detect_cpu_isa, is_all_zero};
use fast_hdd_clone_core::text_zhtw::{
    format_bytes_decimal, format_bytes_human, format_duration_zh, init_console_utf8,
    pad_right_display_width, truncate_display_width,
};
use fast_hdd_clone_core::{
    verify_brand_integrity, version_badge, APP_FULL_TITLE, COPYRIGHT, REPO_URL, TAGLINE,
};
use std::io::{self, Write};
use std::path::PathBuf;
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
    chunk_mb: usize,
    yes: bool,
    json: bool,
) -> Result<(), String> {
    let (is_winpe, _) = detect_env_info();

    let (src_info, src_dev): (DiskInfo, Arc<dyn BlockDevice>) =
        open_source_for_clone(source, sector_size)?;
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

fn open_source_for_clone(
    source: &str,
    sector_size: u32,
) -> Result<(DiskInfo, Arc<dyn BlockDevice>), String> {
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
        let dev = fast_hdd_clone_core::disk::windows_disk::WindowsRawDisk::open_readonly(source)
            .map_err(|e| e.to_string())?;
        return Ok((info, Arc::new(dev)));
    }
    let f = FileBlockDevice::open_readonly(source, sector_size).map_err(|e| e.to_string())?;
    let info = f.to_disk_info(0).map_err(|e| e.to_string())?;
    Ok((info, Arc::new(f)))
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

fn print_no_arg_guide() {
    print_banner();
    println!("這是命令列引擎工具 (CLI)。常用指令：");
    println!("  sxpc-clone-cli version              顯示版本與 CPU 指令集狀態");
    println!("  sxpc-clone-cli list                 列出本機實體磁碟與 4K 對齊狀態");
    println!("  sxpc-clone-cli inspect <裝置路徑>   檢視 MBR / GPT 分割表細節");
    println!("  sxpc-clone-cli clone --source ... --target ... [--verify]");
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
            chunk_mb,
            yes,
            json,
        ),
        Commands::BenchZero { size_mb } => run_bench_zero(size_mb),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("錯誤：{}", msg);
            ExitCode::FAILURE
        }
    }
}
