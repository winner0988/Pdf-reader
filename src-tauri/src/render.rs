//! Scheduling and caching for `render_page` (MVP-07).
//!
//! Requests wait in a first-in, first-out queue served by one thread (the worker renders one
//! page at a time). The same thread also runs background work, such as searching a page
//! (MVP-10), but only while no render is waiting, so scrolling stays responsive during a search. The frontend cancels requests for pages that scrolled out of view; a
//! cancelled request that has not started is dropped and answered with `cancelled`. Finished
//! pages go into an LRU cache bounded by bytes, so scrolling back does not render again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use ipc_contract::types::{
    DocumentId, ErrorCode, IpcError, RasterRegion, RenderPageArgs, RequestId, Rotation,
};
use tokio::sync::oneshot;

/// Initial cache budget for rendered pages. Reduced from 256 MB to 128 MB (#520) based on
/// #488 measurements to keep main + worker process memory within the 1 GB budget.
pub const DEFAULT_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Identifies one rendering of a page, or of a region of it (B3-09). Scales are compared to
/// 1/1000.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey {
    doc: DocumentId,
    page_index: u32,
    rotation: Rotation,
    scale_milli: u32,
    region: Option<RasterRegion>,
    without_annotations: bool,
}

impl CacheKey {
    pub fn of(args: &RenderPageArgs) -> Self {
        Self {
            doc: args.doc,
            page_index: args.page_index,
            rotation: args.rotation,
            scale_milli: (f64::from(args.scale) * 1000.0).round() as u32,
            region: args.region,
            without_annotations: args.without_annotations,
        }
    }
}

/// Least-recently-used cache of encoded pages, bounded by their total size.
pub struct RasterCache {
    capacity: usize,
    used: usize,
    clock: u64,
    entries: HashMap<CacheKey, Entry>,
    epoch: u64,
    retained_docs: HashSet<DocumentId>,
}

struct Entry {
    bytes: Arc<Vec<u8>>,
    last_used: u64,
}

impl RasterCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            used: 0,
            clock: 0,
            entries: HashMap::new(),
            epoch: 0,
            retained_docs: HashSet::new(),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn get(&mut self, key: &CacheKey) -> Option<Arc<Vec<u8>>> {
        self.clock += 1;
        let entry = self.entries.get_mut(key)?;
        entry.last_used = self.clock;
        Some(entry.bytes.clone())
    }

    /// Adds a page, evicting the least recently used ones until it fits. A page larger than the
    /// whole budget is not cached. Renders that started before the latest `retain_documents` and
    /// whose document was not retained in that call are dropped.
    pub fn insert(&mut self, key: CacheKey, bytes: Arc<Vec<u8>>, epoch: u64) {
        if epoch < self.epoch && !self.retained_docs.contains(&key.doc) {
            return;
        }
        if bytes.len() > self.capacity {
            return;
        }
        self.remove(&key);
        while self.used + bytes.len() > self.capacity {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key)
                .expect("used > 0 implies an entry");
            self.remove(&oldest);
        }
        self.clock += 1;
        self.used += bytes.len();
        self.entries.insert(
            key,
            Entry {
                bytes,
                last_used: self.clock,
            },
        );
    }

    /// Drops every cached page of `doc`, increments the epoch, and removes `doc` from
    /// `retained_docs` so any in-flight render of `doc` started before this call will not be
    /// cached when it finishes (B5-05, Issue #442). Other documents remain cached.
    pub fn invalidate_document(&mut self, doc: DocumentId) {
        self.epoch += 1;
        let stale: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|key| key.doc == doc)
            .copied()
            .collect();
        for key in stale {
            self.remove(&key);
        }
        self.retained_docs.remove(&doc);
    }

    /// Drops every page that does not belong to one of `docs`, increments the epoch, and records
    /// the retained documents so that late-arriving renders for closed documents are not cached.
    pub fn retain_documents(&mut self, docs: &[DocumentId]) {
        self.epoch += 1;
        let set: HashSet<DocumentId> = docs.iter().copied().collect();
        let stale: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|key| !set.contains(&key.doc))
            .copied()
            .collect();
        for key in stale {
            self.remove(&key);
        }
        self.retained_docs = set;
    }

    #[cfg(test)]
    fn used_bytes(&self) -> usize {
        self.used
    }

    fn remove(&mut self, key: &CacheKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.used -= entry.bytes.len();
        }
    }
}

type Reply = oneshot::Sender<Result<Arc<Vec<u8>>, IpcError>>;

struct Job {
    args: RenderPageArgs,
    reply: Reply,
}

type BackgroundJob = Box<dyn FnOnce() + Send>;

struct State {
    queue: VecDeque<Job>,
    background: VecDeque<BackgroundJob>,
    cache: RasterCache,
    stopped: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

pub struct Renderer {
    shared: Arc<Shared>,
}

impl Renderer {
    /// Starts the render thread. `render` produces a page in the `render_page` wire format.
    pub fn start(
        cache_bytes: usize,
        render: impl Fn(&RenderPageArgs) -> Result<Vec<u8>, IpcError> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                background: VecDeque::new(),
                cache: RasterCache::new(cache_bytes),
                stopped: false,
            }),
            wake: Condvar::new(),
        });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("render".to_owned())
            .spawn(move || serve(&worker, &render))
            .expect("start the render thread");
        Self { shared }
    }

    /// Returns the page from the cache, or queues it and waits for the render thread.
    pub async fn render(&self, args: RenderPageArgs) -> Result<Arc<Vec<u8>>, IpcError> {
        let receiver = {
            let mut state = self.shared.lock();
            if let Some(bytes) = state.cache.get(&CacheKey::of(&args)) {
                return Ok(bytes);
            }
            let (reply, receiver) = oneshot::channel();
            state.queue.push_back(Job { args, reply });
            receiver
        };
        self.shared.wake.notify_one();
        receiver.await.unwrap_or_else(|_| {
            Err(IpcError {
                code: ErrorCode::Internal,
                message: "the renderer stopped".to_owned(),
            })
        })
    }

    /// Runs `work` on the render thread when no render is waiting, and returns its result
    /// (`None` if the renderer stopped first).
    pub async fn in_background<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (reply, receiver) = oneshot::channel();
        self.shared.lock().background.push_back(Box::new(move || {
            let _ = reply.send(work());
        }));
        self.shared.wake.notify_one();
        receiver.await.ok()
    }

    /// Drops the queued request `request`, which then fails with `cancelled`. A request that is
    /// already rendering finishes (and is cached); the frontend ignores its answer.
    pub fn cancel(&self, request: RequestId) {
        let cancelled: VecDeque<Job> = {
            let mut state = self.shared.lock();
            let (cancelled, kept) = std::mem::take(&mut state.queue)
                .into_iter()
                .partition(|job| job.args.request == request);
            state.queue = kept;
            cancelled
        };
        for job in cancelled {
            let _ = job.reply.send(Err(IpcError {
                code: ErrorCode::Cancelled,
                message: "cancelled".to_owned(),
            }));
        }
    }

    /// Drops cached pages and cancels queued renders for `doc` without touching other open
    /// documents (e.g. after toggling a layer's visibility, B5-05, Issue #442).
    pub fn invalidate_document(&self, doc: DocumentId) {
        let dropped: VecDeque<Job> = {
            let mut state = self.shared.lock();
            state.cache.invalidate_document(doc);
            let (kept, dropped) = std::mem::take(&mut state.queue)
                .into_iter()
                .partition(|job| job.args.doc != doc);
            state.queue = kept;
            dropped
        };
        for job in dropped {
            let _ = job.reply.send(Err(IpcError {
                code: ErrorCode::Cancelled,
                message: "cancelled".to_owned(),
            }));
        }
    }

    /// Forgets everything about documents other than `docs` (the open ones): cached pages are
    /// freed and queued requests fail with `unknownDocument`.
    pub fn retain_documents(&self, docs: &[DocumentId]) {
        let dropped: VecDeque<Job> = {
            let mut state = self.shared.lock();
            state.cache.retain_documents(docs);
            let (kept, dropped) = std::mem::take(&mut state.queue)
                .into_iter()
                .partition(|job| docs.contains(&job.args.doc));
            state.queue = kept;
            dropped
        };
        for job in dropped {
            let _ = job.reply.send(Err(IpcError {
                code: ErrorCode::UnknownDocument,
                message: "the document was closed".to_owned(),
            }));
        }
    }

    #[cfg(test)]
    fn cached_bytes(&self) -> usize {
        self.shared.lock().cache.used_bytes()
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.shared.lock().stopped = true;
        self.shared.wake.notify_all();
    }
}

enum Work {
    Render(Job),
    Background(BackgroundJob),
}

fn serve(shared: &Shared, render: &dyn Fn(&RenderPageArgs) -> Result<Vec<u8>, IpcError>) {
    loop {
        let (work, epoch) = {
            let mut state = shared.lock();
            loop {
                if state.stopped {
                    return;
                }
                if let Some(job) = state.queue.pop_front() {
                    let epoch = state.cache.epoch();
                    break (Work::Render(job), epoch);
                }
                if let Some(job) = state.background.pop_front() {
                    break (Work::Background(job), 0);
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(|poison| poison.into_inner());
            }
        };
        let job = match work {
            Work::Render(job) => job,
            Work::Background(job) => {
                job();
                continue;
            }
        };
        let key = CacheKey::of(&job.args);
        // The same page may have been requested twice; the second waits for the first.
        let cached = shared.lock().cache.get(&key);
        let result = match cached {
            Some(bytes) => Ok(bytes),
            None => render(&job.args).map(Arc::new),
        };
        // A region (B3-09) follows the scroll position and is seldom asked for again; caching it
        // would only push whole pages out.
        if let Ok(bytes) = &result
            && job.args.region.is_none()
        {
            shared.lock().cache.insert(key, bytes.clone(), epoch);
        }
        let _ = job.reply.send(result);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use ipc_contract::limits::MAX_RASTER_PIXELS;
    use ipc_contract::raster::RASTER_HEADER_BYTES;
    use tauri::async_runtime::block_on;

    use super::*;

    fn args(request: u32, doc: u32, page_index: u32) -> RenderPageArgs {
        RenderPageArgs {
            request: RequestId(request),
            doc: DocumentId(doc),
            page_index,
            scale: 1.5,
            rotation: Rotation::None,
            region: None,
            without_annotations: false,
        }
    }

    fn key(doc: u32, page_index: u32) -> CacheKey {
        CacheKey::of(&args(0, doc, page_index))
    }

    #[test]
    fn cache_keys_ignore_the_request_id_but_not_the_view() {
        assert_eq!(CacheKey::of(&args(1, 1, 0)), CacheKey::of(&args(2, 1, 0)));
        let mut rotated = args(1, 1, 0);
        rotated.rotation = Rotation::Cw90;
        assert_ne!(CacheKey::of(&rotated), CacheKey::of(&args(1, 1, 0)));
        let mut zoomed = args(1, 1, 0);
        zoomed.scale = 1.501;
        assert_ne!(CacheKey::of(&zoomed), CacheKey::of(&args(1, 1, 0)));
        // A region is another rendering than the whole page, or another region (B3-09).
        let part = |x| RenderPageArgs {
            region: Some(RasterRegion {
                x,
                y: 0,
                width: 100,
                height: 100,
            }),
            ..args(1, 1, 0)
        };
        assert_ne!(CacheKey::of(&part(0)), CacheKey::of(&args(1, 1, 0)));
        assert_ne!(CacheKey::of(&part(0)), CacheKey::of(&part(1)));
        assert_eq!(CacheKey::of(&part(0)), CacheKey::of(&part(0)));
    }

    #[test]
    fn lru_evicts_the_least_recently_used_page() {
        let mut cache = RasterCache::new(300);
        let epoch = cache.epoch();
        cache.insert(key(1, 0), Arc::new(vec![0; 100]), epoch);
        cache.insert(key(1, 1), Arc::new(vec![0; 100]), epoch);
        cache.insert(key(1, 2), Arc::new(vec![0; 100]), epoch);
        assert!(cache.get(&key(1, 0)).is_some()); // page 1 is now the oldest

        cache.insert(key(1, 3), Arc::new(vec![0; 100]), epoch);
        assert!(cache.get(&key(1, 1)).is_none());
        assert!(cache.get(&key(1, 0)).is_some());
        assert!(cache.get(&key(1, 3)).is_some());
        assert_eq!(cache.used_bytes(), 300);

        // One large page may push out several small ones.
        cache.insert(key(1, 4), Arc::new(vec![0; 250]), epoch);
        assert_eq!(cache.used_bytes(), 250);
        assert!(cache.get(&key(1, 4)).is_some());
    }

    #[test]
    fn lru_skips_pages_larger_than_the_budget_and_replaces_duplicates() {
        let mut cache = RasterCache::new(100);
        let epoch = cache.epoch();
        cache.insert(key(1, 0), Arc::new(vec![0; 101]), epoch);
        assert_eq!(cache.used_bytes(), 0);
        cache.insert(key(1, 0), Arc::new(vec![0; 60]), epoch);
        cache.insert(key(1, 0), Arc::new(vec![0; 70]), epoch);
        assert_eq!(cache.used_bytes(), 70);
    }

    #[test]
    fn default_cache_capacity_holds_largest_raster_pages() {
        // The main process caches the encoded raster returned by Documents::render (via encode_raster),
        // which consists of a 16-byte header (RASTER_HEADER_BYTES) followed by RGBA pixels (4 bytes/px).
        const BYTES_PER_PIXEL: usize = 4;
        let max_raster_bytes = RASTER_HEADER_BYTES + (MAX_RASTER_PIXELS as usize) * BYTES_PER_PIXEL;
        assert_eq!(max_raster_bytes, 16 + 4096 * 4096 * 4);

        // 128 MB (134,217,728 bytes) is at least as large as one maximum raster page.
        assert!(
            DEFAULT_CACHE_BYTES >= max_raster_bytes,
            "default cache must hold at least one maximum page"
        );

        // Two maximum raster pages require 2 * 67,108,880 = 134,217,760 bytes, which exceeds
        // 128 MB by 32 bytes (the two 16-byte headers). Therefore, exactly 1 maximum page fits.
        assert_eq!(
            2 * max_raster_bytes - DEFAULT_CACHE_BYTES,
            2 * RASTER_HEADER_BYTES
        );

        let mut cache = RasterCache::new(DEFAULT_CACHE_BYTES);
        let epoch = cache.epoch();

        let page1 = Arc::new(vec![1u8; max_raster_bytes]);
        let page2 = Arc::new(vec![2u8; max_raster_bytes]);

        // One maximum page fits and is not rejected as too large (bytes.len() <= capacity).
        cache.insert(key(1, 0), page1.clone(), epoch);
        assert_eq!(cache.used_bytes(), max_raster_bytes);
        assert!(cache.get(&key(1, 0)).is_some());

        // Inserting a second maximum page evicts the first because 2 * max_raster_bytes > 128 MB.
        cache.insert(key(1, 1), page2.clone(), epoch);
        assert_eq!(cache.used_bytes(), max_raster_bytes);
        assert!(
            cache.get(&key(1, 0)).is_none(),
            "first page evicted because 2 * 64 MiB + 32 B > 128 MiB"
        );
        assert!(cache.get(&key(1, 1)).is_some());
    }

    #[test]
    fn lru_forgets_other_documents() {
        let mut cache = RasterCache::new(1000);
        let epoch = cache.epoch();
        cache.insert(key(1, 0), Arc::new(vec![0; 10]), epoch);
        cache.insert(key(2, 0), Arc::new(vec![0; 20]), epoch);
        cache.insert(key(3, 0), Arc::new(vec![0; 30]), epoch);
        let epoch_before = cache.epoch();
        cache.retain_documents(&[DocumentId(2), DocumentId(3)]);
        assert_eq!(cache.used_bytes(), 50);
        assert!(cache.get(&key(1, 0)).is_none());

        // An insert for a document that is no longer open and was started before retain_documents is dropped.
        cache.insert(key(1, 1), Arc::new(vec![0; 10]), epoch_before);
        assert_eq!(cache.used_bytes(), 50);
        assert!(cache.get(&key(1, 1)).is_none());

        cache.retain_documents(&[]);
        assert_eq!(cache.used_bytes(), 0);
    }

    /// Controls a renderer whose render function blocks each call until the test releases it.
    struct Gate {
        release: mpsc::Sender<()>,
        calls: Arc<AtomicUsize>,
    }

    impl Gate {
        fn release(&self) {
            self.release.send(()).unwrap();
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    fn gated_renderer() -> (Arc<Renderer>, Gate) {
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let renderer = Renderer::start(1024, move |args: &RenderPageArgs| {
            counter.fetch_add(1, Ordering::SeqCst);
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            Ok(vec![args.page_index as u8; 16])
        });
        (Arc::new(renderer), Gate { release, calls })
    }

    #[test]
    fn rendered_pages_are_served_from_the_cache() {
        let (renderer, gate) = gated_renderer();
        gate.release();
        let first = block_on(renderer.render(args(1, 1, 3))).unwrap();
        let again = block_on(renderer.render(args(2, 1, 3))).unwrap();
        assert_eq!(first, again);
        assert_eq!(gate.calls(), 1);
        assert_eq!(renderer.cached_bytes(), 16);
    }

    #[test]
    fn regions_are_not_cached() {
        let (renderer, gate) = gated_renderer();
        gate.release();
        gate.release();
        let part = |request| RenderPageArgs {
            region: Some(RasterRegion {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            }),
            ..args(request, 1, 3)
        };
        assert!(block_on(renderer.render(part(1))).is_ok());
        assert!(block_on(renderer.render(part(2))).is_ok());
        assert_eq!(gate.calls(), 2);
        assert_eq!(renderer.cached_bytes(), 0);
    }

    #[test]
    fn queued_requests_can_be_cancelled() {
        let (renderer, gate) = gated_renderer();

        // Request 1 starts rendering and blocks; requests 2 and 3 wait in the queue.
        let spawn = |request, page| {
            let renderer = renderer.clone();
            std::thread::spawn(move || block_on(renderer.render(args(request, 1, page))))
        };
        let first = spawn(1, 0);
        while gate.calls() == 0 {
            std::thread::yield_now();
        }
        let second = spawn(2, 1);
        let third = spawn(3, 2);
        while renderer.shared.lock().queue.len() < 2 {
            std::thread::yield_now();
        }

        renderer.cancel(RequestId(2));
        assert_eq!(
            second.join().unwrap().unwrap_err().code,
            ErrorCode::Cancelled
        );
        // Cancelling the running request has no effect; it completes normally.
        renderer.cancel(RequestId(1));
        gate.release();
        gate.release();
        assert!(first.join().unwrap().is_ok());
        assert_eq!(*third.join().unwrap().unwrap(), vec![2u8; 16]);
        assert_eq!(gate.calls(), 2, "the cancelled page was never rendered");
    }

    #[test]
    fn closing_a_document_fails_its_queued_requests() {
        let (renderer, gate) = gated_renderer();
        let spawn = |request, doc| {
            let renderer = renderer.clone();
            std::thread::spawn(move || block_on(renderer.render(args(request, doc, 0))))
        };
        let running = spawn(1, 1);
        while gate.calls() == 0 {
            std::thread::yield_now();
        }
        let old = spawn(2, 1);
        let new = spawn(3, 2);
        while renderer.shared.lock().queue.len() < 2 {
            std::thread::yield_now();
        }

        renderer.retain_documents(&[DocumentId(2)]);
        assert_eq!(
            old.join().unwrap().unwrap_err().code,
            ErrorCode::UnknownDocument
        );
        gate.release();
        gate.release();
        assert!(running.join().unwrap().is_ok());
        assert!(new.join().unwrap().is_ok());
        // Document 1's page was not retained, so only document 2's page was cached.
        assert_eq!(renderer.cached_bytes(), 16);
        assert!(renderer.shared.lock().cache.get(&key(1, 0)).is_none());
        assert!(renderer.shared.lock().cache.get(&key(2, 0)).is_some());
    }

    #[test]
    fn late_arriving_renders_for_closed_documents_are_not_cached() {
        let (renderer, gate) = gated_renderer();
        let spawn = |request, doc| {
            let renderer = renderer.clone();
            std::thread::spawn(move || block_on(renderer.render(args(request, doc, 0))))
        };
        // Document 1 starts rendering and waits at the gate.
        let running = spawn(1, 1);
        while gate.calls() == 0 {
            std::thread::yield_now();
        }

        // Document 1 is closed before its render finishes.
        renderer.retain_documents(&[DocumentId(2)]);

        // The in-flight render for document 1 finishes.
        gate.release();
        assert!(running.join().unwrap().is_ok());

        // Cache must not contain the late-arriving page for the closed document.
        assert_eq!(renderer.cached_bytes(), 0);
        assert!(renderer.shared.lock().cache.get(&key(1, 0)).is_none());

        // Document 2 is retained, so its render is cached.
        let retained = spawn(2, 2);
        gate.release();
        assert!(retained.join().unwrap().is_ok());
        assert_eq!(renderer.cached_bytes(), 16);
        assert!(renderer.shared.lock().cache.get(&key(2, 0)).is_some());

        // Closing document 2 frees its cache entries.
        renderer.retain_documents(&[]);
        assert_eq!(renderer.cached_bytes(), 0);
        assert!(renderer.shared.lock().cache.get(&key(2, 0)).is_none());
    }

    #[test]
    fn new_documents_started_after_retain_documents_are_cached() {
        let (renderer, gate) = gated_renderer();
        let spawn = |request, doc| {
            let renderer = renderer.clone();
            std::thread::spawn(move || block_on(renderer.render(args(request, doc, 0))))
        };
        // Document 1 is retained; document 2 is not yet open or retained.
        renderer.retain_documents(&[DocumentId(1)]);

        // Document 2 starts rendering after the latest retain_documents.
        let job = spawn(1, 2);
        while gate.calls() == 0 {
            std::thread::yield_now();
        }
        gate.release();
        assert!(job.join().unwrap().is_ok());

        // The new document was started after retain_documents, so its render is cached even
        // though it was not in the previous retained list.
        assert_eq!(renderer.cached_bytes(), 16);
        assert!(renderer.shared.lock().cache.get(&key(2, 0)).is_some());
    }

    #[test]
    fn in_flight_render_retained_across_retain_documents_is_cached() {
        let (renderer, gate) = gated_renderer();
        let spawn = |request, doc| {
            let renderer = renderer.clone();
            std::thread::spawn(move || block_on(renderer.render(args(request, doc, 0))))
        };
        // Documents 1 and 2 are open.
        renderer.retain_documents(&[DocumentId(1), DocumentId(2)]);

        // Document 1 starts rendering and waits at the gate.
        let running = spawn(1, 1);
        while gate.calls() == 0 {
            std::thread::yield_now();
        }

        // Another retain_documents happens while document 1 is rendering; document 1 is kept.
        renderer.retain_documents(&[DocumentId(1)]);

        // The in-flight render for document 1 finishes.
        gate.release();
        assert!(running.join().unwrap().is_ok());

        // Since document 1 remains in the retained list, its page is cached.
        assert_eq!(renderer.cached_bytes(), 16);
        assert!(renderer.shared.lock().cache.get(&key(1, 0)).is_some());
    }

    #[test]
    fn background_work_waits_for_renders() {
        let (renderer, gate) = gated_renderer();
        let spawn_render = |request, page| {
            let renderer = renderer.clone();
            std::thread::spawn(move || block_on(renderer.render(args(request, 1, page))))
        };
        // A render is running; a background job and then a second render are queued.
        let first = spawn_render(1, 0);
        while gate.calls() == 0 {
            std::thread::yield_now();
        }
        let background = {
            let renderer = renderer.clone();
            let calls = gate.calls.clone();
            // Runs on the render thread: reports how many renders had started by then.
            std::thread::spawn(move || {
                block_on(renderer.in_background(move || calls.load(Ordering::SeqCst)))
            })
        };
        while renderer.shared.lock().background.is_empty() {
            std::thread::yield_now();
        }
        let second = spawn_render(2, 1);
        while renderer.shared.lock().queue.is_empty() {
            std::thread::yield_now();
        }
        gate.release();
        gate.release();
        assert!(first.join().unwrap().is_ok());
        assert!(second.join().unwrap().is_ok());
        assert_eq!(
            background.join().unwrap(),
            Some(2),
            "the queued render went first"
        );
    }

    #[test]
    fn render_errors_are_returned_and_not_cached() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let renderer = Renderer::start(1024, move |_: &RenderPageArgs| {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(IpcError {
                code: ErrorCode::WorkerCrashed,
                message: String::new(),
            })
        });
        for request in 1..=2 {
            let error = block_on(renderer.render(args(request, 1, 0))).unwrap_err();
            assert_eq!(error.code, ErrorCode::WorkerCrashed);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2, "a retry renders again");
        assert_eq!(renderer.cached_bytes(), 0);
    }

    #[test]
    fn invalidate_document_drops_only_that_document_and_skips_its_in_flight_render() {
        let (renderer, gate) = gated_renderer();
        let spawn = |request, doc| {
            let renderer = renderer.clone();
            std::thread::spawn(move || block_on(renderer.render(args(request, doc, 0))))
        };
        renderer.retain_documents(&[DocumentId(1), DocumentId(2)]);

        // Cache one page for document 2 first.
        let doc2 = spawn(1, 2);
        while gate.calls() < 1 {
            std::thread::yield_now();
        }
        gate.release();
        assert!(doc2.join().unwrap().is_ok());
        assert!(renderer.shared.lock().cache.get(&key(2, 0)).is_some());

        // Start an in-flight render for document 1, plus a queued render for document 1.
        let running = spawn(2, 1);
        while gate.calls() < 2 {
            std::thread::yield_now();
        }
        let queued = spawn(3, 1);
        while renderer.shared.lock().queue.is_empty() {
            std::thread::yield_now();
        }

        // Invalidate only document 1 (e.g. layer toggled).
        renderer.invalidate_document(DocumentId(1));

        // Queued render for document 1 is cancelled; document 2's cache stays intact.
        let queued_err = queued.join().unwrap().unwrap_err();
        assert_eq!(queued_err.code, ErrorCode::Cancelled);
        assert!(renderer.shared.lock().cache.get(&key(2, 0)).is_some());

        // In-flight render for document 1 finishes, but is NOT cached.
        gate.release();
        assert!(running.join().unwrap().is_ok());
        assert!(renderer.shared.lock().cache.get(&key(1, 0)).is_none());

        // A fresh render for document 1 started after invalidation IS cached.
        let fresh = spawn(4, 1);
        while gate.calls() < 3 {
            std::thread::yield_now();
        }
        gate.release();
        assert!(fresh.join().unwrap().is_ok());
        assert!(renderer.shared.lock().cache.get(&key(1, 0)).is_some());
    }
}
