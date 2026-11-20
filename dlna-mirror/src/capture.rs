//! Fontes de quadros: captura do monitor (Windows, via xcap) ou padrão de teste.

use anyhow::Result;
use tiny_skia::Pixmap;

use crate::compose::TestPattern;

pub struct SourceFrame {
    pub pixmap: Pixmap,
    /// Posição do cursor em pixels da imagem capturada (None = fora do monitor/oculto).
    pub cursor: Option<(f32, f32)>,
}

pub trait Source {
    fn grab(&mut self) -> Result<SourceFrame>;
}

impl Source for TestPattern {
    fn grab(&mut self) -> Result<SourceFrame> {
        let (pixmap, cursor) = self.render();
        Ok(SourceFrame { pixmap, cursor: Some(cursor) })
    }
}

/// Monitor disponível para captura.
#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

impl std::fmt::Display for MonitorInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {} {}x{}{}", self.index, self.name, self.width, self.height, if self.primary { " (principal)" } else { "" })
    }
}

#[cfg(windows)]
pub use windows_impl::{ScreenSource, list_monitors};

#[cfg(windows)]
mod windows_impl {
    use super::{Source, SourceFrame};
    use anyhow::{Context, Result, anyhow, bail};
    use tiny_skia::{IntSize, Pixmap};
    use xcap::Monitor;

    pub struct ScreenSource {
        monitor: Monitor,
        origin: (i32, i32),
        size: (u32, u32),
    }

    fn describe(i: usize, m: &Monitor) -> String {
        format!(
            "[{i}] {} {}x{} em ({}, {}){}",
            m.name().unwrap_or_else(|_| "?".into()),
            m.width().unwrap_or(0),
            m.height().unwrap_or(0),
            m.x().unwrap_or(0),
            m.y().unwrap_or(0),
            if m.is_primary().unwrap_or(false) { " (principal)" } else { "" }
        )
    }

    pub fn list_monitors() -> Result<Vec<super::MonitorInfo>> {
        let ms = Monitor::all().map_err(|e| anyhow!("xcap: {e}"))?;
        Ok(ms
            .iter()
            .enumerate()
            .map(|(index, m)| super::MonitorInfo {
                index,
                name: m.name().unwrap_or_else(|_| format!("Monitor {}", index + 1)),
                width: m.width().unwrap_or(0),
                height: m.height().unwrap_or(0),
                primary: m.is_primary().unwrap_or(false),
            })
            .collect())
    }

    impl ScreenSource {
        /// `index`: None = monitor principal.
        pub fn open(index: Option<usize>) -> Result<(Self, String)> {
            let ms = Monitor::all().map_err(|e| anyhow!("xcap: {e}"))?;
            if ms.is_empty() {
                bail!("nenhum monitor encontrado");
            }
            let i = match index {
                Some(i) if i < ms.len() => i,
                Some(i) => bail!("monitor {i} não existe (há {}; use --list)", ms.len()),
                None => ms.iter().position(|m| m.is_primary().unwrap_or(false)).unwrap_or(0),
            };
            let desc = describe(i, &ms[i]);
            let monitor = ms.into_iter().nth(i).unwrap();
            let origin = (monitor.x().map_err(|e| anyhow!("{e}"))?, monitor.y().map_err(|e| anyhow!("{e}"))?);
            let size = (monitor.width().map_err(|e| anyhow!("{e}"))?, monitor.height().map_err(|e| anyhow!("{e}"))?);
            Ok((Self { monitor, origin, size }, desc))
        }
    }

    impl Source for ScreenSource {
        fn grab(&mut self) -> Result<SourceFrame> {
            let img = self.monitor.capture_image().map_err(|e| anyhow!("captura falhou: {e}"))?;
            let (w, h) = (img.width(), img.height());
            let mut data = img.into_raw();
            // tiny-skia usa RGBA pré-multiplicado; a tela é opaca, então alpha = 255.
            for px in data.chunks_exact_mut(4) {
                px[3] = 255;
            }
            let size = IntSize::from_wh(w, h).context("captura vazia")?;
            let pixmap = Pixmap::from_vec(data, size).context("buffer de captura inválido")?;

            let cursor = crate::win::cursor_pos().and_then(|(cx, cy)| {
                let sx = w as f32 / self.size.0.max(1) as f32;
                let sy = h as f32 / self.size.1.max(1) as f32;
                let x = (cx - self.origin.0) as f32 * sx;
                let y = (cy - self.origin.1) as f32 * sy;
                (x >= 0.0 && y >= 0.0 && x < w as f32 && y < h as f32).then_some((x, y))
            });
            Ok(SourceFrame { pixmap, cursor })
        }
    }
}

#[cfg(not(windows))]
pub struct ScreenSource;

#[cfg(not(windows))]
impl ScreenSource {
    pub fn open(_index: Option<usize>) -> Result<(Self, String)> {
        anyhow::bail!("a captura de tela real só está implementada no Windows; use --test-pattern")
    }
}

#[cfg(not(windows))]
impl Source for ScreenSource {
    fn grab(&mut self) -> Result<SourceFrame> {
        unreachable!()
    }
}

#[cfg(not(windows))]
pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    Ok(Vec::new()) // captura real só no Windows
}
