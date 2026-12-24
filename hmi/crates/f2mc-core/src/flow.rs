//! 烧录流程状态机：完整烧录 / 仅擦除 / 仅校验 / 读回导出，含安全锁自动解锁、
//! CR Trimming 检查回写、超时恢复与取消支持。
//!
//! 完整流程：PING → ENTER_PGM → 未锁时备份校准 → ERASE（只擦一次） →
//! FLASH_INIT(0x02,0x7C) → CR Trimming 检查 → 分块 WRITE(≤512B) →
//! READ 校验(跳过 0xFFBB/BC/BD) → [WRITE_SECURE] → QUIT → RESET_RUN

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::chipdef::ChipDef;
use crate::readout::Readout;
use crate::error::{ProgError, Result, StatusCode};
use crate::hexfile::HexImage;
use crate::i18n::{tr, tr_format};
use crate::new8fx::{
    CR_NVR_ADDRS, CR_RAM_ADDRS, FLASH_INIT_XX, FLASH_INIT_YY, VERIFY_SKIP,
};
use crate::proto::{F2mcClient, PowerGrade, PowerStatus, READ_BLOCK_MAX, WRITE_BLOCK_MAX};
use crate::transport::DapTransport;

/// 烧录流程阶段
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Ping,
    EnterPgm,
    Erase,
    FlashInit,
    CrTrim,
    Write,
    Verify,
    Read,
    Secure,
    Quit,
    ResetRun,
}

impl Stage {
    /// 阶段显示名（GUI/CLI 日志）
    pub fn label(&self) -> &'static str {
        match self {
            Stage::Ping => tr("Connecting", "连接握手"),
            Stage::EnterPgm => tr("Entering programming mode", "进入编程模式"),
            Stage::Erase => tr("Erasing", "擦除"),
            Stage::FlashInit => tr("Initializing", "初始化"),
            Stage::CrTrim => tr("Checking CR calibration", "CR 校准检查"),
            Stage::Write => tr("Writing", "写入"),
            Stage::Verify => tr("Verifying", "校验"),
            Stage::Read => tr("Reading", "读取"),
            Stage::Secure => tr("Enabling Flash read protection", "启用 Flash 读保护"),
            Stage::Quit => tr("Done", "完成"),
            Stage::ResetRun => tr("Resetting target", "复位运行"),
        }
    }
}

/// 流程选项
#[derive(Debug, Clone)]
pub struct FlowOptions {
    /// 烧录后写 0xFFFC 安全位
    pub write_secure: bool,
    /// 烧录完成后复位运行
    pub reset_after: bool,
}

impl Default for FlowOptions {
    fn default() -> Self {
        Self { write_secure: false, reset_after: true }
    }
}

/// 流程上报事件
#[derive(Debug)]
pub enum FlowEvent {
    /// 阶段开始
    StageStart(Stage),
    /// (stage, done, total)
    Progress(Stage, usize, usize),
    /// 普通日志
    Log(String),
    /// 告警
    Warn(String),
    /// 冷启动后的实测值；不可用上一次操作的显示值代替。
    Power(PowerStatus),
    /// 仅显式回复 true 才可继续；CLI/无人值守调用丢弃此事件即拒绝。
    ConfirmLowVoltage { mv: u16, reply: mpsc::Sender<bool> },
}

/// 流程结果报告
#[derive(Debug, Default)]
pub struct FlowReport {
    /// 实际写入字节数
    pub bytes_written: usize,
    /// 实际校验字节数
    pub bytes_verified: usize,
    /// CR 校准回写字节数
    pub cr_trim_fixed: usize,
    /// 本次流程是否执行过自动解锁（整片擦除）
    pub unlocked: bool,
    /// 告警信息（镜像清洗告警等）
    pub warnings: Vec<String>,
    /// 总耗时（秒）
    pub elapsed_secs: f32,
}

/// 取消令牌：置 true 后流程在下一个检查点返回 `ProgError::Cancelled`
pub type CancelToken = Arc<AtomicBool>;

/// 构造未置位的取消令牌
pub fn default_cancel() -> CancelToken {
    Arc::new(AtomicBool::new(false))
}

fn check_cancel(cancel: &CancelToken) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(ProgError::Cancelled)
    } else {
        Ok(())
    }
}

/// 只存在于一次顶层任务的栈上，不随连接、RW 会话或下一次任务复用。
#[derive(Default)]
struct WritePermit {
    approved: bool,
}

impl WritePermit {
    fn confirm(&mut self, mv: u16, cb: &mut dyn FnMut(FlowEvent), cancel: &CancelToken) -> Result<()> {
        check_cancel(cancel)?;
        let (reply, answer) = mpsc::channel();
        cb(FlowEvent::ConfirmLowVoltage { mv, reply });
        loop {
            check_cancel(cancel)?;
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(true) => break,
                Ok(false) => return Err(ProgError::Cancelled),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ProgError::LowVoltage(mv)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
        cb(FlowEvent::Warn(tr_format!(
            "Severe undervoltage ({mv} mV) accepted for this job only.",
            "已确认严重欠压（{mv} mV），仅本次任务允许继续擦写"
        )));
        check_cancel(cancel)?;
        self.approved = true;
        Ok(())
    }

    // 电压可能在预检之后才跌落。只处理固件明确保证未触及目标的 0x0D；
    // 不重新进入流程，不重传写缓冲，不重试任何已执行或结果未知的操作。
    fn submit(
        &mut self,
        cb: &mut dyn FnMut(FlowEvent),
        cancel: &CancelToken,
        mut command: impl FnMut(bool) -> Result<()>,
    ) -> Result<()> {
        match command(self.approved) {
            Err(ProgError::LowVoltage(mv)) if !self.approved => {
                self.confirm(mv, cb, cancel)?;
                command(true)
            }
            result => result,
        }
    }
}

/// 完整烧录流程（擦除 + 写入 + 校验）
///
/// @param client L1 客户端（已连接）
/// @param image 清洗后的烧录镜像
/// @param opts 流程选项（安全位/烧录后复位）
/// @param cb 事件回调（阶段/进度/日志/告警）
/// @param cancel 取消令牌
/// @returns 流程报告；失败时状态机停留在出错阶段
pub fn program<T: DapTransport>(
    client: &mut F2mcClient<T>,
    image: &HexImage,
    opts: &FlowOptions,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<FlowReport> {
    let t0 = Instant::now();
    let mut report = FlowReport::default();
    let total = image.total_bytes();

    // --- PING ---
    cb(FlowEvent::StageStart(Stage::Ping));
    let id = client.ping()?;
    cb(FlowEvent::Log(format!("PING: {id}, fw={:?}", client.fw_version)));
    check_cancel(cancel)?;

    let mut permit = WritePermit::default();
    let trim = erase_checked(client, cb, cancel, &mut report, &mut permit)?;

    // --- WRITE（分块 ≤512B）---
    cb(FlowEvent::StageStart(Stage::Write));
    check_cancel(cancel)?;
    let mut done = 0usize;
    for (seg_addr, seg_data) in &image.segments {
        let mut offset = 0usize;
        while offset < seg_data.len() {
            let n = (seg_data.len() - offset).min(WRITE_BLOCK_MAX);
            let addr = (*seg_addr as usize + offset) as u16;
            client.stage_write(addr, &seg_data[offset..offset + n])?;
            check_cancel(cancel)?; // 数据还在编程器缓存，尚未提交目标
            permit.submit(cb, cancel, |allow| client.commit_write(allow))?;
            offset += n;
            done += n;
            cb(FlowEvent::Progress(Stage::Write, done, total));
            // 块间取消（写入中途不取消）
            check_cancel(cancel)?;
        }
    }
    report.bytes_written = done;

    // --- VERIFY（读回比对，跳过 0xFFBB/BC/BD）---
    cb(FlowEvent::StageStart(Stage::Verify));
    report.bytes_verified = verify_image(client, image, total, &mut *cb, cancel)?;

    // --- 结束后再查一次 CR Trimming（写 0xFFBB 区后需再确认一致）---
    verify_trim(client, trim)?;

    // --- WRITE_SECURE（可选；安全位需 QUIT/断电才生效）---
    if opts.write_secure {
        cb(FlowEvent::StageStart(Stage::Secure));
        check_cancel(cancel)?;
        permit.submit(cb, cancel, |allow| client.secure_with_permission(allow))?;
        cb(FlowEvent::StageStart(Stage::Quit));
        client.quit()?;
        cb(FlowEvent::Log(tr(
            "Flash read protection set (0xFFFC=0x01). QUIT sent.",
            "已设置 Flash 读保护（0xFFFC=0x01），已发送 QUIT",
        ).into()));
    }

    // --- 收尾：复位 或 保持编程模式（会话保持，可连续执行下一步）---
    if opts.reset_after {
        cb(FlowEvent::StageStart(Stage::ResetRun));
        check_cancel(cancel)?;
        reset_run_graceful(client, &mut *cb)?;
    } else if opts.write_secure {
        cb(FlowEvent::Log(tr(
            "Read protection is active. The read/write session has ended without a reset.",
            "读保护已生效，读写会话已结束，未执行复位",
        ).into()));
    } else {
        cb(FlowEvent::Log(tr(
            "Staying in programming mode. Ready to program, verify or read again.",
            "保持编程模式：可直接连续执行烧录/校验/读取",
        ).into()));
    }

    cb(FlowEvent::StageStart(Stage::Quit)); // 完成标记
    report.elapsed_secs = t0.elapsed().as_secs_f32();
    Ok(report)
}

/// 仅擦除：同轮核对校准后保持读写模式。
pub fn erase_only<T: DapTransport>(
    client: &mut F2mcClient<T>,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<()> {
    cb(FlowEvent::StageStart(Stage::Ping));
    client.ping()?;
    erase_checked(client, cb, cancel, &mut FlowReport::default(), &mut WritePermit::default())?;
    cb(FlowEvent::StageStart(Stage::Quit));
    Ok(())
}

/// 破坏性恢复：单次整擦后，必须验证下一次冷启动仍能进入并读出同一组校准。
pub fn recover<T: DapTransport>(
    client: &mut F2mcClient<T>,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<()> {
    cb(FlowEvent::StageStart(Stage::Ping));
    client.ping()?;
    let trim = erase_checked(client, cb, cancel, &mut FlowReport::default(), &mut WritePermit::default())?;
    cb(FlowEvent::Log(tr(
        "Chip erase acknowledged. Power cycling to verify without another erase.",
        "整片擦除已应答，断电重进复验（不再擦除）",
    ).into()));
    cb(FlowEvent::StageStart(Stage::EnterPgm));
    EntryRetry::Disabled.enter(client, cb, cancel)?;
    cb(FlowEvent::StageStart(Stage::FlashInit));
    client.flash_init(FLASH_INIT_XX, FLASH_INIT_YY)?;
    verify_trim(client, trim)?;
    check_cancel(cancel)?;
    cb(FlowEvent::Log(tr(
        "Recovery verified: cold-start handshake, initialization and calibration readback passed.",
        "恢复复验通过：冷启动握手、初始化和校准读回正常",
    ).into()));
    cb(FlowEvent::StageStart(Stage::Quit));
    Ok(())
}

/// 仅校验（不擦除；镜像需与片上一致。结束后保持读写模式）
pub fn verify_only<T: DapTransport>(
    client: &mut F2mcClient<T>,
    image: &HexImage,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<()> {
    cb(FlowEvent::StageStart(Stage::Ping));
    client.ping()?;
    cb(FlowEvent::StageStart(Stage::EnterPgm));
    session_begin_rw(client, &mut *cb, cancel)?;

    cb(FlowEvent::StageStart(Stage::Verify));
    let total = image.total_bytes();
    verify_image(client, image, total, &mut *cb, cancel)?;
    cb(FlowEvent::Log(tr(
        "Staying in read/write mode. Ready for the next operation.",
        "保持读写模式：可连续执行下一步操作",
    ).into()));
    cb(FlowEvent::StageStart(Stage::Quit)); // 完成标记
    Ok(())
}

/// 按所选型号的实际地址表读取。所有分段共享一次会话和一个累计进度。
pub fn read_flash<T: DapTransport>(
    client: &mut F2mcClient<T>,
    chip: &ChipDef,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<Readout> {
    read_ranges(client, chip.flash_ranges(), cb, cancel)
}

/// 读取单段（供需要指定起点、长度的调用方使用）。
pub fn read_out<T: DapTransport>(
    client: &mut F2mcClient<T>,
    start: u16,
    len: usize,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    if len == 0 || len > 0x10000 - usize::from(start) {
        return Err(ProgError::BadParam(tr("Invalid read range", "读取范围无效").into()));
    }
    let start = u32::from(start);
    let range = start..=start + len as u32 - 1;
    let mut out = read_ranges(client, std::slice::from_ref(&range), cb, cancel)?;
    Ok(out.0.pop().unwrap().1)
}

fn read_ranges<T: DapTransport>(
    client: &mut F2mcClient<T>,
    ranges: &[std::ops::RangeInclusive<u32>],
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<Readout> {
    check_cancel(cancel)?;
    cb(FlowEvent::StageStart(Stage::Ping));
    client.ping()?;
    cb(FlowEvent::StageStart(Stage::EnterPgm));
    session_begin_rw(client, &mut *cb, cancel)?;

    cb(FlowEvent::StageStart(Stage::Read));
    let total = ranges.iter().map(|r| (r.end() - r.start() + 1) as usize).sum();
    let mut done = 0;
    let mut out = Readout(Vec::with_capacity(ranges.len()));
    for range in ranges {
        let start = *range.start();
        let len = (range.end() - start + 1) as usize;
        let mut data = Vec::with_capacity(len);
        while data.len() < len {
            check_cancel(cancel)?;
            let n = (len - data.len()).min(READ_BLOCK_MAX);
            let addr = (start + data.len() as u32) as u16;
            data.extend_from_slice(&client.read_block(addr, n)?);
            done += n;
            cb(FlowEvent::Progress(Stage::Read, done, total));
        }
        out.0.push((start, data));
    }
    check_cancel(cancel)?;
    cb(FlowEvent::Log(tr(
        "Staying in read/write mode. Ready for the next operation.",
        "保持读写模式：可连续执行下一步操作",
    ).into()));
    cb(FlowEvent::StageStart(Stage::Quit)); // 完成标记
    Ok(out)
}

/// 镜像读回比对（跳过 0xFFBB/BC/BD 三个 CR 校准字节），返回校验字节数
fn verify_image<T: DapTransport>(
    client: &mut F2mcClient<T>,
    image: &HexImage,
    total: usize,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<usize> {
    let mut vdone = 0usize;
    for (seg_addr, seg_data) in &image.segments {
        let mut offset = 0usize;
        while offset < seg_data.len() {
            let n = (seg_data.len() - offset).min(READ_BLOCK_MAX);
            let addr = (*seg_addr as usize + offset) as u16;
            let read = client.read_block(addr, n)?;
            for (i, (&want, &got)) in seg_data[offset..offset + n]
                .iter()
                .zip(read.iter())
                .enumerate()
            {
                let a = addr as u32 + i as u32;
                if VERIFY_SKIP.contains(&a) {
                    continue; // CR 校准字节必须跳过（回写未生效前读回值不可信）
                }
                if want != got {
                    return Err(ProgError::VerifyMismatch { address: a, expected: want, actual: got });
                }
            }
            offset += n;
            vdone += n;
            cb(FlowEvent::Progress(Stage::Verify, vdone, total));
            check_cancel(cancel)?;
        }
    }
    Ok(vdone)
}

/// 会话入口（校验/读取）：到达 RW_MODE（RW 直进；其余完整重进）
fn session_begin_rw<T: DapTransport>(
    client: &mut F2mcClient<T>,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
) -> Result<()> {
    let (state, last_err) = client.get_state()?;
    // last_err 是历史诊断，不是当前锁位。只复用无错误的 RW 会话。
    if state == 3 && last_err == 0 {
        cb(FlowEvent::Log(tr(
            "Reusing the active read/write session.",
            "编程器已在读写模式，直接执行",
        ).into()));
        return Ok(());
    }
    EntryRetry::Available.enter(client, cb, cancel)?;
    cb(FlowEvent::StageStart(Stage::FlashInit));
    client.flash_init(FLASH_INIT_XX, FLASH_INIT_YY)
}

/// 按 FFBB/BC/BD 顺序，读出本片 NVR 和对应寄存器。禁止以复位后寄存器
/// 代替擦前备份：NVR 擦空后，630H 复位仍可读出三个合法外观的 0x1F。
fn read_trim<T: DapTransport>(client: &mut F2mcClient<T>) -> Result<([u8; 3], [u8; 3])> {
    let flash = client.read_block(CR_NVR_ADDRS[0], 3)?;
    let lo = client.read_block(CR_RAM_ADDRS[1], 2)?;
    let hi = client.read_block(CR_RAM_ADDRS[0], 1)?;
    Ok(([flash[0], flash[1], flash[2]], [hi[0], lo[0], lo[1]]))
}

fn checked_trim<T: DapTransport>(client: &mut F2mcClient<T>) -> Result<[u8; 3]> {
    let (flash, regs) = read_trim(client)?;
    let mask = client.trim_mask;
    if flash == [0xff; 3] || regs == [0xff; 3]
        || flash.map(|v| v & mask) != regs.map(|v| v & mask)
    {
        return Err(ProgError::Transport(tr_format!(
            "CR calibration missing or inconsistent: NVR={flash:02X?}, registers={regs:02X?}. Stop and keep the target connected.",
            "CR 校准为空或不一致：NVR={flash:02X?} 寄存器={regs:02X?}，停止并保留现场"
        )));
    }
    Ok(flash)
}

fn verify_trim<T: DapTransport>(client: &mut F2mcClient<T>, expected: [u8; 3]) -> Result<()> {
    let got = checked_trim(client)?;
    if got.map(|v| v & client.trim_mask) != expected.map(|v| v & client.trim_mask) {
        return Err(ProgError::Transport(tr_format!(
            "CR calibration mismatch: expected {expected:02X?}, read {got:02X?}. Further writes blocked.",
            "CR 校准复验失败：预期={expected:02X?} 读回={got:02X?}，禁止继续擦写"
        )));
    }
    Ok(())
}

/// §7.11：解锁用的整片擦除已算一次；不允许再擦。未锁时先做只读备份，
/// 随后冷启动回到 62500，避免依赖 DA 退出后的状态或改用 500K 擦除。
fn erase_checked<T: DapTransport>(
    client: &mut F2mcClient<T>,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
    report: &mut FlowReport,
    permit: &mut WritePermit,
) -> Result<[u8; 3]> {
    cb(FlowEvent::StageStart(Stage::EnterPgm));
    let mut retry = EntryRetry::Available;
    let backup = match retry.enter(client, cb, cancel) {
        Ok(()) => {
            check_cancel(cancel)?;
            cb(FlowEvent::Log(tr(
                "Backing up CR calibration from this chip. Do not change the target.",
                "只读备份本片 CR 校准，请勿更换目标",
            ).into()));
            client.flash_init(FLASH_INIT_XX, FLASH_INIT_YY)?;
            let trim = checked_trim(client)?;
            cb(FlowEvent::Log(tr_format!(
                "Before erase: FFBB/BC/BD={trim:02X?}. Cold starting for erase.",
                "擦前 FFBB/BC/BD={trim:02X?}，冷启动进入擦除"
            )));
            retry.enter(client, cb, cancel)?;
            Some(trim)
        }
        Err(ProgError::SecurityLocked) => {
            cb(FlowEvent::Warn(tr(
                "Target locked; backup unavailable. After chip erase, calibration can only be checked for consistency.",
                "目标已锁，不能备份；整片擦除解锁后只能检查校准自洽性",
            ).into()));
            None
        }
        Err(e) => return Err(e),
    };
    // 未锁片已经二次冷启动；锁片在同一个位置接受保护。确认前不发 ERASE。
    check_cancel(cancel)?;
    if client.supports_power_status() {
        let power = client.get_power()?;
        cb(FlowEvent::Power(power));
        match power.grade {
            PowerGrade::Severe => permit.confirm(power.mv, cb, cancel)?,
            PowerGrade::Normal | PowerGrade::Drop | PowerGrade::Warning => {}
            _ => {
                client.set_power(false)?;
                return Err(ProgError::DeviceStatus(StatusCode::PowerFault));
            }
        }
    }
    cb(FlowEvent::StageStart(Stage::Erase));
    erase_with_recovery(client, 0, cb, cancel, permit)?;
    if backup.is_none() {
        report.unlocked = true;
        EntryRetry::Disabled.enter(client, cb, cancel)?;
    }
    cb(FlowEvent::StageStart(Stage::FlashInit));
    client.flash_init(FLASH_INIT_XX, FLASH_INIT_YY)?;
    cb(FlowEvent::StageStart(Stage::CrTrim));
    let trim = if let Some(saved) = backup {
        let (flash, regs) = read_trim(client)?;
        // 仅修复擦成 FF 的校准字节。不碰非空冲突，也不擦包含程序/向量的扇区。
        for i in 0..3 {
            let mismatch = |v: u8| (v ^ saved[i]) & client.trim_mask != 0;
            if mismatch(regs[i]) || (flash[i] != 0xff && mismatch(flash[i])) {
                return Err(ProgError::Transport(tr_format!(
                    "Calibration conflict after erase: backup={saved:02X?}, NVR={flash:02X?}, registers={regs:02X?}. Nothing overwritten.",
                    "擦后校准冲突：备份={saved:02X?} NVR={flash:02X?} 寄存器={regs:02X?}，未覆盖"
                )));
            }
        }
        for i in 0..3 {
            if flash[i] == 0xff && saved[i] != 0xff {
                cb(FlowEvent::Warn(tr_format!(
                    "Restoring 0x{:04X} from this chip’s pre-erase backup.",
                    "从本片擦前备份恢复 0x{:04X}",
                    CR_NVR_ADDRS[i]
                )));
                client.stage_write(CR_NVR_ADDRS[i], &[saved[i]])?;
                permit.submit(cb, cancel, |allow| client.commit_write(allow))?;
                report.cr_trim_fixed += 1;
            }
        }
        verify_trim(client, saved)?;
        saved
    } else {
        checked_trim(client)?
    };
    check_cancel(cancel)?;
    Ok(trim)
}

/// GET_STATE 与长命令共用同一串行队列，轮询不能查询正在执行的命令，
/// 反而可能把迟到的响应当成下一条命令的成功。超时后停止，不再提交命令。
fn erase_with_recovery<T: DapTransport>(
    client: &mut F2mcClient<T>,
    addr: u16,
    cb: &mut dyn FnMut(FlowEvent),
    cancel: &CancelToken,
    permit: &mut WritePermit,
) -> Result<()> {
    cb(FlowEvent::Warn(tr(
        "Chip erase will run only once. Cancellation is deferred. Do not disconnect power.",
        "物理擦除只能启动一次，期间取消将延后生效，请勿断电",
    ).into()));
    check_cancel(cancel)?;
    match permit.submit(cb, cancel, |allow| client.erase_with_permission(addr, allow)) {
        Err(ProgError::DeviceStatus(StatusCode::Timeout)) => Err(ProgError::Transport(
            tr(
                "Erase ACK timed out. Result unknown; not retried. Keep the connection and check RTT voltage and the DBG waveform.",
                "擦除 ACK 超时，结果未知，未重发。保留现场，检查 RTT 电压及 DBG 波形",
            ).into(),
        )),
        Err(ProgError::Timeout) => Err(ProgError::Transport(
            tr(
                "USB timeout waiting for erase. Result unknown; not retried. Reconnect only after the target is idle.",
                "USB 等待擦除响应超时，结果未知，未重发。确认目标不忙后重新连接",
            ).into(),
        )),
        other => other,
    }
}

/// 整个任务只有一次额外冷启动机会。擦前备份和正式进入共用，擦后复验禁用。
enum EntryRetry {
    Available,
    Disabled,
}

impl EntryRetry {
    fn enter<T: DapTransport>(
        &mut self,
        client: &mut F2mcClient<T>,
        cb: &mut dyn FnMut(FlowEvent),
        cancel: &CancelToken,
    ) -> Result<()> {
        self.attempt(cb, cancel, |retry| {
            // 放电超时和握手超时共用状态码。先确认没有残压/回灌，再冷启动。
            if retry {
                std::thread::sleep(Duration::from_millis(300)); // 给刚关断的输出留出放电时间
                if let Err(e) = check_cancel(cancel).and_then(|_| check_retry_power(client)).and_then(|_| check_cancel(cancel)) {
                    return (Err(e), Duration::ZERO);
                }
            }
            // 只统计这一条 ENTER_PGM 的耗时，不计前序操作或等待用户确认的时间。
            let start = Instant::now();
            let result = client.enter_pgm();
            (result, start.elapsed())
        })
    }

    fn attempt(
        &mut self,
        cb: &mut dyn FnMut(FlowEvent),
        cancel: &CancelToken,
        mut enter: impl FnMut(bool) -> (Result<()>, Duration),
    ) -> Result<()> {
        check_cancel(cancel)?;
        let (mut result, waited) = enter(false);
        // 只有固件明确回包，才能确认上一条命令已经结束。USB 超时不能发下一条。
        if matches!(self, Self::Available)
            && matches!(result, Err(ProgError::DeviceStatus(StatusCode::Timeout)))
            && waited >= Duration::from_secs(10)
        {
            check_cancel(cancel)?;
            *self = Self::Disabled;
            cb(FlowEvent::Warn(tr(
                "Programming mode entry timed out. Checking power before one cold start (no erase).",
                "进入编程模式超时，确认断电后自动重进一次（重试不擦除）",
            ).into()));
            check_cancel(cancel)?;
            result = enter(true).0;
        }
        entry_result(result, cb)
    }
}

fn check_retry_power<T: DapTransport>(client: &mut F2mcClient<T>) -> Result<()> {
    if !client.supports_power_status() {
        return Err(ProgError::Transport(tr(
            "Entry timed out. Cannot verify power-off on this firmware; not retrying.",
            "进入编程模式超时，旧固件无法确认断电状态，未自动重试。",
        ).into()));
    }
    let power = client.get_power()?;
    if power.grade != PowerGrade::Off {
        return Err(ProgError::Transport(tr_format!(
            "Power-off not confirmed ({power}). Check for backfeed. No retry.",
            "无法确认目标已断电（{power}），请检查倒灌。未自动重试。"
        )));
    }
    Ok(())
}

fn entry_result(result: Result<()>, cb: &mut dyn FnMut(FlowEvent)) -> Result<()> {
    match result {
        Err(ProgError::DeviceStatus(StatusCode::Timeout)) => Err(ProgError::Transport(
            tr(
                "Programming mode entry timed out. Remove external power and backfeed paths. Check discharge, DBG and the RTT handshake log.",
                "进入编程模式超时：断开目标外供电和回灌路径，检查放电、DBG 及 RTT 握手记录",
            ).into(),
        )),
        Err(ProgError::Timeout) => Err(ProgError::Transport(
            tr(
                "USB timeout entering programming mode. No further commands sent. Please reconnect.",
                "USB 等待进入编程模式超时，停止发送命令，请重新连接",
            ).into(),
        )),
        Err(e @ ProgError::DeviceStatus(StatusCode::PowerFault)) => {
            cb(FlowEvent::Warn(tr(
                "Check 5V_OUT after the switch, target VCC, load and ADC readings.",
                "检查开关后 5V_OUT、目标芯片 VCC、过载及 ADC 采样",
            ).into()));
            Err(e)
        }
        other => other,
    }
}

/// RESET_RUN 容错：新固件经电源开关模拟复位并上报能力（原生/模拟）；
/// 旧固件恒回 UNSUPPORTED——改走上位机 SET_POWER 断电→上电兜底。
fn reset_run_graceful<T: DapTransport>(
    client: &mut F2mcClient<T>,
    cb: &mut dyn FnMut(FlowEvent),
) -> Result<()> {
    match client.reset_run() {
        Ok(crate::proto::ResetMode::Native) => {
            cb(FlowEvent::Log(tr(
                "Target reset via the reset pin. Running the user program.",
                "已复位运行用户程序（原生复位引脚）",
            ).into()));
            Ok(())
        }
        Ok(crate::proto::ResetMode::Simulated) => {
            cb(FlowEvent::Log(
                tr(
                    "Target reset by power cycling (compatibility mode). Running the user program.",
                    "已复位运行用户程序（当前为兼容模式：断电+上电模拟复位）",
                ).into(),
            ));
            Ok(())
        }
        Err(ProgError::DeviceStatus(StatusCode::Unsupported)) => {
            // 旧固件无复位实现；F2MC-LINK v1.1 起有目标电源开关 → 自动断电 → 上电运行用户程序
            cb(FlowEvent::Log(
                tr(
                    "Older programmer firmware. Power cycling to run the user program.",
                    "编程器固件过旧，自动断电重启以运行用户程序",
                ).into(),
            ));
            client.set_power(false)?;
            std::thread::sleep(std::time::Duration::from_millis(300));
            match client.set_power(true) {
                Ok(()) => {
                    cb(FlowEvent::Log(tr(
                        "Power restored. Running the user program.",
                        "已自动上电，目标运行用户程序",
                    ).into()));
                    Ok(())
                }
                Err(e @ ProgError::DeviceStatus(StatusCode::PowerFault)) => {
                    cb(FlowEvent::Warn(
                        tr(
                            "Output switched off. Check target power, load, shorts and connections.",
                            "目标电源故障（过载/短路/未接目标，已自动关断），请人工检查供电",
                        ).into(),
                    ));
                    Err(e)
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}
