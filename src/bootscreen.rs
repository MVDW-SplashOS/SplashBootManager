//! The SplashOS boot screen's look, for the update page: the static logo
//! and the rounded progress bar under it, with the geometry and colours of
//! SplashBootScreen/splash-boot-screen.c (keep them in sync):
//!
//! - logo height LOGO_PERCENT (25) % of the screen height, width from its
//!   aspect ratio (capped at the screen width), centered, on black;
//! - bar 3/4 of the logo's width, 1/20 of its height thick (at least 6 px),
//!   1/6 of its height below it; a capsule with a grey (176) outline of
//!   1 px (2 px from 16 px thick), a black gap as wide, and a white fill
//!   that starts as a circle fading in.

use gtk::cairo;

pub const LOGO: &str = "/usr/share/splashos/boot-logo-static.raw";
/// the animation (its last frame is the same picture)
pub const LOGO_ANIMATION: &str = "/usr/share/splashos/boot-logo.raw";
const MAGIC: &[u8] = b"SPLASHLOGO2";
const HDR: usize = 28;
const LOGO_PERCENT: u32 = 25;
const OUTLINE: f64 = 176.0 / 255.0;

/// The last frame of a SPLASHLOGO2 file (BGR24 frames after a 28-byte
/// header: magic, width @12, height @16, frames @20, little endian).
#[derive(Debug, PartialEq)]
pub struct Logo {
    pub w: u32,
    pub h: u32,
    /// BGR24
    pub pixels: Vec<u8>,
}

impl Logo {
    pub fn parse(data: &[u8]) -> Option<Logo> {
        if data.len() < HDR || !data.starts_with(MAGIC) {
            return None;
        }
        let le = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let (w, h, n) = (le(12), le(16), le(20));
        let frame = (w as usize).checked_mul(h as usize)?.checked_mul(3)?;
        if w == 0 || h == 0 || n == 0 || HDR + frame.checked_mul(n as usize)? > data.len() {
            return None;
        }
        let last = HDR + frame * (n as usize - 1);
        Some(Logo { w, h, pixels: data[last..last + frame].to_vec() })
    }

    pub fn load() -> Option<Logo> {
        [LOGO, LOGO_ANIMATION].iter().find_map(|p| Logo::parse(&std::fs::read(p).ok()?))
    }

    /// A cairo surface of the picture (RGB24 is xRGB words: B, G, R, x
    /// in memory on little endian).
    pub fn surface(&self) -> Option<cairo::ImageSurface> {
        let stride = cairo::Format::Rgb24.stride_for_width(self.w).ok()? as usize;
        let mut buf = vec![0u8; stride * self.h as usize];
        for y in 0..self.h as usize {
            for x in 0..self.w as usize {
                let s = (y * self.w as usize + x) * 3;
                let px = u32::from(self.pixels[s + 2]) << 16 | u32::from(self.pixels[s + 1]) << 8 | u32::from(self.pixels[s]);
                buf[y * stride + x * 4..y * stride + x * 4 + 4].copy_from_slice(&px.to_ne_bytes());
            }
        }
        cairo::ImageSurface::create_for_data(buf, cairo::Format::Rgb24, self.w as i32, self.h as i32, stride as i32).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Where the logo and the bar go on a `w` × `h` screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub logo: Rect,
    pub bar: Rect,
    pub border: f64,
}

impl Geometry {
    /// `logo` is the picture's size (the boot screen's proportions hold
    /// without one too: a square stands in).
    pub fn new(w: u32, h: u32, logo: Option<(u32, u32)>) -> Geometry {
        let (lw, lh) = logo.unwrap_or((1, 1));
        let mut th = h * LOGO_PERCENT / 100;
        let mut tw = (u64::from(lw) * u64::from(th) / u64::from(lh)) as u32;
        if tw == 0 || th == 0 || tw > w {
            tw = w;
            th = (u64::from(lh) * u64::from(tw) / u64::from(lw)) as u32;
        }
        let xoff = w.saturating_sub(tw) / 2;
        let yoff = h.saturating_sub(th) / 2;
        let bh = (th / 20).max(6);
        let bw = tw * 3 / 4;
        Geometry {
            logo: Rect { x: xoff as f64, y: yoff as f64, w: tw as f64, h: th as f64 },
            bar: Rect { x: (w.saturating_sub(bw) / 2) as f64, y: (yoff + th + th / 6) as f64, w: bw as f64, h: bh as f64 },
            border: if bh >= 16 { 2.0 } else { 1.0 },
        }
    }
}

/// A horizontal capsule (w >= h) as a path.
fn capsule(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64) {
    let r = h / 2.0;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + r, r, std::f64::consts::FRAC_PI_2, 3.0 * std::f64::consts::FRAC_PI_2);
    cr.close_path();
}

/// The fill's width at `progress` inside a trough `iw` wide and `ih`
/// thick, and its opacity (below its own thickness it is a fading circle).
pub fn fill(progress: f64, iw: f64, ih: f64) -> (f64, f64) {
    let fw = iw * progress.clamp(0.0, 1.0);
    if progress <= 0.0 {
        (0.0, 0.0)
    } else if fw < ih {
        (ih, fw / ih)
    } else {
        (fw, 1.0)
    }
}

/// Paint the screen: black, the logo, the bar at `progress`.
pub fn draw(cr: &cairo::Context, g: &Geometry, logo: Option<&cairo::ImageSurface>, progress: f64) {
    cr.set_source_rgb(0.0, 0.0, 0.0);
    let _ = cr.paint();
    if let Some(s) = logo {
        let _ = cr.save();
        cr.translate(g.logo.x, g.logo.y);
        cr.scale(g.logo.w / f64::from(s.width()), g.logo.h / f64::from(s.height()));
        let _ = cr.set_source_surface(s, 0.0, 0.0);
        cr.source().set_filter(cairo::Filter::Best);
        let _ = cr.paint();
        let _ = cr.restore();
    }
    let (b, border) = (g.bar, g.border);
    // the outline: outer capsule minus the inner one
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    capsule(cr, b.x, b.y, b.w, b.h);
    capsule(cr, b.x + border, b.y + border, b.w - 2.0 * border, b.h - 2.0 * border);
    cr.set_source_rgb(OUTLINE, OUTLINE, OUTLINE);
    let _ = cr.fill();
    cr.set_fill_rule(cairo::FillRule::Winding);
    let inset = 2.0 * border;
    let (iw, ih) = (b.w - 2.0 * inset, b.h - 2.0 * inset);
    let (fw, alpha) = fill(progress, iw, ih);
    if alpha > 0.0 {
        capsule(cr, b.x + inset, b.y + inset, fw, ih);
        cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
        let _ = cr.fill();
    }
}

/// One step of the bar's glide towards `target` (splash-boot-screen's
/// motion: GAIN × distance per second, within [0.03, 0.35] of the bar).
pub fn glide(shown: f64, target: f64, dt: f64) -> f64 {
    if target <= shown {
        return target;
    }
    let speed = ((target - shown) * 2.5).clamp(0.03, 0.35);
    (shown + speed * dt).min(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(w: u32, h: u32, frames: &[u8]) -> Vec<u8> {
        let mut d = b"SPLASHLOGO2\0".to_vec();
        for v in [w, h, (frames.len() as u32)] {
            d.extend(v.to_le_bytes());
        }
        d.extend([0; 4]);
        for f in frames {
            d.extend(std::iter::repeat(*f).take((w * h * 3) as usize));
        }
        d
    }

    #[test]
    fn logo_file() {
        let l = Logo::parse(&raw(2, 3, &[1, 2, 9])).unwrap();
        assert_eq!((l.w, l.h, l.pixels.len()), (2, 3, 18));
        assert!(l.pixels.iter().all(|p| *p == 9), "the last frame");
        assert_eq!(Logo::parse(b"short"), None);
        assert_eq!(Logo::parse(&raw(2, 3, &[])), None);
        let mut cut = raw(2, 3, &[1]);
        cut.pop();
        assert_eq!(Logo::parse(&cut), None);
        let mut bad = raw(2, 3, &[1]);
        bad[0] = b'X';
        assert_eq!(Logo::parse(&bad), None);
        assert_eq!(Logo::parse(&raw(0, 3, &[1])), None);

        let s = Logo { w: 1, h: 1, pixels: vec![0x10, 0x20, 0x30] }.surface().unwrap();
        let mut s = s;
        let data = s.data().unwrap();
        assert_eq!(u32::from_ne_bytes(data[0..4].try_into().unwrap()) & 0xffffff, 0x302010);
    }

    #[test]
    fn geometry_matches_the_boot_screen() {
        // 1920x1080, the 560x531 logo: th 270, tw 284
        let g = Geometry::new(1920, 1080, Some((560, 531)));
        assert_eq!(g.logo, Rect { x: 818.0, y: 405.0, w: 284.0, h: 270.0 });
        assert_eq!(g.bar, Rect { x: 853.0, y: 720.0, w: 213.0, h: 13.0 });
        assert_eq!(g.border, 1.0);
        // big screens: thicker outline; tiny ones: at least 6 px
        assert_eq!(Geometry::new(3840, 2160, Some((560, 531))).border, 2.0);
        assert_eq!(Geometry::new(200, 100, Some((560, 531))).bar.h, 6.0);
        // a logo wider than the screen is fitted to its width
        let wide = Geometry::new(100, 1000, Some((1000, 100)));
        assert_eq!((wide.logo.w, wide.logo.h), (100.0, 10.0));
        assert_eq!(Geometry::new(800, 600, None).logo.w, 150.0);
    }

    #[test]
    fn fill_and_glide() {
        assert_eq!(fill(0.0, 100.0, 10.0), (0.0, 0.0));
        assert_eq!(fill(0.05, 100.0, 10.0), (10.0, 0.5));
        assert_eq!(fill(0.5, 100.0, 10.0), (50.0, 1.0));
        assert_eq!(fill(2.0, 100.0, 10.0), (100.0, 1.0));
        assert_eq!(glide(0.0, 1.0, 1.0), 0.35);
        assert!((glide(0.5, 0.51, 1.0) - 0.51).abs() < 1e-9);
        assert!((glide(0.5, 0.6, 0.1) - 0.525).abs() < 1e-9);
        assert_eq!(glide(0.5, 0.2, 0.1), 0.2, "never ahead of the real progress");
    }

    #[test]
    fn draws() {
        let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 400, 300).unwrap();
        let g = Geometry::new(400, 300, Some((2, 2)));
        let logo = Logo { w: 2, h: 2, pixels: vec![255; 12] }.surface();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            draw(&cr, &g, logo.as_ref(), 0.5);
        }
        let mut surface = surface;
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let at = |x: f64, y: f64| u32::from_ne_bytes(data[y as usize * stride + x as usize * 4..][..4].try_into().unwrap()) & 0xff;
        let b = g.bar;
        assert_eq!(at(1.0, 1.0), 0, "black");
        assert_eq!(at(g.logo.x + g.logo.w / 2.0, g.logo.y + g.logo.h / 2.0), 255, "logo");
        assert_eq!(at(b.x + b.w / 2.0, b.y), 176, "outline");
        assert_eq!(at(b.x + b.w / 4.0, b.y + b.h / 2.0), 255, "filled half");
        assert_eq!(at(b.x + b.w * 0.8, b.y + b.h / 2.0), 0, "empty half");
        assert!(at(b.x, b.y) < 100, "rounded corner");
    }
}
