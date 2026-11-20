//! Composição do quadro final com tiny-skia: escala com letterbox para a
//! resolução de saída, cursor do mouse desenhado como vetor e um padrão de
//! teste animado (útil para validar a TV sem capturar a tela).

use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap,
    PixmapPaint, Point, Rect, SpreadMode, Stroke, Transform,
};

pub struct Compositor {
    out: Pixmap,
}

impl Compositor {
    pub fn new(width: u32, height: u32) -> Self {
        let mut out = Pixmap::new(width, height).expect("resolução de saída inválida");
        out.fill(Color::BLACK);
        Self { out }
    }

    /// Escala `src` para caber na saída mantendo a proporção (barras pretas se preciso).
    pub fn compose(&mut self, src: &Pixmap) {
        let (ow, oh) = (self.out.width(), self.out.height());
        if src.width() == ow && src.height() == oh {
            self.out.data_mut().copy_from_slice(src.data());
            return;
        }
        let (sw, sh) = (src.width() as f32, src.height() as f32);
        let scale = (ow as f32 / sw).min(oh as f32 / sh);
        let (dw, dh) = (sw * scale, sh * scale);
        let tx = ((ow as f32 - dw) / 2.0).round();
        let ty = ((oh as f32 - dh) / 2.0).round();
        if dw + 0.5 < ow as f32 || dh + 0.5 < oh as f32 {
            self.out.fill(Color::BLACK);
        }
        let paint = PixmapPaint {
            quality: FilterQuality::Bilinear,
            blend_mode: BlendMode::Source,
            ..Default::default()
        };
        self.out
            .draw_pixmap(0, 0, src.as_ref(), &paint, Transform::from_row(scale, 0.0, 0.0, scale, tx, ty), None);
    }

    pub fn data(&self) -> &[u8] {
        self.out.data()
    }

    pub fn pixmap(&self) -> &Pixmap {
        &self.out
    }
}

/// Desenha a seta do mouse em `pix` na posição (x, y), em pixels da fonte.
pub fn draw_cursor(pix: &mut Pixmap, x: f32, y: f32) {
    let s = (pix.height() as f32 / 1080.0).max(1.0) * 1.15;
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(0.0, 17.0);
    pb.line_to(4.2, 13.2);
    pb.line_to(7.2, 20.0);
    pb.line_to(10.0, 18.8);
    pb.line_to(7.1, 12.2);
    pb.line_to(12.5, 12.2);
    pb.close();
    let Some(path) = pb.finish() else { return };
    let t = Transform::from_row(s, 0.0, 0.0, s, x, y);

    let mut paint = Paint::default();
    paint.anti_alias = true;
    paint.set_color_rgba8(255, 255, 255, 255);
    pix.fill_path(&path, &paint, FillRule::Winding, t, None);
    paint.set_color_rgba8(0, 0, 0, 255);
    let stroke = Stroke { width: 1.2, ..Default::default() };
    pix.stroke_path(&path, &paint, &stroke, t, None);
}

/// Padrão de teste animado (barras, gradiente, bola quicando, ponteiro de relógio).
pub struct TestPattern {
    base: Pixmap,
    frame: u64,
}

impl TestPattern {
    pub fn new(width: u32, height: u32) -> Self {
        Self { base: Pixmap::new(width, height).expect("tamanho inválido"), frame: 0 }
    }

    pub fn render(&mut self) -> (Pixmap, (f32, f32)) {
        let (w, h) = (self.base.width() as f32, self.base.height() as f32);
        let t = self.frame as f32 / 30.0;
        self.frame += 1;
        let pix = &mut self.base;

        // fundo em gradiente que desliza
        let shift = (t * 0.25).sin() * 0.5 + 0.5;
        let shader = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(w, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(15, 23, 42, 255)),
                GradientStop::new(shift.clamp(0.05, 0.95), Color::from_rgba8(30, 64, 175, 255)),
                GradientStop::new(1.0, Color::from_rgba8(15, 118, 110, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        );
        let mut paint = Paint::default();
        if let Some(s) = shader {
            paint.shader = s;
        }
        if let Some(r) = Rect::from_xywh(0.0, 0.0, w, h) {
            pix.fill_rect(r, &paint, Transform::identity(), None);
        }

        // barras de cor (estilo SMPTE)
        let bars = [
            (192, 192, 192),
            (192, 192, 0),
            (0, 192, 192),
            (0, 192, 0),
            (192, 0, 192),
            (192, 0, 0),
            (0, 0, 192),
        ];
        let bw = w / bars.len() as f32;
        let mut p = Paint::default();
        for (i, (r, g, b)) in bars.iter().enumerate() {
            p.set_color_rgba8(*r, *g, *b, 255);
            if let Some(rect) = Rect::from_xywh(i as f32 * bw, 0.0, bw, h * 0.18) {
                pix.fill_rect(rect, &p, Transform::identity(), None);
            }
        }

        // bola quicando
        let bx = (t * 0.9).sin() * 0.5 + 0.5;
        let by = ((t * 1.7).sin() * 0.5 + 0.5).powf(0.6);
        let radius = h * 0.08;
        let cx = radius + bx * (w - 2.0 * radius);
        let cy = h * 0.18 + radius + by * (h * 0.82 - 2.0 * radius);
        if let Some(circle) = PathBuilder::from_circle(cx, cy, radius) {
            p.set_color_rgba8(251, 191, 36, 255);
            pix.fill_path(&circle, &p, FillRule::Winding, Transform::identity(), None);
        }

        // ponteiro de "relógio" (uma volta por segundo: mostra a fluidez)
        let (ccx, ccy, cr) = (w * 0.85, h * 0.62, h * 0.14);
        if let Some(ring) = PathBuilder::from_circle(ccx, ccy, cr) {
            p.set_color_rgba8(255, 255, 255, 255);
            let st = Stroke { width: h * 0.006, ..Default::default() };
            pix.stroke_path(&ring, &p, &st, Transform::identity(), None);
            let ang = t * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            let mut hand = PathBuilder::new();
            hand.move_to(ccx, ccy);
            hand.line_to(ccx + ang.cos() * cr * 0.9, ccy + ang.sin() * cr * 0.9);
            if let Some(hand) = hand.finish() {
                let st = Stroke { width: h * 0.01, line_cap: tiny_skia::LineCap::Round, ..Default::default() };
                p.set_color_rgba8(239, 68, 68, 255);
                pix.stroke_path(&hand, &p, &st, Transform::identity(), None);
            }
        }

        let cursor = (w * 0.5 + (t * 0.7).cos() * w * 0.3, h * 0.6 + (t * 1.3).sin() * h * 0.25);
        (pix.clone(), cursor)
    }
}
