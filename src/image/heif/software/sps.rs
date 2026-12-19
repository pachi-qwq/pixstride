//! 对照容器与 HEVC 序列参数集。只接受单时间层、无裁边的 12 位 4:2:0。
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(u32::from(bit))
    }

    // 无符号 Exp-Golomb。限制前导零，拒绝位移溢出和过长的字段。
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 30 {
                return None;
            }
        }
        let mut value = 1;
        for _ in 0..zeros {
            value = value * 2 + self.bit()?;
        }
        Some(value - 1)
    }
}

/// RBSP 已由 rust_h265 去除防竞争字节。解码器分配图片前要同时核实宽和高，
/// 仅比较总像素数无法发现等面积的伪造尺寸。
pub(super) fn matches(rbsp: &[u8], w: usize, h: usize) -> bool {
    // 首字节含 VPS 编号、最大子层编号和嵌套标志。单层的 profile_tier_level 占 96 位。
    if rbsp.first().is_none_or(|b| b & 0x0e != 0) {
        return false;
    }
    let mut bits = Bits {
        data: rbsp,
        pos: 8 + 96,
    };
    matches!(bits.ue(), Some(0..=15))
        && bits.ue() == Some(1)
        && bits.ue() == Some(w as u32)
        && bits.ue() == Some(h as u32)
        && bits.bit() == Some(0)
        && bits.ue() == Some(4)
        && bits.ue() == Some(4)
}

// rust_h265 0.4.1 不报告填灰的 CTB。只接受不分块、不做波前并行的
// 单一熵编码流，避免把缺失后续子流的首个切片当作完整图片。
pub(super) fn single_stream(pps: &[u8]) -> bool {
    fn flags(rbsp: &[u8]) -> Option<(u32, u32)> {
        let mut bits = Bits { data: rbsp, pos: 0 };
        bits.ue()?; // PPS 编号
        bits.ue()?; // SPS 编号
        bits.pos += 7; // 到两组默认参考索引之前
        bits.ue()?;
        bits.ue()?;
        bits.ue()?; // 带符号的初始 QP 偏移与 ue 码长相同
        bits.pos += 2;
        if bits.bit()? != 0 {
            bits.ue()?; // diff_cu_qp_delta_depth
        }
        bits.ue()?;
        bits.ue()?;
        bits.pos += 4; // 跳过色差偏移标志、加权预测和无损变换标志
        Some((bits.bit()?, bits.bit()?))
    }
    flags(pps) == Some((0, 0))
}
