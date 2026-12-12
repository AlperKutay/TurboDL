//! The screens' pictures as textures (the renderer's `<img>`): asked for only while their tile is on screen, fetched
//! and decoded by `AppCore::instagram_picture` (never on the UI thread), a few at a time, and kept for the next frames.
//! One cache serves the main window and the picker windows (they share egui's context, hence its textures).
//!
//! A tile asks with [`Pictures::get`] each frame it is drawn (a new picture asks the main window for a pass); the
//! main window's logic runs [`Pictures::pump`] every pass: it takes the answers that came, starts what waits,
//! forgets what nobody asked for lately and repaints the windows whose pictures came. Pixels are made ready for
//! the GPU on the blocking threads: the pass only uploads them.
//!
//! What is kept is bounded by its pixels ([`MAX_PIXELS`]), the least recently asked for going first; a large preview
//! is forgotten as soon as nobody asks for it. A picture that couldn't be had is asked for again only when a tile asks
//! for it after a delay that doubles with each failure ([`RETRY_AFTER`] up to [`MAX_RETRY_AFTER`]).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions, ViewportId};

use crate::core::{AppCore, Reply};
use crate::instagram::pictures::Picture;

/// A grid's tile (a 150–250 px square, twice that on a dense screen).
pub const TILE: u32 = 400;
/// A collection's or a backup's cover (32 and 48 px).
pub const COVER: u32 = 128;
/// The large preview.
pub const LARGE: u32 = 1600;

/// How many pictures are fetched at once.
pub const MAX_IN_FLIGHT: usize = 6;
/// How many pixels the kept textures may hold in all (about 256 MB of RGBA).
pub const MAX_PIXELS: usize = 64_000_000;
/// A picture not asked for in this long is no longer wanted (a tile scrolled away, the hold let go): one still
/// waiting to start is dropped, and so is a large preview.
pub const UNWANTED_AFTER: Duration = Duration::from_secs(2);
/// How long after its first failure a picture may be asked for again; doubled with each failure after.
pub const RETRY_AFTER: Duration = Duration::from_secs(2);
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

/// The cache's clock (tests bring their own).
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

type Answer = Result<ColorImage, String>;

enum Slot {
    /// Asked for, not started yet.
    Waiting,
    Loading(Reply<Answer>),
    /// Its texture and how many pixels it holds.
    Ready(TextureHandle, usize),
    /// It couldn't be had (when): the tile stays blank until it is asked for again after the entry's backoff.
    Failed(Instant),
}

struct Entry {
    slot: Slot,
    /// When a tile last asked for it.
    asked: Instant,
    /// The windows that drew it while it wasn't there: repainted when it comes.
    viewports: HashSet<ViewportId>,
    /// How long after its last failure it may be asked for again (zero: it never failed).
    backoff: Duration,
}

/// The pictures' cache, shared by the windows (see the module).
#[derive(Clone)]
pub struct Pictures(Arc<Mutex<Cache>>);

struct Cache {
    entries: HashMap<(String, u32), Entry>,
    /// Pictures asked for over all time (tests: what reached the core).
    started: usize,
    clock: Clock,
    max_pixels: usize,
}

impl Default for Pictures {
    fn default() -> Self {
        Self::with(Arc::new(Instant::now), MAX_PIXELS)
    }
}

impl Pictures {
    /// A cache on `clock`, keeping at most `max_pixels` (tests).
    pub fn with(clock: Clock, max_pixels: usize) -> Self {
        Self(Arc::new(Mutex::new(Cache {
            entries: HashMap::new(),
            started: 0,
            clock,
            max_pixels,
        })))
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The picture at `url` for a tile drawn now, `side` at most ([`TILE`], [`COVER`], [`LARGE`]); `None` until it
    /// came (or when it can't be had). Asking is cheap: nothing starts here, but a picture to start (new, or failed
    /// long enough ago) asks the main window for the pass that starts it (a picker's own frames run no main pass).
    pub fn get(&self, ctx: &egui::Context, url: &str, side: u32) -> Option<TextureHandle> {
        let mut cache = self.cache();
        let now = (cache.clock)();
        let entry = cache
            .entries
            .entry((url.to_string(), side))
            .or_insert_with(|| {
                ctx.request_repaint_of(ViewportId::ROOT);
                Entry {
                    slot: Slot::Waiting,
                    asked: now,
                    viewports: HashSet::new(),
                    backoff: Duration::ZERO,
                }
            });
        entry.asked = now;
        if let Slot::Failed(at) = entry.slot
            && now.duration_since(at) >= entry.backoff
        {
            entry.slot = Slot::Waiting;
            ctx.request_repaint_of(ViewportId::ROOT);
        }
        match &entry.slot {
            Slot::Ready(texture, _) => Some(texture.clone()),
            Slot::Failed(_) => None,
            Slot::Waiting | Slot::Loading(_) => {
                entry.viewports.insert(ctx.viewport_id());
                None
            }
        }
    }

    /// Takes the answers that came, starts what waits (at most [`MAX_IN_FLIGHT`] at once, the latest asked first),
    /// forgets what nobody asked for lately and what is past the pixel budget, and repaints the windows whose
    /// pictures came. From the main window's logic, every pass.
    pub fn pump(&self, ctx: &egui::Context, core: &Arc<AppCore>) {
        let mut cache = self.cache();
        let now = (cache.clock)();
        let mut repaint = HashSet::new();
        for ((url, _), entry) in cache.entries.iter_mut() {
            let Slot::Loading(reply) = &mut entry.slot else {
                continue;
            };
            let Some(answer) = reply.try_take() else {
                continue;
            };
            entry.slot = match answer {
                Ok(image) => {
                    let pixels = image.width() * image.height();
                    entry.backoff = Duration::ZERO;
                    let texture = ctx.load_texture(url.clone(), image, TextureOptions::LINEAR);
                    Slot::Ready(texture, pixels)
                }
                Err(_) => {
                    entry.backoff = if entry.backoff.is_zero() {
                        RETRY_AFTER
                    } else {
                        (entry.backoff * 2).min(MAX_RETRY_AFTER)
                    };
                    Slot::Failed(now)
                }
            };
            repaint.extend(entry.viewports.drain());
        }
        // not wanted now: a tile scrolled away before its picture started (its window draws it again if it shows), a
        // large preview let go, a failure nobody asked about for longer than its backoff could last
        cache.entries.retain(|(_, side), entry| {
            let idle = now.duration_since(entry.asked);
            let unwanted = match entry.slot {
                Slot::Waiting => idle > UNWANTED_AFTER,
                Slot::Ready(..) => *side == LARGE && idle > UNWANTED_AFTER,
                Slot::Failed(_) => idle > MAX_RETRY_AFTER,
                Slot::Loading(_) => false,
            };
            if unwanted {
                repaint.extend(entry.viewports.drain());
            }
            !unwanted
        });
        let in_flight = cache
            .entries
            .values()
            .filter(|e| matches!(e.slot, Slot::Loading(_)))
            .count();
        let mut waiting: Vec<((String, u32), Instant)> = cache
            .entries
            .iter()
            .filter(|(_, e)| matches!(e.slot, Slot::Waiting))
            .map(|(key, e)| (key.clone(), e.asked))
            .collect();
        waiting.sort_by_key(|(_, asked)| std::cmp::Reverse(*asked));
        for (key, _) in waiting
            .into_iter()
            .take(MAX_IN_FLIGHT.saturating_sub(in_flight))
        {
            let (url, side) = key.clone();
            let reply = core.spawn(move |c| async move {
                let picture = c.instagram_picture(url, side).await?;
                // made ready for the GPU on the blocking threads: the UI only uploads it
                tokio::task::spawn_blocking(move || {
                    let Picture { size, rgba } = picture;
                    ColorImage::from_rgba_unmultiplied(size, &rgba)
                })
                .await
                .map_err(|e| e.to_string())
            });
            if let Some(entry) = cache.entries.get_mut(&key) {
                entry.slot = Slot::Loading(reply);
            }
            cache.started += 1;
        }
        // past the pixel budget: the least recently asked for go first
        let mut kept: Vec<((String, u32), Instant, usize)> = cache
            .entries
            .iter()
            .filter_map(|(key, e)| match e.slot {
                Slot::Ready(_, pixels) => Some((key.clone(), e.asked, pixels)),
                _ => None,
            })
            .collect();
        let mut total: usize = kept.iter().map(|(_, _, pixels)| pixels).sum();
        if total > cache.max_pixels {
            kept.sort_by_key(|(_, asked, _)| *asked);
            for (key, _, pixels) in kept {
                if total <= cache.max_pixels {
                    break;
                }
                cache.entries.remove(&key);
                total -= pixels;
            }
        }
        drop(cache);
        for viewport in repaint {
            ctx.request_repaint_of(viewport);
        }
    }

    /// How many pictures were sent for so far (tests).
    pub fn started(&self) -> usize {
        self.cache().started
    }

    /// How many are on their way now (tests).
    pub fn in_flight(&self) -> usize {
        self.cache()
            .entries
            .values()
            .filter(|e| matches!(e.slot, Slot::Loading(_)))
            .count()
    }

    /// The pictures kept as textures, and their pixels in all (tests).
    pub fn kept(&self) -> (Vec<(String, u32)>, usize) {
        let cache = self.cache();
        let mut keys = Vec::new();
        let mut pixels = 0;
        for (key, entry) in &cache.entries {
            if let Slot::Ready(_, p) = entry.slot {
                keys.push(key.clone());
                pixels += p;
            }
        }
        keys.sort();
        (keys, pixels)
    }
}
