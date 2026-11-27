//! Fonts from the system: one named in the config to draw the text with, and fallbacks
//! for characters the built-in fonts lack (CJK, Thai, …).
//!
//! egui asks a font provider only when no installed font has a glyph, once per
//! (family, character), so nothing here runs while every text is Latin or Cyrillic.
//! The fallback comes from the config when one is set, otherwise from `fc-match`.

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

/// How the face of a font is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face<'a> {
    /// The face with this number in a font file (a `.ttc` collection has several); a
    /// font name takes 0 only, its face is fontconfig's choice.
    Index(u32),
    /// fontconfig's properties for the face (`style=Medium`,
    /// `weight=semibold:width=condensed`): added to a font name, or matched against the
    /// faces of a font file, which is then the only font fontconfig is shown.
    Pattern(&'a str),
}

/// The face fontconfig has for `name` (`Inter`, `JetBrains Mono:style=Bold`), or of
/// `name` itself when it is a path to a font file; checked to be a font egui can load.
/// The error says what to do. Takes as long as starting fc-match, about 10–20 ms: call
/// it off the startup path.
pub fn find(name: &str, face: Face<'_>) -> Result<FontFace, String> {
    let face = match (name.contains('/'), face) {
        (true, Face::Index(index)) => (PathBuf::from(name), index),
        (true, Face::Pattern(pattern)) => match_in_file(Path::new(name), trimmed(pattern))?,
        (false, Face::Index(1..)) => {
            return Err(format!(
                "font_index applies to a font file, and {name:?} is a font name; \
                 choose its face with font_pattern"
            ));
        }
        (false, face) => {
            let query = match face {
                Face::Pattern(pattern) => format!("{name}:{}", trimmed(pattern)),
                Face::Index(_) => name.to_string(),
            };
            let output = std::process::Command::new("fc-match")
                .arg("--format=%{family}\\n%{file}\\n%{index}")
                .arg(&query)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .map_err(|error| {
                    format!("cannot run fc-match to find the font {name:?}: {error}")
                })?;
            let answer = String::from_utf8_lossy(&output.stdout);
            matched(&answer, name).ok_or_else(|| {
                format!("no installed font is called {name:?}; `fc-list : family` lists them")
            })?
        }
    };
    checked(face)
}

/// A pattern without the colon that starts the properties in fontconfig's syntax.
fn trimmed(pattern: &str) -> &str {
    pattern.trim().trim_start_matches(':')
}

/// `face` when egui can draw it.
fn checked(face: FontFace) -> Result<FontFace, String> {
    // fontconfig numbers the named instances of a variable font (Medium, Bold) from
    // 1 << 16; egui draws a variable font at its default instance only.
    if face.1 > 0xffff {
        return Err(format!(
            "{} is a variable font, drawn only in its default style; for another style \
             choose a font file with that style alone",
            face.0.display()
        ));
    }
    let data = map_file(&face.0)
        .ok_or_else(|| format!("cannot read the font file {}", face.0.display()))?;
    let data = (*data).as_ref();
    if !loadable(data, face.1) {
        if face.1 > 0 && loadable(data, 0) {
            return Err(format!(
                "{} has {} faces, numbered from 0; font_index {} is not one of them",
                face.0.display(),
                faces(data),
                face.1
            ));
        }
        return Err(format!("{} is not a font file (TTF, OTF or TTC)", face.0.display()));
    }
    Ok(face)
}

/// The face of the font file at `path` that fontconfig matches `pattern` with, the file
/// being the only font it knows of. libfontconfig is loaded for this and unloaded after:
/// nothing else needs it, so a launcher without `font_pattern` never loads it.
fn match_in_file(path: &Path, pattern: &str) -> Result<FontFace, String> {
    use fontconfig_sys as fc;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let file = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("the font file name {} has a zero byte", path.display()))?;
    let syntax = "fontconfig's syntax (`style=Medium`, `weight=bold:slant=italic`)";
    let text = CString::new(format!(":{pattern}"))
        .map_err(|_| format!("font_pattern {pattern:?} is not in {syntax}"))?;
    // SAFETY: loading libfontconfig runs its initialisers, which do nothing else.
    let lib = unsafe { fc::Fc::open("libfontconfig.so.1") }
        .map_err(|error| format!("cannot load libfontconfig for font_pattern: {error}"))?;
    // SAFETY: every pointer passed is one fontconfig returned and not yet freed (or a
    // C string that outlives the call); each object is freed once, by its guard.
    unsafe {
        let config = Owned::new((lib.FcConfigCreate)(), *lib.FcConfigDestroy)
            .ok_or("fontconfig cannot start")?;
        if (lib.FcConfigAppFontAddFile)(config.0, file.as_ptr().cast()) == 0 {
            return Err(format!("{} is not a font file (TTF, OTF or TTC)", path.display()));
        }
        let wanted = Owned::new((lib.FcNameParse)(text.as_ptr().cast()), *lib.FcPatternDestroy)
            .ok_or_else(|| format!("font_pattern {pattern:?} is not in {syntax}"))?;
        (lib.FcConfigSubstitute)(config.0, wanted.0, fc::FcMatchPattern);
        (lib.FcDefaultSubstitute)(wanted.0);
        let mut result = fc::FcResultNoMatch;
        let found =
            Owned::new((lib.FcFontMatch)(config.0, wanted.0, &mut result), *lib.FcPatternDestroy)
                .ok_or_else(|| format!("{} has no font fontconfig can use", path.display()))?;
        let mut index = 0;
        (lib.FcPatternGetInteger)(found.0, fc::constants::FC_INDEX.as_ptr(), 0, &mut index);
        Ok((path.to_path_buf(), u32::try_from(index).unwrap_or(0)))
    }
}

/// A fontconfig object, freed when dropped.
struct Owned<T>(*mut T, unsafe extern "C" fn(*mut T));

impl<T> Owned<T> {
    fn new(pointer: *mut T, free: unsafe extern "C" fn(*mut T)) -> Option<Owned<T>> {
        (!pointer.is_null()).then_some(Owned(pointer, free))
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        // SAFETY: the pointer came from fontconfig, non-null, and is freed only here.
        unsafe { (self.1)(self.0) }
    }
}

/// The face in fc-match's answer (families, file and index, a line each) when one of
/// its families is the one asked for, in any case.
fn matched(answer: &str, name: &str) -> Option<FontFace> {
    let mut lines = answer.lines();
    let (families, file) = (lines.next()?, lines.next()?);
    let index = lines.next().and_then(|index| index.parse().ok()).unwrap_or(0);
    let wanted = name.split(':').next().unwrap_or(name).trim();
    families
        .split(',')
        .any(|family| family.trim().eq_ignore_ascii_case(wanted))
        .then(|| (PathBuf::from(file), index))
}

/// How many faces the font file `data` has: a collection says, a font is one.
fn faces(data: &[u8]) -> u32 {
    match data.get(8..12) {
        Some(count) if data.starts_with(b"ttcf") => {
            u32::from_be_bytes(count.try_into().unwrap_or_default())
        }
        _ => 1,
    }
}

/// Whether egui can load face `index` of `data`. egui panics on a font it cannot load,
/// so these are the checks its parser (read-fonts' `FontRef::from_index`) makes up front;
/// the tables themselves are read lazily and their faults only lose glyphs.
fn loadable(data: &[u8], index: u32) -> bool {
    let u32_at = |at: usize| {
        let bytes = data.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    };
    // A collection's header and a font's table directory are 12 bytes at least.
    let directory = if data.len() >= 12 && data.starts_with(b"ttcf") {
        let fonts = u32_at(8).unwrap_or(0);
        if index >= fonts {
            return false;
        }
        match u32_at(12 + 4 * index as usize) {
            Some(offset) => offset as usize,
            None => return false,
        }
    } else if index == 0 {
        0
    } else {
        return false;
    };
    const VERSIONS: [u32; 3] =
        [0x0001_0000, u32::from_be_bytes(*b"OTTO"), u32::from_be_bytes(*b"true")];
    data.len().saturating_sub(directory) >= 12
        && u32_at(directory).is_some_and(|version| VERSIONS.contains(&version))
}

/// The configured font, put before the built-in ones: they still draw what it lacks.
/// Not installed when it cannot be read or is no font.
pub(crate) fn install(ctx: &egui::Context, face: &FontFace) -> bool {
    let Some(data) = map_file(&face.0).filter(|data| loadable((**data).as_ref(), face.1)) else {
        return false;
    };
    let families = [FontFamily::Monospace, FontFamily::Proportional]
        .into_iter()
        .map(|family| InsertFontFamily { family, priority: FontPriority::Highest })
        .collect();
    ctx.add_font(FontInsert::new(OWN_FONT, FontData::from_blob(data, face.1), families));
    true
}

/// The name egui knows the configured font by.
pub(crate) const OWN_FONT: &str = "cherrypicker:font";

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
pub(crate) mod tests {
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
    fn takes_the_font_fc_match_finds_only_when_it_is_the_one_asked_for() {
        let inter = "Inter,Inter Display\n/usr/share/fonts/inter/Inter.ttc\n2";
        let face = Some((PathBuf::from("/usr/share/fonts/inter/Inter.ttc"), 2));
        assert_eq!(matched(inter, "Inter"), face);
        assert_eq!(matched(inter, "inter display:style=Bold"), face);
        // fc-match answers with its best font for a name nothing has.
        assert_eq!(matched("DejaVu Sans\n/usr/share/fonts/DejaVuSans.ttf\n0", "Intr"), None);
        assert_eq!(matched("", "Inter"), None);
    }

    /// egui's own Hack, as a font file of one's own would be.
    pub(crate) fn hack() -> Vec<u8> {
        egui::FontDefinitions::default().font_data["Hack"].bytes().to_vec()
    }

    #[test]
    fn takes_a_font_file_by_its_path_when_egui_can_load_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let font = dir.path().join("My Font.ttf");
        std::fs::write(&font, hack()).expect("write file");
        assert_eq!(find(font.to_str().expect("utf-8"), Face::Index(0)), Ok((font.clone(), 0)));
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, b"not really a font").expect("write file");
        assert!(
            find(text.to_str().expect("utf-8"), Face::Index(0))
                .is_err_and(|error| error.contains("not a font"))
        );
        assert!(find("/no/such/font.ttf", Face::Index(0)).is_err());
    }

    /// A font collection of Hack (Regular) and Ubuntu Light, both from egui.
    fn collection() -> Vec<u8> {
        let fonts = egui::FontDefinitions::default().font_data;
        let faces = [fonts["Hack"].bytes(), fonts["Ubuntu-Light"].bytes()];
        let mut data = b"ttcf\0\x01\0\0\0\0\0\x02".to_vec();
        let header = data.len() + 4 * faces.len();
        data.resize(header, 0);
        for (number, face) in faces.into_iter().enumerate() {
            data.resize(data.len().next_multiple_of(4), 0);
            let start = data.len();
            data[12 + 4 * number..16 + 4 * number].copy_from_slice(&(start as u32).to_be_bytes());
            data.extend_from_slice(face);
            // The table offsets count from the start of the file, not of the face.
            let tables = u16::from_be_bytes([face[4], face[5]]) as usize;
            for table in 0..tables {
                let at = start + 12 + 16 * table + 8;
                let offset = u32::from_be_bytes(data[at..at + 4].try_into().expect("4 bytes"));
                data[at..at + 4].copy_from_slice(&(offset + start as u32).to_be_bytes());
            }
        }
        data
    }

    #[test]
    fn picks_the_face_of_a_font_file_its_pattern_asks_for() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("Two.ttc");
        std::fs::write(&path, collection()).expect("write file");
        let file = path.to_str().expect("utf-8");
        assert_eq!(find(file, Face::Index(0)), Ok((path.clone(), 0)));
        assert_eq!(find(file, Face::Pattern("weight=light")), Ok((path.clone(), 1)));
        assert_eq!(find(file, Face::Pattern(":style=Light")), Ok((path.clone(), 1)));
        assert_eq!(find(file, Face::Pattern("style=Regular")), Ok((path.clone(), 0)));
        let error = find(file, Face::Pattern("weight=abc")).expect_err("not fontconfig's");
        assert!(error.contains("fontconfig's syntax"), "{error}");
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, b"not really a font").expect("write file");
        let error =
            find(text.to_str().expect("utf-8"), Face::Pattern("style=Light")).expect_err("text");
        assert!(error.contains("not a font"), "{error}");
    }

    #[test]
    fn takes_the_face_of_a_font_file_by_its_number() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("Two.ttc");
        std::fs::write(&path, collection()).expect("write file");
        let file = path.to_str().expect("utf-8");
        assert_eq!(find(file, Face::Index(1)), Ok((path.clone(), 1)));
        let error = find(file, Face::Index(2)).expect_err("no third face");
        assert!(error.ends_with("has 2 faces, numbered from 0; font_index 2 is not one of them"));
        let error = find("Inter", Face::Index(1)).expect_err("a name");
        assert!(error.contains("font_pattern"), "{error}");
    }

    #[test]
    fn says_a_style_of_a_variable_font_cannot_be_drawn() {
        let dir = tempfile::tempdir().expect("temp dir");
        let font = dir.path().join("Variable.ttf");
        std::fs::write(&font, hack()).expect("write file");
        let error = checked((font, 5 << 16)).expect_err("a named instance");
        assert!(error.contains("variable font"), "{error}");
    }

    #[test]
    fn checks_what_egui_would_panic_on() {
        let hack = hack();
        assert!(loadable(&hack, 0));
        assert!(!loadable(&hack, 1), "a single font has face 0 only");
        assert!(!loadable(b"not really a font", 0));
        assert!(!loadable(&hack[..8], 0));
        // A collection of one font, whose table directory starts at byte 16.
        let mut collection = b"ttcf\0\x01\0\0\0\0\0\x01\0\0\0\x10".to_vec();
        collection.extend_from_slice(&hack[..12]);
        assert!(loadable(&collection, 0));
        assert!(!loadable(&collection, 1));
        collection[12..16].copy_from_slice(&1000u32.to_be_bytes());
        assert!(!loadable(&collection, 0), "the directory lies past the end");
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
