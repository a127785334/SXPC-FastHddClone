//! 建置腳本：僅於目標為 Windows 時程式化產生硬碟主題多解析度 .ico、
//! UTF-8 manifest（requireAdministrator + PerMonitorV2 + UTF-8）與 VERSIONINFO 資源。

use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("缺少 OUT_DIR"));
    let ico_path = out_dir.join("sxpc_hdd.ico");
    let manifest_path = out_dir.join("app.manifest");
    let rc_path = out_dir.join("app.rc");

    let ico_bytes = generate_hdd_ico();
    fs::write(&ico_path, ico_bytes).expect("寫入圖示檔案失敗");

    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="0.2.0.0" processorArchitecture="amd64" name="SXPC.FastHddClone" type="win32"/>
  <description>SXPC(三鈊電腦) FastHddClone (Zh-Tw)</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/PM</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2,PerMonitor</dpiAwareness>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;
    fs::write(&manifest_path, manifest).expect("寫入 app.manifest 失敗");

    let ico_escaped = ico_path.to_string_lossy().replace('\\', "/");
    let manifest_escaped = manifest_path.to_string_lossy().replace('\\', "/");

    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "{ico}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION 0,2,0,0
PRODUCTVERSION 0,2,0,0
FILEOS 0x00040004
FILETYPE 0x00000001
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040404B0"
    BEGIN
      VALUE "CompanyName", "SXPC 三鈊電腦"
      VALUE "FileDescription", "SXPC 三鈊電腦 極速硬碟對烤與磁碟整備工具"
      VALUE "FileVersion", "0.2.0.0"
      VALUE "InternalName", "SXPC-FastHddClone"
      VALUE "LegalCopyright", "Copyright (C) 2026 SXPC 三鈊電腦 (GPLv3)"
      VALUE "OriginalFilename", "SXPC-FastHddClone.exe"
      VALUE "ProductName", "SXPC(三鈊電腦) FastHddClone (Zh-Tw)"
      VALUE "ProductVersion", "0.2.0.0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0404, 1200
  END
END
"#,
        ico = ico_escaped,
        manifest = manifest_escaped
    );

    // 寫入 UTF-8 .rc 並透過 embed-resource 編譯（支援 MSVC rc.exe 與 MinGW windres）
    let mut f = File::create(&rc_path).expect("建立 app.rc 失敗");
    f.write_all(rc.as_bytes()).expect("寫入 app.rc 失敗");

    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_required()
        .expect("編譯 Windows .rc / manifest 資源失敗");
}

/// 程式化繪製 16x16 / 32x32 / 48x48 硬碟主題圖示（金屬外殼 + 青藍磁碟盤 + 金色 SXPC 強調條）。
fn generate_hdd_ico() -> Vec<u8> {
    let sizes = [16u32, 32u32, 48u32];
    let mut images: Vec<Vec<u8>> = sizes.iter().map(|&sz| build_bmp_icon_entry(sz)).collect();

    let mut out = Vec::new();
    // ICONDIR
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes()); // count

    let mut offset = 6u32 + (sizes.len() as u32) * 16u32;
    for (i, &sz) in sizes.iter().enumerate() {
        let len = images[i].len() as u32;
        out.push(sz as u8); // width
        out.push(sz as u8); // height
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bit count
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += len;
    }
    for img in &mut images {
        out.append(img);
    }
    out
}

fn build_bmp_icon_entry(size: u32) -> Vec<u8> {
    let w = size as i32;
    let h = size as i32;
    let xor_size = (w * h * 4) as usize;
    let and_row_bytes = (((w + 31) / 32) * 4) as usize;
    let and_size = and_row_bytes * (h as usize);

    let mut buf = Vec::with_capacity(40 + xor_size + and_size);
    // BITMAPINFOHEADER
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&w.to_le_bytes());
    buf.extend_from_slice(&(h * 2).to_le_bytes()); // 包含 AND mask 高度
    buf.extend_from_slice(&1u16.to_le_bytes()); // planes
    buf.extend_from_slice(&32u16.to_le_bytes()); // bpp
    buf.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    buf.extend_from_slice(&((xor_size + and_size) as u32).to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());

    let sf = size as f32;
    let pad = (sf * 0.08).max(1.0);
    let corner = (sf * 0.14).max(2.0);
    let cx = sf * 0.50;
    let cy = sf * 0.44;
    let r_outer = sf * 0.31;
    let r_inner = sf * 0.10;

    // 32-bit BGRA，底列優先 (bottom-up)
    for y_rev in 0..h {
        let y = (h - 1 - y_rev) as f32 + 0.5;
        for x_i in 0..w {
            let x = x_i as f32 + 0.5;
            let inside_body = inside_rounded_rect(x, y, pad, pad, sf - pad, sf - pad, corner);
            if !inside_body {
                buf.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            // 預設深海藍金屬硬碟外殼漸層
            let t = (y / sf).clamp(0.0, 1.0);
            let mut r = (15.0 + t * 18.0) as u8;
            let mut g = (25.0 + t * 28.0) as u8;
            let mut b = (46.0 + t * 44.0) as u8;

            // 外框青藍高光邊
            let inside_inner = inside_rounded_rect(
                x,
                y,
                pad + 1.4,
                pad + 1.4,
                sf - pad - 1.4,
                sf - pad - 1.4,
                corner,
            );
            if !inside_inner {
                r = 56;
                g = 189;
                b = 248;
            }

            // 底部金色 SXPC 強調飾條
            if y > sf * 0.80 && y < sf * 0.89 && x > pad + sf * 0.10 && x < sf - pad - sf * 0.10 {
                r = 245;
                g = 158;
                b = 11;
            }

            // 磁碟盤同心圓與青藍反光
            let dx = x - cx;
            let dy = y - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r_outer && dist >= r_inner {
                let ring = ((dist - r_inner) / (r_outer - r_inner)).clamp(0.0, 1.0);
                let sheen = if dx * dy > 0.0 { 1.18 } else { 0.85 };
                r = ((58.0 + ring * 70.0) * sheen).clamp(0.0, 255.0) as u8;
                g = ((162.0 + ring * 65.0) * sheen).clamp(0.0, 255.0) as u8;
                b = ((228.0 + ring * 24.0) * sheen).clamp(0.0, 255.0) as u8;
                if (dist - r_outer * 0.72).abs() < sf * 0.025 {
                    r = 12;
                    g = 34;
                    b = 64;
                }
            } else if dist < r_inner {
                // 中心主軸軸承（亮銀金色）
                r = 245;
                g = 190;
                b = 66;
            }

            // 讀取頭讀寫臂（右下切向）
            if x > cx
                && y > cy
                && (y - (cy + (x - cx) * 0.75)).abs() < sf * 0.045
                && dist < r_outer * 1.18
            {
                r = 241;
                g = 245;
                b = 249;
            }

            buf.extend_from_slice(&[b, g, r, 255]);
        }
    }

    // AND mask 全 0（使用 Alpha 通道）
    buf.resize(buf.len() + and_size, 0);
    buf
}

fn inside_rounded_rect(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> bool {
    if x < l || x > r || y < t || y > b {
        return false;
    }
    let cx = if x < l + rad {
        l + rad
    } else if x > r - rad {
        r - rad
    } else {
        x
    };
    let cy = if y < t + rad {
        t + rad
    } else if y > b - rad {
        b - rad
    } else {
        y
    };
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= rad * rad
}
