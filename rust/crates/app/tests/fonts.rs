//! The system font: which files of a font folder become egui's fonts, the weights' named
//! families, egui's own fonts kept after them for the glyphs the system font lacks, and egui's
//! fonts alone when the folder has nothing usable; the app's marks face last in every family.

use std::path::Path;
use std::sync::Arc;

use eframe::egui::{self, FontDefinitions, FontFamily, FontId};
use turbodl_app::ui::fonts::{self, Face, SystemFont};

/// Three different valid font files, from egui's bundled fonts.
fn ubuntu() -> Vec<u8> {
    bundled("Ubuntu-Light")
}

fn hack() -> Vec<u8> {
    bundled("Hack")
}

fn icons_font() -> Vec<u8> {
    bundled("egui-icons")
}

fn bundled(name: &str) -> Vec<u8> {
    FontDefinitions::default().font_data[name].bytes().to_vec()
}

fn put(dir: &Path, file: &str, bytes: &[u8]) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn semibold_family() -> FontFamily {
    FontFamily::Name(fonts::SEMIBOLD.into())
}

fn bold_family() -> FontFamily {
    FontFamily::Name(fonts::BOLD.into())
}

/// egui's own `family` chain, then the marks face.
fn egui_chain(family: &FontFamily) -> Vec<String> {
    let mut chain = FontDefinitions::default().families[family].clone();
    chain.push(fonts::MARKS.to_string());
    chain
}

/// egui's own proportional chain and the marks face, after `first`.
fn chain_after(first: &str) -> Vec<String> {
    let mut chain = vec![first.to_string()];
    chain.extend(egui_chain(&FontFamily::Proportional));
    chain
}

fn bytes_of(defs: &FontDefinitions, name: &str) -> Vec<u8> {
    defs.font_data[name].bytes().to_vec()
}

/// egui's fonts and the marks face, no system font.
fn assert_egui_defaults_only(defs: &FontDefinitions) {
    let default = FontDefinitions::default();
    let mut names = default.font_data.keys().cloned().collect::<Vec<_>>();
    names.push(fonts::MARKS.to_string());
    names.sort();
    assert_eq!(defs.font_data.keys().cloned().collect::<Vec<_>>(), names);
    let proportional = &egui_chain(&FontFamily::Proportional);
    assert_eq!(&defs.families[&FontFamily::Proportional], proportional);
    assert_eq!(
        defs.families[&FontFamily::Monospace],
        egui_chain(&FontFamily::Monospace)
    );
    // the bold families are bound even so: text drawn with them must not be fontless
    assert_eq!(&defs.families[&semibold_family()], proportional);
    assert_eq!(&defs.families[&bold_family()], proportional);
}

#[test]
fn windows_uses_segoe_ui_and_its_semibold_and_bold_files() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "segoeui.ttf", &ubuntu());
    put(dir.path(), "seguisb.ttf", &hack());
    put(dir.path(), "segoeuib.ttf", &icons_font());

    let defs = fonts::definitions_from(dir.path(), fonts::WINDOWS);

    assert_eq!(bytes_of(&defs, fonts::SYSTEM_REGULAR), ubuntu());
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_SEMIBOLD), hack());
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_BOLD), icons_font());
    // the system font first, egui's fonts after it for what it lacks
    assert_eq!(
        defs.families[&FontFamily::Proportional],
        chain_after(fonts::SYSTEM_REGULAR)
    );
    assert_eq!(
        defs.families[&semibold_family()],
        chain_after(fonts::SYSTEM_SEMIBOLD)
    );
    assert_eq!(
        defs.families[&bold_family()],
        chain_after(fonts::SYSTEM_BOLD)
    );
    // monospace stays egui's, with the marks face last
    assert_eq!(
        defs.families[&FontFamily::Monospace],
        egui_chain(&FontFamily::Monospace)
    );
    for name in FontDefinitions::builtin_font_names() {
        assert!(defs.font_data.contains_key(*name), "{name} kept");
    }
}

#[test]
fn an_empty_or_missing_folder_gives_egui_fonts_only() {
    let dir = tempfile::tempdir().unwrap();
    assert_egui_defaults_only(&fonts::definitions_from(dir.path(), fonts::WINDOWS));
    assert_egui_defaults_only(&fonts::definitions_from(
        &dir.path().join("not-there"),
        fonts::WINDOWS,
    ));
}

#[test]
fn a_file_that_is_not_a_font_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "segoeui.ttf", b"not a font at all");
    put(dir.path(), "seguisb.ttf", &hack());
    put(dir.path(), "segoeuib.ttf", &hack());
    assert_egui_defaults_only(&fonts::definitions_from(dir.path(), fonts::WINDOWS));

    // a broken bold face is skipped like a missing one
    put(dir.path(), "segoeui.ttf", &ubuntu());
    put(dir.path(), "segoeuib.ttf", &[0u8; 64]);
    let defs = fonts::definitions_from(dir.path(), fonts::WINDOWS);
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_BOLD), hack());
}

#[test]
fn without_its_regular_face_a_font_is_not_used() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "seguisb.ttf", &hack());
    put(dir.path(), "segoeuib.ttf", &hack());
    assert_egui_defaults_only(&fonts::definitions_from(dir.path(), fonts::WINDOWS));
}

#[test]
fn a_missing_weight_takes_the_nearest_face_the_font_has() {
    // CSS font matching: 600 looks heavier first (700), 700 looks lighter (600), then 400
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "segoeui.ttf", &ubuntu());
    put(dir.path(), "segoeuib.ttf", &hack());
    let defs = fonts::definitions_from(dir.path(), fonts::WINDOWS);
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_SEMIBOLD), hack());
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_BOLD), hack());

    std::fs::remove_file(dir.path().join("segoeuib.ttf")).unwrap();
    put(dir.path(), "seguisb.ttf", &icons_font());
    let defs = fonts::definitions_from(dir.path(), fonts::WINDOWS);
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_SEMIBOLD), icons_font());
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_BOLD), icons_font());

    std::fs::remove_file(dir.path().join("seguisb.ttf")).unwrap();
    let defs = fonts::definitions_from(dir.path(), fonts::WINDOWS);
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_SEMIBOLD), ubuntu());
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_BOLD), ubuntu());
    assert_eq!(
        defs.families[&bold_family()],
        chain_after(fonts::SYSTEM_BOLD)
    );
}

#[test]
fn a_variable_font_is_read_once_and_set_to_each_weight() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "SFNS.ttf", &ubuntu());
    let defs = fonts::definitions_from(dir.path(), fonts::MACOS);

    let regular = &defs.font_data[fonts::SYSTEM_REGULAR];
    let semibold = &defs.font_data[fonts::SYSTEM_SEMIBOLD];
    let bold = &defs.font_data[fonts::SYSTEM_BOLD];
    assert!(Arc::ptr_eq(&regular.font, &semibold.font));
    assert!(Arc::ptr_eq(&regular.font, &bold.font));
    let wght = |w: f32| egui::epaint::text::VariationCoords::new([(b"wght", w)]);
    assert_eq!(regular.tweak.coords, wght(400.0));
    assert_eq!(semibold.tweak.coords, wght(600.0));
    assert_eq!(bold.tweak.coords, wght(700.0));
}

#[test]
fn the_first_font_found_wins_and_files_may_sit_in_subfolders() {
    let candidates = &[
        SystemFont {
            regular: Face::file("a/A-Regular.ttf"),
            semibold: Face::file("a/A-SemiBold.ttf"),
            bold: Face::file("a/A-Bold.ttf"),
        },
        SystemFont {
            regular: Face::file("b/deeper/B.ttf"),
            semibold: Face::file("b/deeper/B-Bold.ttf"),
            bold: Face::file("b/deeper/B-Bold.ttf"),
        },
    ];
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "a/A-Bold.ttf", &icons_font());
    put(dir.path(), "b/deeper/B.ttf", &ubuntu());
    put(dir.path(), "b/deeper/B-Bold.ttf", &hack());
    let defs = fonts::definitions_from(dir.path(), candidates);
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_REGULAR), ubuntu());
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_SEMIBOLD), hack());
    // one file for two weights is read once
    assert!(Arc::ptr_eq(
        &defs.font_data[fonts::SYSTEM_SEMIBOLD].font,
        &defs.font_data[fonts::SYSTEM_BOLD].font
    ));

    put(dir.path(), "a/A-Regular.ttf", &hack());
    let defs = fonts::definitions_from(dir.path(), candidates);
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_REGULAR), hack());
    assert_eq!(bytes_of(&defs, fonts::SYSTEM_SEMIBOLD), icons_font());
}

#[test]
fn every_os_list_names_relative_files_with_a_regular_face() {
    for list in [fonts::WINDOWS, fonts::MACOS, fonts::LINUX] {
        assert!(!list.is_empty());
        for font in list {
            for face in [font.regular, font.semibold, font.bold] {
                assert!(Path::new(face.file).is_relative(), "{}", face.file);
            }
        }
    }
    assert_eq!(fonts::WINDOWS[0].regular, Face::file("segoeui.ttf"));
    assert_eq!(fonts::WINDOWS[0].semibold, Face::file("seguisb.ttf"));
    assert_eq!(fonts::WINDOWS[0].bold, Face::file("segoeuib.ttf"));
    // the variable Noto Sans, under both of its file names
    for file in ["NotoSans[wght].ttf", "NotoSans[wdth,wght].ttf"] {
        assert!(
            fonts::LINUX
                .iter()
                .any(|f| f.regular.file == format!("google-noto-vf/{file}")
                    && f.regular.wght == Some(400.0)),
            "{file}"
        );
    }
}

#[test]
fn the_weight_helpers_name_the_bold_families() {
    assert_eq!(fonts::semibold(11.5), FontId::new(11.5, semibold_family()));
    assert_eq!(fonts::bold(16.0), FontId::new(16.0, bold_family()));
}

/// Every non-ASCII character the window's text draws (`src/ui`, and core's lines it shows), and ×:
/// the list rows' marks (✓ ⚠ ✗ ⏳) and the video badges' ▶ come from the marks face. (⌘ is not
/// drawn: egui's fonts have none, so the help text says "Cmd".)
const SYMBOLS: &str = "·–—“”•…›×✓⚠✗⏳▶";

fn assert_glyphs(defs: FontDefinitions) {
    let ctx = egui::Context::default();
    ctx.set_fonts(defs);
    ctx.run_ui(Default::default(), |_| {})
        .textures_delta
        .clear();
    for family in [
        FontFamily::Proportional,
        FontFamily::Monospace,
        semibold_family(),
        bold_family(),
    ] {
        let font = FontId::new(13.0, family);
        for c in format!("Aa1 {SYMBOLS}").chars() {
            assert!(
                ctx.fonts_mut(|f| f.has_glyph(&font, c)),
                "{c:?} in {:?}",
                font.family
            );
        }
    }
}

#[test]
fn the_windows_text_has_its_glyphs_in_every_weight() {
    let dir = tempfile::tempdir().unwrap();
    assert_glyphs(fonts::definitions_from(dir.path(), fonts::WINDOWS));
    // what a system font lacks comes from egui's fonts after it (egui's icon font has no letters)
    put(dir.path(), "segoeui.ttf", &icons_font());
    put(dir.path(), "seguisb.ttf", &icons_font());
    put(dir.path(), "segoeuib.ttf", &icons_font());
    let defs = fonts::definitions_from(dir.path(), fonts::WINDOWS);
    let mut alone = defs.clone();
    alone.families.insert(
        FontFamily::Proportional,
        vec![fonts::SYSTEM_REGULAR.to_string()],
    );
    let ctx = egui::Context::default();
    ctx.set_fonts(alone);
    ctx.run_ui(Default::default(), |_| {})
        .textures_delta
        .clear();
    assert!(!ctx.fonts_mut(|f| f.has_glyph(&FontId::proportional(13.0), 'A')));
    assert_glyphs(defs);
}

#[test]
fn bundled_is_egui_fonts_and_the_marks_with_the_bold_families_bound() {
    // what tests lay out with: the same on every OS, whatever fonts the machine has
    assert_egui_defaults_only(&fonts::bundled());
    assert_glyphs(fonts::bundled());
}

#[test]
fn the_system_fonts_draw_every_mark_too() {
    // whatever this machine's system font lacks, the marks face has
    assert_glyphs(fonts::system());
}

#[test]
fn the_marks_face_holds_the_marks_alone() {
    let defs = fonts::bundled();
    let mut alone = defs.clone();
    alone
        .families
        .insert(FontFamily::Proportional, vec![fonts::MARKS.to_string()]);
    let ctx = egui::Context::default();
    ctx.set_fonts(alone);
    ctx.run_ui(Default::default(), |_| {})
        .textures_delta
        .clear();
    let font = FontId::proportional(13.0);
    for c in "✓⚠✗⏳▶".chars() {
        assert!(ctx.fonts_mut(|f| f.has_glyph(&font, c)), "{c:?}");
    }
    // a subset: no letters, nothing else
    assert!(!ctx.fonts_mut(|f| f.has_glyph(&font, 'A')));
    assert!(defs.font_data[fonts::MARKS].bytes().len() < 8 * 1024);
}

#[test]
fn the_system_fonts_bind_the_families_with_whatever_this_machine_has() {
    let ctx = egui::Context::default();
    ctx.set_fonts(fonts::system());
    ctx.run_ui(Default::default(), |ui| {
        ui.label(egui::RichText::new("Downloads").font(fonts::bold(16.0)));
        ui.label(egui::RichText::new("File name").font(fonts::semibold(12.0)));
    })
    .textures_delta
    .clear();
    let families = ctx.fonts(|f| f.families());
    assert!(families.contains(&semibold_family()));
    assert!(families.contains(&bold_family()));
}
