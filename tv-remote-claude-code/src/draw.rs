//! Primitivas de desenho da interface sobre tiny-skia: retângulos arredondados,
//! gradientes, sombras, texto (fontdue + fontes do sistema) e ícones vetoriais.
//! Tudo recebe coordenadas lógicas; o `Canvas` aplica o fator de escala (DPI).

use anyhow::{Result, bail};
use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path,
    PathBuilder, Pixmap, PixmapPaint, Point, Shader, SpreadMode, Stroke, Transform,
};

pub fn rgb(hex: u32) -> Color {
    Color::from_rgba8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255)
}

pub fn rgba(hex: u32, a: f32) -> Color {
    let mut c = rgb(hex);
    c.set_alpha(a.clamp(0.0, 1.0));
    c
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weight {
    Light,
    Regular,
    Semibold,
}

pub struct Fonts {
    light: Font,
    regular: Font,
    semibold: Font,
}

impl Fonts {
    /// Segoe UI no Windows; DejaVu/Liberation como alternativa em outros sistemas.
    pub fn load_system() -> Result<Self> {
        let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        let wf = |f: &str| format!("{win}\\Fonts\\{f}");
        let candidates = |names: &[String]| -> Option<Font> {
            names.iter().find_map(|p| {
                let bytes = std::fs::read(p).ok()?;
                Font::from_bytes(bytes, FontSettings::default()).ok()
            })
        };
        let dejavu = "/usr/share/fonts/truetype/dejavu";
        let regular = candidates(&[
            wf("segoeui.ttf"),
            format!("{dejavu}/DejaVuSans.ttf"),
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf".into(),
        ]);
        let Some(regular) = regular else { bail!("nenhuma fonte encontrada (esperava Segoe UI)") };
        let semibold = candidates(&[wf("seguisb.ttf"), wf("segoeuib.ttf"), format!("{dejavu}/DejaVuSans-Bold.ttf")]);
        let light = candidates(&[wf("segoeuil.ttf"), wf("segoeuisl.ttf"), format!("{dejavu}/DejaVuSans-ExtraLight.ttf")]);
        let fallback = || candidates(&[wf("segoeui.ttf"), format!("{dejavu}/DejaVuSans.ttf")]).unwrap();
        Ok(Self { semibold: semibold.unwrap_or_else(fallback), light: light.unwrap_or_else(fallback), regular })
    }

    fn get(&self, w: Weight) -> &Font {
        match w {
            Weight::Light => &self.light,
            Weight::Regular => &self.regular,
            Weight::Semibold => &self.semibold,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Icon {
    Tv,
    Power,
    Monitor,
    Resolution,
    Gauge,
    Pointer,
    Leaf,
    ChevronDown,
    Minus,
    Plus,
    Shield,
    Sliders,
    Check,
    Cast,
    ChevronUp,
    ChevronLeft,
    ChevronRight,
    Home,
    Back,
    Play,
    Pause,
    Rewind,
    FastForward,
    Volume,
    VolumeMute,
    Apps,
    Keyboard,
    Hash,
    More,
    Source,
    Info,
    Menu,
    Clock,
}

pub struct Canvas {
    pub pix: Pixmap,
    pub s: f32,
    fonts: Fonts,
    glyphs: HashMap<(Weight, char, u32), (Metrics, Vec<u8>)>,
    gamma: [u8; 256],
}

fn rrect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Arco como polilinha (tiny-skia não tem arc_to). Ângulos em radianos.
fn arc(pb: &mut PathBuilder, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, move_first: bool) {
    // segmentos de ~2 px lógicos: suave em qualquer raio
    let steps = ((a1 - a0).abs() * r / 2.0).ceil().clamp(4.0, 256.0) as usize;
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * i as f32 / steps as f32;
        let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
        if i == 0 && move_first {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
}

impl Canvas {
    pub fn new(width: u32, height: u32, scale: f32, fonts: Fonts) -> Self {
        let mut gamma = [0u8; 256];
        for (i, g) in gamma.iter_mut().enumerate() {
            // engrossa levemente o texto claro sobre fundo escuro
            *g = ((i as f32 / 255.0).powf(0.78) * 255.0).round() as u8;
        }
        Self {
            pix: Pixmap::new(width.max(1), height.max(1)).expect("tamanho de janela inválido"),
            s: scale,
            fonts,
            glyphs: HashMap::new(),
            gamma,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32, scale: f32) {
        if self.s != scale {
            self.glyphs.clear();
        }
        self.s = scale;
        if self.pix.width() != width || self.pix.height() != height {
            self.pix = Pixmap::new(width.max(1), height.max(1)).expect("tamanho de janela inválido");
        }
    }

    fn t(&self) -> Transform {
        Transform::from_scale(self.s, self.s)
    }

    pub fn clear(&mut self, c: Color) {
        self.pix.fill(c);
    }

    fn fill_path_with(&mut self, path: &Path, shader: Shader) {
        let paint = Paint { shader, anti_alias: true, ..Default::default() };
        let t = self.t();
        self.pix.fill_path(path, &paint, FillRule::Winding, t, None);
    }

    pub fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color) {
        if let Some(p) = rrect_path(x, y, w, h, r) {
            self.fill_path_with(&p, Shader::SolidColor(c));
        }
    }

    pub fn rrect_stroke(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color, width: f32) {
        let half = width / 2.0;
        if let Some(p) = rrect_path(x + half, y + half, w - width, h - width, r - half) {
            let paint = Paint { shader: Shader::SolidColor(c), anti_alias: true, ..Default::default() };
            let stroke = Stroke { width, ..Default::default() };
            let t = self.t();
            self.pix.stroke_path(&p, &paint, &stroke, t, None);
        }
    }

    /// Gradiente linear entre (x0,y0) e (x1,y1) em coordenadas lógicas.
    pub fn rrect_gradient(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, p0: (f32, f32), p1: (f32, f32), stops: &[(f32, Color)]) {
        let Some(path) = rrect_path(x, y, w, h, r) else { return };
        let stops = stops.iter().map(|(o, c)| GradientStop::new(*o, *c)).collect();
        let shader = LinearGradient::new(
            Point::from_xy(p0.0, p0.1),
            Point::from_xy(p1.0, p1.1),
            stops,
            SpreadMode::Pad,
            Transform::identity(),
        );
        if let Some(sh) = shader {
            self.fill_path_with(&path, sh);
        }
    }

    /// Sombra suave aproximada por camadas.
    pub fn shadow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, spread: f32, c: Color) {
        let layers = 6;
        for i in (1..=layers).rev() {
            let g = spread * i as f32 / layers as f32;
            let mut cc = c;
            cc.set_alpha(c.alpha() / layers as f32 * 0.9);
            self.rrect(x - g, y - g, w + 2.0 * g, h + 2.0 * g, r + g, cc);
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Color) {
        if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
            self.fill_path_with(&p, Shader::SolidColor(c));
        }
    }

    pub fn circle_stroke(&mut self, cx: f32, cy: f32, r: f32, c: Color, width: f32) {
        if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
            self.stroke(&p, c, width, Transform::identity());
        }
    }

    /// Setor de anel (fatia do D-pad) entre os raios r0..r1 e ângulos a0..a1.
    pub fn ring_sector(&mut self, cx: f32, cy: f32, r0: f32, r1: f32, a0: f32, a1: f32, c: Color) {
        let mut pb = PathBuilder::new();
        arc(&mut pb, cx, cy, r1, a0, a1, true);
        arc(&mut pb, cx, cy, r0, a1, a0, false);
        pb.close();
        if let Some(p) = pb.finish() {
            self.fill_path_with(&p, Shader::SolidColor(c));
        }
    }

    pub fn arc_stroke(&mut self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, c: Color, width: f32) {
        let mut pb = PathBuilder::new();
        arc(&mut pb, cx, cy, r, a0, a1, true);
        if let Some(p) = pb.finish() {
            self.stroke(&p, c, width, Transform::identity());
        }
    }

    fn stroke(&mut self, path: &Path, c: Color, width: f32, local: Transform) {
        let paint = Paint { shader: Shader::SolidColor(c), anti_alias: true, ..Default::default() };
        let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        let t = local.post_concat(self.t());
        self.pix.stroke_path(path, &paint, &stroke, t, None);
    }

    /// Desenha uma imagem dentro de um retângulo arredondado (recorte por máscara).
    pub fn image(&mut self, img: &Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let Some(path) = rrect_path(x, y, w, h, r) else { return };
        let Some(mut mask) = Mask::new(self.pix.width(), self.pix.height()) else { return };
        mask.fill_path(&path, FillRule::Winding, true, self.t());
        let sx = w * self.s / img.width() as f32;
        let sy = h * self.s / img.height() as f32;
        let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
        let t = Transform::from_row(sx, 0.0, 0.0, sy, x * self.s, y * self.s);
        self.pix.draw_pixmap(0, 0, img.as_ref(), &paint, t, Some(&mask));
    }

    // ------------------------------------------------------------------ texto

    pub fn text_width(&mut self, size: f32, weight: Weight, text: &str) -> f32 {
        let px = size * self.s;
        let font = self.fonts.get(weight);
        let mut w = 0.0;
        let mut prev = None;
        for ch in text.chars() {
            if let Some(p) = prev {
                w += font.horizontal_kern(p, ch, px).unwrap_or(0.0);
            }
            w += font.metrics(ch, px).advance_width;
            prev = Some(ch);
        }
        w / self.s
    }

    /// Escreve `text` com a linha de base em `y`. Devolve a largura lógica.
    pub fn text(&mut self, x: f32, y: f32, size: f32, weight: Weight, c: Color, text: &str) -> f32 {
        let px = size * self.s;
        let key_px = (px * 4.0).round() as u32;
        let (cr, cg, cb, ca) = (c.red() * 255.0, c.green() * 255.0, c.blue() * 255.0, c.alpha());
        let mut pen = x * self.s;
        let base = y * self.s;
        let mut prev = None;
        let (pw, ph) = (self.pix.width() as i32, self.pix.height() as i32);
        for ch in text.chars() {
            let font = self.fonts.get(weight);
            if let Some(p) = prev {
                pen += font.horizontal_kern(p, ch, px).unwrap_or(0.0);
            }
            let (m, bmp) = self.glyphs.entry((weight, ch, key_px)).or_insert_with(|| font.rasterize(ch, px));
            let gx = (pen + m.xmin as f32).round() as i32;
            let gy = (base - m.height as f32 - m.ymin as f32).round() as i32;
            let data = self.pix.data_mut();
            for row in 0..m.height as i32 {
                let py = gy + row;
                if py < 0 || py >= ph {
                    continue;
                }
                for col in 0..m.width as i32 {
                    let px_x = gx + col;
                    if px_x < 0 || px_x >= pw {
                        continue;
                    }
                    let cov = bmp[(row as usize) * m.width + col as usize];
                    if cov == 0 {
                        continue;
                    }
                    let a = self.gamma[cov as usize] as f32 / 255.0 * ca;
                    let i = ((py * pw + px_x) * 4) as usize;
                    data[i] = (cr * a + data[i] as f32 * (1.0 - a)) as u8;
                    data[i + 1] = (cg * a + data[i + 1] as f32 * (1.0 - a)) as u8;
                    data[i + 2] = (cb * a + data[i + 2] as f32 * (1.0 - a)) as u8;
                    data[i + 3] = (255.0 * a + data[i + 3] as f32 * (1.0 - a)) as u8;
                }
            }
            pen += m.advance_width;
            prev = Some(ch);
        }
        (pen - x * self.s) / self.s
    }

    pub fn text_right(&mut self, right: f32, y: f32, size: f32, weight: Weight, c: Color, text: &str) {
        let w = self.text_width(size, weight, text);
        self.text(right - w, y, size, weight, c, text);
    }

    pub fn text_center(&mut self, cx: f32, y: f32, size: f32, weight: Weight, c: Color, text: &str) {
        let w = self.text_width(size, weight, text);
        self.text(cx - w / 2.0, y, size, weight, c, text);
    }

    /// Corta o texto com "…" para caber em `max_w`.
    pub fn ellipsize(&mut self, size: f32, weight: Weight, text: &str, max_w: f32) -> String {
        if self.text_width(size, weight, text) <= max_w {
            return text.to_string();
        }
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let s: String = chars.iter().collect::<String>().trim_end().to_string() + "…";
            if self.text_width(size, weight, &s) <= max_w {
                return s;
            }
        }
        "…".into()
    }

    // ------------------------------------------------------------------ ícones

    /// Ícone de traço desenhado numa caixa 24×24 escalada para `size`.
    pub fn icon(&mut self, icon: Icon, x: f32, y: f32, size: f32, c: Color) {
        let mut pb = PathBuilder::new();
        let mut filled: Vec<(f32, f32, f32)> = Vec::new(); // círculos preenchidos com a cor do fundo
        let mut width = 1.7;
        let mut filled_path = false; // ícones sólidos (play, pause...)
        match icon {
            Icon::ChevronUp => {
                pb.move_to(6.5, 14.5);
                pb.line_to(12.0, 9.0);
                pb.line_to(17.5, 14.5);
                width = 2.2;
            }
            Icon::ChevronLeft => {
                pb.move_to(14.5, 6.5);
                pb.line_to(9.0, 12.0);
                pb.line_to(14.5, 17.5);
                width = 2.2;
            }
            Icon::ChevronRight => {
                pb.move_to(9.5, 6.5);
                pb.line_to(15.0, 12.0);
                pb.line_to(9.5, 17.5);
                width = 2.2;
            }
            Icon::Home => {
                pb.move_to(3.5, 11.0);
                pb.line_to(12.0, 4.0);
                pb.line_to(20.5, 11.0);
                pb.move_to(6.0, 9.5);
                pb.line_to(6.0, 19.5);
                pb.line_to(10.0, 19.5);
                pb.line_to(10.0, 14.5);
                pb.line_to(14.0, 14.5);
                pb.line_to(14.0, 19.5);
                pb.line_to(18.0, 19.5);
                pb.line_to(18.0, 9.5);
            }
            Icon::Back => {
                pb.move_to(9.0, 5.5);
                pb.line_to(4.5, 10.0);
                pb.line_to(9.0, 14.5);
                pb.move_to(4.5, 10.0);
                pb.line_to(14.5, 10.0);
                pb.cubic_to(17.8, 10.0, 20.0, 12.4, 20.0, 15.0);
                pb.cubic_to(20.0, 17.6, 17.8, 19.5, 14.5, 19.5);
                pb.line_to(10.0, 19.5);
            }
            Icon::Play => {
                pb.move_to(8.0, 5.0);
                pb.line_to(19.0, 12.0);
                pb.line_to(8.0, 19.0);
                pb.close();
                filled_path = true;
            }
            Icon::Pause => {
                if let Some(r) = rrect_path(6.5, 5.0, 4.0, 14.0, 1.2) {
                    pb.push_path(&r);
                }
                if let Some(r) = rrect_path(13.5, 5.0, 4.0, 14.0, 1.2) {
                    pb.push_path(&r);
                }
                filled_path = true;
            }
            Icon::Rewind => {
                pb.move_to(11.5, 6.0);
                pb.line_to(3.5, 12.0);
                pb.line_to(11.5, 18.0);
                pb.close();
                pb.move_to(20.5, 6.0);
                pb.line_to(12.5, 12.0);
                pb.line_to(20.5, 18.0);
                pb.close();
                filled_path = true;
            }
            Icon::FastForward => {
                pb.move_to(3.5, 6.0);
                pb.line_to(11.5, 12.0);
                pb.line_to(3.5, 18.0);
                pb.close();
                pb.move_to(12.5, 6.0);
                pb.line_to(20.5, 12.0);
                pb.line_to(12.5, 18.0);
                pb.close();
                filled_path = true;
            }
            Icon::Volume | Icon::VolumeMute => {
                pb.move_to(3.5, 9.5);
                pb.line_to(7.0, 9.5);
                pb.line_to(11.5, 5.5);
                pb.line_to(11.5, 18.5);
                pb.line_to(7.0, 14.5);
                pb.line_to(3.5, 14.5);
                pb.close();
                if matches!(icon, Icon::Volume) {
                    arc(&mut pb, 12.0, 12.0, 4.0, -0.9, 0.9, true);
                    arc(&mut pb, 12.0, 12.0, 7.8, -0.95, 0.95, true);
                } else {
                    pb.move_to(15.0, 9.0);
                    pb.line_to(21.0, 15.0);
                    pb.move_to(21.0, 9.0);
                    pb.line_to(15.0, 15.0);
                }
            }
            Icon::Apps => {
                for (ax, ay) in [(4.0, 4.0), (13.5, 4.0), (4.0, 13.5), (13.5, 13.5)] {
                    if let Some(r) = rrect_path(ax, ay, 6.5, 6.5, 1.8) {
                        pb.push_path(&r);
                    }
                }
            }
            Icon::Keyboard => {
                if let Some(r) = rrect_path(2.5, 6.0, 19.0, 12.5, 2.2) {
                    pb.push_path(&r);
                }
                for kx in [6.0, 9.5, 13.0, 16.5] {
                    filled.push((kx, 10.0, 0.9));
                    filled.push((kx + 1.0, 12.8, 0.9));
                }
                pb.move_to(8.0, 15.5);
                pb.line_to(16.0, 15.5);
            }
            Icon::Hash => {
                pb.move_to(9.5, 4.0);
                pb.line_to(7.5, 20.0);
                pb.move_to(16.5, 4.0);
                pb.line_to(14.5, 20.0);
                pb.move_to(4.5, 9.0);
                pb.line_to(20.0, 9.0);
                pb.move_to(4.0, 15.0);
                pb.line_to(19.5, 15.0);
            }
            Icon::More => {
                for mx in [5.5, 12.0, 18.5] {
                    filled.push((mx, 12.0, 1.9));
                }
            }
            Icon::Source => {
                if let Some(r) = rrect_path(7.0, 4.0, 13.5, 16.0, 2.0) {
                    pb.push_path(&r);
                }
                pb.move_to(2.5, 12.0);
                pb.line_to(13.5, 12.0);
                pb.move_to(10.0, 8.5);
                pb.line_to(13.5, 12.0);
                pb.line_to(10.0, 15.5);
            }
            Icon::Clock => {
                if let Some(c) = PathBuilder::from_circle(12.0, 12.0, 8.5) {
                    pb.push_path(&c);
                }
                pb.move_to(12.0, 7.0);
                pb.line_to(12.0, 12.0);
                pb.line_to(15.5, 14.0);
            }
            Icon::Menu => {
                for y in [7.0, 12.0, 17.0] {
                    pb.move_to(4.5, y);
                    pb.line_to(19.5, y);
                }
            }
            Icon::Info => {
                if let Some(c) = PathBuilder::from_circle(12.0, 12.0, 8.5) {
                    pb.push_path(&c);
                }
                pb.move_to(12.0, 11.0);
                pb.line_to(12.0, 16.5);
                filled.push((12.0, 7.8, 1.2));
            }
            Icon::Tv => {
                if let Some(r) = rrect_path(2.5, 4.0, 19.0, 13.0, 2.2) {
                    pb.push_path(&r);
                }
                pb.move_to(8.0, 21.0);
                pb.line_to(16.0, 21.0);
                pb.move_to(12.0, 17.0);
                pb.line_to(12.0, 21.0);
            }
            Icon::Monitor => {
                if let Some(r) = rrect_path(3.0, 4.0, 18.0, 12.0, 1.8) {
                    pb.push_path(&r);
                }
                pb.move_to(9.0, 20.0);
                pb.line_to(15.0, 20.0);
                pb.move_to(10.5, 16.0);
                pb.line_to(10.0, 20.0);
                pb.move_to(13.5, 16.0);
                pb.line_to(14.0, 20.0);
            }
            Icon::Power => {
                let (a0, a1) = (-std::f32::consts::FRAC_PI_2 + 0.75, std::f32::consts::PI * 1.5 - 0.75);
                arc(&mut pb, 12.0, 13.0, 7.5, a0, a1, true);
                pb.move_to(12.0, 3.5);
                pb.line_to(12.0, 11.5);
                width = 2.0;
            }
            Icon::Resolution => {
                for (sx, sy) in [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)] {
                    let (cx, cy) = (12.0 - 8.0 * sx, 12.0 - 7.0 * sy);
                    pb.move_to(cx, cy + 4.5 * sy);
                    pb.line_to(cx, cy);
                    pb.line_to(cx + 4.5 * sx, cy);
                }
                if let Some(r) = rrect_path(8.5, 9.5, 7.0, 5.0, 1.0) {
                    pb.push_path(&r);
                }
            }
            Icon::Gauge => {
                arc(&mut pb, 12.0, 14.0, 8.5, std::f32::consts::PI * 0.82, std::f32::consts::PI * 2.18, true);
                pb.move_to(12.0, 14.0);
                pb.line_to(16.2, 9.6);
                filled.push((12.0, 14.0, 1.4));
            }
            Icon::Pointer => {
                pb.move_to(6.0, 3.5);
                pb.line_to(6.0, 18.5);
                pb.line_to(10.0, 14.8);
                pb.line_to(12.8, 20.5);
                pb.line_to(15.4, 19.3);
                pb.line_to(12.7, 13.7);
                pb.line_to(17.8, 13.7);
                pb.close();
            }
            Icon::Leaf => {
                pb.move_to(5.0, 19.0);
                pb.cubic_to(4.0, 10.0, 10.0, 4.5, 19.5, 4.5);
                pb.cubic_to(19.5, 14.0, 14.0, 19.5, 5.0, 19.0);
                pb.close();
                pb.move_to(5.0, 19.0);
                pb.line_to(13.5, 10.5);
            }
            Icon::ChevronDown => {
                pb.move_to(6.5, 9.5);
                pb.line_to(12.0, 15.0);
                pb.line_to(17.5, 9.5);
                width = 2.0;
            }
            Icon::Minus => {
                pb.move_to(6.0, 12.0);
                pb.line_to(18.0, 12.0);
                width = 2.0;
            }
            Icon::Plus => {
                pb.move_to(6.0, 12.0);
                pb.line_to(18.0, 12.0);
                pb.move_to(12.0, 6.0);
                pb.line_to(12.0, 18.0);
                width = 2.0;
            }
            Icon::Shield => {
                pb.move_to(12.0, 3.0);
                pb.line_to(19.0, 6.0);
                pb.line_to(19.0, 11.5);
                pb.cubic_to(19.0, 16.0, 16.0, 19.2, 12.0, 21.0);
                pb.cubic_to(8.0, 19.2, 5.0, 16.0, 5.0, 11.5);
                pb.line_to(5.0, 6.0);
                pb.close();
                pb.move_to(9.0, 12.0);
                pb.line_to(11.2, 14.2);
                pb.line_to(15.2, 10.0);
            }
            Icon::Sliders => {
                for (y, kx) in [(7.0, 15.0), (12.0, 9.0), (17.0, 13.5)] {
                    pb.move_to(4.0, y);
                    pb.line_to(20.0, y);
                    filled.push((kx, y, 2.4));
                }
            }
            Icon::Check => {
                pb.move_to(5.5, 12.5);
                pb.line_to(10.0, 17.0);
                pb.line_to(18.5, 8.0);
                width = 2.2;
            }
            Icon::Cast => {
                pb.move_to(3.0, 9.0);
                pb.line_to(3.0, 6.5);
                pb.cubic_to(3.0, 5.1, 4.1, 4.0, 5.5, 4.0);
                pb.line_to(18.5, 4.0);
                pb.cubic_to(19.9, 4.0, 21.0, 5.1, 21.0, 6.5);
                pb.line_to(21.0, 17.5);
                pb.cubic_to(21.0, 18.9, 19.9, 20.0, 18.5, 20.0);
                pb.line_to(14.0, 20.0);
                arc(&mut pb, 3.0, 20.0, 7.0, -std::f32::consts::FRAC_PI_2, 0.0, true);
                arc(&mut pb, 3.0, 20.0, 3.5, -std::f32::consts::FRAC_PI_2, 0.0, true);
            }
        }
        let k = size / 24.0;
        let local = Transform::from_row(k, 0.0, 0.0, k, x, y);
        if let Some(p) = pb.finish() {
            if filled_path {
                let paint = Paint { shader: Shader::SolidColor(c), anti_alias: true, ..Default::default() };
                let t = local.post_concat(self.t());
                self.pix.fill_path(&p, &paint, FillRule::Winding, t, None);
            } else {
                self.stroke(&p, c, width, local);
            }
        }
        for (cx, cy, r) in filled {
            if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
                let paint = Paint { shader: Shader::SolidColor(c), anti_alias: true, ..Default::default() };
                let t = local.post_concat(self.t());
                self.pix.fill_path(&p, &paint, FillRule::Winding, t, None);
            }
        }
    }
}
