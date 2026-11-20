//! Drawing icon files into textures.

use std::path::Path;

use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use resvg::usvg;

/// The icon at `path` drawn into a `size` × `size` square, keeping its aspect ratio and
/// centred. SVG is rendered at that size; PNG is scaled. `None` when the file cannot be
/// read or decoded (gzipped `.svgz` included: resvg is built without it).
pub fn render(path: &Path, size: u32) -> Option<egui::ColorImage> {
    let data = std::fs::read(path).ok()?;
    let is_svg = path.extension().is_some_and(|ext| ext == "svg");
    let mut canvas = Pixmap::new(size, size)?;
    let side = size as f32;
    if is_svg {
        let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).ok()?;
        let (width, height) = (tree.size().width(), tree.size().height());
        let (scale, dx, dy) = fit(width, height, side)?;
        resvg::render(
            &tree,
            Transform::from_scale(scale, scale).post_translate(dx, dy),
            &mut canvas.as_mut(),
        );
    } else {
        let image = Pixmap::decode_png(&data).ok()?;
        let (scale, dx, dy) = fit(image.width() as f32, image.height() as f32, side)?;
        let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..PixmapPaint::default() };
        canvas.draw_pixmap(
            0,
            0,
            image.as_ref(),
            &paint,
            Transform::from_scale(scale, scale).post_translate(dx, dy),
            None,
        );
    }
    Some(egui::ColorImage::from_rgba_premultiplied([size as usize, size as usize], canvas.data()))
}

/// The scale and offset that fit `width` × `height` into a square of `side`, centred.
fn fit(width: f32, height: f32, side: f32) -> Option<(f32, f32, f32)> {
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let scale = side / width.max(height);
    Some((scale, (side - width * scale) / 2.0, (side - height * scale) / 2.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(image: &egui::ColorImage, x: usize, y: usize) -> u8 {
        image.pixels[y * image.size[0] + x].a()
    }

    #[test]
    fn renders_svg_at_the_requested_size() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("wide.svg");
        // Twice as wide as tall: it fills the width and is centred vertically.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
            <rect width="20" height="10" fill="#ff0000"/></svg>"##;
        std::fs::write(&path, svg).expect("write svg");
        let image = render(&path, 32).expect("rendered");
        assert_eq!(image.size, [32, 32]);
        assert_eq!(alpha(&image, 16, 16), 255);
        assert_eq!(alpha(&image, 16, 2), 0);
        assert_eq!(alpha(&image, 0, 16), 255);
    }

    #[test]
    fn scales_png_down() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("icon.png");
        let mut source = Pixmap::new(64, 64).expect("pixmap");
        source.fill(resvg::tiny_skia::Color::from_rgba8(0, 128, 255, 255));
        source.save_png(&path).expect("write png");
        let image = render(&path, 16).expect("rendered");
        assert_eq!(image.size, [16, 16]);
        assert_eq!(image.pixels[8 * 16 + 8], egui::Color32::from_rgb(0, 128, 255));
    }

    #[test]
    fn fails_quietly_on_bad_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("broken.png");
        std::fs::write(&path, "not a png").expect("write file");
        assert!(render(&path, 16).is_none());
        assert!(render(&dir.path().join("missing.svg"), 16).is_none());
    }
}
