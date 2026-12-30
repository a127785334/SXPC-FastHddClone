#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod win32;

#[cfg(windows)]
fn main() {
    win32::run_app();
}

#[cfg(not(windows))]
fn main() {
    println!(
        "{} {}",
        fast_hdd_clone_core::APP_FULL_TITLE,
        fast_hdd_clone_core::version_badge()
    );
    println!("原生 Win32/GDI 圖形介面僅於 Windows / WinPE 目標建置與執行。");
    println!("在 Linux 環境請改用命令列工具：cargo run -p sxpc-clone-cli -- version");
}
