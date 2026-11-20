//! Muxer MPEG-TS mínimo (ISO/IEC 13818-1): vídeo H.264 + áudio silencioso opcional.
//!
//! Gera PAT + PMT + SDT antes de cada keyframe (e periodicamente), PES com PTS e
//! PCR no primeiro pacote de cada quadro.

const TS_PACKET: usize = 188;
const PAT_PID: u16 = 0x0000;
const PMT_PID: u16 = 0x1000;
const SDT_PID: u16 = 0x0011;
pub const VIDEO_PID: u16 = 0x0100;
pub const AUDIO_PID: u16 = 0x0101;
const STREAM_TYPE_H264: u8 = 0x1B;
const STREAM_TYPE_AAC_ADTS: u8 = 0x0F;
const STREAM_TYPE_AC3: u8 = 0x81;

/// Um quadro AAC-LC silencioso (ADTS, 48 kHz, estéreo, 1024 amostras).
const SILENT_AAC: [u8; 13] = [0xFF, 0xF1, 0x4C, 0x80, 0x01, 0xBF, 0xFC, 0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C];
/// Um quadro AC-3 silencioso (48 kHz, estéreo, 192 kbps, 1536 amostras).
const SILENT_AC3: &[u8; 768] = include_bytes!("silent_ac3.bin");

/// Faixa de áudio silenciosa: o player DLNA da Samsung recusa TS só com vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum AudioCodec {
    /// Sem faixa de áudio
    None,
    /// AAC-LC (ADTS)
    Aac,
    /// Dolby Digital AC-3
    Ac3,
}

impl AudioCodec {
    /// (quadro silencioso, duração em ticks de 90 kHz, stream_type, stream_id do PES)
    fn params(self) -> Option<(&'static [u8], u64, u8, u8)> {
        match self {
            AudioCodec::None => None,
            AudioCodec::Aac => Some((&SILENT_AAC, 1024 * 90_000 / 48_000, STREAM_TYPE_AAC_ADTS, 0xC0)),
            AudioCodec::Ac3 => Some((SILENT_AC3, 1536 * 90_000 / 48_000, STREAM_TYPE_AC3, 0xBD)),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AudioCodec::None => "sem áudio",
            AudioCodec::Aac => "AAC silencioso",
            AudioCodec::Ac3 => "AC-3 silencioso",
        }
    }
}
const PTS_MASK: u64 = (1 << 33) - 1;

pub struct TsMuxer {
    cc_pat: u8,
    cc_pmt: u8,
    cc_sdt: u8,
    cc_video: u8,
    cc_audio: u8,
    frames_since_psi: u32,
    audio: AudioCodec,
    next_audio_pts: Option<u64>,
}

impl TsMuxer {
    pub fn new(audio: AudioCodec) -> Self {
        Self {
            cc_pat: 0,
            cc_pmt: 0,
            cc_sdt: 0,
            cc_video: 0,
            cc_audio: 0,
            frames_since_psi: u32::MAX,
            audio,
            next_audio_pts: None,
        }
    }

    /// Multiplexa um access unit H.264 (Annex B) e anexa os pacotes TS em `out`.
    /// `pts` e `pcr` estão no relógio de 90 kHz.
    pub fn write_frame(&mut self, out: &mut Vec<u8>, annexb: &[u8], pts: u64, pcr: u64, keyframe: bool) {
        if keyframe || self.frames_since_psi >= 15 {
            self.write_psi(out);
            self.frames_since_psi = 0;
        } else {
            self.frames_since_psi += 1;
        }
        let pes = build_pes(0xE0, annexb, pts & PTS_MASK);
        let mut cc = self.cc_video;
        packetize(out, VIDEO_PID, &mut cc, &pes, Some(pcr & PTS_MASK), keyframe);
        self.cc_video = cc;

        self.write_silence_until(out, pts);
    }

    /// Emite quadros de áudio silenciosos até alcançar o PTS do vídeo.
    fn write_silence_until(&mut self, out: &mut Vec<u8>, video_pts: u64) {
        let Some((frame, ticks, _, stream_id)) = self.audio.params() else { return };
        let mut next = match self.next_audio_pts {
            // após uma pausa (sem clientes) o vídeo pula no tempo: realinha o áudio
            Some(n) if n + 90_000 > video_pts && n <= video_pts + 90_000 => n,
            _ => video_pts,
        };
        let first = next;
        let mut es = Vec::new();
        while next <= video_pts {
            es.extend_from_slice(frame);
            next += ticks;
        }
        self.next_audio_pts = Some(next);
        if es.is_empty() {
            return;
        }
        let pes = build_pes(stream_id, &es, first & PTS_MASK);
        let mut cc = self.cc_audio;
        packetize(out, AUDIO_PID, &mut cc, &pes, None, false);
        self.cc_audio = cc;
    }

    fn write_psi(&mut self, out: &mut Vec<u8>) {
        // PAT: programa 1 -> PMT_PID
        let mut pat = vec![
            0x00, // table_id
            0xB0, 0x0D, // section_syntax=1, length=13
            0x00, 0x01, // transport_stream_id
            0xC1, // version 0, current_next=1
            0x00, 0x00, // section / last_section
            0x00, 0x01, // program_number
            0xE0 | (PMT_PID >> 8) as u8,
            (PMT_PID & 0xFF) as u8,
        ];
        push_crc(&mut pat);
        write_section(out, PAT_PID, &mut self.cc_pat, &pat);

        // PMT: PCR no PID de vídeo, H.264 (+ AAC)
        let audio = self.audio.params();
        let streams = if audio.is_some() { 2 } else { 1 };
        let mut pmt = vec![
            0x02, // table_id
            0xB0, 9 + 5 * streams + 4, // section_length
            0x00, 0x01, // program_number
            0xC1,
            0x00, 0x00,
            0xE0 | (VIDEO_PID >> 8) as u8,
            (VIDEO_PID & 0xFF) as u8, // PCR_PID
            0xF0, 0x00, // program_info_length=0
            STREAM_TYPE_H264,
            0xE0 | (VIDEO_PID >> 8) as u8,
            (VIDEO_PID & 0xFF) as u8,
            0xF0, 0x00, // ES_info_length=0
        ];
        if let Some((_, _, stream_type, _)) = audio {
            pmt.extend_from_slice(&[
                stream_type,
                0xE0 | (AUDIO_PID >> 8) as u8,
                (AUDIO_PID & 0xFF) as u8,
                0xF0,
                0x00,
            ]);
        }
        push_crc(&mut pmt);
        write_section(out, PMT_PID, &mut self.cc_pmt, &pmt);

        // SDT (DVB): nome do serviço — o ffmpeg sempre envia; alguns players exigem
        let (provider, name) = (b"dlna-mirror".as_slice(), "Tela do PC".as_bytes());
        let desc_len = 3 + provider.len() + name.len();
        let mut sdt = vec![0x42, 0xF0, 0x00, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xFF, 0x01, 0xFF];
        sdt.extend_from_slice(&[0x00, 0x01, 0xFC, 0x80, (desc_len + 2) as u8]); // service_id 1, running
        sdt.extend_from_slice(&[0x48, desc_len as u8, 0x01, provider.len() as u8]);
        sdt.extend_from_slice(provider);
        sdt.push(name.len() as u8);
        sdt.extend_from_slice(name);
        let section_len = sdt.len() - 3 + 4;
        sdt[1] = 0xF0 | (section_len >> 8) as u8;
        sdt[2] = (section_len & 0xFF) as u8;
        push_crc(&mut sdt);
        write_section(out, SDT_PID, &mut self.cc_sdt, &sdt);
    }
}

fn write_section(out: &mut Vec<u8>, pid: u16, cc: &mut u8, section: &[u8]) {
    let start = out.len();
    out.extend_from_slice(&[0x47, 0x40 | ((pid >> 8) as u8 & 0x1F), (pid & 0xFF) as u8, 0x10 | *cc]);
    *cc = (*cc + 1) & 0x0F;
    out.push(0x00); // pointer_field
    out.extend_from_slice(section);
    out.resize(start + TS_PACKET, 0xFF);
}

fn build_pes(stream_id: u8, es: &[u8], pts: u64) -> Vec<u8> {
    let mut pes = Vec::with_capacity(es.len() + 14);
    pes.extend_from_slice(&[0x00, 0x00, 0x01, stream_id]);
    let len = 3 + 5 + es.len();
    let len = if len > 0xFFFF { 0 } else { len as u16 }; // 0 = sem limite (permitido p/ vídeo)
    pes.extend_from_slice(&len.to_be_bytes());
    pes.extend_from_slice(&[0x80, 0x80, 0x05]); // marker, PTS only, header_len=5
    pes.push(0x20 | (((pts >> 30) & 0x07) as u8) << 1 | 1);
    pes.push((pts >> 22) as u8);
    pes.push((((pts >> 15) & 0x7F) as u8) << 1 | 1);
    pes.push((pts >> 7) as u8);
    pes.push(((pts & 0x7F) as u8) << 1 | 1);
    pes.extend_from_slice(es);
    pes
}

fn packetize(out: &mut Vec<u8>, pid: u16, cc: &mut u8, data: &[u8], pcr: Option<u64>, random_access: bool) {
    let mut pos = 0;
    let mut first = true;
    let mut af: Vec<u8> = Vec::with_capacity(184);
    while pos < data.len() {
        af.clear();
        let mut has_af = false;
        if first && (pcr.is_some() || random_access) {
            has_af = true;
            let mut flags = 0u8;
            if random_access {
                flags |= 0x40;
            }
            if pcr.is_some() {
                flags |= 0x10;
            }
            af.push(flags);
            if let Some(base) = pcr {
                af.extend_from_slice(&[
                    (base >> 25) as u8,
                    (base >> 17) as u8,
                    (base >> 9) as u8,
                    (base >> 1) as u8,
                    (((base & 1) as u8) << 7) | 0x7E,
                    0x00,
                ]);
            }
        }
        let space = 184 - if has_af { 1 + af.len() } else { 0 };
        let remaining = data.len() - pos;
        if remaining < space {
            // preenche com stuffing no adaptation field
            let mut need = space - remaining;
            if !has_af {
                has_af = true;
                need -= 1; // o próprio byte de adaptation_field_length
                if need > 0 {
                    af.push(0x00);
                    need -= 1;
                }
            }
            af.resize(af.len() + need, 0xFF);
        }
        let take = 184 - if has_af { 1 + af.len() } else { 0 };

        let pusi = if first { 0x40 } else { 0x00 };
        out.push(0x47);
        out.push(pusi | ((pid >> 8) as u8 & 0x1F));
        out.push((pid & 0xFF) as u8);
        out.push(if has_af { 0x30 } else { 0x10 } | *cc);
        *cc = (*cc + 1) & 0x0F;
        if has_af {
            out.push(af.len() as u8);
            out.extend_from_slice(&af);
        }
        out.extend_from_slice(&data[pos..pos + take]);
        pos += take;
        first = false;
    }
}

fn push_crc(section: &mut Vec<u8>) {
    let crc = crc32_mpeg2(section);
    section.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_mpeg2(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_known_pat() {
        // PAT padrão (tsid=1, programa 1 -> PID 0x1000) usado pelo ffmpeg: CRC 0x2AB104B2
        let pat = [0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xF0, 0x00];
        assert_eq!(crc32_mpeg2(&pat), 0x2AB1_04B2);
    }

    #[test]
    fn packets_are_aligned() {
        let mut m = TsMuxer::new(AudioCodec::Ac3);
        for size in [1usize, 2, 150, 166, 167, 168, 175, 176, 177, 182, 183, 184, 1000, 70_000] {
            let mut out = Vec::new();
            m.write_frame(&mut out, &vec![0xAB; size], 90_000, 54_000, true);
            assert_eq!(out.len() % TS_PACKET, 0, "size {size}");
            assert!(out.chunks(TS_PACKET).all(|p| p[0] == 0x47));
        }
    }
}
