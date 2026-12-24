//! 烧录文件解析与清洗：Intel HEX / Motorola S-record 自动嗅探、越界过滤、
//! NVR/安全位剔除、连续区间合并。
//!
//! 支持格式（按内容嗅探，不看扩展名）：
//! - Intel HEX（.hex / .ihx / .ehx）—— `:` 起始，含扩展地址记录
//! - Motorola S-record（.mhx / .s19 / .mot）—— `S` 起始（S1/S2/S3 数据记录）
//!   依据：references/fgm-monitor/EmlCmnB_896.mhx、8FX-MCU-master 各样例

use crate::chipdef::{ChipDef, FLASH_HIGH, FLASH_LOW};
use crate::error::{ProgError, Result};
use crate::i18n::{tr, tr_format};
use crate::new8fx::{NVR_HIGH, NVR_LOW, SECURE_ADDR};

/// 文件格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HexFormat {
    /// Intel HEX（`:` 起始）
    IntelHex,
    /// Motorola S-record（`S` 起始）
    SRecord,
}

impl HexFormat {
    /// 格式显示名
    pub fn label(&self) -> &'static str {
        match self {
            HexFormat::IntelHex => "Intel HEX",
            HexFormat::SRecord => "Motorola S-record",
        }
    }
}

/// 清洗后的烧录镜像：若干连续区间（升序、已合并、无空洞填充）
#[derive(Debug, Clone)]
pub struct HexImage {
    /// (起始地址, 数据)，按起始地址升序，互不重叠
    pub segments: Vec<(u32, Vec<u8>)>,
    /// 解析/清洗过程产生的警告
    pub warnings: Vec<String>,
    /// 嗅探到的文件格式
    pub format: HexFormat,
}

impl HexImage {
    /// 镜像总字节数（各区间之和）
    pub fn total_bytes(&self) -> usize {
        self.segments.iter().map(|(_, d)| d.len()).sum()
    }
}

/// 解析烧录文件（Intel HEX / S-record 自动嗅探）并清洗：
/// - 越界 `< 0x1000`：硬错误
/// - NVR 区 `0xFFBB~0xFFBF`：剔除并告警（保护 CR 校准值）
/// - `0xFFFC` 安全位：剔除并告警（由"写入安全位"选项单独处理）
/// - 超出所选型号 Flash 映射范围：剔除并告警
///
/// @param text 文件全文
/// @param chip 目标型号（决定 Flash 映射范围）
/// @returns 清洗后的烧录镜像
pub fn parse(text: &str, chip: &ChipDef) -> Result<HexImage> {
    let format = sniff_format(text)?;
    let sparse = match format {
        HexFormat::IntelHex => parse_intel_hex(text)?,
        HexFormat::SRecord => parse_srecord(text)?,
    };
    wash(sparse, chip, format)
}

/// 内容嗅探：首个非空行 `:` → Intel HEX；`S` → S-record
fn sniff_format(text: &str) -> Result<HexFormat> {
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        return match l.chars().next() {
            Some(':') => Ok(HexFormat::IntelHex),
            Some('S') | Some('s') => Ok(HexFormat::SRecord),
            _ => Err(ProgError::HexFile(tr_format!(
                "Unrecognized file format (line: {:.20})",
                "无法识别文件格式（首行：{:.20}）",
                l
            ))),
        };
    }
    Err(ProgError::HexFile(tr("empty file", "文件为空").into()))
}

fn parse_intel_hex(text: &str) -> Result<Vec<(u32, u8)>> {
    let reader = ihex::Reader::new(text);
    let mut sparse = Vec::new();
    let mut base = 0u32;
    for record in reader {
        let record = record.map_err(|e| {
            ProgError::HexFile(tr_format!("Intel HEX parse error: {e}", "Intel HEX 解析失败：{e}"))
        })?;
        match record {
            ihex::Record::ExtendedSegmentAddress(segment) => base = u32::from(segment) << 4,
            ihex::Record::ExtendedLinearAddress(upper) => base = u32::from(upper) << 16,
            ihex::Record::Data { offset, value } => {
                append_record(&mut sparse, base + u32::from(offset), &value)?;
            }
            _ => {}
        }
    }
    if sparse.is_empty() {
        return Err(ProgError::HexFile(tr("no data records", "缺少数据记录").into()));
    }
    Ok(sparse)
}

// L2 只有 16 位地址。不能先截断高位再清洗，否则可能擦除后把数据写入另一地址。
fn append_record(out: &mut Vec<(u32, u8)>, addr: u32, bytes: &[u8]) -> Result<()> {
    if u64::from(addr) + bytes.len() as u64 > u64::from(FLASH_HIGH) + 1 {
        return Err(ProgError::HexFile(tr_format!(
            "Record at 0x{addr:X} exceeds the 16-bit target address space.",
            "起始地址为 0x{addr:X} 的记录超出目标 16 位地址空间。"
        )));
    }
    out.extend(bytes.iter().enumerate().map(|(i, b)| (addr + i as u32, *b)));
    Ok(())
}

/// Motorola S-record：S1(16bit)/S2(24bit)/S3(32bit) 数据记录；
/// S0=头 S5=计数 S7/S8/S9=结束（忽略）
fn parse_srecord(text: &str) -> Result<Vec<(u32, u8)>> {
    let mut sparse = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let row = lineno + 1;
        let error = |message: &str| {
            ProgError::HexFile(tr_format!("S-record line {row}: {message}", "S-record 第 {row} 行：{message}"))
        };
        if !l.starts_with(['S', 's']) || !l.is_ascii() || l.len() > 514 {
            return Err(error(tr("invalid record", "记录格式错误")));
        }
        let bytes = (2..l.len())
            .step_by(2)
            .map(|i| {
                u8::from_str_radix(l.get(i..i + 2).unwrap_or(""), 16)
                    .map_err(|_| error(tr("bad hex", "十六进制数据无效")))
            })
            .collect::<Result<Vec<u8>>>()?;
        if bytes.len() < 2 {
            return Err(error(tr("too short", "记录过短")));
        }
        // 校验和：count+addr+data+checksum 之和低 8 位 = 0xFF
        if bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b)) != 0xFF {
            return Err(error(tr("checksum error", "校验和错误")));
        }
        let count = bytes[0] as usize;
        if count + 1 != bytes.len() {
            return Err(error(tr("bad count", "字节数不符")));
        }
        let ty = l.as_bytes()[1];
        let addr_len = match ty {
            b'0' => continue,             // 头记录
            b'1' => 2,
            b'2' => 3,
            b'3' => 4,
            b'5' | b'7' | b'8' | b'9' => continue, // 计数/结束
            _ => {
                return Err(error(&tr_format!("Unknown record S{}", "未知记录 S{}", ty as char)))
            }
        };
        if count <= addr_len {
            return Err(error(tr("incomplete address or checksum", "地址或校验和不完整")));
        }
        let mut addr = 0u32;
        for b in &bytes[1..1 + addr_len] {
            addr = (addr << 8) | *b as u32;
        }
        append_record(&mut sparse, addr, &bytes[1 + addr_len..count])?;
    }
    if sparse.is_empty() {
        return Err(ProgError::HexFile(tr("no S-record data", "缺少 S-record 数据记录").into()));
    }
    Ok(sparse)
}

/// 清洗：过滤 + 合并连续区间（空洞不填充）
fn wash(mut sparse: Vec<(u32, u8)>, chip: &ChipDef, format: HexFormat) -> Result<HexImage> {
    sparse.sort_unstable();

    let mut warnings = Vec::new();
    let mut nvr_dropped = 0usize;
    let mut secure_dropped = 0usize;
    let mut below_low = false;
    let mut out_of_range = 0usize;

    sparse.retain(|&(addr, _)| {
        if addr < FLASH_LOW {
            below_low = true; // 越界即硬错误（retain 后统一报错）
            return false;
        }
        if (NVR_LOW..=NVR_HIGH).contains(&addr) {
            nvr_dropped += 1;
            return false;
        }
        if addr == SECURE_ADDR {
            secure_dropped += 1;
            return false;
        }
        if !chip.is_valid_addr(addr) {
            out_of_range += 1;
            return false;
        }
        true
    });
    if below_low {
        return Err(ProgError::HexFile(tr_format!(
            "Out-of-range data below 0x{FLASH_LOW:04X}",
            "存在低于 0x{FLASH_LOW:04X} 的越界数据"
        )));
    }
    if nvr_dropped > 0 {
        warnings.push(tr_format!(
            "Skipped {nvr_dropped} bytes in NVR (0xFFBB–0xFFBF) to preserve CR calibration.",
            "剔除 NVR 区 0xFFBB~0xFFBF 共 {nvr_dropped} 字节（保护 CR 校准值）"
        ));
    }
    if secure_dropped > 0 {
        warnings.push(tr(
            "Skipped 0xFFFC. Use the Flash read protection option to write this address.",
            "跳过 0xFFFC（由“启用 Flash 读保护”选项处理）",
        ).into());
    }
    if out_of_range > 0 {
        warnings.push(tr_format!(
            "Skipped {out_of_range} bytes outside the {} Flash map ({}). Check the selected chip.",
            "剔除超出 {} Flash 映射（{}）共 {out_of_range} 字节，请确认型号选择",
            chip.name,
            chip.ranges_desc()
        ));
    }
    if sparse.is_empty() {
        return Err(ProgError::HexFile(
            tr(
                "No data left to program after filtering NVR, the security bit and out-of-range addresses.",
                "剔除 NVR、安全位和越界数据后，没有可烧录的数据",
            ).into(),
        ));
    }

    sparse.dedup();
    if let Some(pair) = sparse.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        let addr = pair[0].0;
        return Err(ProgError::HexFile(tr_format!(
            "Conflicting data at 0x{addr:04X}.", "地址 0x{addr:04X} 存在冲突数据。"
        )));
    }
    let mut segments: Vec<(u32, Vec<u8>)> = Vec::new();
    for (addr, byte) in sparse {
        match segments.last_mut() {
            Some((start, data)) if addr == *start + data.len() as u32 => data.push(byte),
            _ => segments.push((addr, vec![byte])),
        }
    }

    Ok(HexImage { segments, warnings, format })
}
