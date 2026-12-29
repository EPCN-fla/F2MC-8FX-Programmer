//! F2MC Studio —— F2MC-8FX / STM32 编程器上位机（egui）

// Windows 下作为 GUI 子系统构建，不弹出控制台黑窗口
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod app;
mod backdrop;
mod settings;
mod widgets;
mod worker;

use std::sync::mpsc;

use f2mc_core::i18n::tr;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

fn main() -> eframe::Result<()> {
    // tracing → GUI 日志桥（级别过滤在 GUI 侧；TRACE 帧日志不转发）
    let (tx_log, rx_log) = mpsc::channel();
    tracing_subscriber::registry()
        .with(tracing_subscriber::filter::LevelFilter::DEBUG)
        .with(widgets::GuiLayer::new(tx_log))
        .init();

    // 在原生窗口创建前读取一次，首帧就使用用户保存的尺寸和最大化状态。
    let settings = settings::Settings::load();
    let mut options = eframe::NativeOptions {
        viewport: settings.window.viewport()
            // 自带 RGBA 图标，避免 eframe 解码内嵌 PNG（libpng iCCP 警告）
            .with_icon(std::sync::Arc::new(app_icon())),
        ..Default::default()
    };

    if cfg!(target_os = "windows") {
        configure_windows_presentation(&mut options.wgpu_options);
    }

    eframe::run_native(
        "f2mc-studio",
        options,
        Box::new(move |cc| {
            // 先载入界面语言，再生成字体诊断日志。
            let app = app::F2mcStudioApp::from_settings(&cc.egui_ctx, rx_log, settings);
            load_cjk_fonts(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}

/// Windows 采用垂直同步的双帧队列。优先硬件 DX12，避免默认选中 Intel Vulkan；
/// 没有兼容的 DX12 设备时仍可使用其他后端，并尊重手动指定的 WGPU 配置。
fn configure_windows_presentation(config: &mut eframe::WgpuConfiguration) {
    use eframe::wgpu::{Backend, DeviceType};
    config.surface = eframe::SurfaceConfig::HIGH_THROUGHPUT;
    if std::env::var_os("WGPU_BACKEND").is_some() || std::env::var_os("WGPU_POWER_PREF").is_some() {
        return;
    }
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup {
        setup.native_adapter_selector = Some(std::sync::Arc::new(|adapters, surface| {
            adapters.iter()
                .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
                .min_by_key(|a| {
                    let info = a.get_info();
                    // 避免把 Microsoft Basic Render Driver 排在其他硬件后端之前。
                    (info.device_type == DeviceType::Cpu, info.backend != Backend::Dx12,
                     info.device_type != DeviceType::DiscreteGpu)
                })
                .cloned()
                .ok_or_else(|| "No display-compatible GPU adapter".to_owned())
        }));
    }
}

/// 嵌入 64×64 RGBA 图标（与 f2mc.ico 同源；避免运行时解码 PNG 触发 libpng iCCP 警告）
fn app_icon() -> egui::IconData {
    const SIDE: u32 = 64;
    const RAW: &[u8] = include_bytes!("../assets/icon-64.rgba");
    debug_assert_eq!(RAW.len(), (SIDE * SIDE * 4) as usize);
    egui::IconData { rgba: RAW.to_vec(), width: SIDE, height: SIDE }
}

/// 加载 CJK 字体（egui 默认字体无中文字形），按候选路径顺序尝试
fn load_cjk_fonts(ctx: &egui::Context) {
    let candidates = [
        // WSL → Windows 字体
        "/mnt/c/Windows/Fonts/msyh.ttc",
        "/mnt/c/Windows/Fonts/simhei.ttf",
        "/mnt/c/Windows/Fonts/simsun.ttc",
        // Linux Noto
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        // Windows 原生
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
    ];
    for path in candidates {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let mut fonts = egui::FontDefinitions::default();
        fonts
            .font_data
            .insert("cjk".into(), egui::FontData::from_owned(bytes).into());
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("cjk".into());
        }
        ctx.set_fonts(fonts);
        tracing::debug!("{}: {path}", tr("Loaded CJK font", "已加载中日韩字体"));
        return;
    }
    tracing::warn!("{}", tr("No CJK font found; Chinese text may not render", "未找到中日韩字体，中文可能无法显示"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icon_is_valid_64x64_rgba() {
        let icon = app_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        assert_eq!(icon.rgba[3], 0);
        let center = (32 * 64 + 32) * 4;
        assert_eq!(icon.rgba[center + 3], 255);
    }
}
