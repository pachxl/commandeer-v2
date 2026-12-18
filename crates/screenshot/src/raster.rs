//! CPU pixel work on 32-bit BGRA buffers (top-down rows, stride = width*4):
//! cropping, burning marker strokes in, colour sampling and clipboard DIBs.

use crate::geom::RectI;

/// Marker colour (v1's `#ff3b30`) as RGB.
pub const MARKER_RGB: [u8; 3] = [255, 59, 48];

/// Copy `r` (clamped to the frame) out of a `fw`×`fh` BGRA frame. Returns the
/// pixels and the rect actually used.
pub fn crop(frame: &[u8], fw: u32, fh: u32, r: RectI) -> (Vec<u8>, RectI) {
    let r = r.intersect(&RectI::new(0, 0, fw as i32, fh as i32));
    let (w, h) = (r.width() as usize, r.height() as usize);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in r.top..r.bottom {
        let start = (y as usize * fw as usize + r.left as usize) * 4;
        out.extend_from_slice(&frame[start..start + w * 4]);
    }
    (out, r)
}

/// `#RRGGBB` of the frame pixel at (`x`, `y`) (clamped to the frame).
pub fn pixel_hex(frame: &[u8], fw: u32, fh: u32, x: u32, y: u32) -> String {
    let x = x.min(fw.saturating_sub(1)) as usize;
    let y = y.min(fh.saturating_sub(1)) as usize;
    let i = (y * fw as usize + x) * 4;
    match frame.get(i..i + 3) {
        Some(p) => format!("#{:02X}{:02X}{:02X}", p[2], p[1], p[0]),
        None => "#000000".to_string(),
    }
}

/// Paint an anti-aliased, round-capped freehand stroke onto a BGRA image.
/// `points` are in frame coordinates; `origin` is the crop's top-left in the
/// frame, so points are translated into image space and anything outside is
/// clipped (matching the overlay preview, which clips to the selection).
///
/// Per-pixel coverage is the max over all segments' capsule SDFs, accumulated
/// in a buffer and composited once — blending segment-by-segment would
/// double-composite the anti-aliased fringe where segments overlap and leave
/// dark seams at every joint (same approach as v1).
pub fn burn_stroke(
    img: &mut [u8],
    iw: u32,
    ih: u32,
    points: &[(f32, f32)],
    width: f32,
    origin: (i32, i32),
    rgb: [u8; 3],
) {
    if points.is_empty() || iw == 0 || ih == 0 {
        return;
    }
    let pts: Vec<(f64, f64)> = points
        .iter()
        .map(|&(x, y)| (x as f64 - origin.0 as f64, y as f64 - origin.1 as f64))
        .collect();
    let half = (width as f64 / 2.0).max(0.5);

    let (iw_i, ih_i) = (iw as i64, ih as i64);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in &pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let bx0 = ((min_x - half - 1.0).floor() as i64).clamp(0, iw_i);
    let bx1 = ((max_x + half + 1.0).ceil() as i64).clamp(0, iw_i);
    let by0 = ((min_y - half - 1.0).floor() as i64).clamp(0, ih_i);
    let by1 = ((max_y + half + 1.0).ceil() as i64).clamp(0, ih_i);
    let (bw, bh) = ((bx1 - bx0) as usize, (by1 - by0) as usize);
    if bw == 0 || bh == 0 {
        return;
    }
    let mut cov = vec![0f32; bw * bh];

    // A single point degenerates to a dot: one p→p "segment".
    let segs: Vec<((f64, f64), (f64, f64))> = if pts.len() == 1 {
        vec![(pts[0], pts[0])]
    } else {
        pts.windows(2).map(|w| (w[0], w[1])).collect()
    };
    for ((ax, ay), (bx, by)) in segs {
        let sx0 = ((ax.min(bx) - half - 1.0).floor() as i64).clamp(bx0, bx1);
        let sx1 = ((ax.max(bx) + half + 1.0).ceil() as i64).clamp(bx0, bx1);
        let sy0 = ((ay.min(by) - half - 1.0).floor() as i64).clamp(by0, by1);
        let sy1 = ((ay.max(by) + half + 1.0).ceil() as i64).clamp(by0, by1);
        let (abx, aby) = (bx - ax, by - ay);
        let len2 = abx * abx + aby * aby;
        for py in sy0..sy1 {
            for px in sx0..sx1 {
                let (qx, qy) = (px as f64 + 0.5, py as f64 + 0.5);
                let t = if len2 > 1e-12 {
                    (((qx - ax) * abx + (qy - ay) * aby) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dist = ((qx - ax - abx * t).powi(2) + (qy - ay - aby * t).powi(2)).sqrt();
                let a = (half + 0.5 - dist).clamp(0.0, 1.0) as f32;
                let idx = (py - by0) as usize * bw + (px - bx0) as usize;
                cov[idx] = cov[idx].max(a);
            }
        }
    }

    let bgr = [rgb[2], rgb[1], rgb[0]];
    for py in by0..by1 {
        for px in bx0..bx1 {
            let a = cov[(py - by0) as usize * bw + (px - bx0) as usize] as f64;
            if a <= 0.0 {
                continue;
            }
            let i = (py as usize * iw as usize + px as usize) * 4;
            for (dst, src) in img[i..i + 3].iter_mut().zip(bgr) {
                *dst = (src as f64 * a + *dst as f64 * (1.0 - a)).round() as u8;
            }
            img[i + 3] = 255;
        }
    }
}

fn push_u16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn push_u32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn push_i32(v: &mut Vec<u8>, x: i32) {
    v.extend_from_slice(&x.to_le_bytes());
}

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
/// `LCS_sRGB` ('sRGB').
const LCS_SRGB: u32 = 0x7352_4742;
const LCS_GM_IMAGES: u32 = 4;

/// Build a packed DIB (header + bottom-up 32-bpp pixels) for the clipboard.
/// `v5 = false`: `BITMAPINFOHEADER`/`BI_RGB` (CF_DIB). `v5 = true`:
/// `BITMAPV5HEADER`/`BI_BITFIELDS` with an alpha mask and sRGB (CF_DIBV5).
/// Bottom-up rows because many consumers mishandle top-down clipboard DIBs.
pub fn build_dib(bgra: &[u8], w: u32, h: u32, v5: bool) -> Vec<u8> {
    let image_size = w * h * 4;
    let header_size: u32 = if v5 { 124 } else { 40 };
    let mut v = Vec::with_capacity((header_size + image_size) as usize);
    push_u32(&mut v, header_size);
    push_i32(&mut v, w as i32);
    push_i32(&mut v, h as i32); // positive = bottom-up
    push_u16(&mut v, 1); // planes
    push_u16(&mut v, 32); // bit count
    push_u32(&mut v, if v5 { BI_BITFIELDS } else { BI_RGB });
    push_u32(&mut v, image_size);
    push_i32(&mut v, 3780); // ~96 dpi in px/metre
    push_i32(&mut v, 3780);
    push_u32(&mut v, 0); // clr used
    push_u32(&mut v, 0); // clr important
    if v5 {
        push_u32(&mut v, 0x00FF_0000); // red mask
        push_u32(&mut v, 0x0000_FF00); // green
        push_u32(&mut v, 0x0000_00FF); // blue
        push_u32(&mut v, 0xFF00_0000); // alpha
        push_u32(&mut v, LCS_SRGB);
        v.extend_from_slice(&[0u8; 36]); // endpoints (CIEXYZTRIPLE)
        push_u32(&mut v, 0); // gamma red
        push_u32(&mut v, 0); // gamma green
        push_u32(&mut v, 0); // gamma blue
        push_u32(&mut v, LCS_GM_IMAGES);
        push_u32(&mut v, 0); // profile data
        push_u32(&mut v, 0); // profile size
        push_u32(&mut v, 0); // reserved
    }
    debug_assert_eq!(v.len(), header_size as usize);
    let stride = w as usize * 4;
    for row in (0..h as usize).rev() {
        v.extend_from_slice(&bgra[row * stride..row * stride + stride]);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Vec<u8> {
        bgra.iter().copied().cycle().take((w * h * 4) as usize).collect()
    }

    fn px(img: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [img[i], img[i + 1], img[i + 2], img[i + 3]]
    }

    #[test]
    fn crop_copies_the_right_rows() {
        // 4x3 frame where each pixel encodes its own coordinates.
        let (w, h) = (4u32, 3u32);
        let mut f = Vec::new();
        for y in 0..h {
            for x in 0..w {
                f.extend_from_slice(&[x as u8, y as u8, 0, 255]);
            }
        }
        let (c, r) = crop(&f, w, h, RectI::new(1, 1, 3, 3));
        assert_eq!(r, RectI::new(1, 1, 3, 3));
        assert_eq!(c.len(), 2 * 2 * 4);
        assert_eq!(px(&c, 2, 0, 0), [1, 1, 0, 255]);
        assert_eq!(px(&c, 2, 1, 1), [2, 2, 0, 255]);
        // Out-of-frame parts are clamped away.
        let (_, r) = crop(&f, w, h, RectI::new(2, -5, 10, 2));
        assert_eq!(r, RectI::new(2, 0, 4, 2));
    }

    #[test]
    fn hex_is_rgb_order() {
        let f = solid(2, 2, [0x30, 0x3B, 0xFF, 255]); // BGRA of #FF3B30
        assert_eq!(pixel_hex(&f, 2, 2, 1, 1), "#FF3B30");
        assert_eq!(pixel_hex(&f, 2, 2, 99, 99), "#FF3B30");
    }

    #[test]
    fn stroke_paints_line_not_surroundings() {
        let mut img = solid(100, 100, [0, 0, 0, 255]);
        burn_stroke(
            &mut img,
            100,
            100,
            &[(20.0, 50.5), (80.0, 50.5)],
            4.0,
            (0, 0),
            MARKER_RGB,
        );
        // On the line: solid marker red (R is byte 2 in BGRA).
        assert_eq!(px(&img, 100, 50, 50), [48, 59, 255, 255]);
        // Round cap reaches past the endpoint by about half the width.
        assert!(px(&img, 100, 81, 50)[2] > 100);
        // Away from the stroke: untouched.
        assert_eq!(px(&img, 100, 50, 60), [0, 0, 0, 255]);
        assert_eq!(px(&img, 100, 5, 5), [0, 0, 0, 255]);
    }

    #[test]
    fn stroke_is_translated_by_crop_origin_and_clipped() {
        let mut img = solid(50, 50, [0, 0, 0, 255]);
        // Frame coordinates; the crop starts at (100, 200).
        let pts = [(80.0, 225.5), (170.0, 225.5), (170.0, 170.0)];
        burn_stroke(&mut img, 50, 50, &pts, 6.0, (100, 200), MARKER_RGB);
        assert_eq!(px(&img, 50, 25, 25)[2], 255);
        assert_eq!(px(&img, 50, 25, 5)[2], 0);
    }

    #[test]
    fn single_point_stroke_paints_a_dot() {
        let mut img = solid(20, 20, [0, 0, 0, 255]);
        burn_stroke(&mut img, 20, 20, &[(10.5, 10.5)], 4.0, (0, 0), MARKER_RGB);
        assert_eq!(px(&img, 20, 10, 10)[2], 255);
        assert_eq!(px(&img, 20, 10, 16)[2], 0);
    }

    #[test]
    fn joints_have_no_seams() {
        // A sharp V: every pixel along both arms is fully covered, including the
        // joint, where per-segment blending would have darkened the fringe.
        let mut img = solid(60, 60, [0, 0, 0, 255]);
        let pts = [(10.5, 10.5), (30.5, 50.5), (50.5, 10.5)];
        burn_stroke(&mut img, 60, 60, &pts, 5.0, (0, 0), MARKER_RGB);
        assert_eq!(px(&img, 60, 30, 50), [48, 59, 255, 255]);
        assert_eq!(px(&img, 60, 20, 30), [48, 59, 255, 255]);
    }

    #[test]
    fn dib_headers_and_row_order() {
        // 1x2 image: top pixel red, bottom pixel blue.
        let img = [0, 0, 255, 255, 255, 0, 0, 255];
        let d = build_dib(&img, 1, 2, false);
        assert_eq!(d.len(), 40 + 8);
        assert_eq!(u32::from_le_bytes(d[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(d[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(d[14..16].try_into().unwrap()), 32);
        assert_eq!(u32::from_le_bytes(d[16..20].try_into().unwrap()), BI_RGB);
        // Bottom-up: first stored row is the bottom (blue) pixel.
        assert_eq!(&d[40..44], &[255, 0, 0, 255]);
        assert_eq!(&d[44..48], &[0, 0, 255, 255]);

        let d5 = build_dib(&img, 1, 2, true);
        assert_eq!(d5.len(), 124 + 8);
        assert_eq!(u32::from_le_bytes(d5[0..4].try_into().unwrap()), 124);
        assert_eq!(u32::from_le_bytes(d5[16..20].try_into().unwrap()), BI_BITFIELDS);
        assert_eq!(u32::from_le_bytes(d5[40..44].try_into().unwrap()), 0x00FF_0000);
        assert_eq!(u32::from_le_bytes(d5[52..56].try_into().unwrap()), 0xFF00_0000);
        assert_eq!(u32::from_le_bytes(d5[56..60].try_into().unwrap()), LCS_SRGB);
        assert_eq!(&d5[124..128], &[255, 0, 0, 255]);
    }
}
