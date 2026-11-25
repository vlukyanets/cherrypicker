//! Drawing egui's output on the CPU into a shared-memory buffer.
//!
//! GL would load the GPU drivers (on a hybrid laptop NVIDIA's and Mesa's with LLVM),
//! about 70 MB of memory for a window that redraws only when something changes. egui
//! already tessellates everything into triangles with anti-aliased edges, so drawing
//! them is a small rasterizer: textured, vertex-coloured triangles, clipped, blended
//! with premultiplied alpha in sRGB space (as egui's own GL painter does).

use std::collections::HashMap;

use egui::epaint::{ClippedPrimitive, Primitive, Vertex};
use egui::{Color32, TextureFilter, TextureId, TexturesDelta};

/// A buffer of `width` × `height` pixels in Wayland's ARGB8888: premultiplied, one
/// `u32` per pixel as `0xAARRGGBB`.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: usize,
    pub height: usize,
}

/// The textures egui has uploaded (the font atlas, icons), kept as premultiplied pixels.
#[derive(Default)]
pub struct Textures {
    map: HashMap<TextureId, Texture>,
}

struct Texture {
    width: usize,
    height: usize,
    pixels: Pixels,
    filter: TextureFilter,
}

/// Premultiplied texels. egui's font atlas is white glyph coverage, texels
/// `(a, a, a, a)`: kept as the alpha alone, it takes a quarter of the memory (egui keeps
/// its own copy of the atlas as well).
enum Pixels {
    White(Vec<u8>),
    Color(Vec<Color32>),
}

fn is_white(color: &Color32) -> bool {
    let alpha = color.a();
    color.r() == alpha && color.g() == alpha && color.b() == alpha
}

impl Pixels {
    fn new(source: &[Color32]) -> Pixels {
        if source.iter().all(is_white) {
            Pixels::White(source.iter().map(Color32::a).collect())
        } else {
            Pixels::Color(source.to_vec())
        }
    }

    fn get(&self, index: usize) -> Color32 {
        match self {
            Pixels::White(alphas) => Color32::from_white_alpha(alphas[index]),
            Pixels::Color(colors) => colors[index],
        }
    }

    /// Overwrites the texels from `at` on with `source`.
    fn write(&mut self, at: usize, source: &[Color32]) {
        if let Pixels::White(alphas) = self {
            if source.iter().all(is_white) {
                for (alpha, color) in alphas[at..at + source.len()].iter_mut().zip(source) {
                    *alpha = color.a();
                }
                return;
            }
            *self = Pixels::Color(
                alphas.iter().map(|&alpha| Color32::from_white_alpha(alpha)).collect(),
            );
        }
        if let Pixels::Color(colors) = self {
            colors[at..at + source.len()].copy_from_slice(source);
        }
    }
}

impl Textures {
    /// Applies new and changed textures; call before painting the frame.
    pub fn set(&mut self, delta: &TexturesDelta) {
        for (id, images) in &delta.set {
            for image in images {
                let egui::ImageData::Color(source) = &image.image;
                let filter = image.options.magnification;
                match image.pos {
                    None => {
                        let texture = Texture {
                            width: source.size[0],
                            height: source.size[1],
                            pixels: Pixels::new(&source.pixels),
                            filter,
                        };
                        self.map.insert(*id, texture);
                    }
                    Some([x, y]) => {
                        let Some(texture) = self.map.get_mut(id) else { continue };
                        texture.filter = filter;
                        for row in 0..source.size[1] {
                            let (to_y, from) = (y + row, row * source.size[0]);
                            if to_y >= texture.height || x >= texture.width {
                                continue;
                            }
                            let count = source.size[0].min(texture.width - x);
                            let to = to_y * texture.width + x;
                            texture.pixels.write(to, &source.pixels[from..from + count]);
                        }
                    }
                }
            }
        }
    }

    /// Drops freed textures; call after painting the frame.
    pub fn free(&mut self, delta: &TexturesDelta) {
        for id in &delta.free {
            self.map.remove(id);
        }
    }
}

#[cfg(test)]
impl Textures {
    /// Bytes the texels of `id` take.
    fn memory(&self, id: TextureId) -> usize {
        match &self.map[&id].pixels {
            Pixels::White(alphas) => alphas.len(),
            Pixels::Color(colors) => colors.len() * 4,
        }
    }

    fn texel(&self, id: TextureId, index: usize) -> Color32 {
        self.map[&id].pixels.get(index)
    }
}

/// Paints `primitives` (from `egui::Context::tessellate`) over the canvas.
pub fn paint(
    canvas: &mut Canvas<'_>,
    primitives: &[ClippedPrimitive],
    textures: &Textures,
    pixels_per_point: f32,
) {
    for primitive in primitives {
        let Primitive::Mesh(mesh) = &primitive.primitive else { continue };
        let Some(texture) = textures.map.get(&mesh.texture_id) else { continue };
        // The clip rect in whole pixels, rounded as egui's GL painter does.
        let clip = primitive.clip_rect;
        let to_pixel = |value: f32, limit: usize| {
            ((value * pixels_per_point).round().max(0.0) as usize).min(limit)
        };
        let bounds = Bounds {
            min_x: to_pixel(clip.min.x, canvas.width),
            min_y: to_pixel(clip.min.y, canvas.height),
            max_x: to_pixel(clip.max.x, canvas.width),
            max_y: to_pixel(clip.max.y, canvas.height),
        };
        if bounds.min_x >= bounds.max_x || bounds.min_y >= bounds.max_y {
            continue;
        }
        for triangle in mesh.indices.as_chunks::<3>().0 {
            let vertex = |index: u32| mesh.vertices.get(index as usize);
            let (Some(a), Some(b), Some(c)) =
                (vertex(triangle[0]), vertex(triangle[1]), vertex(triangle[2]))
            else {
                continue;
            };
            fill_triangle(canvas, &bounds, texture, [a, b, c], pixels_per_point);
        }
    }
}

/// A pixel rectangle, max exclusive.
struct Bounds {
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
}

/// Where in a pixel coverage is sampled: the centre, nudged by amounts no egui
/// coordinate has, so a sample never lies exactly on an edge and a pixel on the edge
/// two triangles share is drawn by exactly one of them (no seams, no double blending).
const SAMPLE_X: f32 = 0.5 + 1.0 / 1024.0;
const SAMPLE_Y: f32 = 0.5 + 1.0 / 2048.0;

fn edge(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn fill_triangle(
    canvas: &mut Canvas<'_>,
    bounds: &Bounds,
    texture: &Texture,
    vertices: [&Vertex; 3],
    scale: f32,
) {
    let position = |vertex: &Vertex| [vertex.pos.x * scale, vertex.pos.y * scale];
    let [mut a, mut b, c] = vertices;
    let mut area = edge(position(a), position(b), position(c));
    if area == 0.0 || !area.is_finite() {
        return;
    }
    if area < 0.0 {
        std::mem::swap(&mut a, &mut b);
        area = -area;
    }
    let (pa, pb, pc) = (position(a), position(b), position(c));
    let row_of = |value: f32| (value - SAMPLE_Y).ceil().max(bounds.min_y as f32) as usize;
    let min_y = row_of(pa[1].min(pb[1]).min(pc[1]));
    let max_y = (row_of(pa[1].max(pb[1]).max(pc[1]))).min(bounds.max_y);
    if min_y >= max_y {
        return;
    }

    // Each weight is linear in x along a row: w = start + step * x.
    let edges = [(pb, pc), (pc, pa), (pa, pb)];
    let steps = edges.map(|(from, to)| -(to[1] - from[1]));
    let colors = [rgba(a.color), rgba(b.color), rgba(c.color)];
    // Fills (the common case) use one texel for the whole triangle: sample it once.
    let constant_texel = (a.uv == b.uv && b.uv == c.uv).then(|| texture.sample(a.uv.x, a.uv.y));
    let constant_source = constant_texel
        .filter(|_| a.color == b.color && b.color == c.color)
        .map(|texel| pack(tint(texel, colors[0])));

    for y in min_y..max_y {
        let py = y as f32 + SAMPLE_Y;
        let starts = edges
            .map(|(from, to)| (to[0] - from[0]) * (py - from[1]) + (to[1] - from[1]) * from[0]);
        // The x range where all three weights are >= 0, as sample positions.
        let (mut low, mut high) =
            (bounds.min_x as f32 + SAMPLE_X, bounds.max_x as f32 - 1.0 + SAMPLE_X);
        let mut empty = false;
        for (start, step) in starts.iter().zip(steps) {
            if step > 0.0 {
                low = low.max(-start / step);
            } else if step < 0.0 {
                high = high.min(-start / step);
            } else if *start < 0.0 {
                empty = true;
            }
        }
        if empty || low > high {
            continue;
        }
        let first = (low - SAMPLE_X).ceil().max(bounds.min_x as f32) as usize;
        let last = ((high - SAMPLE_X).floor() as isize).min(bounds.max_x as isize - 1);
        if last < first as isize {
            continue;
        }
        let row = &mut canvas.pixels[y * canvas.width..][first..=last as usize];
        match constant_source {
            Some(source) if source >> 24 == 0xff => row.fill(source),
            Some(source) => row.iter_mut().for_each(|pixel| *pixel = blend(source, *pixel)),
            None => {
                let weight = |index: usize, x: f32| (starts[index] + steps[index] * x) / area;
                let x0 = first as f32 + SAMPLE_X;
                let (mut la, mut lb) = (weight(0, x0), weight(1, x0));
                let (da, db) = (steps[0] / area, steps[1] / area);
                for pixel in row.iter_mut() {
                    let lc = 1.0 - la - lb;
                    let mix = |values: [f32; 3]| values[0] * la + values[1] * lb + values[2] * lc;
                    let texel = constant_texel.unwrap_or_else(|| {
                        texture.sample(mix([a.uv.x, b.uv.x, c.uv.x]), mix([a.uv.y, b.uv.y, c.uv.y]))
                    });
                    let color = std::array::from_fn(|channel| {
                        mix([colors[0][channel], colors[1][channel], colors[2][channel]])
                    });
                    *pixel = blend(pack(tint(texel, color)), *pixel);
                    la += da;
                    lb += db;
                }
            }
        }
    }
}

/// Premultiplied channels as floats, `[r, g, b, a]` in 0..=255.
fn rgba(color: Color32) -> [f32; 4] {
    [color.r() as f32, color.g() as f32, color.b() as f32, color.a() as f32]
}

/// A texel coloured by the vertex colour; both premultiplied.
fn tint(texel: [f32; 4], color: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|channel| texel[channel] * color[channel] / 255.0)
}

/// Premultiplied float channels as an ARGB8888 pixel.
fn pack(color: [f32; 4]) -> u32 {
    let byte = |value: f32| value.round().clamp(0.0, 255.0) as u32;
    let alpha = byte(color[3]);
    // Rounding must not leave a channel above its alpha (not premultiplied any more).
    let channel = |value: f32| byte(value).min(alpha);
    alpha << 24 | channel(color[0]) << 16 | channel(color[1]) << 8 | channel(color[2])
}

/// `source` over `destination`, both premultiplied ARGB8888: d × (255 − sa) / 255 + s,
/// two channels per multiplication, the division by 255 rounded exactly.
fn blend(source: u32, destination: u32) -> u32 {
    let keep = 255 - (source >> 24);
    let scale = |pair: u32| {
        let product = pair * keep + 0x0080_0080;
        ((product + ((product >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff
    };
    let red_blue = scale(destination & 0x00ff_00ff);
    let alpha_green = scale((destination >> 8) & 0x00ff_00ff) << 8;
    source + (red_blue | alpha_green)
}

impl Texture {
    /// The premultiplied colour at texture coordinates `u`, `v` (0..1), clamped at the
    /// edges.
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [0.0; 4];
        }
        let texel = |x: usize, y: usize| rgba(self.pixels.get(y * self.width + x));
        let (x, y) = (u * self.width as f32, v * self.height as f32);
        match self.filter {
            TextureFilter::Nearest => {
                let clamp =
                    |value: f32, size: usize| (value.floor().max(0.0) as usize).min(size - 1);
                texel(clamp(x, self.width), clamp(y, self.height))
            }
            TextureFilter::Linear => {
                // Texel centres sit at half coordinates.
                let (x, y) = (x - 0.5, y - 0.5);
                let (x0, y0) = (x.floor(), y.floor());
                let (fx, fy) = (x - x0, y - y0);
                let clamp = |value: f32, size: usize| (value.max(0.0) as usize).min(size - 1);
                let (left, right) = (clamp(x0, self.width), clamp(x0 + 1.0, self.width));
                let (top, bottom) = (clamp(y0, self.height), clamp(y0 + 1.0, self.height));
                let (tl, tr) = (texel(left, top), texel(right, top));
                let (bl, br) = (texel(left, bottom), texel(right, bottom));
                std::array::from_fn(|channel| {
                    let upper = tl[channel] + (tr[channel] - tl[channel]) * fx;
                    let lower = bl[channel] + (br[channel] - bl[channel]) * fx;
                    upper + (lower - upper) * fy
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{ImageDelta, Mesh};
    use egui::{ColorImage, ImageData, Pos2, Rect, TextureOptions, pos2};
    use std::sync::Arc;

    const WHITE_TEXTURE: TextureId = TextureId::Managed(0);

    fn textures() -> Textures {
        let mut textures = Textures::default();
        let mut delta = TexturesDelta::default();
        delta.set.entry(WHITE_TEXTURE).or_default().push(ImageDelta::full(
            ImageData::Color(Arc::new(ColorImage::filled([1, 1], Color32::WHITE))),
            TextureOptions::LINEAR,
        ));
        textures.set(&delta);
        delta.clear();
        textures
    }

    fn quad(min: Pos2, max: Pos2, color: Color32, texture: TextureId, uv: Rect) -> Mesh {
        let mut mesh = Mesh::with_texture(texture);
        mesh.add_rect_with_uv(Rect::from_min_max(min, max), uv, color);
        mesh
    }

    fn solid(min: Pos2, max: Pos2, color: Color32) -> Mesh {
        quad(min, max, color, WHITE_TEXTURE, Rect::from_min_max(pos2(0.5, 0.5), pos2(0.5, 0.5)))
    }

    fn draw(
        width: usize,
        height: usize,
        meshes: Vec<(Rect, Mesh)>,
        textures: &Textures,
    ) -> Vec<u32> {
        let mut pixels = vec![0; width * height];
        let primitives: Vec<ClippedPrimitive> = meshes
            .into_iter()
            .map(|(clip_rect, mesh)| ClippedPrimitive {
                clip_rect,
                primitive: Primitive::Mesh(mesh),
            })
            .collect();
        paint(&mut Canvas { pixels: &mut pixels, width, height }, &primitives, textures, 1.0);
        pixels
    }

    fn everything() -> Rect {
        Rect::from_min_max(pos2(-1000.0, -1000.0), pos2(1000.0, 1000.0))
    }

    fn argb(color: Color32) -> u32 {
        u32::from_be_bytes([color.a(), color.r(), color.g(), color.b()])
    }

    #[test]
    fn fills_a_rectangle_exactly() {
        let red = Color32::from_rgb(255, 0, 0);
        let pixels = draw(
            6,
            6,
            vec![(everything(), solid(pos2(1.0, 1.0), pos2(5.0, 4.0), red))],
            &textures(),
        );
        let filled: Vec<usize> = (0..36).filter(|&i| pixels[i] != 0).collect();
        let expected: Vec<usize> = (1..4).flat_map(|y| (1..5).map(move |x| y * 6 + x)).collect();
        assert_eq!(filled, expected);
        assert!(filled.iter().all(|&i| pixels[i] == argb(red)));
    }

    #[test]
    fn clips_to_the_clip_rect_and_the_canvas() {
        let blue = Color32::from_rgb(0, 0, 255);
        let clip = Rect::from_min_max(pos2(2.0, 2.0), pos2(4.0, 3.0));
        let pixels = draw(
            6,
            6,
            vec![(clip, solid(pos2(-10.0, -10.0), pos2(10.0, 10.0), blue))],
            &textures(),
        );
        let filled: Vec<usize> = (0..36).filter(|&i| pixels[i] != 0).collect();
        assert_eq!(filled, [2 * 6 + 2, 2 * 6 + 3]);
    }

    #[test]
    fn a_translucent_quad_has_no_seam_on_its_diagonal() {
        let half = Color32::from_rgba_premultiplied(64, 64, 64, 128);
        let pixels = draw(
            8,
            8,
            vec![(everything(), solid(pos2(0.0, 0.0), pos2(8.0, 8.0), half))],
            &textures(),
        );
        assert!(pixels.iter().all(|&pixel| pixel == argb(half)), "{pixels:x?}");
    }

    #[test]
    fn blends_premultiplied_colours() {
        let blue = Color32::from_rgb(0, 0, 255);
        let half_white = Color32::from_rgba_premultiplied(128, 128, 128, 128);
        let meshes = vec![
            (everything(), solid(pos2(0.0, 0.0), pos2(2.0, 2.0), blue)),
            (everything(), solid(pos2(0.0, 0.0), pos2(2.0, 2.0), half_white)),
        ];
        let pixels = draw(2, 2, meshes, &textures());
        // 128 + 0 × (1 − 128/255) for red and green; 128 + 255 × (1 − 128/255) for blue.
        assert_eq!(pixels[0], u32::from_be_bytes([255, 128, 128, 255]));
    }

    #[test]
    fn samples_textures_and_tints_them() {
        let mut textures = textures();
        let image = ColorImage::new([2, 1], vec![Color32::BLACK, Color32::WHITE]);
        let mut delta = TexturesDelta::default();
        let icon = TextureId::Managed(7);
        delta
            .set
            .entry(icon)
            .or_default()
            .push(ImageDelta::full(ImageData::Color(Arc::new(image)), TextureOptions::NEAREST));
        textures.set(&delta);
        delta.clear();
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let tint = Color32::from_rgb(255, 0, 0);
        let pixels = draw(
            4,
            1,
            vec![(everything(), quad(pos2(0.0, 0.0), pos2(4.0, 1.0), tint, icon, uv))],
            &textures,
        );
        assert_eq!(pixels[0], argb(Color32::BLACK));
        assert_eq!(pixels[3], argb(Color32::from_rgb(255, 0, 0)));
    }

    #[test]
    fn updates_part_of_a_texture_and_frees_it() {
        let mut textures = textures();
        let id = TextureId::Managed(3);
        let mut delta = TexturesDelta::default();
        delta.set.entry(id).or_default().push(ImageDelta::full(
            ImageData::Color(Arc::new(ColorImage::filled([2, 2], Color32::BLACK))),
            TextureOptions::NEAREST,
        ));
        textures.set(&delta);
        delta.clear();
        delta.set.entry(id).or_default().push(ImageDelta::partial(
            [1, 1],
            ImageData::Color(Arc::new(ColorImage::filled([1, 1], Color32::WHITE))),
            TextureOptions::NEAREST,
        ));
        textures.set(&delta);
        delta.clear();
        let texels: Vec<_> = (0..4).map(|index| textures.texel(id, index)).collect();
        assert_eq!(texels, [Color32::BLACK, Color32::BLACK, Color32::BLACK, Color32::WHITE]);
        delta.free.insert(id);
        textures.free(&delta);
        delta.clear();
        assert!(!textures.map.contains_key(&id));
    }

    /// egui's font atlas is white with coverage in alpha: a quarter of the memory holds
    /// it. A colour texel (a colour glyph) turns it into a colour texture.
    #[test]
    fn keeps_the_font_atlas_in_one_byte_a_texel() {
        let mut textures = Textures::default();
        let atlas = TextureId::Managed(0);
        let faint = Color32::from_white_alpha(100);
        let mut delta = TexturesDelta::default();
        delta.set.entry(atlas).or_default().push(ImageDelta::full(
            ImageData::Color(Arc::new(ColorImage::new(
                [3, 1],
                vec![Color32::TRANSPARENT, faint, Color32::WHITE],
            ))),
            TextureOptions::NEAREST,
        ));
        delta.set.entry(atlas).or_default().push(ImageDelta::partial(
            [0, 0],
            ImageData::Color(Arc::new(ColorImage::filled([1, 1], Color32::WHITE))),
            TextureOptions::NEAREST,
        ));
        textures.set(&delta);
        delta.clear();
        assert_eq!(textures.memory(atlas), 3);
        let texels: Vec<_> = (0..3).map(|index| textures.texel(atlas, index)).collect();
        assert_eq!(texels, [Color32::WHITE, faint, Color32::WHITE]);

        let red = Color32::from_rgb(255, 0, 0);
        delta.set.entry(atlas).or_default().push(ImageDelta::partial(
            [2, 0],
            ImageData::Color(Arc::new(ColorImage::filled([1, 1], red))),
            TextureOptions::NEAREST,
        ));
        textures.set(&delta);
        delta.clear();
        assert_eq!(textures.memory(atlas), 12);
        let texels: Vec<_> = (0..3).map(|index| textures.texel(atlas, index)).collect();
        assert_eq!(texels, [Color32::WHITE, faint, red]);
    }

    #[test]
    fn draws_real_egui_text() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(120.0, 40.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            ui.label("Firefox");
        });
        let mut textures = Textures::default();
        textures.set(&output.textures_delta);
        let primitives =
            ctx.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
        let mut pixels = vec![0; 120 * 40];
        paint(
            &mut Canvas { pixels: &mut pixels, width: 120, height: 40 },
            &primitives,
            &textures,
            1.0,
        );
        textures.free(&output.textures_delta);
        output.textures_delta.clear();
        let inked = pixels.iter().filter(|&&pixel| pixel >> 24 > 0).count();
        // The panel background covers everything; the glyphs make some pixels differ.
        let distinct: std::collections::HashSet<u32> = pixels.iter().copied().collect();
        assert!(inked > 0 && distinct.len() > 3, "inked {inked}, colours {}", distinct.len());
    }
}
