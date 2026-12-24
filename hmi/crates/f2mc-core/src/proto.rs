//! L1 命令集封装：vendor 命令的强类型客户端，含 BEGIN/DATA/COMMIT 分块流。
//!
//! 帧格式：请求 `[0x80][CMD][LEN_L][LEN_H][PAYLOAD≤56B]`，响应 `[0x80][STATUS][DATA]`。
//! 状态机：IDLE →（ENTER_PGM）→ SYNCED →（ERASE）→ ERASED →（FLASH_INIT）→ RW_MODE。
//! 协议全貌见 README.md「通信协议」章节。


use crate::error::{ProgError, Result};
use crate::i18n::{tr, tr_format};
use crate::transport::DapTransport;
use crate::vendor;

/// L1 命令 ID 表
pub mod cmd {
    pub const PING: u8 = 0x01;
    pub const SET_POWER: u8 = 0x02;
    pub const ENTER_PGM: u8 = 0x03;
    pub const ERASE: u8 = 0x04;
    pub const FLASH_INIT: u8 = 0x05;
    pub const WRITE_BEGIN: u8 = 0x06;
    pub const WRITE_DATA: u8 = 0x07;
    pub const WRITE_COMMIT: u8 = 0x08;
    pub const READ_BEGIN: u8 = 0x09;
    pub const READ_DATA: u8 = 0x0A;
    pub const CR_TRIM_WRITE: u8 = 0x0B;
    pub const QUIT: u8 = 0x0C;
    pub const RESET_RUN: u8 = 0x0D;
    pub const GET_STATE: u8 = 0x0E;
    pub const WRITE_SECURE: u8 = 0x0F;
    pub const SEND_BREAK: u8 = 0x10;
    pub const DISCONNECT: u8 = 0x11;
    pub const ABORT: u8 = 0x12;
    pub const SET_CHIP: u8 = 0x13;
    pub const GET_POWER: u8 = 0x14;

    pub(crate) fn name(id: u8) -> &'static str {
        match id {
            PING => "PING", SET_POWER => "SET_POWER", ENTER_PGM => "ENTER_PGM",
            ERASE => "ERASE", FLASH_INIT => "FLASH_INIT", WRITE_BEGIN => "WRITE_BEGIN",
            WRITE_DATA => "WRITE_DATA", WRITE_COMMIT => "WRITE_COMMIT", READ_BEGIN => "READ_BEGIN",
            READ_DATA => "READ_DATA", CR_TRIM_WRITE => "CR_TRIM_WRITE", QUIT => "QUIT",
            RESET_RUN => "RESET_RUN", GET_STATE => "GET_STATE", WRITE_SECURE => "WRITE_SECURE",
            SEND_BREAK => "SEND_BREAK", DISCONNECT => "DISCONNECT", ABORT => "ABORT",
            SET_CHIP => "SET_CHIP", GET_POWER => "GET_POWER", _ => "VENDOR",
        }
    }
}

/// 各命令的单条响应等待超时（上位机侧）
///
/// @note ERASE 上限 90 s：固件侧等待上限 60 s，上位机留余量；超时≠失败，需恢复流程。
pub mod timeout {
    use std::time::Duration;
    pub const PING: Duration = Duration::from_secs(1);
    /// SET_POWER：上电含 3 s 上升确认
    pub const SET_POWER: Duration = Duration::from_secs(5);
    /// 单轮放电≤10s + 上升稳定≤3s + 保持1.2s + 握手约5s + 时钟，最多3轮。
    pub const ENTER_PGM: Duration = Duration::from_secs(70);
    pub const ERASE: Duration = Duration::from_secs(90);
    pub const FLASH_INIT: Duration = Duration::from_secs(5);
    pub const WRITE_BEGIN: Duration = Duration::from_secs(1);
    pub const WRITE_DATA: Duration = Duration::from_secs(1);
    pub const WRITE_COMMIT: Duration = Duration::from_secs(5);
    pub const READ_BEGIN: Duration = Duration::from_secs(2);
    pub const READ_DATA: Duration = Duration::from_secs(1);
    pub const CR_TRIM_WRITE: Duration = Duration::from_secs(2);
    pub const QUIT: Duration = Duration::from_secs(2);
    /// RESET_RUN：新固件（0.2.0 修订）做真实的断电→放电→上电循环（最坏 ~13s）；
    /// 旧固件恒回 UNSUPPORTED（秒回，由上位机自行 set_power 兜底）
    pub const RESET_RUN: Duration = Duration::from_secs(15);
    pub const GET_POWER: Duration = Duration::from_secs(1);
    pub const GET_STATE: Duration = Duration::from_secs(1);
    pub const WRITE_SECURE: Duration = Duration::from_secs(2);
    pub const SEND_BREAK: Duration = Duration::from_secs(1);
    pub const DISCONNECT: Duration = Duration::from_secs(1);
    pub const ABORT: Duration = Duration::from_secs(1);
    pub const SET_CHIP: Duration = Duration::from_secs(1);
}

/// 单块写上限（WRITE_BEGIN/DATA/COMMIT 一个事务的总数据量）
pub const WRITE_BLOCK_MAX: usize = 512;
/// 单块读上限（READ_BEGIN/DATA 一个事务的总数据量）
pub const READ_BLOCK_MAX: usize = 1024;

/// 对应固件 GET_POWER；测量位置是开关后的 5V_OUT，不是目标 MCU 引脚。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PowerGrade {
    Off = 0,
    Normal = 1,
    Drop = 2,
    Warning = 3,
    Severe = 4,
    UnderVoltage = 5,
    OverVoltage = 6,
    AdcError = 7,
}

impl PowerGrade {
    pub(crate) fn from_mv(mv: u16) -> Self {
        match mv {
            0..=500 => Self::Off,
            501..=3499 => Self::UnderVoltage,
            3500..=3799 => Self::Severe,
            3800..=4199 => Self::Warning,
            4200..=4499 => Self::Drop,
            4500..=5500 => Self::Normal,
            u16::MAX => Self::AdcError,
            _ => Self::OverVoltage,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => tr("Off", "已断电"),
            Self::Normal => tr("Normal", "正常"),
            Self::Drop => tr("Slight voltage drop", "轻微压降"),
            Self::Warning => tr("Undervoltage warning", "欠压警告"),
            Self::Severe => tr("Severe undervoltage", "严重欠压"),
            Self::UnderVoltage => tr("Below cutoff", "低于保护下限"),
            Self::OverVoltage => tr("Overvoltage", "过压"),
            Self::AdcError => tr("ADC fault", "ADC 故障"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerStatus {
    pub grade: PowerGrade,
    pub mv: u16,
    pub erase_range: Option<(u16, u16)>,
}

impl std::fmt::Display for PowerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "5V_OUT: {}", self.grade.label())?;
        if self.grade != PowerGrade::AdcError {
            write!(f, " ({} mV)", self.mv)?;
        }
        if let Some((min, max)) = self.erase_range {
            write!(f, ", {} {min}–{max} mV", tr("last erase", "最近擦除"))?;
        }
        Ok(())
    }
}

/// 紧跟原负载，仅授权这一条命令，不为设备设置持久的低压模式。
pub(crate) const ALLOW_SEVERE: u8 = 0xa5;

/// 复位能力（RESET_RUN 响应 DATA[0]）：固件按自身硬件自动判定上报
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    /// 原生：复位引脚直接实现
    Native,
    /// 模拟：断电+上电实现（兼容模式）
    Simulated,
}

/// F2MC-8FX 编程器 L1 客户端（泛型于传输层）
pub struct F2mcClient<T: DapTransport> {
    t: T,
    pub(crate) trim_mask: u8,
    /// 固件版本（PING 后填充）
    pub fw_version: Option<[u8; 3]>,
}

impl<T: DapTransport> F2mcClient<T> {
    /// 以指定传输层构造客户端
    pub fn new(t: T) -> Self {
        Self { t, trim_mask: 0xff, fw_version: None }
    }

    /// 可变访问底层传输（检查通道状态和管理取消令牌）
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.t
    }

    /// PING(0x01)：连接握手。
    ///
    /// @returns 设备标识字符串（应为 "F2MC-LINK"），固件版本缓存到 `fw_version`
    pub fn ping(&mut self) -> Result<String> {
        // 响应固定 12 B："F2MC-LINK"(9B) + FW版本(3B)
        // 不能用尾零裁剪：版本号如 [1,0,0] 的尾零会被误裁导致版本解析失败
        self.fw_version = None;
        let data = vendor::transact(&mut self.t, cmd::PING, &[], Some(12), timeout::PING)?;
        if &data[..9] != b"F2MC-LINK" {
            return Err(ProgError::Transport(tr(
                "Unexpected PING response. Select an F2MC-LINK programmer.",
                "编程器标识不匹配，请选择 F2MC-LINK 通道。",
            ).into()));
        }
        self.fw_version = Some([data[9], data[10], data[11]]);
        let id = String::from_utf8_lossy(&data[..9]).into_owned();
        Ok(id)
    }

    /// 旧版不支持分级查询，不能把 HID 填充的零误认为有效测量。
    pub fn supports_power_status(&self) -> bool {
        self.fw_version.is_some_and(|version| version >= [0, 3, 0])
    }

    pub fn get_power(&mut self) -> Result<PowerStatus> {
        let data = vendor::transact(&mut self.t, cmd::GET_POWER, &[], Some(7), timeout::GET_POWER)?;
        let mv = u16::from_le_bytes([data[1], data[2]]);
        let min = u16::from_le_bytes([data[3], data[4]]);
        let max = u16::from_le_bytes([data[5], data[6]]);
        let grade = PowerGrade::from_mv(mv);
        if grade as u8 != data[0] || min > max || max > 6600 || (mv > 6600 && mv != u16::MAX) {
            return Err(ProgError::Transport(tr("Invalid GET_POWER voltage or grade", "GET_POWER 电压或分级无效").into()));
        }
        Ok(PowerStatus { mv, grade, erase_range: (max != 0).then_some((min, max)) })
    }

    /// SET_POWER(0x02)：目标供电开关（payload = [on]）
    pub fn set_power(&mut self, on: bool) -> Result<()> {
        vendor::transact(&mut self.t, cmd::SET_POWER, &[on as u8], Some(0), timeout::SET_POWER)?;
        Ok(())
    }

    /// ENTER_PGM(0x03)：任何状态均完整断电重进，失败不得复用旧会话。
    pub fn enter_pgm(&mut self) -> Result<()> {
        vendor::transact(&mut self.t, cmd::ENTER_PGM, &[], Some(0), timeout::ENTER_PGM)?;
        Ok(())
    }

    /// ERASE(0x04)：擦除（烧录流程只从 SYNCED 启动）。
    ///
    /// @param addr 0x0000 = 整片擦除（同时解除安全锁）；否则扇区擦除
    pub fn erase(&mut self, addr: u16) -> Result<()> {
        self.erase_with_permission(addr, false)
    }

    pub(crate) fn erase_with_permission(&mut self, addr: u16, allow: bool) -> Result<()> {
        let [hi, lo] = addr.to_be_bytes();
        let bytes = [hi, lo, ALLOW_SEVERE];
        let payload = &bytes[..2 + usize::from(allow)];
        vendor::transact(&mut self.t, cmd::ERASE, payload, Some(0), timeout::ERASE)?;
        Ok(())
    }

    /// FLASH_INIT(0x05)：初始化目标 Flash 接口并切高速时钟（SYNCED/ERASED 可用），
    /// 成功后进入 RW_MODE。xx/yy 为时钟配置参数（见 new8fx::FLASH_INIT_XX/YY）。
    /// DA 由固件内嵌表按 SET_CHIP 下发的型号匹配（docs/DA 结构解析.md）。
    pub fn flash_init(&mut self, xx: u8, yy: u8) -> Result<()> {
        vendor::transact(&mut self.t, cmd::FLASH_INIT, &[xx, yy], Some(0), timeout::FLASH_INIT)?;
        Ok(())
    }

    /// SET_CHIP(0x13)：下发型号名（如 "MB95F698K"），固件按系列匹配内嵌 DA。
    /// 每次操作前调用一次即可（固件在 DISCONNECT 前保持匹配结果）。
    pub fn set_chip(&mut self, chip_name: &str) -> Result<()> {
        let name = chip_name.to_ascii_uppercase();
        if matches!(name.strip_prefix("MB95F").and_then(|s| s.get(..2)),
                    Some("31" | "35" | "37" | "20" | "21" | "22")) {
            return Err(ProgError::BadParam(tr_format!(
                "{name} cannot use this fixed 5 V serial interface without a 10 V RSTX supply",
                "{name} 不适用本板固定 5V、无 10V RSTX 的串行编程接口"
            )));
        }
        vendor::transact(
            &mut self.t,
            cmd::SET_CHIP,
            name.as_bytes(),
            Some(0),
            timeout::SET_CHIP,
        )?;
        // 630H 硬件手册 §27.3：高三位未定义，寄存器读出恒零。
        self.trim_mask = if name.starts_with("MB95F63") { 0x1f } else { 0xff };
        Ok(())
    }

    /// 大块写（≤512B，仅 RW_MODE）：WRITE_BEGIN → WRITE_DATA×N（每包 ≤56B）→ WRITE_COMMIT
    ///
    /// @param addr 目标起始地址
    /// @param data 数据（1..=512 字节）
    pub fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()> {
        self.stage_write(addr, data)?;
        self.commit_write(false)
    }

    pub(crate) fn stage_write(&mut self, addr: u16, data: &[u8]) -> Result<()> {
        if data.is_empty() || data.len() > WRITE_BLOCK_MAX {
            return Err(ProgError::BadParam(tr_format!(
                "Write length {} is outside 1..={WRITE_BLOCK_MAX}",
                "写入长度 {} 不在 1..={WRITE_BLOCK_MAX} 范围内",
                data.len()
            )));
        }
        let mut begin = Vec::with_capacity(4);
        begin.extend_from_slice(&addr.to_be_bytes());
        begin.extend_from_slice(&(data.len() as u16).to_be_bytes());
        vendor::transact(&mut self.t, cmd::WRITE_BEGIN, &begin, Some(0), timeout::WRITE_BEGIN)?;

        for chunk in data.chunks(vendor::MAX_PAYLOAD) {
            vendor::transact(&mut self.t, cmd::WRITE_DATA, chunk, Some(0), timeout::WRITE_DATA)?;
        }

        Ok(())
    }

    pub(crate) fn commit_write(&mut self, allow: bool) -> Result<()> {
        let payload: &[u8] = if allow { &[ALLOW_SEVERE] } else { &[] };
        vendor::transact(&mut self.t, cmd::WRITE_COMMIT, payload, Some(0), timeout::WRITE_COMMIT)?;
        Ok(())
    }

    /// 大块读（≤1024B，仅 RW_MODE）：READ_BEGIN → READ_DATA×N（固件在 BEGIN 时已完成 L2 读）
    ///
    /// @param addr 目标起始地址
    /// @param len 读取长度（1..=1024）
    /// @returns 读回的数据（len 字节）
    pub fn read_block(&mut self, addr: u16, len: usize) -> Result<Vec<u8>> {
        if len == 0 || len > READ_BLOCK_MAX {
            return Err(ProgError::BadParam(tr_format!(
                "Read length {len} is outside 1..={READ_BLOCK_MAX}",
                "读取长度 {len} 不在 1..={READ_BLOCK_MAX} 范围内"
            )));
        }
        let mut begin = Vec::with_capacity(4);
        begin.extend_from_slice(&addr.to_be_bytes());
        begin.extend_from_slice(&(len as u16).to_be_bytes());
        vendor::transact(&mut self.t, cmd::READ_BEGIN, &begin, Some(0), timeout::READ_BEGIN)?;

        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let want = (len - out.len()).min(vendor::MAX_PAYLOAD);
            let chunk = vendor::transact(&mut self.t, cmd::READ_DATA, &[], Some(want), timeout::READ_DATA)?;
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// ⚠ 保留的协议命令：真机 DA 不实现 Spec 7.9 的 0x55 命令，固件恒回 ACK_ERROR。
    /// CR 校准回写请改用普通写路径 write_block(0xFFBB, ..)。
    pub fn cr_trim_write(&mut self, addr: u16, data: u8) -> Result<()> {
        let payload = [addr.to_be_bytes()[0], addr.to_be_bytes()[1], data];
        vendor::transact(&mut self.t, cmd::CR_TRIM_WRITE, &payload, Some(0), timeout::CR_TRIM_WRITE)?;
        Ok(())
    }

    /// QUIT(0x0C)：退出读写模式回 SYNCED（仅 RW_MODE 可用）。
    ///
    /// @warning QUIT 后握手失效（目标退回 bootloader 世界），下次擦除/读写前必须
    /// 复位状态机并重新 ENTER_PGM。
    pub fn quit(&mut self) -> Result<()> {
        vendor::transact(&mut self.t, cmd::QUIT, &[], Some(0), timeout::QUIT)?;
        Ok(())
    }

    /// RESET_RUN(0x0D)：复位目标运行用户程序。
    ///
    /// @note 新固件（0.2.0 修订）经电源开关做真实的断电→主动放电→上电循环，
    /// 响应 DATA[0] 上报复位能力（ResetMode）；旧固件恒回 UNSUPPORTED 并把
    /// 状态机复位到 IDLE——该错误码属预期，调用侧应容错（见 flow::reset_run_graceful）。
    pub fn reset_run(&mut self) -> Result<ResetMode> {
        let r = vendor::transact(&mut self.t, cmd::RESET_RUN, &[], Some(1), timeout::RESET_RUN)?;
        Ok(match r.first().copied().unwrap_or(0x01) {
            0x00 => ResetMode::Native,
            _ => ResetMode::Simulated,
        })
    }

    /// GET_STATE(0x0E)：查询状态机。
    ///
    /// @returns (state, last_err)：state 0=IDLE 1=SYNCED 2=ERASED 3=RW_MODE；
    /// last_err 为最近一次非零状态码（如 0x02 安全锁）。
    /// @warning GET_STATE 无法区分「刚握手」与「QUIT 后」的 SYNCED，重进流程一律
    /// 按握手失效处理（见 flow::erase_checked）。
    pub fn get_state(&mut self) -> Result<(u8, u8)> {
        let data = vendor::transact(&mut self.t, cmd::GET_STATE, &[], Some(2), timeout::GET_STATE)?;
        Ok((data[0], data[1]))
    }

    /// WRITE_SECURE(0x0F)：写 0xFFFC 安全位（仅 RW_MODE），QUIT/断电复位后生效。
    pub fn write_secure(&mut self) -> Result<()> {
        self.secure_with_permission(false)
    }

    pub(crate) fn secure_with_permission(&mut self, allow: bool) -> Result<()> {
        let payload: &[u8] = if allow { &[ALLOW_SEVERE] } else { &[] };
        vendor::transact(&mut self.t, cmd::WRITE_SECURE, payload, Some(0), timeout::WRITE_SECURE)?;
        Ok(())
    }

    /// SEND_BREAK(0x10)：向目标发送 BREAK 信号（辅助握手）
    pub fn send_break(&mut self) -> Result<()> {
        vendor::transact(&mut self.t, cmd::SEND_BREAK, &[], Some(0), timeout::SEND_BREAK)?;
        Ok(())
    }

    /// DISCONNECT(0x11)：上位机断开通知——固件熄 LED、状态机复位 IDLE，
    /// 目标侧状态不变。关闭设备前应发送；发送失败不阻塞断开流程。
    pub fn disconnect(&mut self) -> Result<()> {
        vendor::transact(&mut self.t, cmd::DISCONNECT, &[], Some(0), timeout::DISCONNECT)?;
        Ok(())
    }

    /// ABORT(0x12)：强制中止固件当前长操作。
    /// 带外生效（固件 USB ISR 立即置中止标志），原命令将以 ABORTED(0x0B) 应答。
    /// 幂等：无操作在执行时发送无害。⚠ 中止 ENTER_PGM 后目标可能处于半初始化态。
    /// 注：常规取消由传输层在等待期间自动发 ABORT（DapTransport::set_cancel），
    /// 本方法供显式调用。
    pub fn abort(&mut self) -> Result<()> {
        vendor::transact(&mut self.t, cmd::ABORT, &[], Some(0), timeout::ABORT)?;
        Ok(())
    }
}
