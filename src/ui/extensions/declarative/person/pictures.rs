//! Public numbered avatars only. No repository, email, hash, token or arbitrary
//! endpoint crosses this boundary. Fetches and decoding never block the UI.
use crate::ui::render_image::Bitmap;
use gpui_kit::{App, EntityId, Global, RenderImage};
use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
    num::NonZeroU64 as Id,
    sync::{Arc, LazyLock, Weak},
    time::{Duration, Instant},
};

const EDGE: u32 = 72;
const MAX_CACHED: usize = 128;
const MAX_REQUESTS: usize = 3;
const MAX_VIEWERS: usize = 64;
const MAX_FILE: u64 = 256 * 1024;

struct Entry {
    bitmap: Option<Arc<Bitmap>>,
    used: Instant,
    expires: Instant,
}

#[derive(Default)]
struct Pictures {
    entries: HashMap<Id, Entry>,
    loading: HashMap<Id, HashSet<EntityId>>,
    waiting: HashSet<EntityId>,
}
impl Global for Pictures {}

enum Lookup {
    Cached(Option<Weak<Bitmap>>),
    Fetch,
}

impl Pictures {
    fn lookup(&mut self, id: Id, view: EntityId, now: Instant) -> Lookup {
        if let Some(entry) = self.entries.get_mut(&id)
            && entry.expires > now
        {
            entry.used = now;
            return Lookup::Cached(entry.bitmap.as_ref().map(Arc::downgrade));
        }
        self.entries.remove(&id);
        // Remember the view rather than queuing every scrolled-past author.
        // Only the next visible frame will request another picture.
        let observers = if let Some(pending) = self.loading.get_mut(&id) {
            pending
        } else if self.loading.len() >= MAX_REQUESTS {
            &mut self.waiting
        } else {
            self.loading.insert(id, HashSet::from([view]));
            return Lookup::Fetch;
        };
        if observers.len() < MAX_VIEWERS {
            observers.insert(view);
        }
        Lookup::Cached(None)
    }

    fn complete(&mut self, id: Id, bitmap: Option<Arc<Bitmap>>, now: Instant) -> HashSet<EntityId> {
        if self.entries.len() >= MAX_CACHED
            && let Some((&oldest, _)) = self.entries.iter().min_by_key(|(_, entry)| entry.used)
        {
            self.entries.remove(&oldest);
        }
        let ttl = if bitmap.is_some() { 3600 } else { 300 };
        self.entries.insert(
            id,
            Entry {
                bitmap,
                used: now,
                expires: now + Duration::from_secs(ttl),
            },
        );
        let mut viewers = self.loading.remove(&id).unwrap_or_default();
        viewers.extend(self.waiting.drain());
        viewers
    }
}

pub(super) fn picture(id: Id, view: EntityId, cx: &mut App) -> Option<Weak<Bitmap>> {
    match cx
        .default_global::<Pictures>()
        .lookup(id, view, Instant::now())
    {
        Lookup::Cached(picture) => picture,
        Lookup::Fetch => {
            cx.spawn(async move |cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { fetch(id) })
                    .await;
                cx.update(|cx| {
                    let bitmap = result.map(|image| Bitmap::new(image, Some(cx)));
                    for view in cx
                        .default_global::<Pictures>()
                        .complete(id, bitmap, Instant::now())
                    {
                        cx.notify(view);
                    }
                });
            })
            .detach();
            None
        }
    }
}

fn url(id: Id) -> String {
    format!("https://avatars.githubusercontent.com/u/{id}?s={EDGE}")
}

fn fetch(id: Id) -> Option<Arc<RenderImage>> {
    static CLIENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
        ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(3)))
            .timeout_global(Some(Duration::from_secs(6)))
            .build()
            .into()
    });
    let response = CLIENT.get(url(id)).call().ok()?;
    if response.status() != 200 {
        return None;
    }
    let bytes = response
        .into_body()
        .into_with_config()
        .limit(MAX_FILE)
        .read_to_vec()
        .ok()?;
    decode(bytes)
}

fn decode(bytes: Vec<u8>) -> Option<Arc<RenderImage>> {
    if bytes.len() > MAX_FILE as usize {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(512);
    limits.max_image_height = Some(512);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    let source = reader.decode().ok()?;
    if source.width() == 0 || source.height() == 0 {
        return None;
    }
    let mut image = source.thumbnail(EDGE, EDGE).into_rgba8();
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_account_has_a_single_fixed_origin_and_limited_decoder() {
        let id = Id::new(583231).unwrap();
        assert_eq!(
            url(id),
            "https://avatars.githubusercontent.com/u/583231?s=72"
        );
        assert!(decode(b"not an image".to_vec()).is_none());
        assert!(decode(vec![0; MAX_FILE as usize + 1]).is_none());
        let png = |width| {
            let mut file = Cursor::new(Vec::new());
            image::RgbaImage::new(width, 1)
                .write_to(&mut file, image::ImageFormat::Png)
                .unwrap();
            file.into_inner()
        };
        assert!(decode(png(72)).is_some());
        assert!(decode(png(513)).is_none());
    }

    #[test]
    fn visible_views_share_a_flight_and_offline_results_are_cached_and_retried() {
        let id = Id::new(1).unwrap();
        let mut cache = Pictures::default();
        let now = Instant::now();
        let a = EntityId::from(1);
        let b = EntityId::from(2);
        assert!(matches!(cache.lookup(id, a, now), Lookup::Fetch));
        assert!(matches!(cache.lookup(id, b, now), Lookup::Cached(None)));
        assert_eq!(cache.complete(id, None, now), HashSet::from([a, b]));
        assert!(matches!(cache.lookup(id, b, now), Lookup::Cached(None)));
        assert!(matches!(
            cache.lookup(id, a, now + Duration::from_secs(301)),
            Lookup::Fetch
        ));
        let frame = image::Frame::new(image::RgbaImage::new(10, 10));
        let bitmap = Bitmap::new(Arc::new(RenderImage::new(vec![frame])), None);
        cache.complete(id, Some(bitmap.clone()), now);
        let Lookup::Cached(Some(handle)) = cache.lookup(id, a, now) else {
            panic!()
        };
        assert!(Arc::ptr_eq(&handle.upgrade().unwrap(), &bitmap));
    }

    #[test]
    fn a_history_fling_queues_views_not_every_past_author_and_caps_bitmaps() {
        let mut cache = Pictures::default();
        let now = Instant::now();
        let viewer = EntityId::from(1);
        for n in 1..=500 {
            let _ = cache.lookup(Id::new(n).unwrap(), viewer, now);
        }
        assert_eq!(cache.loading.len(), MAX_REQUESTS);
        assert_eq!(cache.waiting.len(), 1);
        for n in 1..=500 {
            cache.complete(Id::new(n).unwrap(), None, now + Duration::from_millis(n));
        }
        assert_eq!(cache.entries.len(), MAX_CACHED);
        assert!(!cache.entries.contains_key(&Id::new(1).unwrap()));
        assert!(cache.entries.contains_key(&Id::new(500).unwrap()));
    }
}
