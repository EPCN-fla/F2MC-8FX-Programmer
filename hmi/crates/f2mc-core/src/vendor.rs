//! L1 vendor 命令收发：组帧、响应解析、重试与迟到响应吸收。
//!
//! 请求: `[0x80] [CMD] [LEN_L] [LEN_H] [PAYLOAD(≤56B)]`
//! 响应: `[0x80] [STATUS] [DATA...]`

use std::time::Duration;

use crate::error::{ProgError, Result, StatusCode};
use crate::transport::DapTransport;
use crate::i18n::tr;
use crate::proto::cmd;

/// CMSIS-DAP vendor 命令首字节（DAP_Transfer vendor ID 起点）
pub const ID_DAP_VENDOR0: u8 = 0x80;
/// 单包应用层载荷上限（v1/v2 两通道取最小余量）
pub const MAX_PAYLOAD: usize = 56;

/// 发送一条 vendor 命令，返回 STATUS 之后的 DATA。
///
/// @param t 传输层
/// @param cmd L1 命令 ID
/// @param payload 应用层载荷（≤56B）
/// @param expect_len 调用方按命令语义期望的 DATA 长度（如 READ_DATA 按剩余量）；
/// `None` 时按尾部 0x00 裁剪（仅用于 PING 这类字符串响应）。
/// @param timeout 单条命令响应等待超时
/// @returns 响应 DATA 段
/// 只有 PING、GET_STATE 可在传输错误时重试一次。响应丢失并不说明设备
/// 没执行；ERASE、写入和推进读取游标等命令都不能自动重放。
pub fn transact<T: DapTransport + ?Sized>(
    t: &mut T,
    cmd: u8,
    payload: &[u8],
    expect_len: Option<usize>,
    timeout: Duration,
) -> Result<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD {
        return Err(ProgError::BadParam(format!(
            "vendor payload {} > {} bytes",
            payload.len(),
            MAX_PAYLOAD
        )));
    }

    let mut req = Vec::with_capacity(4 + payload.len());
    req.push(ID_DAP_VENDOR0);
    req.push(cmd);
    req.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    req.extend_from_slice(payload);

    let mut retried = false;
    loop {
        let result = try_once(t, &req, expect_len, timeout);
        if matches!(result, Err(ProgError::Timeout | ProgError::Transport(_))) {
            // 传输层已经取消并封锁的队列不能再次 drain，更不能重新提交命令。
            if t.requires_reconnect() || !drain_late(t, cmd) { return result; }
            if !retried && matches!(cmd, cmd::PING | cmd::GET_STATE)
                && matches!(result, Err(ProgError::Transport(_)))
            {
                tracing::debug!(cmd, "retrying read-only query");
                retried = true;
                continue;
            }
        }
        return result;
    }
}

/// 吸收超时/错误后可能迟到的响应，防止错位成下一命令的响应
fn drain_late<T: DapTransport + ?Sized>(t: &mut T, cmd: u8) -> bool {
    for _ in 0..3 {
        match t.drain(Duration::from_millis(300)) {
            Ok(Some(bytes)) => {
                tracing::debug!(cmd, "drained late response ({} B)", bytes.len());
            }
            Ok(None) => return true,
            Err(e) => {
                tracing::warn!(cmd, "drain failed: {e}");
                return false;
            }
        }
    }
    false // 连续三包后仍不知队列是否清空，不再发请求
}

fn try_once<T: DapTransport + ?Sized>(
    t: &mut T,
    req: &[u8],
    expect_len: Option<usize>,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let resp = t.dap_transfer(req, timeout).map_err(|err| match err {
        ProgError::Transport(reason) => {
            let id = req[1];
            let name = cmd::name(id);
            let warning = if matches!(id, cmd::ERASE | cmd::WRITE_COMMIT | cmd::WRITE_SECURE | cmd::CR_TRIM_WRITE) {
                tr("Result unknown; not replayed. ", "擦写结果未知，未重发。")
            } else { "" };
            ProgError::Transport(format!("{name} (0x{id:02X}): {warning}{reason}"))
        }
        other => other,
    })?;

    if resp.len() < 2 {
        return Err(ProgError::Transport(format!(
            "short response ({} bytes)",
            resp.len()
        )));
    }
    if resp[0] != ID_DAP_VENDOR0 {
        return Err(ProgError::Transport(format!(
            "bad response id 0x{:02X} (expect 0x80)",
            resp[0]
        )));
    }

    let status = StatusCode::from_u8(resp[1]);
    match status {
        StatusCode::Ok => {}
        StatusCode::SecurityLocked => return Err(ProgError::SecurityLocked),
        // 原命令被 ABORT(0x12) 中止：映射为用户取消
        StatusCode::Aborted => return Err(ProgError::Cancelled),
        // 唯一允许确认后提交的拒绝：必须有合法的严重欠压读数，不能猜测短包含义。
        StatusCode::LowVoltage => {
            if let [_, _, lo, hi, ..] = resp.as_slice() {
                let mv = u16::from_le_bytes([*lo, *hi]);
                if crate::proto::PowerGrade::from_mv(mv) == crate::proto::PowerGrade::Severe {
                    return Err(ProgError::LowVoltage(mv));
                }
            }
            return Err(ProgError::Transport(tr(
                "Missing or invalid severe undervoltage reading",
                "严重欠压响应缺失或电压无效",
            ).into()));
        }
        other => return Err(ProgError::DeviceStatus(other)),
    }

    let mut data = resp[2..].to_vec();
    match expect_len {
        Some(n) => {
            if data.len() < n {
                return Err(ProgError::Transport(format!(
                    "response data {} < expected {n}",
                    data.len()
                )));
            }
            data.truncate(n);
        }
        None => {
            // 无长度语义（PING）：裁剪尾部填充 0x00
            while data.last() == Some(&0) {
                data.pop();
            }
        }
    }
    Ok(data)
}
