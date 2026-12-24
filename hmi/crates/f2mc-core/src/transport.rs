//! 传输层：枚举 CMSIS-DAP 编程器（v2 Bulk 优先 → v1 HID 回退），DAP 包收发，
//! 取消令牌 → 带外 ABORT(0x12) 注入，超时后迟到响应吸收。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::error::{ProgError, Result};
use crate::i18n::tr;

/// 取消令牌（与 flow::CancelToken 同型）
pub type CancelFlag = Arc<AtomicBool>;

/// ABORT 帧（0x12）：带外强制中止当前长操作
const ABORT_FRAME: [u8; 4] = [0x80, 0x12, 0x00, 0x00];
/// 读等待 tick：检查取消令牌的间隔
const CANCEL_TICK: Duration = Duration::from_millis(100);

// 擦除启动后不可打断或断电，须等同轮校准检查完成。短命令在流程检查点取消。
fn interruptible(req: &[u8]) -> bool {
    use crate::proto::cmd;
    matches!(req, [0x80, cmd::ENTER_PGM | cmd::RESET_RUN | cmd::SET_POWER, ..])
}

// 固件给原命令和带外 ABORT 各回一包；部分设备只送达其中一包。两包都
// 不能留给下一条命令，也不能把 ABORT 本身的 OK 当作 ENTER_PGM 成功。
fn finish_abort(t: &mut dyn DapTransport) -> Result<Vec<u8>> {
    let _ = t.drain(Duration::from_millis(300))?;
    Err(ProgError::Cancelled)
}

/// DAP 传输抽象：发送一个请求包（首字节为命令 ID），返回响应包
pub trait DapTransport: Send {
    /// 发送一个 DAP 请求包并等待响应。
    ///
    /// @param request 完整请求包（首字节为命令 ID）
    /// @param timeout 响应等待超时
    /// @returns 响应包
    fn dap_transfer(&mut self, request: &[u8], timeout: Duration) -> Result<Vec<u8>>;
    /// 人类可读的通道描述（日志/UI 显示）
    fn describe(&self) -> String;

    /// 本次传输已失步，不能再向同一会话发送命令或收取迟到应答。
    fn requires_reconnect(&self) -> bool { false }

    /// 设置取消令牌：可中止命令在读等待期间每 100ms 检查，置位时发送 ABORT(0x12)
    /// 强制中止固件侧长操作，原命令将以 ABORTED(0x0B) 应答。
    fn set_cancel(&mut self, flag: CancelFlag) {
        let _ = flag;
    }

    /// 吸收超时后迟到的响应（超时后不得立即发新命令，先把迟到响应读掉）。
    /// `Ok(Some)` = 读到迟到包；`Ok(None)` = 无数据。
    fn drain(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        let _ = timeout;
        Ok(None)
    }
}

impl<T: DapTransport + ?Sized> DapTransport for Box<T> {
    fn dap_transfer(&mut self, request: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        (**self).dap_transfer(request, timeout)
    }
    fn describe(&self) -> String {
        (**self).describe()
    }
    fn requires_reconnect(&self) -> bool {
        (**self).requires_reconnect()
    }
    fn set_cancel(&mut self, flag: CancelFlag) {
        (**self).set_cancel(flag)
    }
    fn drain(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        (**self).drain(timeout)
    }
}

/// CMSIS-DAP 通道类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    /// CMSIS-DAP v2（Bulk / WinUSB）——优先
    V2Bulk,
    /// CMSIS-DAP v1（HID）——Win7 保底回退
    V1Hid,
}

impl ChannelKind {
    /// 通道类型显示名
    pub fn label(&self) -> &'static str {
        match self {
            ChannelKind::V2Bulk => "CMSIS-DAP v2 (Bulk)",
            ChannelKind::V1Hid => "CMSIS-DAP v1 (HID)",
        }
    }
}

/// 枚举到的编程器通道
#[derive(Debug, Clone)]
pub struct DapChannelInfo {
    /// 通道类型（v2 Bulk / v1 HID）
    pub kind: ChannelKind,
    /// USB VID / PID
    pub vid: u16,
    pub pid: u16,
    /// USB 序列号
    pub serial: Option<String>,
    /// USB 产品名
    pub product: String,
    /// v1: hidapi path；v2: 设备 id + 接口号
    pub path: String,
    /// USB 接口号（v2 claim 用）
    pub interface: u8,
}

impl std::fmt::Display for DapChannelInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} | {} | {:04X}:{:04X}",
            self.kind.label(),
            self.serial.as_deref().unwrap_or_else(|| tr("(no serial)", "（无序列号）")),
            self.vid,
            self.pid
        )
    }
}

/// 枚举所有 CMSIS-DAP 通道，v2 在前（调用侧可自动预选 v2）。
/// 同一编程器同时暴露 v1/v2 两接口：检测到 v2 时抑制同设备（VID:PID+序列号）的 v1。
///
/// @returns 通道列表（可能为空），v2 Bulk 在前、v1 HID 在后
pub fn enumerate() -> Vec<DapChannelInfo> {
    combine_channels(enumerate_v2(), enumerate_v1(), false)
}

/// GUI 手动选择通道时保留同一台设备的 HID 接口。不能在任务中跨接口重试。
pub fn enumerate_interfaces() -> Vec<DapChannelInfo> {
    combine_channels(enumerate_v2(), enumerate_v1(), true)
}

fn combine_channels(mut v2: Vec<DapChannelInfo>, mut v1: Vec<DapChannelInfo>, show_both: bool) -> Vec<DapChannelInfo> {
    v1.retain(|a| show_both || {
        !v2.iter().any(|b| {
            a.vid == b.vid
                && a.pid == b.pid
                && match (&a.serial, &b.serial) {
                    (Some(x), Some(y)) => x == y,
                    _ => true, // 无序列号时按 VID:PID 视为同一设备
                }
        })
    });
    v2.extend(v1);
    v2
}

// ---------------------------------------------------------------- v2 (Bulk)

fn enumerate_v2() -> Vec<DapChannelInfo> {
    let mut out = Vec::new();
    let devices = match nusb::list_devices() {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("nusb list_devices failed: {e}");
            return out;
        }
    };
    for dev in devices {
        for iface in dev.interfaces() {
            let is_dap = iface.interface_string().map(|s| s.contains("CMSIS-DAP")).unwrap_or(false)
                || dev
                    .product_string()
                    .map(|s| s.contains("CMSIS-DAP"))
                    .unwrap_or(false);
            // v2 Bulk 接口通常是 vendor class(0xFF)
            if is_dap && iface.class() == 0xFF {
                out.push(DapChannelInfo {
                    kind: ChannelKind::V2Bulk,
                    vid: dev.vendor_id(),
                    pid: dev.product_id(),
                    serial: dev.serial_number().map(|s| s.to_string()),
                    product: dev.product_string().unwrap_or("(unknown)").to_string(),
                    // nusb DeviceId 无 Display，用 bus:address 定位
                    path: format!("{}:{}", dev.bus_number(), dev.device_address()),
                    interface: iface.interface_number(),
                });
                break; // 每设备只取第一个 DAP bulk 接口
            }
        }
    }
    out
}

// ---------------------------------------------------------------- v1 (HID)

fn enumerate_v1() -> Vec<DapChannelInfo> {
    let mut out = Vec::new();
    let api = match hidapi::HidApi::new() {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!("hidapi init failed: {e}");
            return out;
        }
    };
    for dev in api.device_list() {
        let name_match = dev
            .product_string()
            .map(|s| s.contains("CMSIS-DAP"))
            .unwrap_or(false)
            || dev
                .manufacturer_string()
                .map(|s| s.contains("CMSIS-DAP"))
                .unwrap_or(false);
        if name_match {
            out.push(DapChannelInfo {
                kind: ChannelKind::V1Hid,
                vid: dev.vendor_id(),
                pid: dev.product_id(),
                serial: dev.serial_number().map(|s| s.to_string()),
                product: dev.product_string().unwrap_or("(unknown)").to_string(),
                path: dev.path().to_string_lossy().into_owned(),
                interface: dev.interface_number() as u8,
            });
        }
    }
    out
}

// ---------------------------------------------------------------- open

/// 按通道信息打开传输层
///
/// @param info 枚举得到的通道
/// @returns 已打开的传输层（trait object）
pub fn open(info: &DapChannelInfo) -> Result<Box<dyn DapTransport>> {
    match info.kind {
        ChannelKind::V1Hid => Ok(Box::new(HidTransport::open(&info.path)?)),
        ChannelKind::V2Bulk => BulkTransport::open(info).map(|t| Box::new(t) as Box<dyn DapTransport>),
    }
}

// ---------------------------------------------------------------- v1 实现

/// CMSIS-DAP v1 HID：主机侧 65B（ReportID=0x00 + 64B 包，零填充），设备侧 64B 包
pub struct HidTransport {
    dev: hidapi::HidDevice,
    desc: String,
    cancel: Option<CancelFlag>,
    /// 本次传输是否已发过 ABORT（幂等：一次传输内只发一次）
    aborted: bool,
}

impl HidTransport {
    /// 按 hidapi path 打开 v1 HID 通道
    pub fn open(path: &str) -> Result<Self> {
        let api = hidapi::HidApi::new()
            .map_err(|e| ProgError::Transport(format!("hidapi init: {e}")))?;
        let cpath = std::ffi::CString::new(path)
            .map_err(|e| ProgError::Transport(format!("bad path: {e}")))?;
        let dev = api
            .open_path(&cpath)
            .map_err(|e| ProgError::Transport(format!("open hid: {e}")))?;
        Ok(Self { dev, desc: format!("HID {path}"), cancel: None, aborted: false })
    }

    fn write_frame(&mut self, request: &[u8]) -> Result<()> {
        let mut buf = [0u8; 65];
        buf[1..1 + request.len()].copy_from_slice(request);
        tracing::trace!(target: "dap", "TX {}", hex(request));
        self.dev
            .write(&buf)
            .map_err(|e| ProgError::Transport(format!("hid write: {e}")))?;
        Ok(())
    }
}

impl DapTransport for HidTransport {
    fn dap_transfer(&mut self, request: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        if request.len() > 64 {
            return Err(ProgError::BadParam(format!(
                "DAP v1 packet {} > 64 bytes",
                request.len()
            )));
        }
        self.aborted = false;
        self.write_frame(request)?;

        // 读到非空包或超时；每 100ms tick 检查取消令牌 → 发 ABORT
        let deadline = Instant::now() + timeout;
        let mut resp = [0u8; 64];
        loop {
            // 取消：立即发 ABORT 强制中止固件长操作（原命令将以 ABORTED 应答）
            if interruptible(request) && !self.aborted && self.cancel.as_ref().is_some_and(|f| f.load(Ordering::Relaxed)) {
                self.aborted = true;
                tracing::debug!(target: "dap", "cancel: send ABORT(0x12)");
                self.write_frame(&ABORT_FRAME)?;
            }
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err(ProgError::Timeout);
            }
            let tick = remain.min(CANCEL_TICK);
            let n = self
                .dev
                .read_timeout(&mut resp, tick.as_millis() as i32)
                .map_err(|e| ProgError::Transport(format!("hid read: {e}")))?;
            if n == 0 {
                continue; // 该 tick 无数据，继续等到 deadline
            }
            tracing::trace!(target: "dap", "RX {}", hex(&resp[..n]));
            if self.aborted { return finish_abort(self); }
            return Ok(resp[..n].to_vec());
        }
    }

    fn describe(&self) -> String {
        self.desc.clone()
    }

    fn set_cancel(&mut self, flag: CancelFlag) {
        self.cancel = Some(flag);
    }

    fn drain(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        let mut resp = [0u8; 64];
        let n = self
            .dev
            .read_timeout(&mut resp, timeout.as_millis() as i32)
            .map_err(|e| ProgError::Transport(format!("hid drain: {e}")))?;
        if n == 0 {
            Ok(None)
        } else {
            Ok(Some(resp[..n].to_vec()))
        }
    }
}

// ---------------------------------------------------------------- v2 实现

/// CMSIS-DAP v2 Bulk 传输（nusb）。FS 包 ≤64B。
use nusb::transfer::{Completion, EndpointType, Queue, RequestBuffer, TransferError};

/// 只恢复 IN 接收，绝不重发 OUT。Windows 也会把一般 I/O 故障报告为 STALL，
/// 只有未收到任何数据、没有取消且队列为空时才允许清除一次 halt。
#[derive(Default)]
struct BulkReply {
    cleared: bool,
}

impl BulkReply {
    fn accept(
        &mut self,
        completion: Completion<Vec<u8>>,
        can_clear: bool,
        clear: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<Option<Vec<u8>>> {
        match completion.status {
            Ok(()) => Ok(Some(completion.data)),
            Err(TransferError::Stall) if can_clear && !self.cleared && completion.data.is_empty() => {
                self.cleared = true;
                clear().map_err(|e| ProgError::Transport(format!("Bulk IN STALL, clear_halt: {e}")))?;
                Ok(None)
            }
            Err(e) => Err(ProgError::Transport(format!("Bulk IN: {e}"))),
        }
    }
}

/// CMSIS-DAP v2 Bulk 通道：异步端点队列 + 同步超时包装
pub struct BulkTransport {
    out_q: Queue<Vec<u8>>,
    desynced: bool,
    in_q: Queue<RequestBuffer>,
    desc: String,
    cancel: Option<CancelFlag>,
    aborted: bool,
}

impl BulkTransport {
    /// 打开 v2 Bulk 通道：定位设备 → claim 接口 → 找 bulk IN/OUT 端点
    ///
    /// @param info 枚举得到的 v2 通道（path 为 bus:address）
    pub fn open(info: &DapChannelInfo) -> Result<Self> {
        let dev_info = nusb::list_devices()
            .map_err(|e| ProgError::Transport(format!("nusb list: {e}")))?
            .find(|d| d.vendor_id() == info.vid && d.product_id() == info.pid
                && d.serial_number() == info.serial.as_deref()
                && format!("{}:{}", d.bus_number(), d.device_address()) == info.path)
            .ok_or_else(|| ProgError::Transport(tr("device gone", "设备已断开").into()))?;
        let dev = dev_info
            .open()
            .map_err(|e| ProgError::Transport(format!("nusb open: {e}")))?;
        let iface = dev
            .claim_interface(info.interface)
            .map_err(|e| ProgError::Transport(format!("claim interface: {e}")))?;

        // 找 bulk 端点（descriptors() 直接产出 InterfaceAltSetting）
        let (mut out_addr, mut in_addr) = (None, None);
        for alt in iface.descriptors() {
            for e in alt.endpoints() {
                if e.transfer_type() == EndpointType::Bulk {
                    if e.address() & 0x80 == 0 {
                        out_addr = Some(e.address());
                    } else {
                        in_addr = Some(e.address());
                    }
                }
            }
        }
        let out_addr = out_addr.ok_or_else(|| ProgError::Transport(tr("no bulk OUT ep", "找不到 Bulk OUT 端点").into()))?;
        let in_addr = in_addr.ok_or_else(|| ProgError::Transport(tr("no bulk IN ep", "找不到 Bulk IN 端点").into()))?;

        Ok(Self {
            out_q: iface.bulk_out_queue(out_addr),
            desynced: false,
            in_q: iface.bulk_in_queue(in_addr),
            desc: format!("Bulk {} if{}", info.path, info.interface),
            cancel: None,
            aborted: false,
        })
    }
}

impl DapTransport for BulkTransport {
    fn dap_transfer(&mut self, request: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        if self.desynced {
            return Err(ProgError::Transport(tr("USB out of sync. Reconnect.", "USB 通信失步，请重新连接。").into()));
        }
        self.aborted = false;
        let cancel = self.cancel.clone();
        let response = futures_lite::future::block_on(async {
            tracing::trace!(target: "dap", "TX {}", hex(request));
            self.out_q.submit(request.to_vec());
            with_timeout(timeout, self.out_q.next_complete())
                .await?
                .into_result()
                .map_err(|e| ProgError::Transport(format!("bulk out: {e}")))?;

            let mut reply = BulkReply::default();
            self.in_q.submit(RequestBuffer::new(64));
            let deadline = Instant::now() + timeout;
            loop {
                // 取消：带外发 ABORT(0x12)，原命令将以 ABORTED 应答
                if interruptible(request) && !self.aborted && cancel.as_ref().is_some_and(|f| f.load(Ordering::Relaxed)) {
                    self.aborted = true;
                    tracing::debug!(target: "dap", "cancel: send ABORT(0x12)");
                    self.out_q.submit(ABORT_FRAME.to_vec());
                    with_timeout(Duration::from_secs(1), self.out_q.next_complete())
                        .await?
                        .into_result()
                        .map_err(|e| ProgError::Transport(format!("bulk ABORT: {e}")))?;
                }
                let remain = deadline.saturating_duration_since(Instant::now());
                if remain.is_zero() {
                    return Err(ProgError::Timeout);
                }
                // 100ms tick 轮询（next_complete 取消安全，丢弃不影响挂起的传输）
                match with_timeout(remain.min(CANCEL_TICK), self.in_q.next_complete()).await {
                    Ok(c) => {
                        let can_clear = !self.aborted && self.in_q.pending() == 0
                            && !cancel.as_ref().is_some_and(|f| f.load(Ordering::Relaxed));
                        if let Some(buf) = reply.accept(c, can_clear, || self.in_q.clear_halt())? {
                            tracing::trace!(target: "dap", "RX {}", hex(&buf));
                            return Ok(buf);
                        }
                        // 继续等待同一个请求的回复，沿用原 deadline，不延长物理擦除等待期。
                        let id = request.get(1).copied().unwrap_or_default();
                        tracing::debug!(target: "dap", "{} (0x{id:02X}) Bulk IN STALL: {}",
                            crate::proto::cmd::name(id),
                            tr("halt cleared; waiting for original response", "已清除端点停滞，仅等待原应答"));
                        if Instant::now() >= deadline { return Err(ProgError::Timeout); }
                        self.in_q.submit(RequestBuffer::new(64));
                    }
                    Err(ProgError::Timeout) => continue,
                    Err(e) => return Err(e),
                }
            }
        });
        if response.is_err() {
            // next_complete 超时并不取消底层传输。不得让下一条命令消费旧的完成事件。
            self.desynced = true;
            self.out_q.cancel_all();
            self.in_q.cancel_all();
            let _ = futures_lite::future::block_on(with_timeout(Duration::from_secs(1), async {
                while self.out_q.pending() > 0 { let _ = self.out_q.next_complete().await; }
                while self.in_q.pending() > 0 { let _ = self.in_q.next_complete().await; }
            }));
            return response;
        }
        if self.aborted { return finish_abort(self); }
        response
    }

    fn describe(&self) -> String {
        self.desc.clone()
    }

    fn set_cancel(&mut self, flag: CancelFlag) {
        self.cancel = Some(flag);
    }

    fn requires_reconnect(&self) -> bool {
        self.desynced
    }

    fn drain(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        if self.desynced {
            return Err(ProgError::Transport(tr("Reconnect the programmer.", "请重新连接编程器。").into()));
        }
        let r = futures_lite::future::block_on(with_timeout(timeout, async {
            // 超时只丢弃等待 Future，并未取消此前提交的 IN 请求。
            if self.in_q.pending() == 0 {
                self.in_q.submit(RequestBuffer::new(64));
            }
            let c = self.in_q.next_complete().await;
            c.into_result()
                .map_err(|e| ProgError::Transport(format!("bulk drain: {e}")))
        }));
        match r {
            Ok(Ok(buf)) => Ok(Some(buf)),
            Ok(Err(e)) => Err(e),
            Err(ProgError::Timeout) => {
                // nusb 的 cancel_all 仍须取回 completion，否则下次命令读到 Cancelled。
                self.in_q.cancel_all();
                futures_lite::future::block_on(with_timeout(Duration::from_secs(1), async {
                    while self.in_q.pending() != 0 {
                        let _ = self.in_q.next_complete().await;
                    }
                }))?;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

/// 简单超时包装（不引入 tokio）
async fn with_timeout<F: std::future::Future>(dur: Duration, fut: F) -> Result<F::Output> {
    futures_lite::future::or(
        async { Ok(fut.await) },
        async {
            async_io::Timer::after(dur).await;
            Err(ProgError::Timeout)
        },
    )
    .await
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}
