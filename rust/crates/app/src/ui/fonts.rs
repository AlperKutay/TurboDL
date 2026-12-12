//! The system UI font, as `styles.css` asks for it (`font: 13px/1.4 system-ui, -apple-system,
//! "Segoe UI", Roboto, sans-serif`), with its semibold (600) and bold (700) faces as the named
//! families [`SEMIBOLD`] and [`BOLD`]: [`semibold`] and [`bold`] give the font of the places the CSS
//! sets those weights. egui's own fonts stay after the system font in every family, for the glyphs
//! it lacks; when no system font is found (or its regular file doesn't load) egui's fonts are all
//! there is, and the bold families are bound to them. The bundled marks face ([`MARKS`]) comes last
//! in every family, monospace too, on every OS. Nothing here can stop the app from starting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{
    self, FontData, FontDefinitions, FontFamily, FontId, FontTweak, epaint::text::VariationCoords,
};

/// The named family of the semibold (600) face.
pub const SEMIBOLD: &str = "semibold";
/// The named family of the bold (700) face.
pub const BOLD: &str = "bold";

/// The system font's faces among [`FontDefinitions::font_data`].
pub const SYSTEM_REGULAR: &str = "system-regular";
pub const SYSTEM_SEMIBOLD: &str = "system-semibold";
pub const SYSTEM_BOLD: &str = "system-bold";

/// The marks face among [`FontDefinitions::font_data`]: last in every family, for the marks the UI
/// draws that neither egui's fonts nor the system font may have.
pub const MARKS: &str = "marks";

/// Noto Sans Symbols 2 (SIL OFL 1.1) cut down to ✓ ⚠ ✗ ⏳ ▶ (the list rows' marks, the video
/// badges' ▶); see `assets/fonts/README.md`.
const MARKS_FONT: &[u8] = include_bytes!("../../assets/fonts/NotoSansSymbols2-Marks.ttf");

/// The font of `font-weight: 600` at `size`.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// The font of `font-weight: 700` (and of `h1`–`h3`, `strong`) at `size`.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}

/// One weight of a font: a file under the font folder, and the `wght` to set when the file is a
/// variable font holding every weight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Face {
    pub file: &'static str,
    pub wght: Option<f32>,
}

impl Face {
    /// A static font file of one weight.
    pub const fn file(file: &'static str) -> Self {
        Self { file, wght: None }
    }

    /// A variable font file, at weight `wght`.
    pub const fn variable(file: &'static str, wght: f32) -> Self {
        Self {
            file,
            wght: Some(wght),
        }
    }
}

/// A system UI font: its regular (400), semibold (600) and bold (700) faces. A weight the font
/// doesn't have names the file CSS font matching would pick instead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemFont {
    pub regular: Face,
    pub semibold: Face,
    pub bold: Face,
}

impl SystemFont {
    const fn statics(regular: &'static str, semibold: &'static str, bold: &'static str) -> Self {
        Self {
            regular: Face::file(regular),
            semibold: Face::file(semibold),
            bold: Face::file(bold),
        }
    }

    const fn variable(file: &'static str) -> Self {
        Self {
            regular: Face::variable(file, 400.0),
            semibold: Face::variable(file, 600.0),
            bold: Face::variable(file, 700.0),
        }
    }
}

/// Windows (`%WINDIR%\Fonts`): Segoe UI, what `system-ui` is there.
pub const WINDOWS: &[SystemFont] = &[SystemFont::statics(
    "segoeui.ttf",
    "seguisb.ttf",
    "segoeuib.ttf",
)];

/// macOS (`/System/Library/Fonts`): San Francisco, one variable file since macOS 10.15. Older
/// systems get egui's fonts.
pub const MACOS: &[SystemFont] = &[SystemFont::variable("SFNS.ttf")];

/// Linux (`/usr/share/fonts`), without fontconfig: the first of Ubuntu, Noto Sans and DejaVu Sans
/// found where the common distributions put them. Ubuntu has no semibold (600 is its bold) and
/// DejaVu Sans neither.
pub const LINUX: &[SystemFont] = &[
    // Ubuntu before 23.10, then the variable font that replaced it
    SystemFont::statics(
        "truetype/ubuntu/Ubuntu-R.ttf",
        "truetype/ubuntu/Ubuntu-B.ttf",
        "truetype/ubuntu/Ubuntu-B.ttf",
    ),
    SystemFont::variable("truetype/ubuntu/Ubuntu[wdth,wght].ttf"),
    // Debian/Ubuntu (fonts-noto-core), Arch (noto-fonts), Fedora (google-noto-sans-vf-fonts)
    SystemFont::statics(
        "truetype/noto/NotoSans-Regular.ttf",
        "truetype/noto/NotoSans-SemiBold.ttf",
        "truetype/noto/NotoSans-Bold.ttf",
    ),
    SystemFont::statics(
        "noto/NotoSans-Regular.ttf",
        "noto/NotoSans-SemiBold.ttf",
        "noto/NotoSans-Bold.ttf",
    ),
    // the variable Noto Sans: older packages name it by its weight axis, newer ones (with a
    // width axis too) by both
    SystemFont::variable("google-noto-vf/NotoSans[wght].ttf"),
    SystemFont::variable("google-noto-vf/NotoSans[wdth,wght].ttf"),
    SystemFont::variable("noto/NotoSans[wdth,wght].ttf"),
    SystemFont::variable("truetype/noto/NotoSans[wdth,wght].ttf"),
    // Debian/Ubuntu (fonts-dejavu-core), Fedora, Arch
    SystemFont::statics(
        "truetype/dejavu/DejaVuSans.ttf",
        "truetype/dejavu/DejaVuSans-Bold.ttf",
        "truetype/dejavu/DejaVuSans-Bold.ttf",
    ),
    SystemFont::statics(
        "dejavu-sans-fonts/DejaVuSans.ttf",
        "dejavu-sans-fonts/DejaVuSans-Bold.ttf",
        "dejavu-sans-fonts/DejaVuSans-Bold.ttf",
    ),
    SystemFont::statics(
        "TTF/DejaVuSans.ttf",
        "TTF/DejaVuSans-Bold.ttf",
        "TTF/DejaVuSans-Bold.ttf",
    ),
];

/// This OS's font folder and the fonts to look for there.
fn system_fonts() -> (PathBuf, &'static [SystemFont]) {
    if cfg!(windows) {
        let windows = std::env::var_os("WINDIR")
            .or_else(|| std::env::var_os("SystemRoot"))
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        (windows.join("Fonts"), WINDOWS)
    } else if cfg!(target_os = "macos") {
        (PathBuf::from("/System/Library/Fonts"), MACOS)
    } else {
        (PathBuf::from("/usr/share/fonts"), LINUX)
    }
}

/// The fonts with this OS's system font from `font_dir`.
pub fn font_definitions(font_dir: &Path) -> FontDefinitions {
    definitions_from(font_dir, system_fonts().1)
}

/// The fonts with the first of `candidates` whose regular face loads from `font_dir`.
pub fn definitions_from(font_dir: &Path, candidates: &[SystemFont]) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    defs.font_data.insert(
        MARKS.to_string(),
        Arc::new(FontData::from_static(MARKS_FONT)),
    );
    let mut fallbacks = defs.families[&FontFamily::Proportional].clone();
    fallbacks.push(MARKS.to_string());
    defs.families
        .get_mut(&FontFamily::Monospace)
        .expect("egui's monospace family")
        .push(MARKS.to_string());
    let mut files = Files::new(font_dir);
    let found = candidates.iter().find_map(|font| {
        let regular = files.load(font.regular)?;
        // CSS font matching: 600 tries heavier first, 700 lighter, then the regular face
        let semibold = files
            .load(font.semibold)
            .or_else(|| files.load(font.bold))
            .unwrap_or_else(|| regular.clone());
        let bold = files
            .load(font.bold)
            .or_else(|| files.load(font.semibold))
            .unwrap_or_else(|| regular.clone());
        Some([regular, semibold, bold])
    });
    let chain = |first: Option<&str>| -> Vec<String> {
        first
            .map(str::to_string)
            .into_iter()
            .chain(fallbacks.iter().cloned())
            .collect()
    };
    let families = [
        (FontFamily::Proportional, SYSTEM_REGULAR),
        (FontFamily::Name(SEMIBOLD.into()), SYSTEM_SEMIBOLD),
        (FontFamily::Name(BOLD.into()), SYSTEM_BOLD),
    ];
    match found {
        Some(faces) => {
            for ((family, name), data) in families.into_iter().zip(faces) {
                defs.font_data.insert(name.to_string(), Arc::new(data));
                defs.families.insert(family, chain(Some(name)));
            }
        }
        None => {
            for (family, _) in families {
                defs.families.insert(family, chain(None));
            }
        }
    }
    defs
}

/// Reads font files once each; a file that is missing or doesn't parse as a font is `None`.
struct Files<'a> {
    dir: &'a Path,
    read: HashMap<&'static str, Option<egui::epaint::text::Blob>>,
}

impl<'a> Files<'a> {
    fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            read: HashMap::new(),
        }
    }

    fn load(&mut self, face: Face) -> Option<FontData> {
        let dir = self.dir;
        let blob = self
            .read
            .entry(face.file)
            .or_insert_with(|| {
                let bytes = std::fs::read(dir.join(face.file)).ok()?;
                // egui panics on a font it can't parse: check before handing it over
                skrifa::FontRef::from_index(&bytes, 0).ok()?;
                Some(Arc::new(bytes) as egui::epaint::text::Blob)
            })
            .clone()?;
        let mut data = FontData::from_blob(blob, 0);
        if let Some(wght) = face.wght {
            data = data.tweak(FontTweak {
                coords: VariationCoords::new([(b"wght", wght)]),
                ..FontTweak::default()
            });
        }
        Some(data)
    }
}

/// The fonts with this OS's system font (egui's fonts and the marks face when there is none): what
/// the app draws with.
pub fn system() -> FontDefinitions {
    font_definitions(&system_fonts().0)
}

/// egui's fonts and the marks face, with the bold families bound to them; reads no file. Tests
/// lay out with these, so their results don't depend on the fonts of the machine they run on.
pub fn bundled() -> FontDefinitions {
    definitions_from(Path::new(""), &[])
}
