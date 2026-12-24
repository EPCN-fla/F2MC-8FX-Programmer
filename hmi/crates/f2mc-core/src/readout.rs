//! 读取结果以物理地址分段保存。仅完整 BIN 按地址顺序拼接各段，不填充段间空洞。
use crate::chipdef::FLASH_HIGH;
use crate::i18n::tr;
use crate::new8fx::{NVR_HIGH, NVR_LOW, SECURE_ADDR};
use std::fmt::Write;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadMode {
    Full,
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadFormat {
    IntelHex,
    SRecord,
    Binary,
}

#[derive(Debug)]
pub struct Readout(pub(crate) Vec<(u32, Vec<u8>)>);

impl Readout {
    pub fn segments(&self) -> &[(u32, Vec<u8>)] {
        &self.0
    }

    pub fn total_bytes(&self) -> usize {
        self.0.iter().map(|(_, bytes)| bytes.len()).sum()
    }

    /// 先在内存中完成转换。精简后无数据时不产生仅含结束记录的不可用文件。
    pub fn encode(&self, mode: ReadMode, format: ReadFormat) -> io::Result<Vec<u8>> {
        if format == ReadFormat::Binary {
            if mode == ReadMode::Compact {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    tr(
                        "Compact images need addresses. Choose HEX or MHX.",
                        "精简镜像需要保留地址，请选择 HEX 或 MHX。",
                    ),
                ));
            }
            return Ok(self
                .0
                .iter()
                .flat_map(|(_, data)| data.iter().copied())
                .collect());
        }
        let full = 0..=FLASH_HIGH;
        let allowed: &[_] = match mode {
            ReadMode::Full => std::slice::from_ref(&full),
            ReadMode::Compact => &[
                0..=NVR_LOW - 1,
                NVR_HIGH + 1..=SECURE_ADDR - 1,
                SECURE_ADDR + 1..=FLASH_HIGH,
            ],
        };
        let srec = format == ReadFormat::SRecord;
        let mut text = String::new();
        if srec {
            text.push_str("S0030000FC\n");
        }
        let mut wrote_data = false;
        for (base, bytes) in &self.0 {
            // 先切分特殊地址，再按实际地址生成记录，避免删除字节导致后续向量移位。
            for range in allowed {
                let start = (*base).max(*range.start());
                let end = (base + bytes.len() as u32).min(range.end() + 1);
                if start >= end {
                    continue;
                }
                let data = &bytes[(start - base) as usize..(end - base) as usize];
                for (i, chunk) in data.chunks(16).enumerate() {
                    if mode == ReadMode::Compact && chunk.iter().all(|&b| b == 0xff) {
                        continue;
                    }
                    let addr = (start + i as u32 * 16) as u16;
                    write_record(&mut text, addr, chunk, srec);
                    wrote_data = true;
                }
            }
        }
        if !wrote_data {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                tr(
                    "No program data to export. Choose Full to save the entire Flash.",
                    "精简后无程序数据，未保存文件。请选择完整模式备份 Flash。",
                ),
            ));
        }
        text.push_str(if srec {
            "S9030000FC\n"
        } else {
            ":00000001FF\n"
        });
        Ok(text.into_bytes())
    }
}

fn write_record(text: &mut String, addr: u16, data: &[u8], srec: bool) {
    let count = data.len() as u8 + if srec { 3 } else { 0 };
    if srec {
        write!(text, "S1{count:02X}{addr:04X}").unwrap();
    } else {
        write!(text, ":{count:02X}{addr:04X}00").unwrap();
    }
    let [hi, lo] = addr.to_be_bytes();
    let mut sum = count.wrapping_add(hi).wrapping_add(lo);
    for byte in data {
        write!(text, "{byte:02X}").unwrap();
        sum = sum.wrapping_add(*byte);
    }
    let checksum = if srec { !sum } else { sum.wrapping_neg() };
    writeln!(text, "{checksum:02X}").unwrap();
}
