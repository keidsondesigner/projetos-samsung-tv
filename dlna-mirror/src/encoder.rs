//! Codificador H.264 (OpenH264, compilado do fonte pelo crate `openh264`).

use anyhow::{Context, Result};
use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode, UsageType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer};

/// NAL Access Unit Delimiter — vários decodificadores de TV esperam um por quadro em MPEG-TS.
const AUD: [u8; 6] = [0x00, 0x00, 0x00, 0x01, 0x09, 0xF0];

pub struct H264 {
    enc: Encoder,
    yuv: YUVBuffer,
    width: usize,
    height: usize,
    fps: u32,
}

pub struct EncodedFrame {
    pub annexb: Vec<u8>,
    pub keyframe: bool,
}

impl H264 {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32, gop_secs: u32) -> Result<Self> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .usage_type(UsageType::CameraVideoRealTime)
            .skip_frames(true) // necessário p/ o OpenH264 respeitar o bitrate
            .intra_frame_period(IntraFramePeriod::from_num_frames((fps * gop_secs).max(1)));
        let enc = Encoder::with_api_config(OpenH264API::from_source(), config)
            .context("falha ao inicializar o OpenH264")?;
        Ok(Self {
            enc,
            yuv: YUVBuffer::new(width as usize, height as usize),
            width: width as usize,
            height: height as usize,
            fps,
        })
    }

    /// Codifica um quadro RGBA (opaco) do tamanho configurado.
    pub fn encode(&mut self, rgba: &[u8], force_idr: bool) -> Result<Option<EncodedFrame>> {
        self.yuv.read_rgba8(RgbaSliceU8::new(rgba, (self.width, self.height)));
        if force_idr {
            self.enc.force_intra_frame();
        }
        let bs = self.enc.encode(&self.yuv).context("falha ao codificar quadro")?;
        let keyframe = match bs.frame_type() {
            // Só IDR serve de ponto de entrada (traz SPS/PPS) para um cliente novo.
            FrameType::IDR => true,
            FrameType::I | FrameType::P | FrameType::IPMixed => false,
            FrameType::Skip | FrameType::Invalid => return Ok(None),
        };
        let mut annexb = Vec::with_capacity(64 * 1024);
        annexb.extend_from_slice(&AUD);
        bs.write_vec(&mut annexb);
        if annexb.len() <= AUD.len() {
            return Ok(None);
        }
        if keyframe {
            // declara a taxa de quadros no SPS (o OpenH264 não declara)
            annexb = crate::sps::patch_annexb(&annexb, self.fps);
        }
        Ok(Some(EncodedFrame { annexb, keyframe }))
    }
}
