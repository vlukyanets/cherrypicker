//! Fallback fonts for characters the built-in fonts lack (CJK, Thai, …).
//!
//! egui asks a font provider only when no installed font has a glyph, once per
//! (family, character), so nothing here runs while every text is Latin or Cyrillic.
//! The font comes from the config when one is set, otherwise from `fc-match`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::epaint::text::{FallbackRequest, FontProvider};
use egui::{FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily};

/// A font file and the face index inside it (`.ttc` collections hold several).
pub type FontFace = (PathBuf, u32);

pub struct FallbackFonts {
    /// The font from the config; when set, it is the only fallback.
    configured: Option<FontFace>,
    /// Faces already handed to egui: giving one twice would only add a duplicate.
    installed: Mutex<Vec<FontFace>>,
}

impl FallbackFonts {
    pub fn new(configured: Option<FontFace>) -> FallbackFonts {
        FallbackFonts { configured, installed: Mutex::new(Vec::new()) }
    }

    fn find(&self, c: char) -> Option<FontFace> {
        if let Some(face) = &self.configured {
            return Some(face.clone());
        }
        let output = std::process::Command::new("fc-match")
            .arg("--format=%{file}\\n%{index}\\n%{charset}")
            .arg(format!("monospace:charset={:x}", u32::from(c)))
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let mut lines = text.lines();
        let (file, index, charset) = (lines.next()?, lines.next()?, lines.next().unwrap_or(""));
        // fc-match answers with its best font even when no font has the character.
        charset_contains(charset, c).then(|| (PathBuf::from(file), index.parse().unwrap_or(0)))
    }
}

impl FontProvider for FallbackFonts {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let c = request.cluster.chars().next()?;
        let face = self.find(c)?;
        let mut installed = self.installed.lock().ok()?;
        if installed.contains(&face) {
            return None;
        }
        let data = map_file(&face.0)?;
        installed.push(face.clone());
        let name = format!("fallback:{}:{}", face.0.display(), face.1);
        let families = [FontFamily::Monospace, FontFamily::Proportional]
            .into_iter()
            .map(|family| InsertFontFamily { family, priority: FontPriority::Lowest })
            .collect();
        Some(FontInsert::new(&name, FontData::from_blob(data, face.1), families))
    }
}

/// Whether fontconfig's charset (`"20-7e a0-17f 3000"`, hex code points and ranges)
/// contains `c`.
fn charset_contains(charset: &str, c: char) -> bool {
    let code = u32::from(c);
    charset.split_whitespace().any(|item| {
        let (low, high) = item.split_once('-').unwrap_or((item, item));
        match (u32::from_str_radix(low, 16), u32::from_str_radix(high, 16)) {
            (Ok(low), Ok(high)) => (low..=high).contains(&code),
            _ => false,
        }
    })
}

/// A read-only memory map of a font file. CJK fonts are tens of megabytes; mapped,
/// only the pages holding the glyphs in use are read.
struct Mapping {
    pointer: *mut std::ffi::c_void,
    len: usize,
}

// SAFETY: the mapping is read-only and never changes after creation.
unsafe impl Send for Mapping {}
// SAFETY: as above; shared reads of immutable memory are fine.
unsafe impl Sync for Mapping {}

impl AsRef<[u8]> for Mapping {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: `pointer` maps `len` readable bytes for as long as `self` lives.
        unsafe { std::slice::from_raw_parts(self.pointer.cast::<u8>(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the region mapped in `map_file`, once.
        let _ = unsafe { rustix::mm::munmap(self.pointer, self.len) };
    }
}

fn map_file(path: &Path) -> Option<Arc<dyn AsRef<[u8]> + Send + Sync>> {
    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok().filter(|&len| len > 0)?;
    // SAFETY: a private read-only mapping of a regular file. Font files are not
    // rewritten in place by package managers (they replace them), so the bytes stay
    // valid; the mapping outlives the fd as POSIX guarantees.
    let pointer = unsafe {
        rustix::mm::mmap(
            std::ptr::null_mut(),
            len,
            rustix::mm::ProtFlags::READ,
            rustix::mm::MapFlags::PRIVATE,
            &file,
            0,
        )
    }
    .ok()?;
    Some(Arc::new(Mapping { pointer, len }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fontconfig_charsets() {
        let charset = "20-7e a0-17f 3000 4e00-9fff";
        assert!(charset_contains(charset, 'A'));
        assert!(charset_contains(charset, 'é'));
        assert!(charset_contains(charset, '\u{3000}'));
        assert!(charset_contains(charset, '中'));
        assert!(!charset_contains(charset, 'ก'));
        assert!(!charset_contains("", 'A'));
        assert!(!charset_contains("zz-yy", 'A'));
    }

    #[test]
    fn maps_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("font.bin");
        std::fs::write(&path, b"not really a font").expect("write file");
        let data = map_file(&path).expect("mapped");
        assert_eq!((*data).as_ref(), b"not really a font");
        std::fs::write(dir.path().join("empty"), b"").expect("write file");
        assert!(map_file(&dir.path().join("empty")).is_none());
        assert!(map_file(&dir.path().join("missing")).is_none());
    }

    #[test]
    fn hands_out_each_face_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("font.bin");
        std::fs::write(&path, b"font").expect("write file");
        let fonts = FallbackFonts::new(Some((path, 0)));
        let request = |cluster| FallbackRequest { cluster, family: &FontFamily::Monospace };
        assert!(fonts.font_for(&request("中")).is_some());
        assert!(fonts.font_for(&request("文")).is_none());
    }
}
