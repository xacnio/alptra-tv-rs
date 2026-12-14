//! A picture subtitle as it is drawn.
//!
//! The broadcast's pre-drawn lettering is split from its dark edge by brightness into a coverage mask, and
//! everything is redrawn from that mask once per subtitle: the edge at the wanted thickness and colour, a
//! shadow, and the letters in their own or the broadcaster's colour.

use super::subtitle_style::SubtitleStyle;

/// How much bigger the drawn picture is than the canvas it is measured in, so the picture is reduced to its
/// size on screen rather than enlarged a second time.
const ENLARGEMENT: i32 = 4;
/// How far the shadow falls, against the edge's thickness.
const SHADOW_STEP: i32 = 2;

/// A subtitle before it is styled: straight-alpha BGRA and where it sits on the canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub canvas_width: i32,
    pub canvas_height: i32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

/// A subtitle drawn: premultiplied BGRA at `pixel_width` by `pixel_height`, and where it sits on the canvas
/// once the edge and the shadow have made it bigger.
#[derive(Clone, Debug, PartialEq)]
pub struct Art {
    pub canvas_width: i32,
    pub canvas_height: i32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub pixel_width: i32,
    pub pixel_height: i32,
    pub bgra: Vec<u8>,
}

impl Art {
    /// The pixels with straight alpha, as the window's images take them.
    pub fn straight_bgra(&self) -> Vec<u8> {
        let mut out = self.bgra.clone();
        for pixel in out.chunks_exact_mut(4) {
            let alpha = pixel[3] as u32;
            if alpha == 0 {
                pixel[..3].fill(0);
            } else if alpha < 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((*channel as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        out
    }
}

fn luminance(r: u8, g: u8, b: u8) -> f32 {
    (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0
}

/// Straight alpha laid over what is underneath.
#[allow(clippy::too_many_arguments)]
fn over(r: &mut f32, g: &mut f32, b: &mut f32, a: &mut f32, sr: f32, sg: f32, sb: f32, sa: f32) {
    if sa <= 0.0 {
        return;
    }
    let left = 1.0 - sa;
    *r = sr * sa + *r * left;
    *g = sg * sa + *g * left;
    *b = sb * sa + *b * left;
    *a = sa + *a * left;
}

fn channels(colour: u32) -> (f32, f32, f32) {
    (((colour >> 16) & 0xff) as f32, ((colour >> 8) & 0xff) as f32, (colour & 0xff) as f32)
}

pub fn compose(source: &Source, style: &SubtitleStyle) -> Option<Art> {
    let (width, height) = (source.width, source.height);
    if width <= 0 || height <= 0 || source.bgra.len() < (width * height * 4) as usize {
        return None;
    }
    let pixels = &source.bgra;
    let count = (width * height) as usize;

    // The extremes first, so a broadcaster's grey is read the same as another's white.
    let (mut low, mut high) = (1.0f32, 0.0f32);
    for at in (0..count * 4).step_by(4) {
        if pixels[at + 3] < 64 {
            continue;
        }
        let l = luminance(pixels[at + 2], pixels[at + 1], pixels[at]);
        low = low.min(l);
        high = high.max(l);
    }
    if high <= 0.0 {
        return None;
    }
    let span = high - low;
    let mut text = vec![0f32; count];
    for (i, cover) in text.iter_mut().enumerate() {
        let at = i * 4;
        let alpha = pixels[at + 3] as f32 / 255.0;
        if alpha <= 0.0 {
            continue;
        }
        // One shade only (drawn flat, or words drawn here): every pixel is lettering.
        let l = luminance(pixels[at + 2], pixels[at + 1], pixels[at]);
        let covered = if span < 0.05 { alpha } else { alpha * ((l - low) / span).clamp(0.0, 1.0) };
        // A wash laid behind the words is far short of a letter's cover; what is left is the letters' edges.
        *cover = ((covered - 0.30) / 0.55).clamp(0.0, 1.0);
    }

    let (crop_x, crop_y, crop_width, crop_height) = bounds(&text, width, height)?;
    let outline = style.outline_width();
    let shadow = if style.shadow { SHADOW_STEP.max(outline) } else { 0 };
    let pad = outline + shadow + 1;
    let (out_width, out_height) = (crop_width + pad * 2, crop_height + pad * 2);
    let mut mask = vec![0f32; (out_width * out_height) as usize];
    for y in 0..crop_height {
        for x in 0..crop_width {
            mask[((y + pad) * out_width + x + pad) as usize] = text[((y + crop_y) * width + x + crop_x) as usize];
        }
    }

    let (pixel_width, pixel_height) = (out_width * ENLARGEMENT, out_height * ENLARGEMENT);
    // The fill keeps the broadcaster's own edge coverage, enlarged; a distance field is only for the outline
    // and the shadow, outside the letters.
    let high_mask = resample_lanczos(&mask, out_width, out_height, ENLARGEMENT);
    let outline_pixels = outline * ENLARGEMENT;
    let shadow_pixels = shadow * ENLARGEMENT;
    let reach = outline_pixels + shadow_pixels + ENLARGEMENT;
    let distance = (outline_pixels > 0 || shadow_pixels > 0)
        .then(|| signed_distance(&high_mask, pixel_width, pixel_height, reach as f32));

    let (text_r, text_g, text_b) = channels(style.text_colour());
    let (edge_r, edge_g, edge_b) = channels(style.outline_colour());
    let mut result = vec![0u8; (pixel_width * pixel_height * 4) as usize];
    for y in 0..pixel_height {
        for x in 0..pixel_width {
            let high_at = (y * pixel_width + x) as usize;
            let letters = high_mask[high_at];
            let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
            if let Some(distance) = &distance {
                if shadow > 0 {
                    let (sx, sy) = (x - shadow_pixels, y - shadow_pixels);
                    let behind = if sx >= 0 && sy >= 0 && sx < pixel_width && sy < pixel_height {
                        distance[(sy * pixel_width + sx) as usize]
                    } else {
                        -(reach as f32)
                    };
                    let cast = edge_coverage(behind + outline_pixels as f32, 2.25);
                    over(&mut r, &mut g, &mut b, &mut a, 0.0, 0.0, 0.0, cast * 0.65);
                }
                if outline > 0 {
                    let edge = edge_coverage(distance[high_at] + outline_pixels as f32, 1.5);
                    over(&mut r, &mut g, &mut b, &mut a, edge_r, edge_g, edge_b, edge);
                }
            }
            if letters > 0.0 {
                // The broadcaster's colour comes from the source pixel; a chosen colour replaces it.
                let at_x = (x as f32 + 0.5) / ENLARGEMENT as f32 - 0.5;
                let at_y = (y as f32 + 0.5) / ENLARGEMENT as f32 - 0.5;
                let source_x = (at_x - pad as f32 + crop_x as f32).round() as i64;
                let source_y = (at_y - pad as f32 + crop_y as f32).round() as i64;
                let from = (source_y * width as i64 + source_x) * 4;
                if style.recolour_text() || from < 0 || from as usize + 3 >= pixels.len() {
                    over(&mut r, &mut g, &mut b, &mut a, text_r, text_g, text_b, letters);
                } else {
                    let from = from as usize;
                    let (pr, pg, pb) = (pixels[from + 2] as f32, pixels[from + 1] as f32, pixels[from] as f32);
                    over(&mut r, &mut g, &mut b, &mut a, pr, pg, pb, letters);
                }
            }
            // over() leaves the colour premultiplied already.
            let to = high_at * 4;
            result[to] = b.clamp(0.0, 255.0) as u8;
            result[to + 1] = g.clamp(0.0, 255.0) as u8;
            result[to + 2] = r.clamp(0.0, 255.0) as u8;
            result[to + 3] = (a * 255.0).clamp(0.0, 255.0) as u8;
        }
    }
    Some(Art {
        canvas_width: source.canvas_width,
        canvas_height: source.canvas_height,
        x: source.x + crop_x - pad,
        y: source.y + crop_y - pad,
        width: out_width,
        height: out_height,
        pixel_width,
        pixel_height,
        bgra: result,
    })
}

fn edge_coverage(distance: f32, softness: f32) -> f32 {
    (0.5 + distance / softness).clamp(0.0, 1.0)
}

/// What the letters cover: x, y, width, height.
fn bounds(mask: &[f32], width: i32, height: i32) -> Option<(i32, i32, i32, i32)> {
    let (mut left, mut top, mut right, mut bottom) = (width, height, -1, -1);
    for row in 0..height {
        for column in 0..width {
            if mask[(row * width + column) as usize] <= 0.01 {
                continue;
            }
            left = left.min(column);
            right = right.max(column);
            top = top.min(row);
            bottom = bottom.max(row);
        }
    }
    (right >= 0 && bottom >= 0).then_some((left, top, right - left + 1, bottom - top + 1))
}

/// Distance from every pixel centre to the lettering's edge, positive inside; exact Euclidean, so a large
/// curved outline does not turn octagonal.
fn signed_distance(mask: &[f32], width: i32, height: i32, limit: f32) -> Vec<f32> {
    let to_text = distance_to(mask, width, height, true);
    let to_ground = distance_to(mask, width, height, false);
    mask.iter()
        .enumerate()
        .map(|(i, &m)| {
            let distance = if m >= 0.5 { to_ground[i] - 0.5 + m - 1.0 } else { -to_text[i] + 0.5 + m };
            distance.clamp(-limit, limit)
        })
        .collect()
}

fn distance_to(mask: &[f32], width: i32, height: i32, inside: bool) -> Vec<f32> {
    const FAR: f32 = 1e20;
    let (w, h) = (width as usize, height as usize);
    let longest = w.max(h);
    let mut input = vec![0f32; longest];
    let mut output = vec![0f32; longest];
    let mut sites = vec![0usize; longest];
    let mut boundaries = vec![0f32; longest + 1];
    let mut across = vec![0f32; mask.len()];
    for y in 0..h {
        for x in 0..w {
            input[x] = if (mask[y * w + x] >= 0.5) == inside { 0.0 } else { FAR };
        }
        transform_1d(&input, &mut output, w, &mut sites, &mut boundaries);
        across[y * w..(y + 1) * w].copy_from_slice(&output[..w]);
    }
    let mut distance = vec![0f32; mask.len()];
    for x in 0..w {
        for y in 0..h {
            input[y] = across[y * w + x];
        }
        transform_1d(&input, &mut output, h, &mut sites, &mut boundaries);
        for y in 0..h {
            distance[y * w + x] = output[y].sqrt();
        }
    }
    distance
}

/// Exact squared Euclidean distance along one row: the lower envelope of parabolas (Felzenszwalb-Huttenlocher).
fn transform_1d(input: &[f32], output: &mut [f32], length: usize, sites: &mut [usize], boundaries: &mut [f32]) {
    if length == 0 {
        return;
    }
    let mut envelope: isize = 0;
    sites[0] = 0;
    boundaries[0] = f32::NEG_INFINITY;
    boundaries[1] = f32::INFINITY;
    for point in 1..length {
        let mut crossing;
        loop {
            let site = sites[envelope as usize];
            let (p, s) = (point as f32, site as f32);
            crossing = ((input[point] + p * p) - (input[site] + s * s)) / (2.0 * (p - s));
            if crossing > boundaries[envelope as usize] {
                break;
            }
            envelope -= 1;
            if envelope < 0 {
                break;
            }
        }
        envelope += 1;
        sites[envelope as usize] = point;
        boundaries[envelope as usize] = crossing;
        boundaries[envelope as usize + 1] = f32::INFINITY;
    }
    let mut envelope = 0usize;
    for (point, out) in output.iter_mut().enumerate().take(length) {
        while boundaries[envelope + 1] < point as f32 {
            envelope += 1;
        }
        let delta = point as f32 - sites[envelope] as f32;
        *out = delta * delta + input[sites[envelope]];
    }
}

/// Grey coverage at a whole multiple of its size: Lanczos-3 in two passes keeps stems crisp and curves smooth.
fn resample_lanczos(source: &[f32], width: i32, height: i32, scale: i32) -> Vec<f32> {
    let (w, h, s) = (width as usize, height as usize, scale as usize);
    let (big_w, big_h) = (w * s, h * s);
    let mut across = vec![0f32; big_w * h];
    for y in 0..h {
        for x in 0..big_w {
            let position = (x as f32 + 0.5) / scale as f32 - 0.5;
            let first = position.floor() as i64 - 2;
            let (mut value, mut weights) = (0f32, 0f32);
            for sample in first..=first + 5 {
                let weight = lanczos(position - sample as f32);
                let clamped = sample.clamp(0, w as i64 - 1) as usize;
                value += source[y * w + clamped] * weight;
                weights += weight;
            }
            across[y * big_w + x] = (value / weights).clamp(0.0, 1.0);
        }
    }
    let mut enlarged = vec![0f32; big_w * big_h];
    for y in 0..big_h {
        let position = (y as f32 + 0.5) / scale as f32 - 0.5;
        let first = position.floor() as i64 - 2;
        for x in 0..big_w {
            let (mut value, mut weights) = (0f32, 0f32);
            for sample in first..=first + 5 {
                let weight = lanczos(position - sample as f32);
                let clamped = sample.clamp(0, h as i64 - 1) as usize;
                value += across[clamped * big_w + x] * weight;
                weights += weight;
            }
            enlarged[y * big_w + x] = (value / weights).clamp(0.0, 1.0);
        }
    }
    enlarged
}

fn lanczos(distance: f32) -> f32 {
    const LOBES: f32 = 3.0;
    let absolute = distance.abs();
    if absolute < 0.00001 {
        return 1.0;
    }
    if absolute >= LOBES {
        return 0.0;
    }
    let pi_distance = std::f32::consts::PI * distance;
    LOBES * pi_distance.sin() * (pi_distance / LOBES).sin() / (pi_distance * pi_distance)
}

/// Where a drawn subtitle goes in a picture at `picture` (left, top, width, height): its image box and the
/// box behind it. The canvas is stretched over the picture; the broadcast's place is kept unless a margin
/// sets its distance from the bottom, and it is grown about its foot and kept inside the picture.
pub fn place(art: &Art, picture: (f32, f32, f32, f32), style: &SubtitleStyle) -> Option<([f32; 4], [f32; 4])> {
    let (picture_x, picture_y, picture_width, picture_height) = picture;
    if picture_width <= 0.0 || picture_height <= 0.0 || art.canvas_width <= 0 || art.canvas_height <= 0 {
        return None;
    }
    let across_x = picture_width / art.canvas_width as f32;
    let across_y = picture_height / art.canvas_height as f32;
    let scale = style.scale_percent as f32 / 100.0;
    let width = art.width as f32 * across_x * scale;
    let height = art.height as f32 * across_y * scale;
    let centre = picture_x + (art.x as f32 + art.width as f32 / 2.0) * across_x;
    let foot = if style.bottom_margin_percent > 0 {
        picture_y + picture_height * (1.0 - style.bottom_margin_percent as f32 / 100.0)
    } else {
        picture_y + (art.y + art.height) as f32 * across_y
    };
    let left = (centre - width / 2.0).clamp(picture_x, picture_x.max(picture_x + picture_width - width));
    let top = (foot - height).clamp(picture_y, picture_y.max(picture_y + picture_height - height));
    let padding = (height * 0.12).max(4.0);
    Some((
        [left, top, width, height],
        [left - padding, top - padding / 2.0, width + padding * 2.0, height + padding],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White letters with a black edge on a clear ground: a 3x3 white block ringed by black.
    fn source() -> Source {
        let (w, h) = (9, 7);
        let mut bgra = vec![0u8; w * h * 4];
        for y in 1..6 {
            for x in 2..7 {
                let at = (y * w + x) * 4;
                let white = (2..5).contains(&y) && (3..6).contains(&x);
                let v = if white { 255 } else { 0 };
                bgra[at..at + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        Source { canvas_width: 720, canvas_height: 576, x: 100, y: 500, width: w as i32, height: h as i32, bgra }
    }

    #[test]
    fn the_edge_is_taken_off_and_drawn_again() {
        let plain = SubtitleStyle::read(|k| match k {
            "subtitle_outline" | "subtitle_shadow" => Some(0),
            _ => None,
        });
        let art = compose(&source(), &plain).unwrap();
        // Only the white letters are left, with a pixel of room round them.
        assert_eq!((art.width, art.height), (3 + 2, 3 + 2));
        assert_eq!((art.x, art.y), (100 + 3 - 1, 500 + 2 - 1));
        assert_eq!((art.pixel_width, art.pixel_height), (art.width * 4, art.height * 4));
        let centre = ((art.pixel_height / 2 * art.pixel_width + art.pixel_width / 2) * 4) as usize;
        assert_eq!(&art.bgra[centre..centre + 4], &[255, 255, 255, 255]);
        assert_eq!(&art.bgra[0..4], &[0, 0, 0, 0]);

        let outlined = compose(&source(), &SubtitleStyle::default()).unwrap();
        assert_eq!(outlined.width, 3 + 2 * (2 + 1));
        // The corner is beyond the edge's reach; just outside the letters is the outline, dark and opaque.
        assert_eq!(outlined.bgra[3], 0);
        let row = outlined.pixel_height / 2;
        let x = (2 + 1) * 4 - 2;
        let at = ((row * outlined.pixel_width + x) * 4) as usize;
        assert!(outlined.bgra[at + 3] > 200 && outlined.bgra[at] < 40, "{:?}", &outlined.bgra[at..at + 4]);

        let yellow = compose(&source(), &plain.with("subtitle_color", 2)).unwrap();
        assert_eq!(&yellow.bgra[centre..centre + 4], &[0x00, 0xde, 0xff, 255]);
    }

    #[test]
    fn nothing_to_draw() {
        let mut empty = source();
        empty.bgra.fill(0);
        assert!(compose(&empty, &SubtitleStyle::default()).is_none());
        let mut short = source();
        short.bgra.truncate(8);
        assert!(compose(&short, &SubtitleStyle::default()).is_none());
    }

    #[test]
    fn straight_alpha_for_the_window() {
        let art = Art {
            canvas_width: 1,
            canvas_height: 1,
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            pixel_width: 3,
            pixel_height: 1,
            bgra: vec![64, 32, 0, 128, 9, 9, 9, 0, 1, 2, 3, 255],
        };
        assert_eq!(art.straight_bgra(), vec![128, 64, 0, 128, 0, 0, 0, 0, 1, 2, 3, 255]);
    }

    #[test]
    fn placed_on_the_picture() {
        let art = Art {
            canvas_width: 720,
            canvas_height: 576,
            x: 260,
            y: 500,
            width: 200,
            height: 40,
            pixel_width: 800,
            pixel_height: 160,
            bgra: Vec::new(),
        };
        let at_broadcast = SubtitleStyle::read(|k| (k == "subtitle_margin").then_some(0));
        let (image, back) = place(&art, (0.0, 0.0, 1440.0, 1152.0), &at_broadcast).unwrap();
        assert_eq!(image, [520.0, 1000.0, 400.0, 80.0]);
        assert!((back[2] - (400.0 + 2.0 * 9.6)).abs() < 1e-3);
        // A margin of 10% puts the foot at 90% of the picture; twice the size grows about the foot.
        let raised = SubtitleStyle::read(|k| match k {
            "subtitle_margin" => Some(10),
            "subtitle_scale" => Some(200),
            _ => None,
        });
        let (image, _) = place(&art, (0.0, 0.0, 1440.0, 1152.0), &raised).unwrap();
        assert_eq!(image[3], 160.0);
        assert!((image[1] + image[3] - 1152.0 * 0.9).abs() < 1e-3);
        // Kept inside the picture.
        let huge = SubtitleStyle::read(|k| (k == "subtitle_scale").then_some(200));
        let wide = Art { x: 0, width: 700, ..art };
        let (image, _) = place(&wide, (10.0, 0.0, 720.0, 576.0), &huge).unwrap();
        assert_eq!(image[0], 10.0);
    }
}
