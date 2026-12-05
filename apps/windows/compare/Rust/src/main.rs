//! The main screen of the design canvas, drawn by hand: a Win32 window with no caption of its
//! own, Direct2D for shapes, DirectWrite for words. Everything WinUI gives as a control (the
//! window's buttons, a row's hover and choice, the pills) is drawn and hit-tested here.
//!
//! `--log FILE` writes how long the first frame took from the process's start.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("A Windows program: build it with --target x86_64-pc-windows-msvc.");
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    win::run()
}

#[cfg(windows)]
mod win {
    use std::cell::RefCell;

    use serde_json::Value;
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::Win32::Graphics::Dwm::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    use windows::Win32::UI::HiDpi::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::*;
    use windows_numerics::{Matrix3x2, Vector2};

    const DEMO: &str = include_str!("../../demo.json");
    const FONTS: [&[u8]; 6] = [
        include_bytes!("../../Fonts/Barlow-Regular.ttf"),
        include_bytes!("../../Fonts/Barlow-Medium.ttf"),
        include_bytes!("../../Fonts/Barlow-SemiBold.ttf"),
        include_bytes!("../../Fonts/BarlowSemiCondensed-Regular.ttf"),
        include_bytes!("../../Fonts/BarlowSemiCondensed-Medium.ttf"),
        include_bytes!("../../Fonts/BarlowSemiCondensed-SemiBold.ttf"),
    ];

    // The family's palette (Theme.swift).
    const GROUND: u32 = 0x0B1217;
    const PORCELAIN: u32 = 0xE8EDEA;
    const MIST: u32 = 0xB2BFC3;
    const MIST_DIM: u32 = 0x7F9197;
    const BRASS: u32 = 0xC9A45C;
    const PATINA: u32 = 0x5FB3A3;
    const ALARM: u32 = 0xE5625E;
    const WHITE: u32 = 0xFFFFFF;

    // The canvas's geometry, in device-independent pixels.
    const W: f32 = 1280.0;
    const H: f32 = 800.0;
    const HEADER: f32 = 60.0;
    const CAPTION_W: f32 = 46.0;
    const CAPTION_H: f32 = 48.0;
    const LEFT: f32 = 44.0;
    const INSPECTOR_W: f32 = 372.0;
    const RIGHT_PAD: f32 = 36.0;
    const ROW_H: f32 = 40.0;
    /// The list's columns after the name, as the canvas's grid: size, pieces, done, down, up, left.
    const COLS: [f32; 6] = [62.0, 112.0, 38.0, 70.0, 70.0, 50.0];
    const COL_GAP: f32 = 12.0;

    #[derive(Clone, Copy, PartialEq)]
    enum Face {
        Text,
        Medium,
        Bold,
        Figures,
        FiguresBold,
        Icons,
    }

    impl Face {
        fn family(self) -> &'static str {
            match self {
                Face::Text => "Barlow",
                Face::Medium => "Barlow Medium",
                Face::Bold => "Barlow SemiBold",
                Face::Figures => "Barlow Semi Condensed Medium",
                Face::FiguresBold => "Barlow Semi Condensed SemiBold",
                Face::Icons => "Segoe Fluent Icons",
            }
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Hit {
        Caption,
        Min,
        Max,
        Close,
        Row(usize),
        Control,
    }

    fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a,
        }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
        D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
    }

    fn v(x: f32, y: f32) -> Vector2 {
        Vector2 { X: x, Y: y }
    }

    /// The canvas's random cells (mulberry32), the same as the C# one, so both draw the same strip.
    fn cells(kind: &str, frac: f64, seed: u32) -> Vec<u8> {
        let mut a = seed;
        let mut r = move || {
            a = a.wrapping_add(0x6D2B_79F5);
            let mut t = a;
            t = (t ^ (t >> 15)).wrapping_mul(t | 1);
            t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
            (t ^ (t >> 14)) as f64 / 4_294_967_296.0
        };
        let run = (frac * 32.0).round() as usize;
        (0..32)
            .map(|i| match kind {
                "full" => b'h',
                "order" if i < run => b'h',
                "order" if i == run => b'p',
                "order" => b' ',
                _ => {
                    if r() < frac {
                        b'h'
                    } else if r() < 0.06 {
                        b'p'
                    } else {
                        b' '
                    }
                }
            })
            .collect()
    }

    fn metrics(l: &IDWriteTextLayout) -> DWRITE_TEXT_METRICS {
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = l.GetMetrics(&mut m);
        }
        m
    }

    struct App {
        hwnd: HWND,
        d2d: ID2D1Factory,
        dw: IDWriteFactory5,
        fonts: IDWriteFontCollection1,
        icons: Option<String>,
        rt: Option<ID2D1HwndRenderTarget>,
        brush: Option<ID2D1SolidColorBrush>,
        demo: Value,
        selected: usize,
        hover: Option<Hit>,
        pressed: Option<Hit>,
        hits: Vec<(D2D_RECT_F, Hit)>,
        log: Option<String>,
        ready: bool,
    }

    thread_local! {
        static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    }

    fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
        APP.with(|a| a.borrow_mut().as_mut().map(f))
    }

    fn since_start_ms() -> i64 {
        unsafe {
            let (mut created, mut exited, mut kernel, mut user) = Default::default();
            if GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user).is_err() {
                return -1;
            }
            let now = windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime();
            let t = |f: FILETIME| ((f.dwHighDateTime as i64) << 32) | f.dwLowDateTime as i64;
            (t(now) - t(created)) / 10_000
        }
    }

    impl App {
        fn new(hwnd: HWND, log: Option<String>) -> Result<Self> {
            unsafe {
                let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                let dw: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                // Barlow from inside the program: no files beside it, nothing installed.
                let loader = dw.CreateInMemoryFontFileLoader()?;
                dw.RegisterFontFileLoader(&loader)?;
                let builder: IDWriteFontSetBuilder1 = dw.CreateFontSetBuilder()?.cast()?;
                for bytes in FONTS {
                    let file = loader.CreateInMemoryFontFileReference(&dw, bytes.as_ptr().cast(), bytes.len() as u32, None)?;
                    builder.AddFontFile(&file)?;
                }
                let fonts = dw.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?;
                // Windows 11's icons, or Windows 10's where those are missing.
                let mut system = None;
                dw.GetSystemFontCollection(false, &mut system, false)?;
                let icons = system.and_then(|s| {
                    ["Segoe Fluent Icons", "Segoe MDL2 Assets"].into_iter().find(|name| {
                        let (mut index, mut exists) = (0u32, BOOL(0));
                        s.FindFamilyName(&HSTRING::from(*name), &mut index, &mut exists).is_ok() && exists.as_bool()
                    })
                });
                Ok(App {
                    hwnd,
                    d2d,
                    dw,
                    fonts,
                    icons: icons.map(str::to_owned),
                    rt: None,
                    brush: None,
                    demo: serde_json::from_str(DEMO).expect("demo.json"),
                    selected: 1,
                    hover: None,
                    pressed: None,
                    hits: Vec::new(),
                    log,
                    ready: false,
                })
            }
        }

        fn target(&mut self) -> Result<ID2D1HwndRenderTarget> {
            if let Some(rt) = &self.rt {
                return Ok(rt.clone());
            }
            unsafe {
                let mut client = RECT::default();
                GetClientRect(self.hwnd, &mut client)?;
                let dpi = GetDpiForWindow(self.hwnd) as f32;
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: dpi,
                    dpiY: dpi,
                    ..Default::default()
                };
                let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd: self.hwnd,
                    pixelSize: D2D_SIZE_U { width: client.right as u32, height: client.bottom as u32 },
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                };
                let rt = self.d2d.CreateHwndRenderTarget(&props, &hwnd_props)?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                self.brush = Some(rt.CreateSolidColorBrush(&rgba(WHITE, 1.0), None)?);
                self.rt = Some(rt.clone());
                Ok(rt)
            }
        }

        fn paint(&mut self) -> Result<()> {
            let rt = self.target()?;
            self.hits.clear();
            unsafe {
                rt.BeginDraw();
                rt.SetTransform(&Matrix3x2::identity());
                self.draw(&rt)?;
                if let Err(e) = rt.EndDraw(None, None) {
                    if e.code() == D2DERR_RECREATE_TARGET {
                        self.rt = None;
                        return Ok(());
                    }
                    return Err(e);
                }
            }
            if !self.ready {
                self.ready = true;
                if let Some(log) = &self.log {
                    let _ = std::fs::write(log, format!("Ready: {} ms from the process's start to the first frame\n", since_start_ms()));
                }
            }
            Ok(())
        }

        // --- drawing helpers -------------------------------------------------------------

        fn brush(&self, hex: u32, a: f32) -> ID2D1SolidColorBrush {
            let b = self.brush.clone().expect("brush");
            unsafe { b.SetColor(&rgba(hex, a)) };
            b
        }

        fn fill(&self, rt: &ID2D1HwndRenderTarget, r: D2D_RECT_F, radius: f32, hex: u32, a: f32) {
            unsafe { rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &self.brush(hex, a)) };
        }

        fn stroke(&self, rt: &ID2D1HwndRenderTarget, r: D2D_RECT_F, radius: f32, hex: u32, a: f32, width: f32) {
            let h = width / 2.0;
            let r = D2D_RECT_F { left: r.left + h, top: r.top + h, right: r.right - h, bottom: r.bottom - h };
            unsafe { rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius - h, radiusY: radius - h }, &self.brush(hex, a), width, None) };
        }

        /// A pane of the design's glass: slate, translucent, a fine edge and a lit rim at the top.
        fn glass(&self, rt: &ID2D1HwndRenderTarget, r: D2D_RECT_F, radius: f32) {
            self.fill(rt, r, radius, 0x1E2A33, 0.62);
            self.stroke(rt, r, radius, WHITE, 0.13, 1.0);
            unsafe {
                rt.PushAxisAlignedClip(&D2D_RECT_F { bottom: r.top + radius.min(8.0), ..r }, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                let inner = D2D_RECT_F { left: r.left + 1.0, top: r.top + 1.0, right: r.right - 1.0, bottom: r.bottom - 1.0 };
                rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inner, radiusX: radius - 1.0, radiusY: radius - 1.0 }, &self.brush(WHITE, 0.12), 1.0, None);
                rt.PopAxisAlignedClip();
            }
        }

        fn layout(&self, s: &str, face: Face, size: f32, max_w: f32) -> Result<IDWriteTextLayout> {
            unsafe {
                let family = match face {
                    Face::Icons => HSTRING::from(self.icons.as_deref().unwrap_or("Segoe MDL2 Assets")),
                    _ => HSTRING::from(face.family()),
                };
                let format = if face == Face::Icons {
                    self.dw.CreateTextFormat(&family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?
                } else {
                    self.dw.CreateTextFormat(&family, &self.fonts, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?
                };
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                let sign = self.dw.CreateEllipsisTrimmingSign(&format)?;
                format.SetTrimming(&trimming, &sign)?;
                let text: Vec<u16> = s.encode_utf16().collect();
                self.dw.CreateTextLayout(&text, &format, max_w, 200.0)
            }
        }

        fn measure(&self, s: &str, face: Face, size: f32) -> f32 {
            self.layout(s, face, size, 4000.0)
                .map(|l| metrics(&l).widthIncludingTrailingWhitespace)
                .unwrap_or(0.0)
        }

        /// Words with their line's middle at `cy`; `align` 0 left of x, 1 right of x (x is the
        /// right edge), 0.5 centred. Gives back the width they took.
        #[allow(clippy::too_many_arguments)]
        fn text(&self, rt: &ID2D1HwndRenderTarget, s: &str, face: Face, size: f32, hex: u32, a: f32, x: f32, cy: f32, max_w: f32, align: f32) -> f32 {
            let Ok(l) = self.layout(s, face, size, max_w) else { return 0.0 };
            let m = metrics(&l);
            let w = m.width.min(max_w);
            let left = x - w * align;
            unsafe { rt.DrawTextLayout(v(left.round(), (cy - m.height / 2.0).round()), &l, &self.brush(hex, a), D2D1_DRAW_TEXT_OPTIONS_NONE) };
            w
        }

        fn icon(&self, rt: &ID2D1HwndRenderTarget, glyph: char, size: f32, hex: u32, a: f32, cx: f32, cy: f32) {
            self.text(rt, &glyph.to_string(), Face::Icons, size, hex, a, cx, cy, 100.0, 0.5);
        }

        /// A row of pills in a capsule of glass; the first is chosen. Gives back the capsule's width.
        fn pills(&mut self, rt: &ID2D1HwndRenderTarget, items: &[(String, String)], x: f32, y: f32, h: f32, size: f32, pad: f32, chosen: usize) -> f32 {
            let widths: Vec<f32> = items
                .iter()
                .map(|(label, count)| {
                    let mut w = self.measure(label, Face::Medium, size) + pad * 2.0;
                    if !count.is_empty() {
                        w += 7.0 + self.measure(count, Face::Figures, size - 1.0);
                    }
                    w
                })
                .collect();
            let total = widths.iter().sum::<f32>() + 2.0 * (items.len() as f32 - 1.0) + 6.0;
            self.glass(rt, rect(x, y, total, h), h / 2.0);
            let mut px = x + 3.0;
            let cy = y + h / 2.0;
            for (i, ((label, count), w)) in items.iter().zip(&widths).enumerate() {
                let bad = label == "Errors";
                if i == chosen {
                    self.fill(rt, rect(px, y + 3.0, *w, h - 6.0), (h - 6.0) / 2.0, WHITE, 0.14);
                }
                let (fg, fa) = if bad { (ALARM, 1.0) } else if i == chosen { (PORCELAIN, 1.0) } else { (MIST, 1.0) };
                let lw = self.text(rt, label, Face::Medium, size, fg, fa, px + pad, cy, 400.0, 0.0);
                if !count.is_empty() {
                    let ch = if bad { ALARM } else if i == chosen { MIST } else { MIST_DIM };
                    self.text(rt, count, Face::Figures, size - 1.0, ch, 1.0, px + pad + lw + 7.0, cy + 0.5, 100.0, 0.0);
                }
                self.hits.push((rect(px, y, *w, h), Hit::Control));
                px += w + 2.0;
            }
            total
        }

        /// A key: a capsule of glass with an icon and/or words. Gives back its width.
        fn key(&mut self, rt: &ID2D1HwndRenderTarget, glyph: Option<char>, label: &str, x: f32, y: f32, h: f32, size: f32, align_right: bool) -> f32 {
            let lw = if label.is_empty() { 0.0 } else { self.measure(label, Face::Medium, size) };
            let w = if label.is_empty() { h } else { lw + 28.0 + if glyph.is_some() { 23.0 } else { 0.0 } };
            let x = if align_right { x - w } else { x };
            self.glass(rt, rect(x, y, w, h), h / 2.0);
            let cy = y + h / 2.0;
            match glyph {
                Some(g) if label.is_empty() => self.icon(rt, g, 15.0, PORCELAIN, 1.0, x + w / 2.0, cy),
                Some(g) => {
                    self.icon(rt, g, 14.0, PORCELAIN, 1.0, x + 14.0 + 7.0, cy);
                    self.text(rt, label, Face::Medium, size, PORCELAIN, 1.0, x + 14.0 + 23.0, cy, 400.0, 0.0);
                }
                None => {
                    self.text(rt, label, Face::Medium, size, PORCELAIN, 1.0, x + 14.0, cy, 400.0, 0.0);
                }
            }
            self.hits.push((rect(x, y, w, h), Hit::Control));
            w
        }

        fn radial(&self, rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, rx: f32, ry: f32, hex: u32, a: f32, stop: f32) -> Result<()> {
            unsafe {
                let stops = [
                    D2D1_GRADIENT_STOP { position: 0.0, color: rgba(hex, a) },
                    D2D1_GRADIENT_STOP { position: stop, color: rgba(hex, 0.0) },
                ];
                let collection = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let brush = rt.CreateRadialGradientBrush(
                    &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: v(cx, cy), gradientOriginOffset: v(0.0, 0.0), radiusX: rx, radiusY: ry },
                    None,
                    &collection,
                )?;
                rt.FillRectangle(&rect(0.0, 0.0, W * 2.0, H * 2.0), &brush);
            }
            Ok(())
        }

        fn vertical(&self, rt: &ID2D1HwndRenderTarget, r: D2D_RECT_F, top: D2D1_COLOR_F, bottom: D2D1_COLOR_F, at: f32, radius: f32) -> Result<()> {
            unsafe {
                let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: top }, D2D1_GRADIENT_STOP { position: at, color: bottom }];
                let collection = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let brush = rt.CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v(0.0, r.top), endPoint: v(0.0, r.bottom) },
                    None,
                    &collection,
                )?;
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &brush);
            }
            Ok(())
        }

        // --- the screen ------------------------------------------------------------------

        fn draw(&mut self, rt: &ID2D1HwndRenderTarget) -> Result<()> {
            let size = unsafe { rt.GetSize() };
            let (w, h) = (size.width, size.height);
            unsafe { rt.Clear(Some(&rgba(GROUND, 1.0))) };
            // The ground, lit by what the client is doing.
            self.radial(rt, 260.0, 240.0, 640.0, 480.0, BRASS, 0.20, 0.7)?;
            self.radial(rt, 1120.0, 160.0, 760.0, 520.0, 0x223A60, 0.42, 0.72)?;
            self.radial(rt, 1040.0, 820.0, 700.0, 520.0, PATINA, 0.16, 0.7)?;

            self.header(rt, w)?;
            let list_w = w - LEFT - RIGHT_PAD - INSPECTOR_W - 36.0;
            self.list(rt, list_w, h)?;
            self.session(rt, list_w, h)?;
            self.inspector(rt, w - RIGHT_PAD - INSPECTOR_W)?;
            self.caption_buttons(rt, w);
            Ok(())
        }

        fn header(&mut self, rt: &ID2D1HwndRenderTarget, w: f32) -> Result<()> {
            let cy = HEADER / 2.0;
            let mark = self.text(rt, "BitSpring Torrent", Face::FiguresBold, 19.0, PORCELAIN, 1.0, 20.0, cy, 400.0, 0.0);
            let tabs = [("Transfers".to_owned(), String::new()), ("Feeds".to_owned(), "3 new".to_owned())];
            self.pills(rt, &tabs, 20.0 + mark + 14.0, cy - 19.0, 38.0, 14.0, 15.0, 0);
            // The keys, left of the window's own buttons.
            let mut x = w - CAPTION_W * 3.0 - 12.0;
            x -= self.key(rt, Some('\u{E713}'), "", x, cy - 18.0, 36.0, 14.0, true) + 10.0;
            x -= self.key(rt, Some('\u{E71B}'), "Magnet", x, cy - 18.0, 36.0, 14.0, true) + 10.0;
            self.key(rt, Some('\u{E710}'), "Add", x, cy - 18.0, 36.0, 14.0, true);
            Ok(())
        }

        fn caption_buttons(&mut self, rt: &ID2D1HwndRenderTarget, w: f32) {
            let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
            let buttons = [
                (Hit::Min, '\u{E921}'),
                (Hit::Max, if maximized { '\u{E923}' } else { '\u{E922}' }),
                (Hit::Close, '\u{E8BB}'),
            ];
            for (i, (hit, glyph)) in buttons.into_iter().enumerate() {
                let r = rect(w - CAPTION_W * (3 - i) as f32, 0.0, CAPTION_W, CAPTION_H);
                if self.hover == Some(hit) {
                    if hit == Hit::Close {
                        unsafe { rt.FillRectangle(&r, &self.brush(0xC42B1C, 1.0)) };
                    } else {
                        unsafe { rt.FillRectangle(&r, &self.brush(WHITE, 0.12)) };
                    }
                }
                self.icon(rt, glyph, 10.0, PORCELAIN, 1.0, r.left + CAPTION_W / 2.0, CAPTION_H / 2.0);
                self.hits.push((r, hit));
            }
            // Everything else in the header that is not a control drags the window.
            self.hits.push((rect(0.0, 0.0, w, HEADER), Hit::Caption));
        }

        fn list(&mut self, rt: &ID2D1HwndRenderTarget, list_w: f32, h: f32) -> Result<()> {
            let top = HEADER + 14.0;
            // The bar: filters, search, category.
            let filters: Vec<(String, String)> = self.demo["filters"]
                .as_array()
                .map(|a| a.iter().map(|f| (f[0].as_str().unwrap_or("").to_owned(), f[1].as_str().unwrap_or("").to_owned())).collect())
                .unwrap_or_default();
            let fw = self.pills(rt, &filters, LEFT, top, 34.0, 13.5, 12.0, 0);
            let sx = LEFT + fw + 12.0;
            self.glass(rt, rect(sx, top, 190.0, 34.0), 17.0);
            self.text(rt, "Search", Face::Text, 13.5, MIST_DIM, 1.0, sx + 13.0, top + 17.0, 150.0, 0.0);
            self.icon(rt, '\u{E721}', 13.0, MIST, 1.0, sx + 190.0 - 20.0, top + 17.0);
            self.hits.push((rect(sx, top, 190.0, 34.0), Hit::Control));
            let cx = sx + 190.0 + 12.0;
            let cw = self.measure("Any category", Face::Text, 13.5) + 28.0 + 22.0;
            self.glass(rt, rect(cx, top, cw, 34.0), 17.0);
            self.text(rt, "Any category", Face::Text, 13.5, MIST, 1.0, cx + 14.0, top + 17.0, 300.0, 0.0);
            self.icon(rt, '\u{E70D}', 10.0, MIST, 1.0, cx + cw - 18.0, top + 17.0);
            self.hits.push((rect(cx, top, cw, 34.0), Hit::Control));

            // The columns
            let pad_l = 10.0;
            let pad_r = 12.0;
            let fixed: f32 = COLS.iter().sum::<f32>() + COL_GAP * 7.0 + 18.0;
            let name_w = list_w - pad_l - pad_r - fixed;
            let mut xs = vec![LEFT + pad_l + 18.0 + COL_GAP];
            let mut x = xs[0] + name_w + COL_GAP;
            for c in COLS {
                xs.push(x);
                x += c + COL_GAP;
            }
            let head_y = top + 34.0 + 18.0;
            let head_cy = head_y + 7.0;
            self.text(rt, "Name", Face::Text, 12.0, MIST_DIM, 1.0, xs[0], head_cy, 100.0, 0.0);
            for (i, label) in ["Size", "Pieces", "Done", "Down", "Up", "Left"].iter().enumerate() {
                let (x, align) = if *label == "Pieces" { (xs[i + 1], 0.0) } else { (xs[i + 1] + COLS[i], 1.0) };
                self.text(rt, label, Face::Text, 12.0, MIST_DIM, 1.0, x, head_cy, 100.0, align);
            }
            let rule_y = head_y + 21.0;
            unsafe { rt.FillRectangle(&rect(LEFT, rule_y, list_w, 1.0), &self.brush(WHITE, 0.08)) };

            // The rows
            let rows = self.demo["rows"].as_array().cloned().unwrap_or_default();
            let mut y = rule_y + 5.0;
            for (i, row) in rows.iter().enumerate() {
                if y + ROW_H > h {
                    break;
                }
                let s = |k: &str| row[k].as_str().unwrap_or("").to_owned();
                let r = rect(LEFT, y, list_w, ROW_H);
                let chosen = i == self.selected;
                if chosen {
                    self.fill(rt, r, 9.0, WHITE, 0.075);
                    // Windows' selection mark, in brass.
                    self.fill(rt, rect(LEFT + 1.0, y + 12.0, 3.0, 16.0), 1.5, BRASS, 1.0);
                } else if self.hover == Some(Hit::Row(i)) {
                    self.fill(rt, r, 9.0, WHITE, 0.06);
                } else if i > 0 && i != self.selected + 1 {
                    unsafe { rt.FillRectangle(&rect(LEFT + 10.0, y, list_w - 22.0, 1.0), &self.brush(WHITE, 0.055)) };
                }
                self.hits.push((r, Hit::Row(i)));
                let cy = y + ROW_H / 2.0;
                let tone = s("tone");
                let (glyph, color) = match tone.as_str() {
                    "down" => ('\u{E896}', BRASS),
                    "up" => ('\u{E898}', PATINA),
                    "done" => ('\u{E73E}', PORCELAIN),
                    "bad" => ('\u{E783}', ALARM),
                    _ if s("eta") == "paused" => ('\u{E769}', MIST_DIM),
                    _ => ('\u{E823}', MIST_DIM),
                };
                self.icon(rt, glyph, 14.0, color, 1.0, LEFT + pad_l + 9.0, cy);
                // The name gives way to its category, which always shows.
                let cat = s("cat");
                let cat_w = self.measure(&cat, Face::Text, 12.5);
                let name_color = if tone == "idle" { MIST } else { PORCELAIN };
                let nw = self.text(rt, &s("name"), Face::Medium, 14.0, name_color, 1.0, xs[0], cy, (name_w - cat_w - 9.0).max(0.0), 0.0);
                self.text(rt, &cat, Face::Text, 12.5, MIST_DIM, 1.0, xs[0] + nw + 9.0, cy + 1.0, cat_w + 1.0, 0.0);
                self.text(rt, &s("size"), Face::Figures, 13.5, MIST, 1.0, xs[1] + COLS[0], cy, COLS[0], 1.0);
                // The strip: 32 cells of what has arrived.
                let cells = cells(&s("strip"), row["frac"].as_f64().unwrap_or(0.0), row["seed"].as_u64().unwrap_or(0) as u32);
                let cw = (COLS[1] - 1.5 * 31.0) / 32.0;
                for (k, c) in cells.iter().enumerate() {
                    let (hex, a) = match c {
                        b'h' => (BRASS, 1.0),
                        b'p' => (BRASS, 0.38),
                        _ => (WHITE, 0.09),
                    };
                    self.fill(rt, rect(xs[2] + k as f32 * (cw + 1.5), cy - 4.0, cw, 8.0), 1.0, hex, a);
                }
                self.text(rt, &s("pct"), Face::Figures, 13.5, MIST, 1.0, xs[3] + COLS[2], cy, 60.0, 1.0);
                let problem = s("problem");
                if !problem.is_empty() {
                    let span = COLS[3] + COLS[4] + COLS[5] + COL_GAP * 2.0;
                    self.text(rt, &problem, Face::Text, 13.0, ALARM, 1.0, xs[4], cy, span, 0.0);
                } else {
                    self.text(rt, &s("down"), Face::Figures, 13.5, BRASS, 1.0, xs[4] + COLS[3], cy, COLS[3], 1.0);
                    self.text(rt, &s("up"), Face::Figures, 13.5, PATINA, 1.0, xs[5] + COLS[4], cy, COLS[4], 1.0);
                    self.text(rt, &s("eta"), Face::Figures, 13.5, MIST, 1.0, xs[6] + COLS[5], cy, COLS[5], 1.0);
                }
                y += ROW_H;
            }
            Ok(())
        }

        fn session(&mut self, rt: &ID2D1HwndRenderTarget, list_w: f32, h: f32) -> Result<()> {
            // The list fades under the bar.
            self.vertical(rt, rect(0.0, h - 140.0, LEFT + list_w, 140.0), rgba(GROUND, 0.0), rgba(GROUND, 0.94), 0.62, 0.0)?;
            let y = h - 18.0 - 58.0;
            let r = rect(LEFT, y, list_w, 58.0);
            self.glass(rt, r, 20.0);
            let cy = y + 29.0;
            let s = self.demo["session"].clone();
            let st = |k: &str| s[k].as_str().unwrap_or("").to_owned();
            // The last minute's speeds.
            for (key, hex) in [("sparkUp", PATINA), ("sparkDown", BRASS)] {
                let vals: Vec<f32> = s[key].as_array().map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect()).unwrap_or_default();
                self.spark(rt, &vals, LEFT + 16.0, cy - 15.0, hex)?;
            }
            let mut x = LEFT + 16.0 + 120.0 + 16.0;
            for (big, of, hex, arrow) in [(st("down"), st("downOf"), BRASS, '↓'), (st("up"), st("upOf"), PATINA, '↑')] {
                let bw = self.text(rt, &format!("{arrow} {big}"), Face::FiguresBold, 17.0, hex, 1.0, x, cy - 8.0, 200.0, 0.0);
                let uw = self.text(rt, "MB/s", Face::Figures, 12.5, MIST, 1.0, x + bw + 3.0, cy - 7.0, 60.0, 0.0);
                let ow = self.text(rt, &of, Face::Text, 12.0, MIST_DIM, 1.0, x, cy + 10.0, 200.0, 0.0);
                x += (bw + 3.0 + uw).max(ow) + 16.0;
            }
            unsafe { rt.FillRectangle(&rect(x, cy - 13.0, 1.0, 26.0), &self.brush(WHITE, 0.12)) };
            x += 17.0;
            unsafe {
                rt.FillEllipse(&D2D1_ELLIPSE { point: v(x + 3.5, cy), radiusX: 3.5, radiusY: 3.5 }, &self.brush(PATINA, 1.0));
            }
            x += 14.0;
            for k in ["port", "dht", "peers"] {
                x += self.text(rt, &st(k), Face::Text, 13.0, MIST, 1.0, x, cy, 300.0, 0.0) + 16.0;
            }
            self.key(rt, None, &st("limits"), LEFT + list_w - 10.0, cy - 19.0, 38.0, 13.5, true);
            Ok(())
        }

        fn spark(&self, rt: &ID2D1HwndRenderTarget, vals: &[f32], x: f32, y: f32, hex: u32) -> Result<()> {
            if vals.len() < 2 {
                return Ok(());
            }
            let pt = |i: usize| v(x + i as f32 / (vals.len() - 1) as f32 * 120.0, y + 28.0 - vals[i] * 26.0);
            unsafe {
                let area = self.d2d.CreatePathGeometry()?;
                let sink = area.Open()?;
                sink.BeginFigure(pt(0), D2D1_FIGURE_BEGIN_FILLED);
                for i in 1..vals.len() {
                    sink.AddLine(pt(i));
                }
                sink.AddLine(v(x + 120.0, y + 30.0));
                sink.AddLine(v(x, y + 30.0));
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close()?;
                self.vertical_geometry(rt, &area, y, y + 30.0, hex)?;
                let line = self.d2d.CreatePathGeometry()?;
                let sink = line.Open()?;
                sink.BeginFigure(pt(0), D2D1_FIGURE_BEGIN_HOLLOW);
                for i in 1..vals.len() {
                    sink.AddLine(pt(i));
                }
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()?;
                rt.DrawGeometry(&line, &self.brush(hex, 1.0), 1.5, None);
            }
            Ok(())
        }

        fn vertical_geometry(&self, rt: &ID2D1HwndRenderTarget, g: &ID2D1PathGeometry, top: f32, bottom: f32, hex: u32) -> Result<()> {
            unsafe {
                let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: rgba(hex, 0.33) }, D2D1_GRADIENT_STOP { position: 1.0, color: rgba(hex, 0.0) }];
                let collection = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let brush = rt.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v(0.0, top), endPoint: v(0.0, bottom) }, None, &collection)?;
                rt.FillGeometry(g, &brush, None);
            }
            Ok(())
        }

        fn inspector(&mut self, rt: &ID2D1HwndRenderTarget, x: f32) -> Result<()> {
            let i = self.demo["inspector"].clone();
            let st = |v: &Value| v.as_str().unwrap_or("").to_owned();
            let mut y = HEADER + 14.0 + 2.0;
            // Where it is
            let cy = y + 8.0;
            self.icon(rt, '\u{E8B7}', 13.0, MIST, 1.0, x + 6.5, cy);
            let mut cx = x + 13.0 + 7.0;
            for (k, c) in i["crumbs"].as_array().cloned().unwrap_or_default().iter().enumerate() {
                let color = if k == 1 { MIST_DIM } else { MIST };
                cx += self.text(rt, &st(c), Face::Text, 13.0, color, 1.0, cx, cy, 300.0, 0.0) + 7.0;
            }
            y += 16.0 + 8.0;
            // The title: up to two lines, as the canvas lets it wrap.
            let title = st(&i["title"]);
            unsafe {
                let format = self.dw.CreateTextFormat(&HSTRING::from(Face::FiguresBold.family()), &self.fonts, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 28.0, w!("en-us"))?;
                let text: Vec<u16> = title.encode_utf16().collect();
                let l = self.dw.CreateTextLayout(&text, &format, INSPECTOR_W, 200.0)?;
                let m = metrics(&l);
                rt.DrawTextLayout(v(x, y), &l, &self.brush(PORCELAIN, 1.0), D2D1_DRAW_TEXT_OPTIONS_NONE);
                y += m.height + 6.0;
            }
            let mut fx = x;
            for (k, f) in i["facts"].as_array().cloned().unwrap_or_default().iter().enumerate() {
                let (face, color) = if k == 0 { (Face::Medium, PORCELAIN) } else { (Face::Text, MIST) };
                fx += self.text(rt, &st(f), face, 13.5, color, 1.0, fx, y + 9.0, 300.0, 0.0) + 14.0;
            }
            y += 18.0 + 16.0;

            // The instrument
            let mosaic = &i["mosaic"];
            let (columns, rows) = (mosaic["columns"].as_u64().unwrap_or(46) as usize, mosaic["rows"].as_u64().unwrap_or(9) as usize);
            let mosaic_h = rows as f32 * 6.5 - 1.5;
            let display_h = 12.0 + 52.0 + 13.0 + mosaic_h + 10.0 + 16.0 + 12.0;
            let inst_h = 13.0 + 18.0 + 11.0 + display_h + 10.0 + 18.0 + 14.0;
            self.glass(rt, rect(x, y, INSPECTOR_W, inst_h), 22.0);
            let ix = x + 16.0;
            let iw = INSPECTOR_W - 32.0;
            let mut iy = y + 13.0;
            unsafe { rt.FillEllipse(&D2D1_ELLIPSE { point: v(ix + 3.5, iy + 9.0), radiusX: 3.5, radiusY: 3.5 }, &self.brush(BRASS, 1.0)) };
            self.text(rt, &st(&i["state"]), Face::Bold, 14.0, BRASS, 1.0, ix + 16.0, iy + 9.0, 300.0, 0.0);
            self.text(rt, &st(&i["peers"]), Face::Text, 13.0, MIST, 1.0, ix + iw, iy + 9.0, 200.0, 1.0);
            iy += 18.0 + 11.0;
            // The display set into the glass
            let d = rect(ix, iy, iw, display_h);
            self.vertical(rt, d, rgba(0x03070C, 0.78), rgba(0x060B10, 0.66), 1.0, 13.0)?;
            self.stroke(rt, d, 13.0, WHITE, 0.05, 1.0);
            let dx = ix + 15.0;
            let dw = iw - 30.0;
            let mut dy = iy + 12.0;
            let rate_w = self.text(rt, &st(&i["rate"]), Face::FiguresBold, 50.0, PORCELAIN, 1.0, dx, dy + 26.0, 300.0, 0.0);
            self.text(rt, &st(&i["unit"]), Face::Figures, 18.0, MIST, 1.0, dx + rate_w + 5.0, dy + 36.0, 100.0, 0.0);
            let lw = self.text(rt, " left", Face::Text, 13.0, MIST, 1.0, dx + dw, dy + 28.0, 100.0, 1.0);
            self.text(rt, &st(&i["left"]), Face::FiguresBold, 17.0, PORCELAIN, 1.0, dx + dw - lw, dy + 27.0, 100.0, 1.0);
            let ow = self.text(rt, " to others", Face::Text, 13.0, MIST, 1.0, dx + dw, dy + 45.0, 100.0, 1.0);
            self.text(rt, &st(&i["upRate"]), Face::Figures, 13.0, PATINA, 1.0, dx + dw - ow, dy + 45.0, 100.0, 1.0);
            dy += 52.0 + 13.0;
            // The mosaic: every piece of the torrent, in order.
            let total = columns * rows;
            let got = (mosaic["frac"].as_f64().unwrap_or(0.0) * total as f64).round() as usize;
            let flight = mosaic["flight"].as_u64().unwrap_or(0) as usize;
            let cw = (dw - 1.5 * (columns as f32 - 1.0)) / columns as f32;
            for k in 0..total {
                let r = rect(dx + (k % columns) as f32 * (cw + 1.5), dy + (k / columns) as f32 * 6.5, cw, 5.0);
                if k < got {
                    self.fill(rt, r, 1.0, BRASS, 1.0);
                } else if k < got + flight {
                    self.fill(rt, r, 1.0, BRASS, 0.42);
                    self.stroke(rt, r, 1.0, 0xE8D7AA, 0.55, 1.0);
                } else {
                    self.fill(rt, r, 1.0, WHITE, 0.085);
                }
            }
            dy += mosaic_h + 10.0;
            let legend = i["legend"].as_array().cloned().unwrap_or_default();
            let n = legend.len();
            let widths: Vec<f32> = legend
                .iter()
                .map(|l| self.measure(&format!("{} ", st(&l[0])), Face::Text, 12.0) + self.measure(&st(&l[1]), Face::Figures, 13.0))
                .collect();
            let gap = if n > 1 { (dw - widths.iter().sum::<f32>()) / (n - 1) as f32 } else { 0.0 };
            let mut lx = dx;
            for (l, w) in legend.iter().zip(&widths) {
                let a = self.text(rt, &format!("{} ", st(&l[0])), Face::Text, 12.0, MIST_DIM, 1.0, lx, dy + 8.0, 200.0, 0.0);
                self.text(rt, &st(&l[1]), Face::Figures, 13.0, MIST, 1.0, lx + a, dy + 8.0, 200.0, 0.0);
                lx += w + gap;
            }
            iy += display_h + 10.0;
            self.text(rt, &st(&i["promise"]), Face::Text, 13.0, BRASS, 1.0, ix, iy + 9.0, iw, 0.0);
            y += inst_h + 14.0;

            // What can be done with it
            let watch = rect(x, y, INSPECTOR_W - 3.0 * 49.0, 40.0);
            self.fill(rt, watch, 20.0, 0x2A2618, 0.9);
            self.stroke(rt, watch, 20.0, BRASS, 1.0, 1.5);
            let label = "Watch in BitSpring Video";
            let lw = self.measure(label, Face::Medium, 14.5);
            let start = watch.left + (watch.right - watch.left - lw - 21.0) / 2.0;
            self.icon(rt, '\u{E768}', 12.0, BRASS, 1.0, start + 6.0, y + 20.0);
            self.text(rt, label, Face::Medium, 14.5, BRASS, 1.0, start + 21.0, y + 20.0, 300.0, 0.0);
            self.hits.push((watch, Hit::Control));
            let mut bx = watch.right + 9.0;
            for g in ['\u{E769}', '\u{E838}', '\u{E712}'] {
                self.key(rt, Some(g), "", bx, y, 40.0, 14.0, false);
                bx += 49.0;
            }
            y += 40.0 + 16.0;

            let tabs: Vec<(String, String)> = i["tabs"].as_array().map(|a| a.iter().map(|t| (st(&t[0]), st(&t[1]))).collect()).unwrap_or_default();
            self.pills(rt, &tabs, x, y, 32.0, 13.0, 12.0, 0);
            y += 32.0 + 8.0;

            for (k, f) in i["files"].as_array().cloned().unwrap_or_default().iter().enumerate() {
                if k > 0 {
                    unsafe { rt.FillRectangle(&rect(x, y, INSPECTOR_W, 1.0), &self.brush(WHITE, 0.055)) };
                }
                let cy = y + 19.0;
                let name = st(&f["name"]);
                let prio = f["prio"].as_u64().unwrap_or(1) as usize;
                self.icon(rt, if name.ends_with(".mp4") { '\u{E8B2}' } else { '\u{E8A5}' }, 14.0, MIST_DIM, 1.0, x + 6.0 + 8.0, cy);
                let size_w = self.text(rt, &st(&f["size"]), Face::Figures, 13.0, MIST, 1.0, x + INSPECTOR_W - 4.0 - 34.0 - 10.0, cy, 100.0, 1.0);
                let nx = x + 6.0 + 16.0 + 10.0;
                let room = INSPECTOR_W - 4.0 - 34.0 - 10.0 - size_w - 10.0 - (nx - x);
                let nw = self.text(rt, &name, Face::Text, 13.5, if prio == 0 { MIST_DIM } else { PORCELAIN }, 1.0, nx, cy, room, 0.0);
                if prio == 0 {
                    unsafe { rt.FillRectangle(&rect(nx, cy, nw, 1.0), &self.brush(WHITE, 0.25)) };
                }
                for b in 0..3 {
                    let (hex, a) = if b < prio { (PORCELAIN, 1.0) } else { (WHITE, 0.12) };
                    self.fill(rt, rect(x + INSPECTOR_W - 4.0 - 22.0 + b as f32 * 8.0, cy - 5.5, 6.0, 11.0), 1.5, hex, a);
                }
                y += 38.0;
            }
            Ok(())
        }

        fn hit(&self, x: f32, y: f32) -> Option<Hit> {
            self.hits
                .iter()
                .find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
                .map(|(_, h)| *h)
        }

        fn scale(&self) -> f32 {
            unsafe { GetDpiForWindow(self.hwnd) as f32 / 96.0 }
        }
    }

    fn client_point(hwnd: HWND, lparam: LPARAM, screen: bool) -> (f32, f32) {
        let mut p = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
        if screen {
            unsafe {
                let _ = ScreenToClient(hwnd, &mut p);
            }
        }
        let s = unsafe { GetDpiForWindow(hwnd) as f32 / 96.0 };
        (p.x as f32 / s, p.y as f32 / s)
    }

    fn set_hover(hwnd: HWND, hit: Option<Hit>) {
        let changed = with(|a| {
            let interesting = matches!(hit, Some(Hit::Row(_) | Hit::Min | Hit::Max | Hit::Close));
            let hit = if interesting { hit } else { None };
            let changed = a.hover != hit;
            a.hover = hit;
            changed
        })
        .unwrap_or(false);
        if changed {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_NCCALCSIZE if wparam.0 != 0 => {
                    // No caption: the client reaches the window's top. The sides and the
                    // bottom keep the system's frame, so the window still resizes there.
                    let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
                    let top = (*params).rgrc[0].top;
                    let r = DefWindowProcW(hwnd, msg, wparam, lparam);
                    (*params).rgrc[0].top = top + if IsZoomed(hwnd).as_bool() { GetSystemMetricsForDpi(SM_CYFRAME, GetDpiForWindow(hwnd)) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, GetDpiForWindow(hwnd)) } else { 0 };
                    r
                }
                WM_NCHITTEST => {
                    let (x, y) = client_point(hwnd, lparam, true);
                    if y < 0.0 {
                        return DefWindowProcW(hwnd, msg, wparam, lparam);
                    }
                    if y < 5.0 && !IsZoomed(hwnd).as_bool() {
                        return LRESULT(HTTOP as isize);
                    }
                    let code = match with(|a| a.hit(x, y)).flatten() {
                        Some(Hit::Caption) => HTCAPTION,
                        Some(Hit::Min) => HTMINBUTTON,
                        // Windows 11 offers its snap layouts over this one.
                        Some(Hit::Max) => HTMAXBUTTON,
                        Some(Hit::Close) => HTCLOSE,
                        _ => HTCLIENT,
                    };
                    LRESULT(code as isize)
                }
                WM_NCMOUSEMOVE => {
                    let (x, y) = client_point(hwnd, lparam, true);
                    let hit = with(|a| a.hit(x, y)).flatten();
                    set_hover(hwnd, hit);
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | windows::Win32::UI::Input::KeyboardAndMouse::TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_NCLBUTTONDOWN if matches!(wparam.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
                    // The window's buttons are ours: the system would draw its old ones.
                    with(|a| a.pressed = a.hover);
                    LRESULT(0)
                }
                WM_NCLBUTTONUP if matches!(wparam.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
                    let pressed = with(|a| a.pressed.take()).flatten();
                    match (wparam.0 as u32, pressed) {
                        (HTMINBUTTON, Some(Hit::Min)) => {
                            let _ = ShowWindow(hwnd, SW_MINIMIZE);
                        }
                        (HTMAXBUTTON, Some(Hit::Max)) => {
                            let _ = ShowWindow(hwnd, if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                        }
                        (HTCLOSE, Some(Hit::Close)) => {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        _ => {}
                    }
                    LRESULT(0)
                }
                WM_NCMOUSELEAVE | windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                    set_hover(hwnd, None);
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_MOUSEMOVE => {
                    let (x, y) = client_point(hwnd, lparam, false);
                    let hit = with(|a| a.hit(x, y)).flatten();
                    set_hover(hwnd, hit);
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = client_point(hwnd, lparam, false);
                    if let Some(Some(Hit::Row(i))) = with(|a| a.hit(x, y)) {
                        with(|a| a.selected = i);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    LRESULT(0)
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    BeginPaint(hwnd, &mut ps);
                    if let Some(Err(e)) = with(|a| a.paint()) {
                        with(|a| {
                            if let Some(log) = &a.log {
                                let _ = std::fs::write(format!("{log}.crash.txt"), format!("Paint: {e}\n"));
                            }
                        });
                    }
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_SIZE => {
                    with(|a| {
                        if let Some(rt) = &a.rt {
                            let size = D2D_SIZE_U { width: (lparam.0 & 0xFFFF) as u32, height: ((lparam.0 >> 16) & 0xFFFF) as u32 };
                            let _ = rt.Resize(&size);
                        }
                    });
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    LRESULT(0)
                }
                WM_DPICHANGED => {
                    let r = &*(lparam.0 as *const RECT);
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                    with(|a| {
                        if let Some(rt) = &a.rt {
                            let dpi = (wparam.0 & 0xFFFF) as f32;
                            rt.SetDpi(dpi, dpi);
                        }
                    });
                    LRESULT(0)
                }
                WM_ERASEBKGND => LRESULT(1),
                WM_DESTROY => {
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    pub fn run() -> Result<()> {
        let args: Vec<String> = std::env::args().collect();
        let log = args.iter().position(|a| a == "--log").and_then(|i| args.get(i + 1)).cloned();
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(None)?;
            let class = w!("BitSpringTorrentCompare");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class,
                hbrBackground: CreateSolidBrush(COLORREF(0x17120B)),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                w!("BitSpring Torrent"),
                WS_OVERLAPPEDWINDOW,
                40,
                40,
                1300,
                820,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            // Dark frame, rounded corners, as WinUI's window has them.
            let dark = BOOL(1);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), size_of::<BOOL>() as u32);
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const round).cast(), size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32);
            // 1280 x 800 of client in the screen's own pixels: the frame is only at the sides and the bottom.
            let dpi = GetDpiForWindow(hwnd);
            let s = dpi as f32 / 96.0;
            let fx = GetSystemMetricsForDpi(SM_CXFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            let fy = GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            let app = App::new(hwnd, log)?;
            APP.with(|a| *a.borrow_mut() = Some(app));
            SetWindowPos(hwnd, None, 40, 40, (W * s) as i32 + 2 * fx, (H * s) as i32 + fy, SWP_FRAMECHANGED | SWP_NOZORDER)?;
            let _ = with(|a| a.scale());
            let _ = ShowWindow(hwnd, SW_SHOW);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}
