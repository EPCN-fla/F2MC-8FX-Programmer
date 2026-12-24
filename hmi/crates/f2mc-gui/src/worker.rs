//! 后台工作线程：UI 命令 → 执行烧录流程 → UI 事件
//!
//! ```text
//! [egui 主线程] --UiCommand--> [worker 线程] --UiEvent--> [egui 主线程]
//!    渲染/交互                  执行烧录流程              进度/日志/结果
//! ```
//! ⚠ 烧录阻塞 I/O 绝不许在 egui 主线程执行。

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use f2mc_core::chipdef::chips;
use f2mc_core::error::StatusCode;
use f2mc_core::flow::{self, FlowEvent, FlowOptions};
use f2mc_core::hexfile;
use f2mc_core::readout::{ReadFormat, ReadMode};
use f2mc_core::i18n::{set_language, tr, Language};
use f2mc_core::proto::{F2mcClient, PowerGrade, PowerStatus};
use f2mc_core::transport::{self, DapChannelInfo, DapTransport};
use f2mc_core::{ProgError, Result as CoreResult};
use stm32_flash::{self as stm32, ImageFormat, ProbeInfo, Stm32Error, Stm32Session, TargetChoice};

/// 取消令牌（与 flow::CancelToken 同型）
pub type CancelToken = Arc<AtomicBool>;

type Client = F2mcClient<Box<dyn DapTransport>>;

/// 一次烧录/校验任务的参数
#[derive(Debug, Clone)]
pub struct JobCfg {
    /// 型号在 chips() 中的索引
    pub chip_idx: usize,
    /// 烧录文件路径
    pub hex_path: PathBuf,
    /// 烧录后写 0xFFFC 安全位
    pub write_secure: bool,
    /// 烧录完成后复位运行
    pub reset_after: bool,
}

/// UI → worker 命令
#[derive(Debug)]
pub enum UiCommand {
    /// 工作线程的语言与主线程独立。
    SetLanguage(Language),
    /// 重新枚举 CMSIS-DAP 通道
    RefreshChannels,
    /// 连接编程器（通道来自枚举列表）
    Connect { channel: DapChannelInfo },
    /// 断开连接（先发 DISCONNECT 通知固件）
    Disconnect,
    /// 烧录（擦除+写入+校验）
    Program(JobCfg),
    /// 仅整片擦除
    EraseOnly(usize),
    /// 仅校验
    VerifyOnly(JobCfg),
    /// 按所选型号分段读取，保存完整或精简镜像
    ReadOut { chip_idx: usize, mode: ReadMode, out: PathBuf },
    /// 复位目标运行用户程序
    ResetRun,
    /// 目标电源开关（F2MC-LINK v1.1）：true=上电 / false=断电（断电使固件状态机复位 IDLE）
    SetPower(bool),
    // ---------------- STM32 路径（probe-rs） ----------------
    /// 枚举调试探针
    Stm32RefreshProbes,
    /// 连接 STM32 目标；保留用户选择的探针身份
    Stm32Connect {
        probe: ProbeInfo,
        /// 自动识别型号（false 时用 target_name）
        auto: bool,
        target_name: String,
        /// SWD 速率 kHz
        speed_khz: u32,
    },
    /// 烧录 STM32（擦除+写入+校验）
    Stm32Program {
        path: PathBuf,
        fmt: ImageFormat,
        /// 烧录后自动读回校验
        verify_after: bool,
        /// 烧录后软件复位运行
        reset_after: bool,
    },
    /// STM32 整片擦除
    Stm32Erase,
    /// STM32 仅校验
    Stm32Verify { path: PathBuf, fmt: ImageFormat },
    /// STM32 复位运行（SYSRESETREQ 软复位）
    Stm32ResetRun,
}

/// worker → UI 事件
#[derive(Debug, Clone)]
pub enum UiEvent {
    /// 通道枚举结果
    Channels(Vec<DapChannelInfo>),
    /// 已连接（通道描述 + 设备标识 + 固件版本）
    Connected(String),
    /// 已断开
    Disconnected,
    /// None 表示无可用读数（旧固件或通信中断）。
    Power(Option<PowerStatus>),
    ConfirmLowVoltage { mv: u16, reply: Sender<bool> },
    /// 仅在调试级别显示的协议、适配器和探针详情。
    Debug(String),
    /// 普通日志
    Log(String),
    /// 告警
    Warn(String),
    /// 阶段切换（阶段显示名）
    Stage(&'static str),
    /// 进度
    Progress { done: usize, total: usize },
    /// 任务成功完成
    Done(String),
    /// 任务失败
    Failed(String),
    /// STM32 探针枚举结果
    Stm32Probes(Vec<ProbeInfo>),
}

fn send(tx: &Sender<UiEvent>, ctx: &egui::Context, ev: UiEvent) {
    // 字节进度可能一帧内更新多次；完成、异常、授权等事件仍立即唤醒。
    let progress = matches!(ev, UiEvent::Progress { .. });
    let _ = tx.send(ev);
    if progress {
        ctx.request_repaint_after(Duration::from_millis(33));
    } else {
        ctx.request_repaint();
    }
}

fn forward(tx: &Sender<UiEvent>, ctx: &egui::Context, e: FlowEvent) {
    match e {
        FlowEvent::StageStart(s) => {
            send(tx, ctx, UiEvent::Stage(s.label()));
            send(tx, ctx, UiEvent::Debug(format!("{}: {}", tr("Stage", "阶段"), s.label())));
        }
        FlowEvent::Progress(_, done, total) => send(tx, ctx, UiEvent::Progress { done, total }),
        // 流程日志含 PING、校准备份、会话状态等技术细节；功能结果由 Done 汇总。
        FlowEvent::Log(m) => send(tx, ctx, UiEvent::Debug(m)),
        FlowEvent::Warn(m) => send(tx, ctx, UiEvent::Warn(m)),
        FlowEvent::Power(power) => {
            send(tx, ctx, UiEvent::Power(Some(power)));
            let message = format!("{}: {power}", tr("Before erase", "擦除前"));
            let event = match power.grade {
                PowerGrade::Normal | PowerGrade::Drop => UiEvent::Debug(message),
                _ => UiEvent::Warn(message),
            };
            send(tx, ctx, event);
        }
        FlowEvent::ConfirmLowVoltage { mv, reply } => {
            send(tx, ctx, UiEvent::ConfirmLowVoltage { mv, reply });
        }
    }
}

fn core_error(error: ProgError) -> String {
    let text = match error {
        ProgError::Cancelled | ProgError::DeviceStatus(StatusCode::Aborted) => tr(
            "Task cancelled. Completed erase or write operations cannot be undone.",
            "已取消任务，已执行的擦写无法撤销。",
        ),
        ProgError::SecurityLocked | ProgError::DeviceStatus(StatusCode::SecurityLocked) => tr(
            "The target is locked. Unlocking requires a full chip erase.",
            "目标已加安全锁，需整片擦除才能解锁。",
        ),
        ProgError::Timeout | ProgError::DeviceStatus(StatusCode::Timeout) => tr(
            "No response in time. Check that the target is idle before reconnecting.",
            "等待响应超时，请确认目标不忙后再重新连接。",
        ),
        ProgError::DeviceStatus(StatusCode::PowerFault) => tr(
            "Output switched off due to a 5V_OUT or ADC fault. Erasing or writing may be incomplete. Check the load, voltage and RTT log.",
            "5V_OUT 异常或 ADC 故障，已关断。如擦写已开始，结果可能不完整。请检查负载、电压及 RTT 记录。",
        ),
        ProgError::DeviceStatus(StatusCode::AckError | StatusCode::UartError) => tr(
            "Unexpected target response. Check the DBG line and power.",
            "目标应答异常，请检查 DBG 接线和供电。",
        ),
        // 流程层的超时、校准冲突等错误包含具体恢复建议，不能用通用错误覆盖。
        other => return other.to_string(),
    };
    text.into()
}

fn finish(tx: &Sender<UiEvent>, ctx: &egui::Context, r: CoreResult<()>, ok_msg: &str) {
    match r {
        Ok(()) => send(tx, ctx, UiEvent::Done(ok_msg.into())),
        Err(e) => send(tx, ctx, UiEvent::Failed(core_error(e))),
    }
}

fn stm32_error(error: &Stm32Error) -> &'static str {
    match error {
        Stm32Error::Cancelled => tr("Task cancelled.", "已取消任务。"),
        Stm32Error::NoProbe => {
            tr("No debug probe found. Check the USB connection.", "未发现调试探针，请检查 USB 连接。")
        }
        Stm32Error::AmbiguousProbe => tr(
            "Multiple probes have the same identity. Leave only the selected probe connected.",
            "多个探针标识相同，请只连接需要使用的探针。",
        ),
        Stm32Error::ProbeNotFound(_) => {
            tr("The selected probe is unavailable. Refresh the list.", "找不到选定的探针，请刷新列表。")
        }
        Stm32Error::UnknownChip(_) => tr(
            "Could not identify the target. Select the chip manually.",
            "无法识别目标芯片，请取消自动识别并手动选择型号。",
        ),
        Stm32Error::Probe(_) => {
            tr("Probe communication failed. Check the USB connection.", "探针通信失败，请检查 USB 连接。")
        }
        Stm32Error::Session(_) => {
            tr("Target communication failed. Check SWD wiring and power.", "目标通信失败，请检查 SWD 接线和供电。")
        }
        Stm32Error::Download(_) => {
            tr("Programming failed. Check the image and target.", "烧录失败，请检查镜像文件和目标芯片。")
        }
        Stm32Error::Flash(_) => tr(
            "Flash operation failed. Check the target and debug log.",
            "Flash 操作失败，请检查目标芯片和调试日志。",
        ),
    }
}

/// 把型号名下发给编程器（固件按系列匹配内嵌 DA，docs/DA 结构解析.md）
fn apply_chip(
    client: &mut Client,
    chip: &f2mc_core::ChipDef,
    tx: &Sender<UiEvent>,
    ctx: &egui::Context,
) -> CoreResult<()> {
    send(tx, ctx, UiEvent::Debug(format!("{}: {}", tr("Target", "目标型号"), chip.name)));
    client.set_chip(&chip.name)
}

/// 后台工作线程句柄：接收 UI 命令、执行烧录流程、回发 UI 事件
pub struct Worker {
    rx: Receiver<UiCommand>,
    tx: Sender<UiEvent>,
    ctx: egui::Context,
    cancel: CancelToken,
    client: Option<Client>,
    poll_power: bool,
    last_power: Option<PowerStatus>,
    /// STM32 会话（probe-rs）
    stm32: Option<Stm32Session>,
}

impl Worker {
    /// 启动 worker 线程（名为 "f2mc-worker"）
    ///
    /// @param rx UI 命令接收端
    /// @param tx UI 事件发送端
    /// @param ctx egui 上下文（事件后 request_repaint 唤醒 UI）
    /// @param cancel 取消令牌（连接时接入传输层自动 ABORT）
    pub fn spawn(
        rx: Receiver<UiCommand>,
        tx: Sender<UiEvent>,
        ctx: egui::Context,
        cancel: CancelToken,
    ) -> std::thread::JoinHandle<()> {
        let w = Worker { rx, tx, ctx, cancel, client: None, poll_power: false, last_power: None, stm32: None };
        std::thread::Builder::new()
            .name("f2mc-worker".into())
            .spawn(move || w.run())
            .expect("spawn worker")
    }

    fn run(mut self) {
        set_language(Language::English);
        // 与所有烧录命令共用同一个线程。等待 ACK 或用户确认时不穿插 USB 查询。
        loop {
            if self.poll_power && self.client.is_some() {
                match self.rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(cmd) => self.handle(cmd),
                    Err(RecvTimeoutError::Timeout) => self.sample_power(),
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else if let Ok(cmd) = self.rx.recv() {
                self.handle(cmd);
            } else {
                break;
            }
        }
    }

    /// 通道失步后只在本地结束会话，不能再向编程器发 DISCONNECT 或自动切换通道。
    fn release_failed_channel(&mut self) -> bool {
        if !self.client.as_mut().is_some_and(|c| c.transport_mut().requires_reconnect()) {
            return false;
        }
        self.poll_power = false;
        self.client = None;
        send(&self.tx, &self.ctx, UiEvent::Disconnected);
        send(&self.tx, &self.ctx, UiEvent::Warn(tr(
            "Bulk connection lost. Wait for the target to become idle, then select CMSIS-DAP v1 (HID) and reconnect.",
            "Bulk 通信已中断。确认目标不忙后，选择 CMSIS-DAP v1 (HID) 重新连接。",
        ).into()));
        true
    }

    fn sample_power(&mut self) {
        let Some(client) = self.client.as_mut() else { return };
        match client.get_power() {
            // 每秒照常采样。只合并连续相同的空闲读数，不改变电压精度或安全判断。
            Ok(power) if self.last_power == Some(power) => {}
            Ok(power) => {
                self.last_power = Some(power);
                send(&self.tx, &self.ctx, UiEvent::Power(Some(power)));
            }
            Err(e) => {
                self.poll_power = false;
                send(&self.tx, &self.ctx, UiEvent::Power(None));
                send(&self.tx, &self.ctx, UiEvent::Debug(format!("GET_POWER: {e}")));
                if self.release_failed_channel() { return; }
                send(
                    &self.tx,
                    &self.ctx,
                    UiEvent::Warn(
                        tr(
                            "Voltage unavailable. Polling paused. Reconnect the programmer.",
                            "电压查询失败，已暂停轮询，请重新连接。",
                        )
                        .into(),
                    ),
                );
            }
        }
    }

    fn after_job<T>(&mut self, result: &CoreResult<T>) {
        if self.release_failed_channel() || !self.poll_power {
            return;
        }
        match result {
            // 长操作结果未知时绝不能向同一队列发送查询，也不再显示旧读数。
            Err(ProgError::Timeout | ProgError::Transport(_) | ProgError::DeviceStatus(StatusCode::Timeout)) => {
                self.poll_power = false;
                send(&self.tx, &self.ctx, UiEvent::Power(None));
                send(
                    &self.tx,
                    &self.ctx,
                    UiEvent::Warn(
                        tr(
                            "Voltage polling paused. Reconnect when the target is idle.",
                            "已暂停电压轮询，请确认目标不忙后重新连接。",
                        )
                        .into(),
                    ),
                );
            }
            _ => self.sample_power(),
        }
    }

    fn client(&mut self) -> CoreResult<&mut Client> {
        // begin_job 已在入队前复位；不可覆盖排队期间用户发出的取消。
        self.client
            .as_mut()
            .ok_or_else(|| ProgError::Transport(tr("Programmer not connected.", "编程器未连接。").into()))
    }

    fn stm32_session(&mut self) -> Result<&mut Stm32Session, Stm32Error> {
        self.stm32.as_mut().ok_or(Stm32Error::NoProbe)
    }

    /// OpEvent → UiEvent 投影（probe-rs 进度粒度映射到阶段/进度条）
    fn stm32_forward(tx: &Sender<UiEvent>, ctx: &egui::Context) -> impl FnMut(stm32::OpEvent) {
        let tx = tx.clone();
        let ctx = ctx.clone();
        let mut cur_total: u64 = 0;
        move |e| match e {
            stm32::OpEvent::StageStart { op, total } => {
                cur_total = total.unwrap_or(0);
                let label: &'static str = match op.as_str() {
                    "erase" => tr("Erase", "擦除"),
                    "program" => tr("Write", "写入"),
                    "verify" => tr("Verify", "校验"),
                    "fill" => tr("Fill", "填充"),
                    _ => tr("Run", "执行"),
                };
                send(&tx, &ctx, UiEvent::Stage(label));
                send(&tx, &ctx, UiEvent::Progress { done: 0, total: cur_total as usize });
            }
            stm32::OpEvent::Progress { done } => send(
                &tx,
                &ctx,
                UiEvent::Progress { done: done as usize, total: cur_total as usize },
            ),
            stm32::OpEvent::StageEnd => {}
            stm32::OpEvent::Message(m) => send(&tx, &ctx, UiEvent::Debug(m)),
        }
    }

    fn fail_stm32(tx: &Sender<UiEvent>, ctx: &egui::Context, error: Stm32Error) {
        match &error {
            Stm32Error::Cancelled => {}
            Stm32Error::UnknownChip(id) => send(tx, ctx, UiEvent::Debug(format!("STM32 IDCODE: 0x{id:08X}"))),
            _ => send(tx, ctx, UiEvent::Debug(format!("STM32: {error:?}"))),
        }
        send(tx, ctx, UiEvent::Failed(stm32_error(&error).into()));
    }

    fn finish_stm32(tx: &Sender<UiEvent>, ctx: &egui::Context, r: Result<(), Stm32Error>, ok: &str) {
        match r {
            Ok(()) => send(tx, ctx, UiEvent::Done(ok.into())),
            Err(e) => Self::fail_stm32(tx, ctx, e),
        }
    }

    fn handle(&mut self, cmd: UiCommand) {
        // 命令期间可能已经独立上报擦前电压；结束后必须重新同步最新读数。
        self.last_power = None;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let cancel = self.cancel.clone();
        match cmd {
            UiCommand::SetLanguage(language) => set_language(language),
            UiCommand::RefreshChannels => {
                let list = transport::enumerate_interfaces();
                let v2 = list.iter().filter(|c| c.kind == transport::ChannelKind::V2Bulk).count();
                send(
                    &tx,
                    &ctx,
                    UiEvent::Debug(format!(
                        "{}: {} (v2: {v2}, v1: {})",
                        tr("Channels", "通道数"),
                        list.len(),
                        list.len() - v2,
                    )),
                );
                send(&tx, &ctx, UiEvent::Channels(list));
            }
            UiCommand::Connect { channel } => {
                self.poll_power = false;
                self.client = None;
                let result: CoreResult<(Box<dyn DapTransport>, String)> =
                    transport::open(&channel).map(|t| (t, channel.to_string()));
                match result {
                    Ok((mut t, desc)) => {
                        // 取消令牌接入传输层：读等待期间自动发 ABORT(0x12)
                        t.set_cancel(cancel.clone());
                        let mut client = F2mcClient::new(t);
                        match client.ping() {
                            Ok(id) => {
                                let fw = client
                                    .fw_version
                                    .map(|v| format!("v{}.{}.{}", v[0], v[1], v[2]))
                                    .unwrap_or_else(|| "v?".into());
                                send(&tx, &ctx, UiEvent::Connected(format!("{desc} | {id} {fw}")));
                                send(&tx, &ctx, UiEvent::Debug(format!("{desc} | PING: {id} {fw}")));
                                send(&tx, &ctx, UiEvent::Log(tr("Connected", "已连接").into()));
                                self.poll_power = client.supports_power_status();
                                self.client = Some(client);
                                if self.poll_power {
                                    self.sample_power();
                                } else {
                                    send(&tx, &ctx, UiEvent::Power(None));
                                    send(&tx, &ctx, UiEvent::Warn(tr(
                                        "Voltage monitoring and confirmation require firmware v0.3.0 or later.",
                                        "旧固件不支持分级电压与欠压确认，请升级到 v0.3.0 或更高版本。",
                                    ).into()));
                                }
                            }
                            Err(e) => {
                                send(&tx, &ctx, UiEvent::Debug(format!("PING: {e}")));
                                send(
                                    &tx,
                                    &ctx,
                                    UiEvent::Failed(
                                        tr(
                                            "The programmer did not respond. Check the connection and firmware.",
                                            "编程器未正常响应，请检查连接和固件。",
                                        )
                                        .into(),
                                    ),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        send(&tx, &ctx, UiEvent::Debug(format!("{channel}: {e}")));
                        send(&tx, &ctx, UiEvent::Failed(tr(
                            "Cannot open the channel. Check the USB connection and close other tools using it.",
                            "无法打开通道，请检查 USB 连接并关闭占用设备的其他工具。",
                        ).into()));
                    }
                }
            }
            UiCommand::Disconnect => {
                // 关闭设备前发 DISCONNECT（0x11）通知固件熄 LED、复位状态机
                if let Some(c) = self.client.as_mut() {
                    match c.disconnect() {
                        Ok(()) => {
                            send(&tx, &ctx, UiEvent::Debug(tr("DISCONNECT sent", "已发送 DISCONNECT").into()))
                        }
                        Err(e) => {
                            send(&tx, &ctx, UiEvent::Debug(format!("DISCONNECT: {e}")));
                            send(
                                &tx,
                                &ctx,
                                UiEvent::Warn(
                                    tr("The programmer did not confirm disconnection.", "编程器未确认断开连接。")
                                        .into(),
                                ),
                            );
                        }
                    }
                }
                self.poll_power = false;
                self.client = None;
                // 断开时同时释放 STM32 会话（两个家族不同时连接）
                self.stm32 = None;
                send(&tx, &ctx, UiEvent::Disconnected);
                send(&tx, &ctx, UiEvent::Log(tr("Disconnected", "已断开连接").into()));
            }
            UiCommand::Program(job) => {
                let r = self.run_program(&job);
                self.after_job(&r);
                let done = if job.write_secure {
                    tr("Programmed and verified. Flash read protection enabled.", "烧录及校验完成，已启用 Flash 读保护。")
                } else {
                    tr("Programmed and verified.", "烧录及校验完成。")
                };
                finish(&tx, &ctx, r, done);
            }
            UiCommand::EraseOnly(chip_idx) => {
                let r = match self.client() {
                    Ok(c) => apply_chip(c, &chips()[chip_idx], &tx, &ctx)
                        .and_then(|_| flow::erase_only(c, &mut |e| forward(&tx, &ctx, e), &cancel)),
                    Err(e) => Err(e),
                };
                self.after_job(&r);
                finish(&tx, &ctx, r, tr("Chip erased.", "整片擦除完成。"));
            }
            UiCommand::VerifyOnly(job) => {
                let r = self.run_verify(&job);
                self.after_job(&r);
                finish(&tx, &ctx, r, tr("Verification passed.", "校验通过。"));
            }
            UiCommand::ReadOut { chip_idx, mode, out } => {
                let format = match readout_format(&out, mode) {
                    Ok(format) => format,
                    Err(message) => {
                        send(&tx, &ctx, UiEvent::Failed(message.into()));
                        return;
                    }
                };
                let chip = &chips()[chip_idx];
                let r = self.client().and_then(|c| {
                    apply_chip(c, chip, &tx, &ctx)?;
                    flow::read_flash(c, chip, &mut |e| forward(&tx, &ctx, e), &cancel)
                });
                self.after_job(&r);
                let data = match r {
                    Ok(data) => data,
                    Err(e) => {
                        send(&tx, &ctx, UiEvent::Failed(format!("{}: {}", tr("Read failed", "读取失败"), core_error(e))));
                        return;
                    }
                };
                let encoded = data.encode(mode, format);
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    send(&tx, &ctx, UiEvent::Failed(tr("Read cancelled. File not saved.", "读取已取消，未保存文件。").into()));
                    return;
                }
                let save = encoded.and_then(|bytes| std::fs::write(&out, bytes));
                let label = match mode {
                    ReadMode::Full => tr("Full", "完整"),
                    ReadMode::Compact => tr("Compact", "精简"),
                };
                let event = match save {
                    Ok(()) => UiEvent::Done(format!("{}: {} B → {} ({label})",
                        tr("Read complete", "读取完成"), data.total_bytes(), out.display())),
                    Err(e) => UiEvent::Failed(format!("{}: {e}", tr("Could not save the file", "保存文件失败"))),
                };
                send(&tx, &ctx, event);
            }
            UiCommand::ResetRun => {
                let r = self.client().and_then(|client| client.reset_run());
                self.after_job(&r);
                match r {
                    Ok(mode) => {
                        if mode == f2mc_core::ResetMode::Simulated {
                            send(
                                &tx,
                                &ctx,
                                UiEvent::Debug(
                                    tr("Reset simulated by power cycling the target.", "通过断电再上电模拟复位。")
                                        .into(),
                                ),
                            );
                        }
                        send(&tx, &ctx, UiEvent::Done(tr("Target reset and running.", "已复位运行。").into()));
                    }
                    Err(ProgError::DeviceStatus(StatusCode::Unsupported)) => send(
                        &tx,
                        &ctx,
                        UiEvent::Failed(
                            tr(
                                "Reset unsupported. Power cycle the target manually.",
                                "编程器不支持复位，请手动断电重启目标板。",
                            )
                            .into(),
                        ),
                    ),
                    Err(e) => send(&tx, &ctx, UiEvent::Failed(core_error(e))),
                }
            }
            UiCommand::SetPower(on) => {
                let r = match self.client() {
                    Ok(c) => c.set_power(on),
                    Err(e) => Err(e),
                };
                self.after_job(&r);
                let done = if on {
                    tr("Target powered on.", "目标已上电。")
                } else {
                    tr("Target powered off.", "目标已断电。")
                };
                finish(&tx, &ctx, r, done);
            }
            // ---------------- STM32 路径 ----------------
            UiCommand::Stm32RefreshProbes => {
                let probes = stm32::list_probes();
                send(&tx, &ctx, UiEvent::Debug(format!("{}: {}", tr("Debug probes", "调试探针数"), probes.len())));
                send(&tx, &ctx, UiEvent::Stm32Probes(probes));
            }
            UiCommand::Stm32Connect { probe, auto, target_name, speed_khz } => {
                self.stm32 = None;
                self.poll_power = false;
                self.client = None; // 两个家族不同时连接
                let choice = if auto { TargetChoice::Auto } else { TargetChoice::Named(target_name.clone()) };
                match Stm32Session::connect(&probe, &choice, speed_khz) {
                    Ok(s) => {
                        let name = s.target_name().to_string();
                        self.stm32 = Some(s);
                        let mode = if auto { tr("auto", "自动识别") } else { tr("manual", "手动指定") };
                        send(&tx, &ctx, UiEvent::Connected(format!("STM32 | {name}")));
                        send(&tx, &ctx, UiEvent::Debug(format!("STM32 | {name} ({mode}) | SWD {speed_khz} kHz")));
                        send(&tx, &ctx, UiEvent::Log(tr("Connected", "已连接").into()));
                    }
                    Err(e) => Self::fail_stm32(&tx, &ctx, e),
                }
            }
            UiCommand::Stm32Program { path, fmt, verify_after, reset_after } => {
                let cancel = self.cancel.clone();
                let r = match self.stm32_session() {
                    Ok(s) => {
                        let mut cb = Self::stm32_forward(&tx, &ctx);
                        s.program(&path, &fmt, verify_after, &mut cb, &cancel).and_then(|_| {
                            if reset_after {
                                s.reset_run()
                            } else {
                                Ok(())
                            }
                        })
                    }
                    Err(e) => Err(e),
                };
                let ok = match (verify_after, reset_after) {
                    (true, true) => tr("Programmed, verified and reset.", "烧录及校验完成，已复位运行。"),
                    (true, false) => tr("Programmed and verified.", "烧录及校验完成。"),
                    (false, true) => tr("Programmed and reset.", "烧录完成，已复位运行。"),
                    (false, false) => tr("Programming complete.", "烧录完成。"),
                };
                Self::finish_stm32(&tx, &ctx, r, ok);
            }
            UiCommand::Stm32Erase => {
                let cancel = self.cancel.clone();
                let r = match self.stm32_session() {
                    Ok(s) => {
                        let mut cb = Self::stm32_forward(&tx, &ctx);
                        s.erase_all(&mut cb, &cancel)
                    }
                    Err(e) => Err(e),
                };
                Self::finish_stm32(&tx, &ctx, r, tr("Chip erased.", "整片擦除完成。"));
            }
            UiCommand::Stm32Verify { path, fmt } => {
                let cancel = self.cancel.clone();
                let r = match self.stm32_session() {
                    Ok(s) => {
                        let mut cb = Self::stm32_forward(&tx, &ctx);
                        s.verify(&path, &fmt, &mut cb, &cancel)
                    }
                    Err(e) => Err(e),
                };
                Self::finish_stm32(&tx, &ctx, r, tr("Verification passed.", "校验通过。"));
            }
            UiCommand::Stm32ResetRun => {
                let r = match self.stm32_session() {
                    Ok(s) => s.reset_run(),
                    Err(e) => Err(e),
                };
                Self::finish_stm32(&tx, &ctx, r, tr("Target reset and running.", "已复位运行。"));
            }
        }
    }

    fn run_program(&mut self, job: &JobCfg) -> CoreResult<()> {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let cancel = self.cancel.clone();
        let client = self.client()?;

        let chip = &chips()[job.chip_idx.min(chips().len() - 1)];
        apply_chip(client, chip, &tx, &ctx)?;
        let text = std::fs::read_to_string(&job.hex_path)?;
        let img = hexfile::parse(&text, chip)?;
        for w in &img.warnings {
            send(&tx, &ctx, UiEvent::Warn(w.clone()));
        }
        let opts = FlowOptions { write_secure: job.write_secure, reset_after: job.reset_after };
        let report = flow::program(client, &img, &opts, &mut |e| forward(&tx, &ctx, e), &cancel)?;
        if report.unlocked {
            send(
                &tx,
                &ctx,
                UiEvent::Warn(
                    tr("The locked target was automatically unlocked.", "目标曾加安全锁，已自动解锁。").into(),
                ),
            );
        }
        if report.cr_trim_fixed > 0 {
            send(
                &tx,
                &ctx,
                UiEvent::Warn(format!(
                    "{}: {} B",
                    tr("CR calibration restored", "已恢复 CR 校准"),
                    report.cr_trim_fixed
                )),
            );
        }
        send(
            &tx,
            &ctx,
            UiEvent::Debug(format!(
                "{}: {} B | {}: {} B | {:.1} s",
                tr("Written", "写入"),
                report.bytes_written,
                tr("Verified", "校验"),
                report.bytes_verified,
                report.elapsed_secs,
            )),
        );
        Ok(())
    }

    fn run_verify(&mut self, job: &JobCfg) -> CoreResult<()> {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let cancel = self.cancel.clone();
        let client = self.client()?;

        let chip = &chips()[job.chip_idx.min(chips().len() - 1)];
        apply_chip(client, chip, &tx, &ctx)?;
        let text = std::fs::read_to_string(&job.hex_path)?;
        let img = hexfile::parse(&text, chip)?;
        flow::verify_only(client, &img, &mut |e| forward(&tx, &ctx, e), &cancel)
    }
}

/// 文件选择器允许手输扩展名；不支持的组合在访问目标前拒绝。
fn readout_format(path: &std::path::Path, mode: ReadMode) -> Result<ReadFormat, &'static str> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mhx" | "s19" | "mot" => Ok(ReadFormat::SRecord),
        "hex" | "ihx" | "ehx" | "" => Ok(ReadFormat::IntelHex),
        "bin" if mode == ReadMode::Full => Ok(ReadFormat::Binary),
        _ if mode == ReadMode::Compact => Err(tr(
            "Use HEX or MHX for compact images.", "精简模式请使用 HEX 或 MHX 格式。")),
        _ => Err(tr("Choose HEX, MHX or BIN.", "请选择 HEX、MHX 或 BIN 格式。")),
    }
}
