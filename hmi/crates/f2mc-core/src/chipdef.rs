//! F2MC-8FX 型号库。896.csv 第 40 列列出全部代码区（RC），第 3 列只有最高一段。
//! 例如 MB95F636H 的低段从 0x1000 开始，MB95F262H 从 0xB000 开始，MB95F202H 无低段。

use std::ops::RangeInclusive;
use std::sync::OnceLock;

pub const FLASH_LOW: u32 = 0x1000;
pub const FLASH_HIGH: u32 = 0xFFFF;

/// F2MC-8FX 器件定义（Flash 布局 + 器件属性）
#[derive(Debug, Clone)]
pub struct ChipDef {
    /// 型号名，如 "MB95F636H"
    pub name: String,
    /// 按物理地址升序、不重叠，含首尾地址。
    ranges: Vec<RangeInclusive<u32>>,
    /// 最高一段的起始地址
    pub upper_low: u32,
    /// Flash 总容量，不含地址空洞
    pub flash_bytes: u32,
    /// 非 MB95F 前缀（FRAM/掩膜器件，New8FX 串行编程不适用，仅列出提示）
    pub fram: bool,
}

impl ChipDef {
    /// 型号库也包含非 Flash 器件及需要其他电压的系列，不能只凭有地址表就上电。
    pub fn interface_error(&self) -> Option<&'static str> {
        use crate::i18n::tr;
        if self.fram {
            Some(tr("FRAM/mask devices do not support New8FX serial programming",
                    "FRAM/掩膜器件不支持 New8FX 串行烧录"))
        } else {
            match self.name.get(5..7) {
                Some("31" | "35" | "37") => Some(tr(
                    "This series cannot use the fixed 5 V output", "该系列不适用本板固定 5 V 输出")),
                Some("20" | "21" | "22") => Some(tr(
                    "This series requires a 10 V RSTX supply", "该系列需要本板不具备的 10 V RSTX 电源")),
                _ => None,
            }
        }
    }

    pub fn flash_ranges(&self) -> &[RangeInclusive<u32>] {
        &self.ranges
    }

    pub fn is_valid_addr(&self, addr: u32) -> bool {
        self.ranges.iter().any(|range| range.contains(&addr))
    }

    pub fn ranges_desc(&self) -> String {
        self.ranges.iter()
            .map(|r| format!("0x{:04X}~0x{:04X}", r.start(), r.end()))
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

static CHIPS: OnceLock<Vec<ChipDef>> = OnceLock::new();

/// 全部 FMC8FX 型号（按名称排序）
pub fn chips() -> &'static [ChipDef] {
    CHIPS.get_or_init(load_chips)
}

fn load_chips() -> Vec<ChipDef> {
    let csv = include_str!("../data/896.csv");
    let mut out = Vec::new();
    for line in csv.lines() {
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 3 || cols[1] != "FMC8FX" || cols[0].is_empty() {
            continue;
        }
        let name = cols[0].to_string();
        let Some(ranges) = cols.get(39).and_then(|s| parse_ranges(s)) else {
            continue; // 缺失或错误的地址表不能退回猜测的默认区间
        };
        let upper_low = *ranges.last().unwrap().start();
        let flash_bytes = ranges.iter().map(|r| r.end() - r.start() + 1).sum();
        let fram = !name.starts_with("MB95F");
        out.push(ChipDef { name, ranges, upper_low, flash_bytes, fram });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 例如 `2:0xb000:0xbfff:RC:0xf000:0xffff:RC`。
fn parse_ranges(s: &str) -> Option<Vec<RangeInclusive<u32>>> {
    let addr = |v: &str| u32::from_str_radix(v.strip_prefix("0x")?, 16).ok();
    let mut fields = s.split(':');
    let count = fields.next()?.parse::<usize>().ok()?;
    let mut ranges = Vec::new();
    let mut next = FLASH_LOW;
    for _ in 0..count {
        let start = addr(fields.next()?)?;
        let end = addr(fields.next()?)?;
        if fields.next()? != "RC" || start < next || end < start || end > FLASH_HIGH {
            return None;
        }
        ranges.push(start..=end);
        next = end + 1;
    }
    (next == FLASH_HIGH + 1 && fields.next().is_none()).then_some(ranges)
}

/// 关键词过滤（大小写不敏感，子串匹配）
pub fn search(keyword: &str) -> Vec<&'static ChipDef> {
    let kw = keyword.trim().to_uppercase();
    chips()
        .iter()
        .filter(|c| kw.is_empty() || c.name.to_uppercase().contains(&kw))
        .collect()
}

/// 按名称精确查找型号
///
/// @param name 型号名，如 "MB95F636H"
pub fn by_name(name: &str) -> Option<&'static ChipDef> {
    chips().iter().find(|c| c.name == name)
}

/// 默认型号（MB95F636H；找不到时回退到包含 "F636" 的型号，再回退首项）
pub fn default_chip() -> &'static ChipDef {
    by_name("MB95F636H")
        .or_else(|| chips().iter().find(|c| c.name.contains("F636")))
        .unwrap_or(&chips()[0])
}
