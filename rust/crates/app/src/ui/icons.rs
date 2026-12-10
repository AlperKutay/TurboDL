//! The renderer's icons (`apps/desktop/src/renderer/src/components/Icon.tsx`): the same SVG paths,
//! stroked as there (24×24 view box, width 2, round caps and joins), rendered by `egui_extras`'
//! SVG loader (resvg). Each icon is drawn white and tinted with the text colour when shown; the
//! loaders rasterize at the screen's pixel size and cache the textures.

use eframe::egui::{self, Color32, ImageSource, Vec2};

/// TS `IconName`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconName {
    Plus,
    Play,
    Pause,
    Trash,
    PlayAll,
    Stop,
    Clock,
    Sliders,
    Folder,
    Download,
    Link,
    Video,
    Music,
    App,
    Archive,
    Doc,
    Image,
    File,
    List,
    Check,
    Queue,
    Close,
    Bookmark,
    User,
}

impl IconName {
    pub const ALL: [IconName; 24] = [
        IconName::Plus,
        IconName::Play,
        IconName::Pause,
        IconName::Trash,
        IconName::PlayAll,
        IconName::Stop,
        IconName::Clock,
        IconName::Sliders,
        IconName::Folder,
        IconName::Download,
        IconName::Link,
        IconName::Video,
        IconName::Music,
        IconName::App,
        IconName::Archive,
        IconName::Doc,
        IconName::Image,
        IconName::File,
        IconName::List,
        IconName::Check,
        IconName::Queue,
        IconName::Close,
        IconName::Bookmark,
        IconName::User,
    ];

    /// The key of `PATHS` in `Icon.tsx`.
    pub fn name(self) -> &'static str {
        match self {
            IconName::Plus => "plus",
            IconName::Play => "play",
            IconName::Pause => "pause",
            IconName::Trash => "trash",
            IconName::PlayAll => "playAll",
            IconName::Stop => "stop",
            IconName::Clock => "clock",
            IconName::Sliders => "sliders",
            IconName::Folder => "folder",
            IconName::Download => "download",
            IconName::Link => "link",
            IconName::Video => "video",
            IconName::Music => "music",
            IconName::App => "app",
            IconName::Archive => "archive",
            IconName::Doc => "doc",
            IconName::Image => "image",
            IconName::File => "file",
            IconName::List => "list",
            IconName::Check => "check",
            IconName::Queue => "queue",
            IconName::Close => "close",
            IconName::Bookmark => "bookmark",
            IconName::User => "user",
        }
    }

    /// The icon of a `PATHS` key (e.g. what [`crate::ui::model::category_icon`] returns).
    pub fn from_name(name: &str) -> Option<IconName> {
        IconName::ALL.into_iter().find(|icon| icon.name() == name)
    }

    /// The SVG path of `Icon.tsx`, verbatim.
    pub fn path(self) -> &'static str {
        match self {
            IconName::Plus => "M12 5v14M5 12h14",
            IconName::Play => "M7 5l12 7-12 7z",
            IconName::Pause => "M8 5v14M16 5v14",
            IconName::Trash => "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13",
            IconName::PlayAll => "M3 5l8 7-8 7zM13 5l8 7-8 7z",
            IconName::Stop => "M6 6h12v12H6z",
            IconName::Clock => "M12 7v5l3 3M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z",
            IconName::Sliders => {
                "M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6"
            }
            IconName::Folder => {
                "M3 6a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"
            }
            IconName::Download => "M12 4v11M7 10l5 5 5-5M5 20h14",
            IconName::Link => {
                "M10 14a5 5 0 0 0 7 0l3-3a5 5 0 0 0-7-7l-1 1M14 10a5 5 0 0 0-7 0l-3 3a5 5 0 0 0 7 7l1-1"
            }
            IconName::Video => "M3 6h13v12H3zM16 10l5-3v10l-5-3",
            IconName::Music => {
                "M9 18V5l11-2v13M9 18a3 3 0 1 1-6 0 3 3 0 0 1 6 0zM20 16a3 3 0 1 1-6 0 3 3 0 0 1 6 0z"
            }
            IconName::App => "M4 4h16v16H4zM4 9h16",
            IconName::Archive => "M3 4h18v4H3zM5 8v12h14V8M10 12h4",
            IconName::Doc => "M6 2h9l5 5v15H6zM14 2v6h6M9 13h6M9 17h6",
            IconName::Image => "M3 5h18v14H3zM3 16l5-5 4 4 3-3 6 6M15 9h.01",
            IconName::File => "M6 2h9l5 5v15H6zM14 2v6h6",
            IconName::List => "M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01",
            IconName::Check => "M5 12l5 5L20 7",
            IconName::Queue => "M4 6h16M4 12h10M4 18h7",
            IconName::Close => "M6 6l12 12M18 6L6 18",
            IconName::Bookmark => "M6 3h12v18l-6-4-6 4z",
            IconName::User => "M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21a8 8 0 0 1 16 0",
        }
    }

    /// Where the loaders find the icon's SVG (registered by [`install`]).
    pub fn uri(self) -> &'static str {
        match self {
            IconName::Plus => "bytes://turbodl/icon/plus.svg",
            IconName::Play => "bytes://turbodl/icon/play.svg",
            IconName::Pause => "bytes://turbodl/icon/pause.svg",
            IconName::Trash => "bytes://turbodl/icon/trash.svg",
            IconName::PlayAll => "bytes://turbodl/icon/playAll.svg",
            IconName::Stop => "bytes://turbodl/icon/stop.svg",
            IconName::Clock => "bytes://turbodl/icon/clock.svg",
            IconName::Sliders => "bytes://turbodl/icon/sliders.svg",
            IconName::Folder => "bytes://turbodl/icon/folder.svg",
            IconName::Download => "bytes://turbodl/icon/download.svg",
            IconName::Link => "bytes://turbodl/icon/link.svg",
            IconName::Video => "bytes://turbodl/icon/video.svg",
            IconName::Music => "bytes://turbodl/icon/music.svg",
            IconName::App => "bytes://turbodl/icon/app.svg",
            IconName::Archive => "bytes://turbodl/icon/archive.svg",
            IconName::Doc => "bytes://turbodl/icon/doc.svg",
            IconName::Image => "bytes://turbodl/icon/image.svg",
            IconName::File => "bytes://turbodl/icon/file.svg",
            IconName::List => "bytes://turbodl/icon/list.svg",
            IconName::Check => "bytes://turbodl/icon/check.svg",
            IconName::Queue => "bytes://turbodl/icon/queue.svg",
            IconName::Close => "bytes://turbodl/icon/close.svg",
            IconName::Bookmark => "bytes://turbodl/icon/bookmark.svg",
            IconName::User => "bytes://turbodl/icon/user.svg",
        }
    }
}

/// The toolbar's icons this slice (no Scheduler).
pub const TOOLBAR: [IconName; 8] = [
    IconName::Download,
    IconName::Plus,
    IconName::Play,
    IconName::Pause,
    IconName::Trash,
    IconName::PlayAll,
    IconName::Stop,
    IconName::Sliders,
];

/// The sidebar's icons besides the categories' (no Instagram block this slice).
pub const SIDEBAR: [IconName; 4] = [
    IconName::List,
    IconName::Download,
    IconName::Check,
    IconName::Queue,
];

/// The brand mark (`.brand-mark`) of each theme.
pub const BRAND_LIGHT_URI: &str = "bytes://turbodl/brand-light.svg";
pub const BRAND_DARK_URI: &str = "bytes://turbodl/brand-dark.svg";

/// `<Icon>`'s SVG, stroked white so a tint gives it any colour.
pub fn svg(icon: IconName) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="{}"/></svg>"##,
        icon.path()
    )
}

/// `.brand-mark`: a 28×28 square, radius 8, `linear-gradient(135deg, accent, accent-2)`, with
/// the white download icon (18 px) in the middle.
pub fn brand_svg(accent: Color32, accent_2: Color32) -> String {
    let hex = |c: Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="28" height="28" viewBox="0 0 28 28"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient></defs><rect width="28" height="28" rx="8" fill="url(#g)"/><g transform="translate(5 5) scale(0.75)" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="{}"/></g></svg>"##,
        hex(accent),
        hex(accent_2),
        IconName::Download.path()
    )
}

/// Installs `egui_extras`' loaders and registers every icon's SVG. Once, at start.
pub fn install(ctx: &egui::Context) {
    egui_extras::install_image_loaders(ctx);
    for icon in IconName::ALL {
        ctx.include_bytes(icon.uri(), svg(icon).into_bytes());
    }
    for (uri, dark) in [(BRAND_LIGHT_URI, false), (BRAND_DARK_URI, true)] {
        let p = super::theme::palette(dark);
        ctx.include_bytes(uri, brand_svg(p.accent, p.accent_2).into_bytes());
    }
}

/// The icon at `size` points, in `color`.
pub fn image(icon: IconName, size: f32, color: Color32) -> egui::Image<'static> {
    egui::Image::new(ImageSource::Uri(icon.uri().into()))
        .fit_to_exact_size(Vec2::splat(size))
        .tint(color)
}

/// The brand mark of the theme `dark`.
pub fn brand(dark: bool) -> egui::Image<'static> {
    let uri = if dark {
        BRAND_DARK_URI
    } else {
        BRAND_LIGHT_URI
    };
    egui::Image::new(ImageSource::Uri(uri.into())).fit_to_exact_size(Vec2::splat(28.0))
}
