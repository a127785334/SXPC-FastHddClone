//! Windows 原生 WinPE 雙開機隨身碟 / ISO 製作與既有 PE 注入引擎。
//!
//! 全程僅呼叫 Windows 內建工具（`reagentc.exe`、`dism.exe`、`bcdedit.exe`、`diskpart.exe`、
//! `bootsect.exe` 與隱藏視窗之 `powershell.exe`）及純 Rust `iso_builder`，**零新增靜態 DLL 依賴**，
//! 完全免安裝 Microsoft Windows ADK 即可製作 UEFI + Legacy BIOS 雙開機繁中救援隨身碟與 ISO。

use super::iso_builder::{build_bootable_iso, build_efisys_fat16_image, IsoBuildOptions};
use super::{
    generate_desktop_launcher_cmd, generate_fresh_winpeshl_ini, generate_sxpc_boot_cmd,
    merge_existing_winpeshl_ini, parse_reagentc_winre_dir, resolve_existing_wim_path,
    UsbTargetDisk, WinPeBaseSource, WinPeBuildOptions, WinPeBuildReport, WinPeEnvironmentInfo,
    WinPeOperationMode, WinPeProgress,
};
use crate::disk::windows_disk::{enumerate_physical_disks, is_winpe_environment};
use crate::disk::BusType;
use crate::error::CloneError;
use crate::text_zhtw::to_utf16_null;
use std::fs;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_NORMAL};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MIN_USB_BYTES: u64 = 1_400 * 1024 * 1024;
const FAT32_SPLIT_THRESHOLD: u64 = 32 * 1024 * 1024 * 1024;
const LARGE_DISK_WARN_BYTES: u64 = 128 * 1024 * 1024 * 1024;

fn run_hidden(program: &str, args: &[&str]) -> Result<Output, CloneError> {
    Command::new(program)
        .creation_flags(CREATE_NO_WINDOW)
        .args(args)
        .output()
        .map_err(|e| CloneError::io(format!("執行 {} 失敗", program), e))
}

fn run_hidden_path_args(program: &str, args: &[String]) -> Result<Output, CloneError> {
    Command::new(program)
        .creation_flags(CREATE_NO_WINDOW)
        .args(args)
        .output()
        .map_err(|e| CloneError::io(format!("執行 {} 失敗", program), e))
}

fn output_text(out: &Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    format!("{}\n{}", stdout.trim(), stderr.trim())
        .trim()
        .to_string()
}

fn sys_root() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

fn first_existing(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|p| p.exists()).cloned()
}

fn clear_file_readonly_hidden(path: &Path) {
    let wide = to_utf16_null(&path.to_string_lossy());
    unsafe {
        SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_NORMAL);
    }
    if let Ok(meta) = fs::metadata(path) {
        let mut perm = meta.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = fs::set_permissions(path, perm);
        }
    }
}

fn unique_work_dir() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    std::env::temp_dir().join(format!("sxpc-winpe-{}-{}", std::process::id(), ts))
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// RAII 管理 `dism /Mount-Image`，若中途發生任何錯誤自動執行 `/Discard` 卸載，不殘留孤兒掛載目錄。
struct MountedWimGuard {
    mount_dir: PathBuf,
    active: bool,
}

impl MountedWimGuard {
    fn mount(wim_path: &Path, mount_dir: &Path) -> Result<Self, CloneError> {
        fs::create_dir_all(mount_dir)
            .map_err(|e| CloneError::io(format!("建立掛載目錄 {}", mount_dir.display()), e))?;
        let args = vec![
            "/Mount-Image".to_string(),
            format!("/ImageFile:{}", wim_path.display()),
            "/Index:1".to_string(),
            format!("/MountDir:{}", mount_dir.display()),
        ];
        let out = run_hidden_path_args("dism.exe", &args)?;
        if !out.status.success() {
            let _ = fs::remove_dir_all(mount_dir);
            return Err(CloneError::Unsupported(format!(
                "DISM 掛載 WIM 失敗（{}）：\n{}",
                wim_path.display(),
                output_text(&out)
            )));
        }
        Ok(Self {
            mount_dir: mount_dir.to_path_buf(),
            active: true,
        })
    }

    fn path(&self) -> &Path {
        &self.mount_dir
    }

    fn commit(mut self) -> Result<(), CloneError> {
        let args = vec![
            "/Unmount-Image".to_string(),
            format!("/MountDir:{}", self.mount_dir.display()),
            "/Commit".to_string(),
        ];
        let out = run_hidden_path_args("dism.exe", &args)?;
        if !out.status.success() {
            return Err(CloneError::Unsupported(format!(
                "DISM 提交卸載 WIM 失敗：\n{}",
                output_text(&out)
            )));
        }
        self.active = false;
        let _ = fs::remove_dir_all(&self.mount_dir);
        Ok(())
    }
}

impl Drop for MountedWimGuard {
    fn drop(&mut self) {
        if self.active {
            let args = vec![
                "/Unmount-Image".to_string(),
                format!("/MountDir:{}", self.mount_dir.display()),
                "/Discard".to_string(),
            ];
            let _ = run_hidden_path_args("dism.exe", &args);
            let _ = fs::remove_dir_all(&self.mount_dir);
        }
    }
}

fn find_adk_winpe_wim() -> Option<PathBuf> {
    let mut cands = Vec::new();
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(base) = std::env::var_os(env_key) {
            cands.push(
                PathBuf::from(base)
                    .join("Windows Kits")
                    .join("10")
                    .join("Assessment and Deployment Kit")
                    .join("Windows Preinstallation Environment")
                    .join("amd64")
                    .join("en-us")
                    .join("winpe.wim"),
            );
        }
    }
    first_existing(&cands)
}

fn find_winre_wim() -> Option<PathBuf> {
    if let Ok(out) = run_hidden("reagentc.exe", &["/info"]) {
        if let Some(dir) = parse_reagentc_winre_dir(&String::from_utf8_lossy(&out.stdout)) {
            let wim = PathBuf::from(format!(r"{}\Winre.wim", dir.trim_end_matches('\\')));
            if wim.exists() {
                return Some(wim);
            }
        }
    }
    let root = sys_root();
    let sys_drive = std::env::var_os("SystemDrive")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\"));
    first_existing(&[
        root.join("System32").join("Recovery").join("Winre.wim"),
        sys_drive
            .join("Recovery")
            .join("WindowsRE")
            .join("Winre.wim"),
    ])
}

/// 偵測本機可用之 `Winre.wim`、Windows ADK、UEFI / BIOS 開機檔與系統工具。
pub fn probe_winpe_environment() -> WinPeEnvironmentInfo {
    let root = sys_root();
    let is_winpe = is_winpe_environment();
    let winre_wim_path = find_winre_wim();
    let adk_winpe_wim_path = find_adk_winpe_wim();
    let bootmgr_bios_path = first_existing(&[
        root.join("Boot").join("PCAT").join("bootmgr"),
        PathBuf::from(r"C:\bootmgr"),
    ]);
    let bootmgfw_efi_path = first_existing(&[
        root.join("Boot").join("EFI").join("bootmgfw.efi"),
        root.join("Boot").join("EFI").join("bootmgr.efi"),
    ]);
    let etfsboot_path = first_existing(&[root
        .join("Boot")
        .join("DVD")
        .join("PCAT")
        .join("etfsboot.com")]);
    let boot_sdi_path = first_existing(&[
        root.join("Boot").join("DVD").join("PCAT").join("boot.sdi"),
        root.join("System32").join("boot.sdi"),
    ]);
    let boot_fonts_dir = {
        let p = root.join("Boot").join("Fonts");
        p.is_dir().then_some(p)
    };
    let dism_available = root.join("System32").join("Dism.exe").exists()
        || root.join("System32").join("dism.exe").exists();
    let bcdedit_available = root.join("System32").join("bcdedit.exe").exists();
    let bootsect_path = first_existing(&[root.join("System32").join("bootsect.exe")]);

    let mut notes = Vec::new();
    if is_winpe {
        notes.push("目前位於 WinPE 環境：若需製作新隨身碟，請手動指定基底 .wim 或使用「注入既有 PE」功能。".to_string());
    } else if winre_wim_path.is_some() {
        notes.push("已偵測本機繁中 Winre.wim，免安裝 Windows ADK 即可一鍵製作 UEFI + Legacy BIOS 雙開機救援碟與 ISO！".to_string());
    } else if adk_winpe_wim_path.is_some() {
        notes.push("已偵測 Windows ADK winpe.wim，可直接用於製作救援隨身碟與 ISO。".to_string());
    } else {
        notes.push("未自動找到 Winre.wim 或 ADK winpe.wim（若非管理員權限，reagentc /info 可能無法顯示位置）；亦可手動選擇 .wim 基底檔。".to_string());
    }
    if etfsboot_path.is_none() {
        notes.push("本機缺少 Boot\\DVD\\PCAT\\etfsboot.com：ISO 將以 UEFI 模式封裝（USB 隨身碟仍支援 UEFI + Legacy BIOS 雙開機）。".to_string());
    }

    WinPeEnvironmentInfo {
        winre_wim_path,
        adk_winpe_wim_path,
        bootmgr_bios_path,
        bootmgfw_efi_path,
        etfsboot_path,
        boot_sdi_path,
        boot_fonts_dir,
        dism_available,
        bcdedit_available,
        bootsect_path,
        is_winpe,
        notes,
    }
}

fn query_disk_drive_letters(disk_num: u32) -> Vec<String> {
    let script = format!(
        "Get-Partition -DiskNumber {} -ErrorAction SilentlyContinue | Where-Object {{ $_.DriveLetter }} | ForEach-Object {{ \"$($_.DriveLetter):\" }}",
        disk_num
    );
    let Ok(out) = run_hidden(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
    ) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// 僅列舉非系統碟之 USB / 可移除式外接磁碟，防止誤清本機硬碟。
pub fn enumerate_usb_target_disks() -> Vec<UsbTargetDisk> {
    enumerate_physical_disks()
        .into_iter()
        .filter(|d| {
            !d.is_system_disk && (d.bus_type == BusType::Usb || d.is_removable) && d.size_bytes > 0
        })
        .map(|d| UsbTargetDisk {
            disk_index: d.index,
            device_path: d.device_path,
            model: d.model,
            size_bytes: d.size_bytes,
            drive_letters: query_disk_drive_letters(d.index),
            is_removable: d.is_removable,
            large_disk_warning: d.size_bytes > LARGE_DISK_WARN_BYTES,
        })
        .collect()
}

fn count_inf_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0usize;
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_dir() {
            total += count_inf_files(&p);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("inf"))
        {
            total += 1;
        }
    }
    total
}

fn copy_dir_files(src: &Path, dst: &Path) -> Result<(), CloneError> {
    fs::create_dir_all(dst)
        .map_err(|e| CloneError::io(format!("建立目錄 {}", dst.display()), e))?;
    let entries =
        fs::read_dir(src).map_err(|e| CloneError::io(format!("讀取目錄 {}", src.display()), e))?;
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_file() {
            let target = dst.join(ent.file_name());
            fs::copy(&p, &target).map_err(|e| {
                CloneError::io(format!("複製 {} → {}", p.display(), target.display()), e)
            })?;
        }
    }
    Ok(())
}

fn copy_sxpc_binaries(dest_dir: &Path, opts: &WinPeBuildOptions) -> Result<(), CloneError> {
    fs::create_dir_all(dest_dir)
        .map_err(|e| CloneError::io(format!("建立 SXPC 目錄 {}", dest_dir.display()), e))?;
    let gui_dst = dest_dir.join("SXPC-FastHddClone.exe");
    fs::copy(&opts.gui_exe_path, &gui_dst).map_err(|e| {
        CloneError::io(
            format!(
                "複製 GUI 執行檔 {} → {}",
                opts.gui_exe_path.display(),
                gui_dst.display()
            ),
            e,
        )
    })?;
    if let Some(ref cli_src) = opts.cli_exe_path {
        if cli_src.is_file() {
            let cli_dst = dest_dir.join("sxpc-clone-cli.exe");
            fs::copy(cli_src, &cli_dst).map_err(|e| {
                CloneError::io(
                    format!(
                        "複製 CLI 執行檔 {} → {}",
                        cli_src.display(),
                        cli_dst.display()
                    ),
                    e,
                )
            })?;
        }
    }
    Ok(())
}

fn customize_mounted_wim(
    mount_dir: &Path,
    opts: &WinPeBuildOptions,
    notes: &mut Vec<String>,
) -> Result<usize, CloneError> {
    let sxpc_dir = mount_dir.join("Windows").join("System32").join("SXPC");
    copy_sxpc_binaries(&sxpc_dir, opts)?;

    // 寫入桌面與 System32 快速啟動批次檔
    let launcher = generate_desktop_launcher_cmd();
    for rel in [
        r"Windows\System32\SXPC-FastHddClone.cmd",
        r"Users\Default\Desktop\SXPC-FastHddClone.cmd",
        r"Users\Public\Desktop\SXPC-FastHddClone.cmd",
    ] {
        let p = mount_dir.join(rel);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&p, launcher.as_bytes());
    }

    // 確保繁體中文微軟正黑體存在，避免文字變方塊
    let host_fonts = sys_root().join("Fonts");
    let dst_fonts = mount_dir.join("Windows").join("Fonts");
    if !dst_fonts.join("msjh.ttc").exists() && host_fonts.join("msjh.ttc").exists() {
        let _ = fs::create_dir_all(&dst_fonts);
        for fname in ["msjh.ttc", "msjhbd.ttc"] {
            let src = host_fonts.join(fname);
            let dst = dst_fonts.join(fname);
            if src.exists() && !dst.exists() {
                let _ = fs::copy(&src, &dst);
            }
        }
        notes.push("已自動補入繁體中文微軟正黑體字型（msjh.ttc / msjhbd.ttc）。".to_string());
    }

    // 設定開機啟動腳本
    let ini_path = mount_dir
        .join("Windows")
        .join("System32")
        .join("winpeshl.ini");
    match opts.mode {
        WinPeOperationMode::CreateUsb | WinPeOperationMode::CreateIso => {
            let boot_cmd = generate_sxpc_boot_cmd(opts.keep_cmd_after_exit);
            fs::write(sxpc_dir.join("sxpc_boot.cmd"), boot_cmd.as_bytes())
                .map_err(|e| CloneError::io("寫入 sxpc_boot.cmd", e))?;
            let ini = generate_fresh_winpeshl_ini(opts.auto_launch_gui, opts.keep_cmd_after_exit);
            fs::write(&ini_path, ini.as_bytes())
                .map_err(|e| CloneError::io("寫入 winpeshl.ini", e))?;
        }
        WinPeOperationMode::InjectExisting => {
            let existing = fs::read_to_string(&ini_path).ok();
            if let Some(merged) =
                merge_existing_winpeshl_ini(existing.as_deref(), opts.auto_launch_gui)
            {
                fs::write(&ini_path, merged.as_bytes())
                    .map_err(|e| CloneError::io("更新既有 winpeshl.ini", e))?;
                notes.push("已以非破壞性方式合併 winpeshl.ini（保留既有 PE 外殼）。".to_string());
            } else {
                notes.push(
                    "保留原有 winpeshl.ini 未變更（可於 PE 桌面執行 SXPC-FastHddClone.cmd 啟動）。"
                        .to_string(),
                );
            }
        }
    }

    // 遞迴注入驅動程式（Intel VMD / NVMe / SATA RAID / USB3）
    let mut injected = 0usize;
    if let Some(ref drv_dir) = opts.drivers_dir {
        if !drv_dir.as_os_str().is_empty() && drv_dir.is_dir() {
            let inf_count = count_inf_files(drv_dir);
            if inf_count > 0 {
                let args = vec![
                    format!("/Image:{}", mount_dir.display()),
                    "/Add-Driver".to_string(),
                    format!("/Driver:{}", drv_dir.display()),
                    "/Recurse".to_string(),
                    "/ForceUnsigned".to_string(),
                ];
                let out = run_hidden_path_args("dism.exe", &args)?;
                if out.status.success() {
                    injected = inf_count;
                    notes.push(format!(
                        "已遞迴注入 {} 個 .inf 驅動程式（{}）。",
                        inf_count,
                        drv_dir.display()
                    ));
                } else {
                    notes.push(format!(
                        "部分驅動注入出現警告（ExitCode {:?}）：{}",
                        out.status.code(),
                        output_text(&out)
                    ));
                }
            }
        }
    }

    Ok(injected)
}

fn extract_guid_token(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'{' && i + 38 <= bytes.len() && bytes[i + 37] == b'}' {
            let cand = &text[i..i + 38];
            let ok = cand.bytes().enumerate().all(|(idx, b)| match idx {
                0 => b == b'{',
                37 => b == b'}',
                9 | 14 | 19 | 24 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            });
            if ok {
                return Some(cand.to_string());
            }
        }
    }
    None
}

fn create_single_bcd_store(store_path: &Path, winload_path: &str) -> Result<(), CloneError> {
    if let Some(parent) = store_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CloneError::io(format!("建立 BCD 目錄 {}", parent.display()), e))?;
    }
    if store_path.exists() {
        let _ = fs::remove_file(store_path);
    }
    let sp = store_path.to_string_lossy().into_owned();
    let run = |args: &[&str]| -> Result<String, CloneError> {
        let out = run_hidden("bcdedit.exe", args)?;
        if !out.status.success() {
            return Err(CloneError::Unsupported(format!(
                "bcdedit 失敗（{:?}）：\n{}",
                args,
                output_text(&out)
            )));
        }
        Ok(output_text(&out))
    };

    run(&["/createstore", &sp])?;
    run(&[
        "/store",
        &sp,
        "/create",
        "{ramdiskoptions}",
        "/d",
        "Ramdisk Options",
    ])?;
    run(&[
        "/store",
        &sp,
        "/set",
        "{ramdiskoptions}",
        "ramdisksdidevice",
        "boot",
    ])?;
    run(&[
        "/store",
        &sp,
        "/set",
        "{ramdiskoptions}",
        "ramdisksdipath",
        r"\Boot\boot.sdi",
    ])?;

    let created = run(&[
        "/store",
        &sp,
        "/create",
        "/d",
        "SXPC(三鈊電腦) FastHddClone WinPE",
        "/application",
        "osloader",
    ])?;
    let guid = extract_guid_token(&created).ok_or_else(|| {
        CloneError::Unsupported(format!(
            "無法從 bcdedit 輸出解析 OS Loader GUID：{}",
            created
        ))
    })?;

    run(&[
        "/store",
        &sp,
        "/set",
        &guid,
        "device",
        r"ramdisk=[boot]\sources\boot.wim,{ramdiskoptions}",
    ])?;
    run(&[
        "/store",
        &sp,
        "/set",
        &guid,
        "osdevice",
        r"ramdisk=[boot]\sources\boot.wim,{ramdiskoptions}",
    ])?;
    run(&["/store", &sp, "/set", &guid, "systemroot", r"\windows"])?;
    run(&["/store", &sp, "/set", &guid, "detecthal", "Yes"])?;
    run(&["/store", &sp, "/set", &guid, "winpe", "Yes"])?;
    run(&["/store", &sp, "/set", &guid, "path", winload_path])?;
    let _ = run(&["/store", &sp, "/set", &guid, "locale", "zh-TW"]);

    let _ = run_hidden(
        "bcdedit.exe",
        &[
            "/store",
            &sp,
            "/create",
            "{bootmgr}",
            "/d",
            "Windows Boot Manager",
        ],
    );
    run(&["/store", &sp, "/set", "{bootmgr}", "device", "boot"])?;
    run(&["/store", &sp, "/set", "{bootmgr}", "default", &guid])?;
    run(&["/store", &sp, "/set", "{bootmgr}", "displayorder", &guid])?;
    run(&["/store", &sp, "/set", "{bootmgr}", "timeout", "3"])?;
    let _ = run(&["/store", &sp, "/set", "{bootmgr}", "locale", "zh-TW"]);
    Ok(())
}

fn create_dual_bcd_stores(boot_bcd: &Path, efi_bcd: &Path) -> Result<(), CloneError> {
    create_single_bcd_store(boot_bcd, r"\windows\system32\boot\winload.exe")?;
    create_single_bcd_store(efi_bcd, r"\windows\system32\boot\winload.efi")?;
    Ok(())
}

fn sanitize_fat32_label(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .map(|c| c.to_ascii_uppercase())
        .take(11)
        .collect();
    if cleaned.is_empty() {
        "SXPC_WINPE".to_string()
    } else {
        cleaned
    }
}

fn copy_boot_assets_to_root(
    root: &Path,
    env: &WinPeEnvironmentInfo,
    customized_wim: &Path,
    opts: &WinPeBuildOptions,
) -> Result<(bool, bool), CloneError> {
    let mut bios_ok = false;
    let mut uefi_ok = false;

    if let Some(ref bios_mgr) = env.bootmgr_bios_path {
        fs::copy(bios_mgr, root.join("bootmgr")).map_err(|e| CloneError::io("複製 bootmgr", e))?;
        bios_ok = true;
    }

    if let Some(ref efi_mgr) = env.bootmgfw_efi_path {
        let efi_boot_dir = root.join("EFI").join("Boot");
        fs::create_dir_all(&efi_boot_dir).map_err(|e| CloneError::io("建立 EFI\\Boot 目錄", e))?;
        fs::copy(efi_mgr, efi_boot_dir.join("bootx64.efi"))
            .map_err(|e| CloneError::io("複製 bootx64.efi", e))?;
        let alt_bootmgr_efi = sys_root().join("Boot").join("EFI").join("bootmgr.efi");
        let root_efi_src = if alt_bootmgr_efi.exists() {
            &alt_bootmgr_efi
        } else {
            efi_mgr
        };
        fs::copy(root_efi_src, root.join("bootmgr.efi"))
            .map_err(|e| CloneError::io("複製 bootmgr.efi", e))?;
        uefi_ok = true;
    }

    let boot_dir = root.join("Boot");
    fs::create_dir_all(&boot_dir).map_err(|e| CloneError::io("建立 Boot 目錄", e))?;
    if let Some(ref sdi) = env.boot_sdi_path {
        fs::copy(sdi, boot_dir.join("boot.sdi")).map_err(|e| CloneError::io("複製 boot.sdi", e))?;
    }

    if let Some(ref fonts_dir) = env.boot_fonts_dir {
        let _ = copy_dir_files(fonts_dir, &boot_dir.join("Fonts"));
        let _ = copy_dir_files(
            fonts_dir,
            &root
                .join("EFI")
                .join("Microsoft")
                .join("Boot")
                .join("Fonts"),
        );
    }

    let boot_bcd = boot_dir.join("BCD");
    let efi_bcd = root.join("EFI").join("Microsoft").join("Boot").join("BCD");
    create_dual_bcd_stores(&boot_bcd, &efi_bcd)?;

    let sources_dir = root.join("sources");
    fs::create_dir_all(&sources_dir).map_err(|e| CloneError::io("建立 sources 目錄", e))?;
    fs::copy(customized_wim, sources_dir.join("boot.wim"))
        .map_err(|e| CloneError::io("複製客製化 boot.wim", e))?;

    copy_sxpc_binaries(&root.join("SXPC"), opts)?;
    Ok((bios_ok, uefi_ok))
}

fn format_usb_disk_with_diskpart(
    disk_num: u32,
    disk_size_bytes: u64,
    label: &str,
    work_dir: &Path,
) -> Result<String, CloneError> {
    let safe_label = sanitize_fat32_label(label);
    let script_path = work_dir.join("diskpart_winpe.txt");
    let mut script = format!("select disk {disk_num}\r\nclean\r\nconvert mbr\r\n");
    if disk_size_bytes > FAT32_SPLIT_THRESHOLD {
        script.push_str(&format!(
            "create partition primary size=8192\r\n\
             format fs=fat32 quick label=\"{safe_label}\"\r\n\
             active\r\n\
             assign\r\n\
             create partition primary\r\n\
             format fs=ntfs quick label=\"SXPC_DATA\"\r\n\
             assign\r\n"
        ));
    } else {
        script.push_str(&format!(
            "create partition primary\r\n\
             format fs=fat32 quick label=\"{safe_label}\"\r\n\
             active\r\n\
             assign\r\n"
        ));
    }
    let mut f =
        fs::File::create(&script_path).map_err(|e| CloneError::io("建立 diskpart 腳本", e))?;
    f.write_all(script.as_bytes())
        .map_err(|e| CloneError::io("寫入 diskpart 腳本", e))?;
    drop(f);

    let out = run_hidden_path_args(
        "diskpart.exe",
        &["/s".to_string(), script_path.to_string_lossy().into_owned()],
    )?;
    if !out.status.success() {
        return Err(CloneError::Unsupported(format!(
            "diskpart 分割/格式化 USB 磁碟 {} 失敗：\n{}",
            disk_num,
            output_text(&out)
        )));
    }

    // 等待 Windows 隨插即用掛載並取得第 1 分割區（FAT32 開機區）代號
    let ps_cmd = format!(
        "(Get-Partition -DiskNumber {disk_num} -PartitionNumber 1 -ErrorAction SilentlyContinue).DriveLetter"
    );
    for _ in 0..12 {
        if let Ok(pout) = run_hidden(
            "powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", &ps_cmd],
        ) {
            let letter = String::from_utf8_lossy(&pout.stdout).trim().to_string();
            if letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphabetic() {
                return Ok(format!(r"{}:\", letter.to_ascii_uppercase()));
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
    Err(CloneError::Unsupported(format!(
        "USB 磁碟 {} 已完成格式化，但無法自動取得第 1 分割區磁碟機代號。",
        disk_num
    )))
}

fn select_base_wim(
    opts: &WinPeBuildOptions,
    env: &WinPeEnvironmentInfo,
) -> Result<PathBuf, CloneError> {
    match &opts.base_source {
        WinPeBaseSource::CustomWim(p) => {
            if !p.is_file() {
                return Err(CloneError::InvalidParameter(format!(
                    "指定的基底 WIM 映像不存在：{}",
                    p.display()
                )));
            }
            Ok(p.clone())
        }
        WinPeBaseSource::AutoDetect => env
            .winre_wim_path
            .clone()
            .or_else(|| env.adk_winpe_wim_path.clone())
            .ok_or_else(|| {
                CloneError::Unsupported(
                    "找不到可用的本機 Winre.wim 或 Windows ADK winpe.wim；請以系統管理員身分執行或手動選擇基底 .wim 檔。".to_string(),
                )
            }),
    }
}

/// 執行 WinPE 製作（隨身碟 / ISO）或既有 PE 隨身碟 / `boot.wim` 注入作業。
pub fn execute_winpe_build<F>(
    opts: &WinPeBuildOptions,
    mut on_progress: F,
) -> Result<WinPeBuildReport, CloneError>
where
    F: FnMut(&WinPeProgress),
{
    let start = Instant::now();
    if !opts.gui_exe_path.is_file() {
        return Err(CloneError::InvalidParameter(format!(
            "找不到 SXPC-FastHddClone.exe：{}",
            opts.gui_exe_path.display()
        )));
    }

    let mut report_progress = |step: u8, total: u8, pct: f64, msg: &str| {
        on_progress(&WinPeProgress {
            step_index: step,
            total_steps: total,
            percent: pct,
            message: msg.to_string(),
        });
    };

    let work_guard = TempDirGuard(unique_work_dir());
    fs::create_dir_all(&work_guard.0).map_err(|e| CloneError::io("建立 WinPE 暫存工作目錄", e))?;
    let mut notes = Vec::new();

    match opts.mode {
        WinPeOperationMode::InjectExisting => {
            let input = opts.existing_wim_or_drive.as_ref().ok_or_else(|| {
                CloneError::InvalidParameter(
                    "請指定既有 WinPE 隨身碟根目錄或 .wim 路徑。".to_string(),
                )
            })?;
            report_progress(1, 4, 10.0, "正在解析既有 WinPE 映像位置…");
            let target_wim = resolve_existing_wim_path(input)?;

            let mut backup_path = None;
            if opts.backup_existing_wim {
                let bak = PathBuf::from(format!("{}.sxpc.bak", target_wim.display()));
                if !bak.exists() {
                    report_progress(1, 4, 20.0, "正在建立既有映像 .sxpc.bak 安全備份…");
                    fs::copy(&target_wim, &bak).map_err(|e| {
                        CloneError::io(
                            format!("備份映像失敗 {} → {}", target_wim.display(), bak.display()),
                            e,
                        )
                    })?;
                    clear_file_readonly_hidden(&bak);
                    notes.push(format!("已建立備份：{}", bak.display()));
                }
                backup_path = Some(bak);
            }

            clear_file_readonly_hidden(&target_wim);
            report_progress(2, 4, 35.0, "正在掛載既有 WIM 映像…");
            let mount_dir = work_guard.0.join("mount");
            let guard = MountedWimGuard::mount(&target_wim, &mount_dir)?;
            report_progress(
                3,
                4,
                60.0,
                "正在注入 SXPC-FastHddClone、桌面捷徑、字型與驅動…",
            );
            let drv_cnt = customize_mounted_wim(guard.path(), opts, &mut notes)?;
            report_progress(4, 4, 85.0, "正在寫入並卸載 WIM 映像…");
            guard.commit()?;

            if input.is_dir() {
                let _ = copy_sxpc_binaries(&input.join("SXPC"), opts);
                notes.push(format!(
                    "已同步放置免安裝單檔至 {}SXPC\\。",
                    input.display()
                ));
            }
            report_progress(4, 4, 100.0, "既有 WinPE 映像注入完成！");

            Ok(WinPeBuildReport {
                mode: opts.mode,
                base_wim_used: target_wim.display().to_string(),
                output_target: input.display().to_string(),
                drivers_injected: drv_cnt,
                backup_path,
                iso_size_bytes: None,
                uefi_bootable: true,
                bios_bootable: true,
                elapsed_secs: start.elapsed().as_secs_f64(),
                notes,
            })
        }

        WinPeOperationMode::CreateIso | WinPeOperationMode::CreateUsb => {
            let env = probe_winpe_environment();
            let base_wim = select_base_wim(opts, &env)?;
            if !env.dism_available || !env.bcdedit_available {
                return Err(CloneError::Unsupported(
                    "系統缺少 dism.exe 或 bcdedit.exe，無法製作 WinPE 開機媒體。".to_string(),
                ));
            }
            if env.boot_sdi_path.is_none() {
                return Err(CloneError::Unsupported(
                    "找不到系統 boot.sdi，無法建立 WinPE 開機 BCD。".to_string(),
                ));
            }

            // 模式 A 前置驗證 USB 目標磁碟安全性
            let target_usb = if opts.mode == WinPeOperationMode::CreateUsb {
                let req_idx = opts.target_usb_disk_index.ok_or_else(|| {
                    CloneError::InvalidParameter("請先選擇要製作的目標 USB 隨身碟。".to_string())
                })?;
                let found = enumerate_usb_target_disks()
                    .into_iter()
                    .find(|d| d.disk_index == req_idx)
                    .ok_or_else(|| {
                        CloneError::SafetyBlocked(format!(
                            "安全防護攔截：磁碟 #{} 不在可移除式 USB 非系統磁碟清單內，已拒絕格式化。",
                            req_idx
                        ))
                    })?;
                if found.size_bytes < MIN_USB_BYTES {
                    return Err(CloneError::SafetyBlocked(format!(
                        "目標 USB 磁碟 #{} 容量不足（至少需要約 1.4 GiB）。",
                        req_idx
                    )));
                }
                Some(found)
            } else {
                None
            };

            let total_steps = 5u8;
            report_progress(1, total_steps, 10.0, "正在複製基底 WIM 映像至暫存區…");
            let work_wim = work_guard.0.join("boot.wim");
            fs::copy(&base_wim, &work_wim).map_err(|e| {
                CloneError::io(
                    format!(
                        "複製基底映像 {} → {}",
                        base_wim.display(),
                        work_wim.display()
                    ),
                    e,
                )
            })?;
            clear_file_readonly_hidden(&work_wim);

            report_progress(2, total_steps, 25.0, "正在掛載基底 WIM 並客製化繁中環境…");
            let mount_dir = work_guard.0.join("mount");
            let guard = MountedWimGuard::mount(&work_wim, &mount_dir)?;
            let drv_cnt = customize_mounted_wim(guard.path(), opts, &mut notes)?;
            report_progress(3, total_steps, 55.0, "正在提交並卸載客製化 boot.wim…");
            guard.commit()?;

            match opts.mode {
                WinPeOperationMode::CreateUsb => {
                    let usb = target_usb.unwrap();
                    report_progress(
                        4,
                        total_steps,
                        70.0,
                        &format!("正在分割並格式化 USB 磁碟 #{}…", usb.disk_index),
                    );
                    let root_str = format_usb_disk_with_diskpart(
                        usb.disk_index,
                        usb.size_bytes,
                        &opts.volume_label,
                        &work_guard.0,
                    )?;
                    let usb_root = PathBuf::from(&root_str);

                    report_progress(
                        5,
                        total_steps,
                        85.0,
                        "正在寫入 UEFI + Legacy BIOS 雙開機檔與 boot.wim…",
                    );
                    let (bios_ok, uefi_ok) =
                        copy_boot_assets_to_root(&usb_root, &env, &work_wim, opts)?;
                    if let Some(ref bootsect) = env.bootsect_path {
                        let drv_arg = root_str.trim_end_matches('\\');
                        let _ =
                            run_hidden(&bootsect.to_string_lossy(), &["/nt60", drv_arg, "/mbr"]);
                    }
                    notes.push(format!(
                        "已製作完成並掛載於 {}（支援 UEFI={} / BIOS={}）。",
                        root_str, uefi_ok, bios_ok
                    ));
                    report_progress(5, total_steps, 100.0, "WinPE 雙開機隨身碟製作完成！");
                    Ok(WinPeBuildReport {
                        mode: opts.mode,
                        base_wim_used: base_wim.display().to_string(),
                        output_target: format!("磁碟 #{} ({})", usb.disk_index, root_str),
                        drivers_injected: drv_cnt,
                        backup_path: None,
                        iso_size_bytes: None,
                        uefi_bootable: uefi_ok,
                        bios_bootable: bios_ok,
                        elapsed_secs: start.elapsed().as_secs_f64(),
                        notes,
                    })
                }
                WinPeOperationMode::CreateIso => {
                    let out_iso = opts.output_iso_path.as_ref().ok_or_else(|| {
                        CloneError::InvalidParameter("請指定 ISO 映像檔輸出路徑。".to_string())
                    })?;
                    report_progress(4, total_steps, 68.0, "正在組裝 ISO 雙開機暫存結構…");
                    let iso_root = work_guard.0.join("iso_root");
                    fs::create_dir_all(&iso_root)
                        .map_err(|e| CloneError::io("建立 iso_root 目錄", e))?;
                    let (_bios_mgr_ok, uefi_mgr_ok) =
                        copy_boot_assets_to_root(&iso_root, &env, &work_wim, opts)?;

                    let mut bios_rel = None;
                    if let Some(ref etfs) = env.etfsboot_path {
                        let dst = iso_root.join("Boot").join("etfsboot.com");
                        fs::copy(etfs, &dst).map_err(|e| CloneError::io("複製 etfsboot.com", e))?;
                        bios_rel = Some("Boot/etfsboot.com".to_string());
                    }

                    let mut uefi_rel = None;
                    if uefi_mgr_ok {
                        let bootx64 =
                            fs::read(iso_root.join("EFI").join("Boot").join("bootx64.efi"))
                                .map_err(|e| CloneError::io("讀取 bootx64.efi", e))?;
                        let efisys = build_efisys_fat16_image(&bootx64)?;
                        let efisys_dst = iso_root
                            .join("EFI")
                            .join("Microsoft")
                            .join("Boot")
                            .join("efisys.bin");
                        fs::write(&efisys_dst, &efisys)
                            .map_err(|e| CloneError::io("寫入 efisys.bin", e))?;
                        uefi_rel = Some("EFI/Microsoft/Boot/efisys.bin".to_string());
                    }

                    let iso_opts = IsoBuildOptions {
                        volume_id: sanitize_fat32_label(&opts.volume_label),
                        bios_boot_rel: bios_rel,
                        uefi_boot_rel: uefi_rel,
                    };
                    let iso_rep = build_bootable_iso(&iso_root, out_iso, &iso_opts, |p, msg| {
                        let scaled = 72.0 + (p / 100.0) * 28.0;
                        report_progress(5, total_steps, scaled, msg);
                    })?;
                    notes.push(format!(
                        "已建立 {}（{} 檔案，UEFI={} / BIOS={}）。",
                        iso_rep.output_path.display(),
                        iso_rep.file_count,
                        iso_rep.has_uefi_boot,
                        iso_rep.has_bios_boot
                    ));

                    Ok(WinPeBuildReport {
                        mode: opts.mode,
                        base_wim_used: base_wim.display().to_string(),
                        output_target: iso_rep.output_path.display().to_string(),
                        drivers_injected: drv_cnt,
                        backup_path: None,
                        iso_size_bytes: Some(iso_rep.total_bytes),
                        uefi_bootable: iso_rep.has_uefi_boot,
                        bios_bootable: iso_rep.has_bios_boot,
                        elapsed_secs: start.elapsed().as_secs_f64(),
                        notes,
                    })
                }
                WinPeOperationMode::InjectExisting => unreachable!(),
            }
        }
    }
}
