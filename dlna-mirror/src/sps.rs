//! Reescreve o SPS do H.264 para incluir `timing_info` na VUI (taxa de quadros).
//!
//! O OpenH264 não escreve a taxa de quadros no SPS. Sem ela, demuxers como o
//! da TV Samsung (e o ffmpeg) deduzem "90000 fps" a partir do relógio do TS —
//! acima do limite da TV, que então responde "formato não suportado".

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // em bits
    end: usize, // posição do stop bit (exclusivo)
}

impl<'a> BitReader<'a> {
    fn bit(&mut self) -> Option<u32> {
        if self.pos >= self.end {
            return None;
        }
        let b = (self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(b as u32)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
}

#[derive(Default)]
struct BitWriter {
    out: Vec<u8>,
    nbits: usize,
}

impl BitWriter {
    fn bit(&mut self, b: u32) {
        if self.nbits % 8 == 0 {
            self.out.push(0);
        }
        if b & 1 == 1 {
            let last = self.out.len() - 1;
            self.out[last] |= 1 << (7 - self.nbits % 8);
        }
        self.nbits += 1;
    }

    fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.bit((v >> i) & 1);
        }
    }

    /// Copia bits de `r` desde `from` até a posição atual de `r`.
    fn copy(&mut self, data: &[u8], from: usize, to: usize) {
        for p in from..to {
            self.bit(((data[p / 8] >> (7 - p % 8)) & 1) as u32);
        }
    }

    fn timing(&mut self, fps: u32) {
        self.bit(1); // timing_info_present_flag
        self.bits(1, 32); // num_units_in_tick
        self.bits(fps * 2, 32); // time_scale (2 ticks por quadro)
        self.bit(1); // fixed_frame_rate_flag
    }

    fn finish(mut self) -> Vec<u8> {
        self.bit(1); // rbsp_stop_one_bit
        while self.nbits % 8 != 0 {
            self.bit(0);
        }
        self.out
    }
}

fn unescape(ebsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ebsp.len());
    let mut zeros = 0;
    for &b in ebsp {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 4);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Recebe o payload de um NAL SPS (sem o byte de cabeçalho) e devolve um novo
/// payload com timing_info. `None` se não deu para interpretar (fica o original).
pub fn add_timing(payload: &[u8], fps: u32) -> Option<Vec<u8>> {
    let rbsp = unescape(payload);
    let last_one = rbsp.iter().rposition(|&b| b != 0)?;
    let stop = last_one * 8 + 7 - rbsp[last_one].trailing_zeros() as usize;
    let mut r = BitReader { data: &rbsp, pos: 0, end: stop };

    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags + level
    r.ue()?; // seq_parameter_set_id
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        if r.ue()? == 3 {
            r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        r.bit()?;
        if r.bit()? == 1 {
            return None; // scaling lists: não esperado do OpenH264
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.ue()?;
            r.ue()?;
            for _ in 0..r.ue()? {
                r.ue()?;
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?; // gaps_in_frame_num_value_allowed_flag
    r.ue()?;
    r.ue()?;
    if r.bit()? == 0 {
        r.bit()?; // mb_adaptive_frame_field_flag
    }
    r.bit()?; // direct_8x8_inference_flag
    if r.bit()? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let vui_flag_pos = r.pos;
    let mut w = BitWriter::default();

    if r.bit()? == 0 {
        // sem VUI: cria uma só com timing
        w.copy(&rbsp, 0, vui_flag_pos);
        w.bit(1); // vui_parameters_present_flag
        w.bits(0, 4); // aspect, overscan, video_signal, chroma_loc
        w.timing(fps);
        w.bits(0, 4); // nal_hrd, vcl_hrd, pic_struct, bitstream_restriction
        return Some(escape(&w.finish()));
    }
    if r.bit()? == 1 && r.bits(8)? == 255 {
        r.bits(32)?;
    }
    if r.bit()? == 1 {
        r.bit()?;
    }
    if r.bit()? == 1 {
        r.bits(4)?;
        if r.bit()? == 1 {
            r.bits(24)?;
        }
    }
    if r.bit()? == 1 {
        r.ue()?;
        r.ue()?;
    }
    let timing_pos = r.pos;
    if r.bit()? == 1 {
        return None; // já tem timing
    }
    w.copy(&rbsp, 0, timing_pos);
    w.timing(fps);
    w.copy(&rbsp, timing_pos + 1, stop);
    Some(escape(&w.finish()))
}

/// Aplica `add_timing` em todo SPS de um access unit Annex B.
pub fn patch_annexb(annexb: &[u8], fps: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(annexb.len() + 16);
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 && annexb[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    if starts.is_empty() {
        return annexb.to_vec();
    }
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map(|&n| n - 3).unwrap_or(annexb.len());
        while end > s && annexb[end - 1] == 0 && k + 1 < starts.len() {
            end -= 1; // zeros do próximo start code de 4 bytes
        }
        let nal = &annexb[s..end];
        out.extend_from_slice(&[0, 0, 0, 1]);
        if nal.first().is_some_and(|h| h & 0x1F == 7) {
            if let Some(p) = add_timing(&nal[1..], fps) {
                out.push(nal[0]);
                out.extend_from_slice(&p);
                continue;
            }
        }
        out.extend_from_slice(nal);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_roundtrip() {
        let raw = [0u8, 0, 1, 0, 0, 0, 0, 3, 5];
        assert_eq!(unescape(&escape(&raw)), raw);
    }
}
