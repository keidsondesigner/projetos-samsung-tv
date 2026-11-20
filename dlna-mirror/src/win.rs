//! Chamadas Win32 mínimas (sem crates extras): DPI awareness e posição do cursor.

#[cfg(windows)]
mod imp {
    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct CursorInfo {
        cb_size: u32,
        flags: u32,
        h_cursor: isize,
        pt_screen_pos: Point,
    }

    const CURSOR_SHOWING: u32 = 0x0000_0001;
    const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorInfo(pci: *mut CursorInfo) -> i32;
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
        fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
    }

    /// Abre o painel "Transmitir" do Windows (Win+K) — espelhamento Miracast nativo,
    /// de baixa latência, que a TV Samsung aceita via "Screen Mirroring".
    pub fn open_cast_flyout() {
        const VK_LWIN: u8 = 0x5B;
        const VK_K: u8 = 0x4B;
        const KEYUP: u32 = 0x0002;
        unsafe {
            keybd_event(VK_LWIN, 0, 0, 0);
            keybd_event(VK_K, 0, 0, 0);
            keybd_event(VK_K, 0, KEYUP, 0);
            keybd_event(VK_LWIN, 0, KEYUP, 0);
        }
    }

    /// Faz o processo enxergar pixels físicos (senão, com escala 125%/150%,
    /// a captura e o cursor ficam em coordenadas "virtualizadas").
    pub fn init_dpi() {
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    }

    /// Posição do cursor em coordenadas da área de trabalho virtual, se visível.
    pub fn cursor_pos() -> Option<(i32, i32)> {
        let mut ci = CursorInfo {
            cb_size: std::mem::size_of::<CursorInfo>() as u32,
            flags: 0,
            h_cursor: 0,
            pt_screen_pos: Point::default(),
        };
        let ok = unsafe { GetCursorInfo(&mut ci) } != 0;
        (ok && ci.flags & CURSOR_SHOWING != 0).then_some((ci.pt_screen_pos.x, ci.pt_screen_pos.y))
    }
}

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
pub fn init_dpi() {}

#[cfg(not(windows))]
pub fn open_cast_flyout() {
    eprintln!("Miracast (Win+K) só existe no Windows");
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn cursor_pos() -> Option<(i32, i32)> {
    None
}
