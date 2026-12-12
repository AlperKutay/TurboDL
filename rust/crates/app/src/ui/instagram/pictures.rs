//! The screens' pictures as textures (the renderer's `<img>`): asked for only while their tile is on screen, fetched
//! and decoded by `AppCore::instagram_picture` (never on the UI thread), a few at a time, and kept for the next frames.
//! One cache serves the main window and the picker windows (they share egui's context, hence its textures).
//!
//! A tile asks with [`Pictures::get`] each frame it is drawn (a new picture asks the main window for a pass); the
//! main window's logic runs [`Pictures::pump`] every pass: it takes the answers that came, starts what waits,
//! forgets what nobody asked for lately and repaints the windows whose pictures came. Pixels are made ready for
//! the GPU off the UI thread: the pass only uploads them.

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
/// How many textures are kept; past it the ones not drawn lately go.
const MAX_KEPT: usize = 300;
/// A picture not asked for in this long is no longer wanted (a tile scrolled away): one still waiting to start, or
/// one that couldn't be had (asked for again later), is dropped; a texture may go when there are too many.
const UNWANTED_AFTER: Duration = Duration::from_secs(2);

type Answer = Result<ColorImage, String>;

enum Slot {
    /// Asked for, not started yet.
    Waiting,
    Loading(Reply<Answer>),
    Ready(TextureHandle),
    /// It couldn't be had: the tile stays blank.
    Failed,
}

struct Entry {
    slot: Slot,
    /// When a tile last asked for it.
    asked: Instant,
    /// The windows that drew it while it wasn't there: repainted when it comes.
    viewports: HashSet<ViewportId>,
}

/// The pictures' cache, shared by the windows (see the module).
#[derive(Clone, Default)]
pub struct Pictures(Arc<Mutex<Cache>>);

#[derive(Default)]
struct Cache {
    entries: HashMap<(String, u32), Entry>,
    /// Pictures asked for over all time (tests: what reached the core).
    started: usize,
}

impl Pictures {
    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The picture at `url` for a tile drawn now, `side` at most ([`TILE`], [`COVER`], [`LARGE`]); `None` until it
    /// came (or when it can't be had). Asking is cheap: nothing starts here, but a picture not asked for before asks
    /// the main window for the pass that starts it (a picker's own frames run no main pass).
    pub fn get(&self, ctx: &egui::Context, url: &str, side: u32) -> Option<TextureHandle> {
        let mut cache = self.cache();
        let entry = cache
            .entries
            .entry((url.to_string(), side))
            .or_insert_with(|| {
                ctx.request_repaint_of(ViewportId::ROOT);
                Entry {
                    slot: Slot::Waiting,
                    asked: Instant::now(),
                    viewports: HashSet::new(),
                }
            });
        entry.asked = Instant::now();
        match &entry.slot {
            Slot::Ready(texture) => Some(texture.clone()),
            Slot::Failed => None,
            Slot::Waiting | Slot::Loading(_) => {
                entry.viewports.insert(ctx.viewport_id());
                None
            }
        }
    }

    /// Takes the answers that came, starts what waits (at most [`MAX_IN_FLIGHT`] at once, the latest asked first),
    /// forgets what nobody asked for lately, and repaints the windows whose pictures came. From the main window's
    /// logic, every pass.
    pub fn pump(&self, ctx: &egui::Context, core: &Arc<AppCore>) {
        let mut cache = self.cache();
        let now = Instant::now();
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
                    Slot::Ready(ctx.load_texture(url.clone(), image, TextureOptions::LINEAR))
                }
                Err(_) => Slot::Failed,
            };
            repaint.extend(entry.viewports.drain());
        }
        // a tile scrolled away before its picture started, or one whose picture couldn't be had: not wanted now (its
        // window draws it again if it shows, and a failed one is asked for afresh)
        cache.entries.retain(|_, entry| {
            let unwanted = matches!(entry.slot, Slot::Waiting | Slot::Failed)
                && now.duration_since(entry.asked) > UNWANTED_AFTER;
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
            // made ready for the GPU on the core's threads: the UI only uploads it
            let reply = core.spawn(move |c| async move {
                c.instagram_picture(url, side)
                    .await
                    .map(|p: Picture| ColorImage::from_rgba_unmultiplied(p.size, &p.rgba))
            });
            if let Some(entry) = cache.entries.get_mut(&key) {
                entry.slot = Slot::Loading(reply);
            }
            cache.started += 1;
        }
        // too many textures: the ones not drawn lately go
        let kept = cache
            .entries
            .values()
            .filter(|e| matches!(e.slot, Slot::Ready(_)))
            .count();
        if kept > MAX_KEPT {
            let mut old: Vec<((String, u32), Instant)> = cache
                .entries
                .iter()
                .filter(|(_, e)| {
                    matches!(e.slot, Slot::Ready(_)) && now.duration_since(e.asked) > UNWANTED_AFTER
                })
                .map(|(key, e)| (key.clone(), e.asked))
                .collect();
            old.sort_by_key(|(_, asked)| *asked);
            for (key, _) in old.into_iter().take(kept - MAX_KEPT) {
                cache.entries.remove(&key);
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
}
