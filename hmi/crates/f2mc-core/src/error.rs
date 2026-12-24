//! 错误类型：L1 设备状态码与上位机统一错误枚举。

use thiserror::Error;

use crate::i18n::tr;

/// L1 响应 STATUS 字节（响应帧 `[0x80][STATUS][DATA...]` 的第 2 字节）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusCode {
    /// 0x00：成功
    Ok,
    /// 0x01：目标侧操作超时（如握手/擦除等待）
    Timeout,
    /// 0x02：目标已加安全锁
    SecurityLocked,
    /// 0x03：L2 串行通讯 ACK 错误
    AckError,
    /// 0x04：目标检查失败
    TargetChkError,
    /// 0x05：参数非法
    BadParam,
    /// 0x06：UART 帧错误
    UartError,
    /// 0x07：当前状态下不允许该命令
    StateError,
    /// 0x08：L2 帧 CRC 错误
    FrameCrcError,
    /// 0x09：固件忙
    Busy,
    /// 0x0A：命令不支持
    Unsupported,
    /// 0x0B：操作被 ABORT(0x12) 中止
    Aborted,
    /// 0x0C：目标电源故障（过载/短路/未接目标，固件已自动关断）
    PowerFault,
    /// 0x0D：本条擦写尚未下发目标，需严重欠压确认。
    LowVoltage,
    /// 未定义状态码
    Unknown(u8),
}

impl StatusCode {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => tr("Success", "成功"),
            Self::Timeout => tr("Target response timed out", "目标应答超时"),
            Self::SecurityLocked => tr("Target is security-locked", "目标已加安全锁"),
            Self::AckError => tr("Unexpected target ACK", "目标 ACK 异常"),
            Self::TargetChkError => tr("Target checksum error", "目标校验和错误"),
            Self::BadParam => tr("Invalid command parameters", "命令参数无效"),
            Self::UartError => tr("UART communication error", "UART 通信错误"),
            Self::StateError => tr("Command not valid in this state", "当前状态不允许此命令"),
            Self::FrameCrcError => tr("Frame CRC error", "帧 CRC 错误"),
            Self::Busy => tr("Programmer busy", "编程器忙"),
            Self::Unsupported => tr("Unsupported command", "不支持该命令"),
            Self::Aborted => tr("Operation aborted", "操作已中止"),
            Self::PowerFault => tr("Target power fault; output switched off", "目标供电异常，输出已关闭"),
            Self::LowVoltage => tr("Severe undervoltage", "严重欠压"),
            Self::Unknown(_) => tr("Unknown device status", "未知设备状态"),
        }
    }

    /// STATUS 字节 → 枚举（未定义值落入 `Unknown`）
    pub fn from_u8(v: u8) -> Self {
        match v {
            0x00 => Self::Ok,
            0x01 => Self::Timeout,
            0x02 => Self::SecurityLocked,
            0x03 => Self::AckError,
            0x04 => Self::TargetChkError,
            0x05 => Self::BadParam,
            0x06 => Self::UartError,
            0x07 => Self::StateError,
            0x08 => Self::FrameCrcError,
            0x09 => Self::Busy,
            0x0A => Self::Unsupported,
            0x0B => Self::Aborted,
            0x0C => Self::PowerFault,
            0x0D => Self::LowVoltage,
            other => Self::Unknown(other),
        }
    }
}

/// 上位机统一错误类型
#[derive(Debug, Error)]
pub enum ProgError {
    /// 设备返回非零状态码
    #[error("{label} ({0:?})", label = .0.label())]
    DeviceStatus(StatusCode),

    #[error("{label} ({0} mV)", label = tr(
        "Severe undervoltage: erase/write command not sent; confirm in the GUI",
        "严重欠压，本条擦写未执行，需在上位机明确确认"
    ))]
    LowVoltage(u16),

    /// 目标已加安全锁（需整片擦除解锁）
    #[error("{}", tr("Target is security-locked", "目标已加安全锁"))]
    SecurityLocked,

    /// 传输层错误（USB/帧格式）
    #[error("{label}: {0}", label = tr("Communication error", "通信错误"))]
    Transport(String),

    /// 命令等待响应超时（固件可能仍在执行——超时后不得立即发新命令，
    /// 必须先吸收迟到响应，见 vendor::drain_late）
    #[error("{}", tr("Command response timed out", "命令应答超时"))]
    Timeout,

    /// 烧录文件解析/清洗错误
    #[error("{label}: {0}", label = tr("Firmware file error", "烧录文件错误"))]
    HexFile(String),

    /// 目标内容可读取，但与镜像不匹配；这不是传输层错误
    #[error("{label} 0x{address:04X}: {want} 0x{expected:02X}, {got} 0x{actual:02X}",
        label = tr("Verification failed at", "校验失败，地址"),
        want = tr("expected", "预期"), got = tr("read", "读回"))]
    VerifyMismatch { address: u32, expected: u8, actual: u8 },

    /// 调用参数非法
    #[error("{label}: {0}", label = tr("Invalid parameter", "参数无效"))]
    BadParam(String),

    /// 用户取消（含 ABORTED(0x0B) 映射）
    #[error("{}", tr("Cancelled", "已取消"))]
    Cancelled,

    /// IO 错误
    #[error("{label}: {0}", label = tr("I/O error", "输入输出错误"))]
    Io(#[from] std::io::Error),
}

/// 核心库统一结果类型
pub type Result<T> = std::result::Result<T, ProgError>;
