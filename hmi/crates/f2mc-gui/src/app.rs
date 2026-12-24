//! 主状态机 + 布局（工业风格）

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use egui::{Color32, RichText};

use f2mc_core::chipdef::{self, chips};
use f2mc_core::hexfile::{self, HexImage};
use f2mc_core::proto::{PowerGrade, PowerStatus};
use f2mc_core::readout::ReadMode;
use f2mc_core::i18n::{set_language, tr, Language};
use stm32_flash::{self as stm32, ImageFormat, ProbeInfo};
use f2mc_core::transport::DapChannelInfo;

use crate::settings::{Settings, WindowState};
use crate::widgets::{self, Level, LogLine, Theme};
use crate::worker::{JobCfg, UiCommand, UiEvent, Worker};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    F2mc,
    Stm32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    Disconnected,
    Connected,
    Busy,
}

/// 页面：主页（模式选择）/ 工作页
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Work,
}

struct LowVoltagePrompt {
    mv: u16,
    reply: Sender<bool>,
    first_frame: bool,
}

/// 应用主状态机：通道/连接/文件/选项/进度/日志状态 + 三栏布局绘制
pub struct F2mcStudioApp {
    // 页面
    page: Page,
    // 通道
    tx_cmd: Sender<UiCommand>,
    rx_evt: Receiver<UiEvent>,
    rx_log: Receiver<LogLine>,
    cancel: crate::worker::CancelToken,

    // 连接区
    family: Family,
    channels: Vec<DapChannelInfo>,
    channel_sel: Option<usize>, // None = 未选择
    chip_idx: usize,
    chip_filter: String,
    conn: ConnState,
    connection_pending: bool,
    close_when_idle: bool,
    conn_desc: String,
    last_error: Option<String>,
    power: Option<PowerStatus>,
    low_voltage: Option<LowVoltagePrompt>,

    // STM32 区
    stm32_probes: Vec<ProbeInfo>,
    stm32_probe_sel: Option<usize>,
    /// 首次切到 STM32 面板时自动枚举一次探针
    stm32_probes_requested: bool,
    /// 自动识别芯片型号（勾选时手动选择灰化不可选）
    stm32_auto: bool,
    stm32_filter: String,
    stm32_matches: Vec<String>,
    stm32_target: Option<String>,
    /// 连接后识别到的型号（顶栏显示；断开清空）
    stm32_detected: String,
    stm32_file: String,
    /// BIN 烧入基地址（十六进制输入）
    stm32_bin_base: String,
    /// 烧录后自动读回校验
    stm32_verify_after: bool,
    /// 烧录后软件复位运行
    stm32_reset_after: bool,
    /// SWD 速率档（STM32_SPEEDS 索引）
    stm32_speed_idx: usize,

    // 文件区
    hex_path: String,
    image: Option<HexImage>,
    hex_error: Option<String>,
    preview_language: Language,
    parsed_key: String, // "path@chip_idx"，避免每帧重复解析

    // 选项
    read_dialog: Option<ReadMode>,
    read_capture: Option<crate::backdrop::Capture>,
    read_backdrop: Option<egui::TextureHandle>,
    write_secure: bool,
    /// 烧录后动作：None = 未选择（禁止烧录）
    reset_after: Option<bool>,

    // 进度区
    stage: String,
    done: usize,
    total: usize,
    started: Option<Instant>,
    cancel_requested: bool,

    // 日志区
    logs: VecDeque<LogLine>,
    debug_count: usize,
    min_level: Level,

    // 外观
    window: WindowState,
    language: Language,
    dark: bool,
    theme: Theme,
    theme_dirty: bool,
}

impl F2mcStudioApp {
    pub fn from_settings(ctx: &egui::Context, rx_log: Receiver<LogLine>, settings: Settings) -> Self {
        let language = if settings.chinese { Language::Chinese } else { Language::English };
        set_language(language);

        let (tx_cmd, rx_cmd) = mpsc::channel();
        let (tx_evt, rx_evt) = mpsc::channel();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        Worker::spawn(rx_cmd, tx_evt, ctx.clone(), cancel.clone());

        let _ = tx_cmd.send(UiCommand::SetLanguage(language));
        let theme = widgets::apply_theme(ctx, settings.dark_theme);

        // 型号名 → 索引（旧配置回退默认型号）
        let chip_idx = chips()
            .iter()
            .position(|c| c.name == settings.chip_name)
            .unwrap_or_else(|| {
                chips()
                    .iter()
                    .position(|c| c.name == chipdef::default_chip().name)
                    .unwrap_or(0)
            });

        let mut app = Self {
            page: Page::Home,
            tx_cmd,
            rx_evt,
            rx_log,
            cancel,
            family: Family::F2mc,
            channels: Vec::new(),
            channel_sel: None,
            chip_idx,
            chip_filter: String::new(),
            conn: ConnState::Disconnected,
            connection_pending: false,
            close_when_idle: false,
            conn_desc: String::new(),
            last_error: None,
            power: None,
            low_voltage: None,
            stm32_probes: Vec::new(),
            stm32_probe_sel: None,
            stm32_probes_requested: false,
            stm32_auto: true,
            stm32_filter: String::new(),
            stm32_matches: Vec::new(),
            stm32_target: None,
            stm32_detected: String::new(),
            stm32_file: settings.stm32_file.clone(),
            stm32_bin_base: settings.stm32_bin_base.clone(),
            stm32_verify_after: true,
            stm32_reset_after: true,
            stm32_speed_idx: 2, // 默认 4 MHz
            hex_path: settings.last_hex.clone(),
            image: None,
            hex_error: None,
            preview_language: language,
            parsed_key: String::new(),
            read_dialog: None,
            read_capture: None,
            read_backdrop: None,
            write_secure: settings.write_secure,
            reset_after: settings.reset_after,
            stage: String::new(),
            done: 0,
            total: 0,
            started: None,
            cancel_requested: false,
            window: settings.window,
            language,
            logs: VecDeque::new(),
            debug_count: 0,
            min_level: Level::Info,
            dark: settings.dark_theme,
            theme,
            theme_dirty: false,
        };
        app.log(Level::Info, tr("F2MC Studio started", "F2MC Studio 已启动"));
        app
    }

    fn log(&mut self, level: Level, text: impl Into<String>) {
        self.push_log(LogLine {
            time: widgets::now_stamp(),
            level,
            text: text.into(),
        });
    }

    fn push_log(&mut self, mut line: LogLine) {
        // 显示和导出共用同一条记录，保留文件扩展名、版本号、电压等数据中的点。
        let text = line.text.trim_end().trim_end_matches(['.', '。']);
        line.text.truncate(text.len());
        // 操作、告警和错误保留至用户清空或退出。后台调试洪峰只淘汰旧调试行，
        // 批量回收避免每收到一条消息就遍历整个队列。
        const MAX_DEBUG: usize = 10_000;
        if line.level == Level::Debug {
            if self.debug_count >= MAX_DEBUG {
                let mut discard = MAX_DEBUG / 4;
                self.logs.retain(|entry| {
                    if entry.level == Level::Debug && discard > 0 {
                        discard -= 1;
                        false
                    } else {
                        true
                    }
                });
                self.debug_count -= MAX_DEBUG / 4;
            }
            self.debug_count += 1;
        }
        self.logs.push_back(line);
    }

    fn clear_logs(&mut self) {
        self.logs.clear();
        self.debug_count = 0;
    }

    fn connection_command(&mut self, command: UiCommand) {
        if self.conn != ConnState::Busy && !self.connection_pending {
            self.connection_pending = self.tx_cmd.send(command).is_ok();
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx_evt.try_recv() {
            match ev {
                UiEvent::Channels(list) => {
                    // 按设备路径保持选择；列表缩短后不能沿用失效的索引。
                    let selected = self.channel_sel.and_then(|i| self.channels.get(i));
                    self.channel_sel = selected.and_then(|old| list.iter().position(|c| c.kind == old.kind && c.path == old.path))
                        .or_else(|| (!list.is_empty()).then_some(0));
                    self.channels = list;
                }
                UiEvent::Connected(desc) => {
                    self.connection_pending = false;
                    self.clear_power();
                    // STM32 模式从描述中提取识别到的型号（格式 "STM32 | {name}"）
                    if self.family == Family::Stm32 {
                        if let Some(n) = desc.strip_prefix("STM32 | ") {
                            self.stm32_detected = n.trim().to_string();
                        }
                    }
                    self.conn = ConnState::Connected;
                    self.conn_desc = desc;
                    self.last_error = None;
                }
                UiEvent::Disconnected => {
                    self.connection_pending = false;
                    self.clear_power();
                    self.conn = ConnState::Disconnected;
                    self.conn_desc.clear();
                    self.stm32_detected.clear();
                }
                UiEvent::Power(status) => {
                    if self.family == Family::F2mc
                        && self.page == Page::Work
                        && self.conn != ConnState::Disconnected
                    {
                        self.power = status;
                    }
                }
                UiEvent::ConfirmLowVoltage { mv, reply } => {
                    if self.family == Family::F2mc
                        && self.page == Page::Work
                        && self.conn == ConnState::Busy
                        && !self.cancel_requested
                        && self.low_voltage.is_none()
                    {
                        self.low_voltage = Some(LowVoltagePrompt {
                            mv,
                            reply,
                            first_frame: true,
                        });
                    } else {
                        let _ = reply.send(false);
                    }
                }
                UiEvent::Debug(m) => self.log(Level::Debug, m),
                UiEvent::Log(m) => self.log(Level::Info, m),
                UiEvent::Warn(m) => self.log(Level::Warn, m),
                UiEvent::Stage(s) => {
                    self.stage = s.to_string();
                }
                UiEvent::Progress { done, total } => {
                    self.done = done;
                    self.total = total;
                }
                UiEvent::Done(m) => {
                    self.answer_low_voltage(false);
                    // 操作成功后的电压查询也可能丢失 USB 通道，不能用 Done 恢复旧连接。
                    if self.conn == ConnState::Busy {
                        self.conn = ConnState::Connected;
                    }
                    self.started = None;
                    self.cancel_requested = false;
                    self.log(Level::Info, format!("[+] {m}"));
                }
                UiEvent::Stm32Probes(list) => {
                    let selected = self.stm32_probe_sel.and_then(|i| self.stm32_probes.get(i));
                    self.stm32_probe_sel = selected.and_then(|old| list.iter().position(|p|
                        (p.vid, p.pid, &p.serial) == (old.vid, old.pid, &old.serial)))
                        .or_else(|| (!list.is_empty()).then_some(0));
                    self.stm32_probes = list;
                }
                UiEvent::Failed(m) => {
                    self.connection_pending = false;
                    self.answer_low_voltage(false);
                    self.conn = if self.conn_desc.is_empty() {
                        ConnState::Disconnected
                    } else {
                        ConnState::Connected
                    };
                    self.started = None;
                    self.cancel_requested = false;
                    self.last_error = Some(m.clone());
                    self.log(Level::Error, format!("[-] {m}"));
                }
            }
        }
        while let Ok(l) = self.rx_log.try_recv() {
            self.push_log(l);
        }
    }

    fn begin_job(&mut self, cmd: UiCommand) {
        self.conn = ConnState::Busy;
        self.done = 0;
        self.total = 0;
        self.stage.clear();
        self.started = Some(Instant::now());
        self.cancel_requested = false;
        self.cancel.store(false, Ordering::Relaxed);
        let _ = self.tx_cmd.send(cmd);
    }

    fn job(&self) -> Option<JobCfg> {
        self.image.as_ref()?;
        Some(JobCfg {
            chip_idx: self.chip_idx,
            hex_path: PathBuf::from(&self.hex_path),
            write_secure: self.write_secure,
            reset_after: self.reset_after.unwrap_or(true),
        })
    }

    /// 路径或型号变化时解析 hex（UI 线程，解析很快）
    fn maybe_parse_hex(&mut self) {
        let key = format!("{}@{}", self.hex_path, self.chip_idx);
        let new_image = key != self.parsed_key;
        if !new_image && self.preview_language == self.language {
            return;
        }
        self.preview_language = self.language;
        self.parsed_key = key;
        self.image = None;
        self.hex_error = None;
        if self.hex_path.is_empty() {
            return;
        }
        match std::fs::read_to_string(&self.hex_path) {
            Ok(text) => match hexfile::parse(&text, &chips()[self.chip_idx]) {
                Ok(img) => {
                    // 语言变化只刷新预览文案，不把同一镜像再次当作导入事件。
                    if new_image {
                        for warning in &img.warnings {
                            self.log(Level::Warn, format!("hex: {warning}"));
                        }
                    }
                    self.image = Some(img);
                }
                Err(e) => self.hex_error = Some(format!("{e}")),
            },
            Err(e) => self.hex_error = Some(format!("{} {e}", tr("Cannot read file:", "读取文件失败："))),
        }
    }

    fn set_hex_path(&mut self, p: PathBuf) {
        self.hex_path = p.to_string_lossy().into_owned();
        self.parsed_key.clear();
    }

    fn save_settings(&self) {
        Settings {
            window: self.window,
            chinese: self.language == Language::Chinese,
            dark_theme: self.dark,
            chip_name: chips()[self.chip_idx].name.clone(),
            last_hex: self.hex_path.clone(),
            write_secure: self.write_secure,
            reset_after: self.reset_after,
            channel_desc: self
                .channel_sel
                .and_then(|i| self.channels.get(i))
                .map(|c| c.to_string())
                .unwrap_or_default(),
            stm32_file: self.stm32_file.clone(),
            stm32_bin_base: self.stm32_bin_base.clone(),
        }
        .save();
    }

    // ---------------------------------------------------------- 各区绘制

    fn clear_power(&mut self) {
        self.power = None;
        self.answer_low_voltage(false);
    }

    fn answer_low_voltage(&mut self, allow: bool) {
        if let Some(prompt) = self.low_voltage.take() {
            let _ = prompt.reply.send(allow);
        }
    }

    fn power_indicator(&self, ui: &mut egui::Ui) {
        if self.family != Family::F2mc || self.conn == ConnState::Disconnected {
            return;
        }
        let Some(status) = self.power else { return };
        let color = match status.grade {
            PowerGrade::Off => self.theme.text_dim,
            PowerGrade::Normal => self.theme.ok,
            PowerGrade::Drop => self.theme.accent,
            PowerGrade::Warning => self.theme.warn,
            _ => self.theme.err,
        };
        let reading = if status.grade == PowerGrade::AdcError {
            "—".to_owned()
        } else {
            format!("{:.3} V", f32::from(status.mv) / 1000.0)
        };
        ui.separator();
        widgets::mono_num(ui, &reading, 13.0, color);
        ui.label(RichText::new(status.grade.label()).size(12.0).strong().color(color));
    }

    fn preferences(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // 工作线程在执行任务时不能同步切换，避免同一个任务内出现两种语言。
            if ui.add_enabled(self.conn != ConnState::Busy && !self.connection_pending, egui::Button::new(tr("Chinese", "英语"))).clicked() {
                self.language = match self.language {
                    Language::English => Language::Chinese,
                    Language::Chinese => Language::English,
                };
                set_language(self.language);
                let _ = self.tx_cmd.send(UiCommand::SetLanguage(self.language));
                self.stage.clear();
                self.save_settings();
                ui.ctx().request_repaint();
            }
            let btn = if self.dark { tr("Light", "浅色") } else { tr("Dark", "深色") };
            if ui.button(btn).clicked() {
                self.dark = !self.dark;
                self.theme_dirty = true;
                self.save_settings();
                ui.ctx().request_repaint();
            }
        });
    }

    fn readout_modal(&mut self, ctx: &egui::Context) {
        if self.read_dialog.is_none() && self.read_capture.is_none() { return; }
        if self.conn != ConnState::Connected || self.connection_pending
            || ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested())
        {
            self.read_dialog = None;
            self.read_backdrop = None;
            self.read_capture = None;
            return;
        }
        // 等待窗口自身的帧返回再显示弹窗，避免把弹窗一起截入背景。
        if let Some(capture) = &self.read_capture {
            self.read_backdrop = capture.image(ctx);
            if self.read_backdrop.is_none() && capture.waiting(ctx) { return; }
            self.read_capture = None;
            self.read_dialog = Some(ReadMode::Full);
        }
        let Some(mut mode) = self.read_dialog else { return };
        let chip = &chips()[self.chip_idx];
        let mut dialog = egui::Modal::new(egui::Id::new("f2mc_readout"));
        if let Some(texture) = &self.read_backdrop {
            crate::backdrop::paint(ctx, texture);
            dialog = dialog.backdrop_color(Color32::from_black_alpha(42));
        }
        let modal = dialog.show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(240.0, 440.0));
            ui.heading(tr("Read Mode", "读取模式"));
            ui.label(RichText::new(format!("{}  ·  {} KB  ·  {}", chip.name, chip.flash_bytes / 1024, chip.ranges_desc()))
                .size(12.0).color(self.theme.text_dim));
            ui.add_space(10.0);
            ui.radio_value(&mut mode, ReadMode::Full, RichText::new(tr("Full", "完整")).strong());
            ui.indent("full", |ui| {
                ui.label(tr(
                    "Keep all mapped bytes, including blank areas, calibration and security. BIN joins banks in address order without gaps.",
                    "保留全部 Flash 数据，包括空白区、校准区和保护码。BIN 按地址顺序拼接各段，不填充段间空洞。",
                ));
            });
            ui.add_space(8.0);
            ui.radio_value(&mut mode, ReadMode::Compact, RichText::new(tr("Compact", "精简")).strong());
            ui.indent("compact", |ui| {
                ui.label(tr(
                    "Skip all-FF records, calibration and security. HEX and MHX preserve the original addresses.",
                    "跳过全 FF 记录、校准区和保护码。仅支持 HEX、MHX，保留原始地址。",
                ));
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let save = ui.add(egui::Button::new(RichText::new(tr("Save as", "另存为")).color(Color32::WHITE))
                    .fill(self.theme.accent).min_size(egui::vec2(92.0, 26.0)));
                let cancel = ui.add_sized([80.0, 26.0], egui::Button::new(tr("Cancel", "取消")));
                (save.clicked(), cancel.clicked())
            }).inner
        });
        let (save, cancel) = modal.inner;
        if cancel || modal.should_close() {
            self.read_dialog = None;
            self.read_backdrop = None;
        } else if save {
            let mut dialog = rfd::FileDialog::new()
                .set_file_name(if mode == ReadMode::Full { "readout.hex" } else { "readout-compact.hex" })
                .add_filter("Intel HEX", &["hex"])
                .add_filter("Motorola S-record", &["mhx"]);
            if mode == ReadMode::Full {
                dialog = dialog.add_filter(tr("Binary", "二进制"), &["bin"]);
            }
            self.read_dialog = None;
            self.read_backdrop = None;
            if let Some(out) = dialog.save_file() {
                self.begin_job(UiCommand::ReadOut { chip_idx: self.chip_idx, mode, out });
            }
        } else {
            self.read_dialog = Some(mode);
        }
    }

    fn low_voltage_modal(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.low_voltage else {
            return;
        };
        let mv = prompt.mv;
        let first_frame = std::mem::take(&mut prompt.first_frame);
        let mut dismiss =
            ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested());
        let modal = egui::Modal::new(egui::Id::new("f2mc_low_voltage")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(240.0, 480.0));
            let title = ui.vertical_centered(|ui| {
                ui.label(RichText::new(tr("Low voltage warning", "欠压警告")).size(17.0).strong().color(self.theme.err));
            });
            let close = egui::Rect::from_center_size(
                egui::pos2(ui.max_rect().right() - 12.0, title.response.rect.center().y),
                egui::vec2(24.0, 22.0),
            );
            dismiss |= ui.put(close, egui::Button::new("×")).on_hover_text(tr("Cancel task", "取消任务")).clicked();
            ui.add_space(10.0);
            ui.label(match self.language {
                Language::English => format!("The programmer is supplying {mv} mV. The voltage at the target chip may be lower."),
                Language::Chinese => format!("编程器当前输出电压为 {mv} mV，目标芯片实际电压可能更低。"),
            });
            ui.label(tr("Continuing may reset the chip, cause a write failure, or corrupt data.", "继续擦写可能导致芯片复位、写入失败或数据损坏。"));
            ui.add_space(10.0);
            ui.label(tr("Do you want to continue?", "请手动确认是否继续。"));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let proceed = ui.add_enabled(!first_frame, egui::Button::new(tr("Continue programming", "继续擦写")));
                ui.add_space(12.0);
                let cancel = ui.button(tr("Cancel task", "取消任务"));
                // 弹窗首帧禁止继续，避免前一个控件的按键或焦点误授权。
                if first_frame {
                    cancel.request_focus();
                    ctx.request_repaint();
                }
                dismiss |= cancel.clicked();
                proceed.clicked()
            })
            .inner
        });
        if dismiss || modal.should_close() || self.cancel_requested {
            self.answer_low_voltage(false);
        } else if modal.inner {
            self.answer_low_voltage(true);
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                // 返回主页（执行中禁用；已连接则先断开）
                if ui
                    .add_enabled(self.conn != ConnState::Busy && !self.connection_pending, egui::Button::new(tr("Home", "主页")))
                    .clicked()
                {
                    if self.conn != ConnState::Disconnected {
                        self.connection_command(UiCommand::Disconnect);
                    }
                    self.clear_power();
                    self.page = Page::Home;
                }
                ui.separator();
                ui.label(
                    RichText::new(concat!("Studio v", env!("CARGO_PKG_VERSION")))
                        .monospace()
                        .size(15.0)
                        .strong()
                        .color(self.theme.accent),
                );
                ui.separator();
                // 当前型号（STM32 模式显示识别/选择的型号）
                let model = match self.family {
                    Family::F2mc => chips()[self.chip_idx].name.clone(),
                    Family::Stm32 => {
                        if !self.stm32_detected.is_empty() {
                            self.stm32_detected.clone()
                        } else if let Some(t) = &self.stm32_target {
                            t.clone()
                        } else {
                            "STM32".into()
                        }
                    }
                };
                ui.label(
                    RichText::new(model)
                        .monospace()
                        .size(12.0)
                        .strong()
                        .color(self.theme.accent),
                );
                ui.separator();
                // 状态 LED
                let (color, text) = match self.conn {
                    ConnState::Disconnected => (self.theme.text_dim, tr("Disconnected", "未连接")),
                    ConnState::Connected => (self.theme.ok, tr("Connected", "已连接")),
                    ConnState::Busy => (self.theme.warn, tr("Busy", "执行中")),
                };
                widgets::led(ui, color, text);
                self.power_indicator(ui);
                self.preferences(ui);
            });
            ui.add_space(2.0);
        });
    }

    /// 主页：两个大按钮选择目标家族（参考 serial-helper 布局）
    fn home_page(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            let avail = ui.available_size();
            const TITLE_H: f32 = 44.0;
            const GAP: f32 = 50.0;
            const BTN_H: f32 = 150.0;
            const CONTENT_W: f32 = 2.0 * 220.0 + 20.0 + 20.0;
            let total_h = TITLE_H + GAP + BTN_H;
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(((avail.y - total_h) / 2.0).max(10.0));
                    ui.horizontal(|ui| {
                        ui.add_space(((avail.x - CONTENT_W) / 2.0).max(10.0));
                        ui.allocate_ui(egui::vec2(CONTENT_W, total_h), |ui| {
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("F2MC STUDIO")
                                        .size(32.0)
                                        .strong()
                                        .color(self.theme.accent),
                                );
                                ui.add_space(GAP);
                                ui.horizontal(|ui| {
                                    for (label, family) in
                                        [("F2MC-8FX", Family::F2mc), ("STM32", Family::Stm32)]
                                    {
                                        if ui
                                            .add_sized(
                                                [220.0, BTN_H],
                                                egui::Button::new(
                                                    RichText::new(label).size(28.0),
                                                ),
                                            )
                                            .clicked()
                                        {
                                            self.family = family;
                                            self.page = Page::Work;
                                            // 进入模式页即刷新对应编程器列表
                                            match family {
                                                Family::F2mc => {
                                                    let _ = self
                                                        .tx_cmd
                                                        .send(UiCommand::RefreshChannels);
                                                }
                                                Family::Stm32 => {
                                                    let _ = self
                                                        .tx_cmd
                                                        .send(UiCommand::Stm32RefreshProbes);
                                                    self.stm32_probes_requested = true;
                                                }
                                            }
                                        }
                                        ui.add_space(20.0);
                                    }
                                });
                            });
                        });
                    });
                });
        });
    }

    fn left_panel(&mut self, ui: &mut egui::Ui) {
        let theme = self.theme.clone();
        egui::Panel::left("left")
            .exact_size(330.0)
            .resizable(false)
            .show_separator_line(true)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("sidebar", self.family == Family::Stm32))
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                ui.add_space(6.0);
                let busy = self.conn == ConnState::Busy || self.connection_pending;
                if busy { ui.disable(); }
                let connected = self.conn == ConnState::Connected;

                // ---------------- 连接区 ----------------
                widgets::group(ui, &theme, tr("Connection", "连接"), |ui| {
                    if self.family == Family::Stm32 {
                        // 首次进入自动枚举一次探针
                        if !self.stm32_probes_requested {
                            self.stm32_probes_requested = true;
                            let _ = self.tx_cmd.send(UiCommand::Stm32RefreshProbes);
                        }
                        ui.add_enabled_ui(!connected, |ui| {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(tr("Programmer", "编程器通道"));
                            if ui.add_enabled(!busy, egui::Button::new(tr("Refresh", "刷新"))).clicked() {
                                let _ = self.tx_cmd.send(UiCommand::Stm32RefreshProbes);
                            }
                        });
                        let probe_desc = |p: &ProbeInfo| {
                            format!("{} (SN: {})", p.identifier, p.serial.as_deref().unwrap_or("-"))
                        };
                        let sel_text = self
                            .stm32_probe_sel
                            .and_then(|i| self.stm32_probes.get(i))
                            .map(&probe_desc)
                            .unwrap_or_else(|| tr("No probe detected", "未发现探针").to_string());
                        egui::ComboBox::from_id_salt("stm32_probe")
                            .selected_text(RichText::new(sel_text).size(11.0))
                            .width(280.0)
                            .show_ui(ui, |ui| {
                                for (i, p) in self.stm32_probes.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut self.stm32_probe_sel,
                                        Some(i),
                                        RichText::new(probe_desc(p)).size(11.0),
                                    );
                                }
                            });

                        ui.add_space(4.0);
                        ui.checkbox(&mut self.stm32_auto, tr("Detect chip automatically", "自动识别芯片型号"));
                        // 手动选择：自动识别勾选时灰化且不可选
                        ui.add_enabled_ui(!self.stm32_auto, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(tr("Chip", "型号"));
                                let edited = ui.add(
                                    egui::TextEdit::singleline(&mut self.stm32_filter)
                                        .hint_text(tr("Search chips", "输入关键词检索"))
                                        .desired_width(180.0),
                                );
                                let clear = ui.small_button("×").clicked();
                                if clear { self.stm32_filter.clear(); }
                                if clear || edited.changed() {
                                    self.stm32_matches = stm32::search_targets(&self.stm32_filter);
                                }
                            });
                            if self.stm32_matches.is_empty() && self.stm32_filter.is_empty() {
                                self.stm32_matches = stm32::search_targets("");
                            }
                            egui::Frame::NONE
                                .stroke(egui::Stroke::new(1.0f32, theme.border))
                                .inner_margin(egui::Margin::same(2))
                                .show(ui, |ui| {
                                    egui::ScrollArea::vertical()
                                        .id_salt("stm32_targets")
                                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                                        .max_height(120.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            for name in self.stm32_matches.iter().take(200) {
                                                let selected =
                                                    self.stm32_target.as_deref() == Some(name);
                                                if ui
                                                    .selectable_label(
                                                        selected,
                                                        RichText::new(name).size(11.0),
                                                    )
                                                    .clicked()
                                                {
                                                    self.stm32_target = Some(name.clone());
                                                }
                                            }
                                        });
                                });
                        });
                        if self.stm32_auto {
                            ui.label(
                                RichText::new(tr("Read chip ID on connection", "连接时自动读取目标芯片 ID"))
                                    .size(10.0)
                                    .color(theme.text_dim),
                            );
                        } else {
                            match &self.stm32_target {
                                Some(t) => ui.label(
                                    RichText::new(format!("{} {t}", tr("Selected:", "当前：")))
                                        .monospace()
                                        .size(11.0)
                                        .strong()
                                        .color(theme.accent),
                                ),
                                None => ui.label(
                                    RichText::new(tr("Select a chip first", "请先选择型号"))
                                        .size(10.0)
                                        .color(theme.warn),
                                ),
                            };
                        }

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(tr("SWD speed", "SWD 速率"));
                            egui::ComboBox::from_id_salt("stm32_speed")
                                .selected_text(format!("{} MHz", STM32_SPEEDS[self.stm32_speed_idx] / 1000))
                                .show_ui(ui, |ui| {
                                    for (i, &khz) in STM32_SPEEDS.iter().enumerate() {
                                        ui.selectable_value(
                                            &mut self.stm32_speed_idx,
                                            i,
                                            format!("{} MHz", khz / 1000),
                                        );
                                    }
                                });
                        });

                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let can_connect = !busy && self.stm32_probe_sel.is_some()
                                && !connected
                                && (self.stm32_auto || self.stm32_target.is_some());
                            if ui
                                .add_enabled(can_connect, egui::Button::new(tr("Connect", "连接")))
                                .clicked()
                            {
                                let Some(probe) = self.stm32_probe_sel.and_then(|i| self.stm32_probes.get(i)) else {
                                    return;
                                };
                                self.connection_command(UiCommand::Stm32Connect {
                                    probe: probe.clone(),
                                    auto: self.stm32_auto,
                                    target_name: self.stm32_target.clone().unwrap_or_default(),
                                    speed_khz: STM32_SPEEDS[self.stm32_speed_idx],
                                });
                            }
                            if ui
                                .add_enabled(!busy && connected, egui::Button::new(tr("Disconnect", "断开")))
                                .clicked()
                            {
                                self.connection_command(UiCommand::Disconnect);
                            }
                        });
                        return;
                    }

                    ui.add_enabled_ui(!connected, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(tr("Programmer", "编程器通道"));
                        if ui
                            .add_enabled(!busy, egui::Button::new(tr("Refresh", "刷新")))
                            .clicked()
                        {
                            let _ = self.tx_cmd.send(UiCommand::RefreshChannels);
                        }
                    });
                    let selected_text = match self.channel_sel {
                        Some(i) => self
                            .channels
                            .get(i)
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| tr("No programmer detected", "未检测到编程器").to_string()),
                        None => tr("No programmer detected", "未检测到编程器").to_string(),
                    };
                    egui::ComboBox::from_id_salt("channel")
                        .selected_text(RichText::new(selected_text).size(11.0))
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            for (i, c) in self.channels.iter().enumerate() {
                                ui.selectable_value(
                                    &mut self.channel_sel,
                                    Some(i),
                                    RichText::new(c.to_string()).size(11.0),
                                );
                            }
                        });

                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(tr("Chip", "型号"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.chip_filter)
                                .hint_text(tr("Search chips", "输入关键词检索"))
                                .desired_width(180.0),
                        );
                        if ui.small_button("×").clicked() {
                            self.chip_filter.clear();
                        }
                    });
                    // 常驻过滤列表（216 款，避免 ComboBox 弹窗点击即关闭的问题）
                    let filter = self.chip_filter.trim().to_ascii_uppercase();
                    let results = chips().iter().enumerate().filter(|(_, chip)| chip.name.contains(&filter));
                    egui::Frame::NONE
                        .stroke(egui::Stroke::new(1.0f32, theme.border))
                        .inner_margin(egui::Margin::same(2))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("f2mc_targets")
                                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                                .max_height(120.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    for (idx, c) in results {
                                        let selected = idx == self.chip_idx;
                                        let label = if c.fram {
                                            format!("{}  ({} KB, FRAM)", c.name, c.flash_bytes / 1024)
                                        } else {
                                            format!("{}  ({} KB)", c.name, c.flash_bytes / 1024)
                                        };
                                        if ui.selectable_label(selected, RichText::new(label).size(11.0)).clicked() {
                                            self.chip_idx = idx;
                                            self.parsed_key.clear(); // 重解析 hex
                                        }
                                    }
                                });
                        });
                    let cur = &chips()[self.chip_idx];
                    ui.label(
                        RichText::new(format!("{} {} ({} KB)", tr("Selected:", "当前："), cur.name, cur.flash_bytes / 1024))
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(theme.accent),
                    );
                    ui.label(
                        RichText::new(format!("{} {}", tr("Map:", "映射："), cur.ranges_desc()))
                            .monospace()
                            .size(10.0)
                            .color(theme.text_dim),
                    );
                    if let Some(reason) = cur.interface_error() {
                        ui.label(
                            RichText::new(reason)
                                .size(10.0)
                                .color(theme.warn),
                        );
                    }

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !busy && !connected && self.channel_sel.is_some(),
                                egui::Button::new(tr("Connect", "连接")),
                            )
                            .clicked()
                        {
                            if let Some(channel) =
                                self.channel_sel.and_then(|i| self.channels.get(i).cloned())
                            {
                                self.connection_command(UiCommand::Connect { channel });
                            }
                        }
                        if ui
                            .add_enabled(!busy && connected, egui::Button::new(tr("Disconnect", "断开")))
                            .clicked()
                        {
                            self.connection_command(UiCommand::Disconnect);
                        }
                    });
                });

                ui.add_space(8.0);

                // ---------------- 文件区 ----------------
                if self.family == Family::F2mc {
                widgets::group(ui, &theme, tr("File", "文件"), |ui| {
                    if widgets::file_path(ui, &mut self.hex_path, tr("Drop a file or browse", "拖放文件或点击浏览")) {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter(tr("Firmware files", "烧录文件"), &["mhx", "hex", "ihx", "ehx", "s19"])
                            .add_filter("Intel HEX", &["hex", "ihx", "ehx"])
                            .add_filter("Motorola S-record", &["mhx", "s19", "mot"])
                            .pick_file()
                        {
                            self.set_hex_path(p);
                        }
                    }

                    if let Some(err) = &self.hex_error {
                        ui.label(RichText::new(format!("[-] {err}")).size(11.0).color(theme.err));
                    } else if let Some(img) = &self.image {
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(format!(
                                "{} | {} {} · {} {}",
                                img.format.label(),
                                img.total_bytes(), tr("bytes", "字节"),
                                img.segments.len(), tr("segments", "个区间")
                            ))
                            .monospace()
                            .size(11.0),
                        );
                        for (addr, data) in img.segments.iter().take(4) {
                            ui.label(
                                RichText::new(format!(
                                    "  0x{:04X}..0x{:04X}  ({} B)",
                                    addr,
                                    addr + data.len() as u32 - 1,
                                    data.len()
                                ))
                                .monospace()
                                .size(10.0)
                                .color(theme.text_dim),
                            );
                        }
                        if img.segments.len() > 4 {
                            ui.label(
                                RichText::new(format!("  … {} {}", img.segments.len(), tr("segments in total", "个区间")))
                                    .size(10.0)
                                    .color(theme.text_dim),
                            );
                        }
                        for w in &img.warnings {
                            ui.label(RichText::new(format!("[!] {w}")).size(10.0).color(theme.warn));
                        }
                    }
                });

                ui.add_space(8.0);

                // ---------------- 操作区 ----------------
                widgets::group(ui, &theme, tr("Operations", "操作"), |ui| {
                    let can_op = connected && !busy && chips()[self.chip_idx].interface_error().is_none();
                    let has_img = self.image.is_some();
                    let can_burn = can_op && has_img && self.reset_after.is_some();

                    let burn = ui.add_enabled(
                        can_burn,
                        egui::Button::new(RichText::new(tr("Program", "烧录")).strong().color(Color32::WHITE))
                            .min_size(egui::Vec2::new(ui.available_width(), 28.0))
                            .fill(theme.accent),
                    );
                    if burn.clicked() {
                        if let Some(job) = self.job() {
                            self.begin_job(UiCommand::Program(job));
                        }
                    }
                    if has_img && self.reset_after.is_none() {
                        ui.label(
                            RichText::new(tr("Choose an action after programming first.", "请先选择下方“烧录完成后”动作"))
                                .size(10.0)
                                .color(theme.warn),
                        );
                    }

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        ui.spacing_mut().button_padding.x = 2.0;
                        ui.style_mut().override_font_id = Some(egui::FontId::proportional(12.0));
                        // 两行共用本帧的按钮边界。英文电源按钮较长，末项吸收像素舍入误差。
                        let gap = ui.spacing().item_spacing.x;
                        let width = burn.rect.width() - 5.0 * gap;
                        let unit = width / if self.language == Language::English { 7.0 } else { 6.0 };
                        let power_width = (width - 4.0 * unit) / 2.0;
                        let button = |text, width| egui::Button::new(text)
                            .min_size(egui::vec2(width, 21.0));
                        if ui
                            .add_enabled(can_op, button(tr("Erase", "擦除"), unit))
                            .clicked()
                        {
                            self.begin_job(UiCommand::EraseOnly(self.chip_idx));
                        }
                        if ui
                            .add_enabled(can_op && has_img, button(tr("Verify", "校验"), unit))
                            .clicked()
                        {
                            if let Some(job) = self.job() {
                                self.begin_job(UiCommand::VerifyOnly(job));
                            }
                        }
                        if ui
                            .add_enabled(can_op, button(tr("Read", "读取"), unit))
                            .clicked()
                        {
                            self.read_capture = Some(crate::backdrop::Capture::request(ui.ctx()));
                        }
                        if ui
                            .add_enabled(can_op, button(tr("Reset", "复位"), unit))
                            .clicked()
                        {
                            self.begin_job(UiCommand::ResetRun);
                        }
                        if ui
                            .add_enabled(connected && !busy, button(tr("Power off", "断电"), power_width))
                            .on_hover_text(tr("Switch off target power and return to idle", "断开目标供电（状态机复位 IDLE）"))
                            .clicked()
                        {
                            self.begin_job(UiCommand::SetPower(false));
                        }
                        if ui
                            .add_enabled(can_op, button(tr("Power on", "上电"), burn.rect.right() - ui.next_widget_position().x))
                            .on_hover_text(tr("Power on and wait up to 3 s for a stable voltage", "目标上电（含上升确认，约 3 s）"))
                            .clicked()
                        {
                            self.begin_job(UiCommand::SetPower(true));
                        }
                    });
                    ui.add_space(6.0);
                    // 烧录完成后动作：显式单选，无默认（未选择时禁止烧录）
                    ui.label(tr("After programming:", "烧录完成后："));
                    ui.horizontal_wrapped(|ui| {
                        ui.radio_value(&mut self.reset_after, Some(true), tr("Reset and run", "下载后复位运行"));
                        ui.radio_value(&mut self.reset_after, Some(false), tr("Stay in program mode", "保持编程模式"));
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.write_secure, tr("Enable Flash read protection (0xFFFC)", "启用 Flash 读保护 (0xFFFC)"));
                    });
                    if self.write_secure {
                        ui.label(
                            RichText::new(tr(
                                    "After programming, external reads, writes and sector erases are blocked. Unlocking erases all programs and user data.",
                                    "烧录后将禁止外部读取、写入和扇区擦除。解除保护必须整片擦除，程序和用户数据将丢失。",
                                ))
                                .size(11.0)
                                .strong()
                                .color(theme.err),
                        );
                    }
                });
                } else {
                    self.ui_stm32_file_ops(ui, &theme, busy, connected);
                }
                ui.add_space(8.0);
            });
                    });
    }

    /// STM32 家族的文件与操作区（烧录 / 擦除 / 校验 / 复位）
    fn ui_stm32_file_ops(&mut self, ui: &mut egui::Ui, theme: &Theme, busy: bool, connected: bool) {
        let can_op = connected && !busy;
        let file_now = self.stm32_file.clone();
        let bin_base_now = self.stm32_bin_base.clone();
        // fmt：扩展名判格式；BIN 时用偏移输入框的值
        let fmt = stm32_image_format(&file_now, &bin_base_now);
        let bin_base_valid = parse_addr(&bin_base_now).is_some();
        let is_bin = matches!(fmt, Some((ImageFormat::Bin { .. }, _)));
        let can_burn = can_op && fmt.is_some() && (!is_bin || bin_base_valid);

        widgets::group(ui, theme, tr("File", "文件"), |ui| {
            if widgets::file_path(ui, &mut self.stm32_file, "hex / bin / elf") {
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter(tr("Firmware files", "烧录文件"), &["hex", "ihx", "bin", "elf", "axf"])
                    .add_filter("Intel HEX", &["hex", "ihx"])
                    .add_filter(tr("Binary", "二进制"), &["bin"])
                    .add_filter("ELF", &["elf", "axf"])
                    .pick_file()
                {
                    self.stm32_file = p.to_string_lossy().into_owned();
                }
            }
            match &fmt {
                Some((_, label)) => {
                    ui.label(RichText::new(format!("{} {label}", tr("Format:", "格式："))).monospace().size(11.0));
                }
                None if !file_now.is_empty() => {
                    ui.label(
                        RichText::new(tr("Unsupported format. Select HEX, BIN or ELF.", "[-] 无法识别的格式（支持 hex/bin/elf）"))
                            .size(11.0)
                            .color(theme.err),
                    );
                }
                None => {
                    ui.label(RichText::new(tr("No file selected", "未选择文件")).size(10.0).color(theme.text_dim));
                }
            }
            // BIN 无内嵌地址：提供烧入地址输入
            if is_bin {
                ui.horizontal(|ui| {
                    ui.label(tr("Base address", "烧入地址"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.stm32_bin_base)
                            .desired_width(110.0)
                            .hint_text("0x08000000"),
                    );
                });
                if !bin_base_valid {
                    ui.label(
                        RichText::new(tr("Use a hexadecimal (0x…) or decimal address.", "[-] 地址格式错误（十六进制 0x... 或十进制）"))
                            .size(10.0)
                            .color(theme.err),
                    );
                }
            }
        });

        ui.add_space(8.0);

        widgets::group(ui, theme, tr("Operations", "操作"), |ui| {
            let burn = ui.add_enabled(
                can_burn,
                egui::Button::new(RichText::new(tr("Program", "烧录")).strong().color(Color32::WHITE))
                    .min_size(egui::Vec2::new(ui.available_width(), 28.0))
                    .fill(theme.accent),
            );
            if burn.clicked() {
                if let Some((f, _)) = fmt.clone() {
                    self.begin_job(UiCommand::Stm32Program {
                        path: PathBuf::from(&self.stm32_file),
                        fmt: f,
                        verify_after: self.stm32_verify_after,
                        reset_after: self.stm32_reset_after,
                    });
                }
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(can_op, egui::Button::new(tr("Erase", "擦除"))).clicked() {
                    self.begin_job(UiCommand::Stm32Erase);
                }
                if ui
                    .add_enabled(can_burn, egui::Button::new(tr("Verify", "校验")))
                    .clicked()
                {
                    if let Some((f, _)) = fmt.clone() {
                        self.begin_job(UiCommand::Stm32Verify {
                            path: PathBuf::from(&self.stm32_file),
                            fmt: f,
                        });
                    }
                }
                if ui.add_enabled(can_op, egui::Button::new(tr("Reset", "复位"))).clicked() {
                    self.begin_job(UiCommand::Stm32ResetRun);
                }
            });

            ui.add_space(6.0);
            // 执行中灰化，禁止改选项
            ui.add_enabled_ui(!busy, |ui| {
                ui.checkbox(&mut self.stm32_verify_after, tr("Verify after programming", "烧录后自动校验"));
                ui.checkbox(&mut self.stm32_reset_after, tr("Reset and run after programming", "烧录后复位运行（软复位）"));
            });
        });
    }

    fn central_panel(&mut self, ui: &mut egui::Ui) {
        let theme = self.theme.clone();
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(6.0);

            // ---------------- 进度区 ----------------
            widgets::group(ui, &theme, tr("Progress", "进度"), |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr("Stage", "阶段"));
                    widgets::mono_num(
                        ui,
                        if self.stage.is_empty() { tr("Idle", "等待") } else { &self.stage },
                        13.0,
                        theme.accent,
                    );
                    if let Some(t0) = self.started {
                        ui.label(
                            RichText::new(format!("{} {:.1} s", tr("Elapsed", "已用"), t0.elapsed().as_secs_f32()))
                                .monospace()
                                .size(11.0)
                                .color(theme.text_dim),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.conn == ConnState::Busy {
                            let label = if self.cancel_requested { tr("Cancelling…", "取消中…") } else { tr("Cancel", "取消") };
                            if ui
                                .add_enabled(!self.cancel_requested, egui::Button::new(label))
                                .clicked()
                            {
                                self.cancel_requested = true;
                                self.cancel.store(true, Ordering::Relaxed);
                            }
                        }
                    });
                });
                ui.add_space(2.0);
                let frac = if self.total > 0 {
                    self.done as f32 / self.total as f32
                } else {
                    0.0
                };
                let text = if self.total > 0 {
                    format!("{:.1}%   {} / {} B", frac * 100.0, self.done, self.total)
                } else if self.conn == ConnState::Busy {
                    tr("Working…", "执行中…").to_string()
                } else {
                    String::new()
                };
                let bar_w = ui.available_width();
                let bar = egui::ProgressBar::new(frac)
                    .desired_height(16.0)
                    .desired_width(bar_w)
                    .text(
                        RichText::new(text)
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                // 未知总量时由阶段和计时器反馈状态，不开启逐帧动画。
                ui.add(bar.fill(theme.accent));
            });

            ui.add_space(8.0);

            // ---------------- 日志区 ----------------
            widgets::group(ui, &theme, tr("Log", "日志"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(tr("Level", "级别")).strong().color(theme.accent));
                    ui.separator();
                    for lv in Level::all() {
                        let name = match lv {
                            Level::Error => tr("Error", "错误"),
                            Level::Warn => tr("Warning", "警告"),
                            Level::Info => tr("Info", "信息"),
                            Level::Debug => tr("Debug", "调试"),
                        };
                        ui.selectable_value(&mut self.min_level, lv, name);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(tr("Clear", "清空")).clicked() {
                            self.clear_logs();
                        }
                        if ui.button(tr("Export", "导出")).clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_file_name("f2mc-trace.log")
                                .save_file()
                            {
                                let text: String = self
                                    .logs
                                    .iter()
                                    .map(|l| format!("{} [{}] {}\n", l.time, l.level.label(), l.text))
                                    .collect();
                                match std::fs::write(&p, text) {
                                    Ok(()) => self.log(Level::Info, format!("{} {}", tr("Log exported:", "日志已导出："), p.display())),
                                    Err(e) => self.log(Level::Error, format!("{} {e}", tr("Export failed:", "导出失败："))),
                                }
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                egui::Frame::NONE
                    .stroke(egui::Stroke::new(1.0f32, theme.border))
                    .inner_margin(egui::Margin::same(4))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.set_min_height(ui.available_height().max(80.0));
                        if self.logs.is_empty() {
                            widgets::centered_hint(ui, &theme, tr("No log entries", "暂无日志"));
                        } else {
                            widgets::log_view(ui, &theme, &self.logs, self.min_level);
                        }
                    });
            });
        });
    }
}

impl eframe::App for F2mcStudioApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // ViewportBuilder 使用逻辑像素；移除 egui 手动缩放，避免下次启动尺寸漂移。
        let size = ctx.viewport_rect().size() * ctx.zoom_factor();
        ctx.input(|input| self.window.observe(input.viewport(), size));
        if self.theme_dirty {
            self.theme = widgets::apply_theme(&ctx, self.dark);
            self.theme_dirty = false;
        }

        self.drain_events();
        // 原生窗口退出不能抢在擦除应答与校准回写之前终止进程。
        if self.conn == ConnState::Busy && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.answer_low_voltage(false);
            self.cancel_requested = true;
            self.cancel.store(true, Ordering::Relaxed);
            self.close_when_idle = true;
        }
        if self.close_when_idle && self.conn != ConnState::Busy {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        // 模态确认期间不接收文件拖放或背景操作。
        if self.low_voltage.is_some() || self.read_dialog.is_some() || self.read_capture.is_some() {
            ui.disable();
        } else if self.page == Page::Work && self.conn != ConnState::Busy {
            if let Some(path) = ctx.input(|i| i.raw.dropped_files.first()?.path.clone()) {
                match self.family {
                    Family::F2mc => self.set_hex_path(path),
                    Family::Stm32 => self.stm32_file = path.to_string_lossy().into_owned(),
                }
            }
        }

        if self.page == Page::Home {
            egui::Panel::top("home_preferences").show(ui, |ui| {
                ui.horizontal(|ui| self.preferences(ui));
            });
            self.home_page(ui);
            return;
        }

        self.top_bar(ui);
        if self.family == Family::F2mc {
            self.maybe_parse_hex();
        }
        self.left_panel(ui);
        self.central_panel(ui);
        self.readout_modal(&ctx);
        self.low_voltage_modal(&ctx);

        // busy 时保持刷新（计时显示）
        if self.conn == ConnState::Busy && self.low_voltage.is_none() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn on_exit(&mut self) {
        self.answer_low_voltage(false);
        // GUI 关闭前发送 DISCONNECT（0x11）：通知固件熄 LED、复位状态机
        if self.conn != ConnState::Disconnected || self.connection_pending {
            let _ = self.tx_cmd.send(UiCommand::Disconnect);
            std::thread::sleep(std::time::Duration::from_millis(200)); // 给 worker 留出发送时间
        }
        self.save_settings();
    }
}

/// SWD 速率档位（kHz）：1/2/4/8 MHz，默认 4 MHz（OpenOCD 实测 4 MHz 烧录 ~7 s）
const STM32_SPEEDS: [u32; 4] = [1000, 2000, 4000, 8000];

/// 解析地址输入：支持 "0x..." 十六进制或十进制
fn parse_addr(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

/// STM32 镜像格式判定：按扩展名（优先级 hex > bin > elf）；BIN 解析烧入地址
///
/// @param path 文件路径
/// @param bin_base BIN 烧入基地址输入（仅 BIN 使用）
/// @returns (格式, 显示名)；无法识别返回 None
fn stm32_image_format(path: &str, bin_base: &str) -> Option<(ImageFormat, &'static str)> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "hex" | "ihx" => Some((ImageFormat::Hex, "Intel HEX")),
        "bin" => Some((
            ImageFormat::Bin { base_address: parse_addr(bin_base) },
            "BIN",
        )),
        "elf" | "axf" => Some((ImageFormat::Elf, "ELF")),
        _ => None,
    }
}
