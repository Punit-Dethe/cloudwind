//! Bounded thumbnail generation and portable image decoding for the shelf.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufReader, Seek},
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

use image::{
    codecs::png::PngEncoder, DynamicImage, ImageEncoder, ImageFormat, ImageReader, Limits,
};

use crate::{ItemId, Kind};

/// Straight RGBA8 pixels, compatible with the platform thumbnail output.
pub use image::RgbaImage as Thumbnail;

/// Fits the shelf's roughly 130×100 logical-pixel cards at up to 200% scaling.
pub const MAX_THUMBNAIL_DIMENSION: u32 = 256;
const QUEUE_CAPACITY: usize = 32;
const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 128 * 1024 * 1024;

/// Decode a PNG, JPEG, WebP, GIF, BMP or ICO file, fitting it within `max` pixels per side.
/// The fallback has file-size and decode limits. GIFs use the first frame.
pub fn decode_thumbnail(path: &Path, max: u32) -> io::Result<Thumbnail> {
    decode_image(path, max, max, false)
}

/// Decode an image to fit within the given bounds without upscaling.
/// Non-interlaced still PNGs are sampled by row to avoid a full-size raster.
/// Other supported formats use the allocation-limited general decoder.
pub fn decode_bounded_image(path: &Path, max_width: u32, max_height: u32) -> io::Result<Thumbnail> {
    decode_image(path, max_width, max_height, true)
}

fn decode_image(
    path: &Path,
    max_width: u32,
    max_height: u32,
    sample_png: bool,
) -> io::Result<Thumbnail> {
    if max_width == 0 || max_height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "zero thumbnail size",
        ));
    }
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular image file",
        ));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "thumbnail fallback requires a regular file of at most 32 MiB",
        ));
    }

    let mut source = BufReader::new(file);
    let mut reader = ImageReader::new(&mut source).with_guessed_format()?;
    if sample_png && reader.format() == Some(ImageFormat::Png) {
        if let Some(thumb) = decode_png_rows(&mut source, max_width, max_height)? {
            return Ok(thumb);
        }
        // Interlaced and animated PNGs use the allocation-limited general decoder.
        source.rewind()?;
        reader = ImageReader::with_format(&mut source, ImageFormat::Png);
    }
    if !matches!(
        reader.format(),
        Some(
            ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::WebP
                | ImageFormat::Gif
                | ImageFormat::Bmp
                | ImageFormat::Ico
        )
    ) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported image format",
        ));
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    reader.limits(limits);
    let image = reader.decode().map_err(invalid_image)?;
    Ok(fit_image(image, max_width, max_height))
}

/// Sample large non-interlaced PNGs without allocating a full raster.
fn decode_png_rows(
    source: &mut BufReader<File>,
    max_width: u32,
    max_height: u32,
) -> io::Result<Option<Thumbnail>> {
    let png_error = |err| io::Error::new(io::ErrorKind::InvalidData, err);
    let mut decoder = png::Decoder::new(source);
    let header = decoder.read_header_info().map_err(png_error)?;
    let (width, height) = (header.width, header.height);
    let longest = width.max(height);
    if longest > 16_384 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG dimensions exceed fallback limits",
        ));
    }
    if header.interlaced || (width <= max_width && height <= max_height) {
        return Ok(None);
    }

    let max_width = max_width.min(width);
    let max_height = max_height.min(height);
    let round_scale = |side: u32, bound: u32, divisor: u32| {
        ((side * bound + divisor / 2) / divisor).max(1)
    };
    let (out_width, out_height) = if max_width * height <= max_height * width {
        (max_width, round_scale(height, max_width, width))
    } else {
        (round_scale(width, max_height, height), max_height)
    };
    if u64::from(out_width) * u64::from(out_height) * 4 > MAX_DECODE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG output exceeds fallback allocation limit",
        ));
    }
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(png_error)?;
    if reader.info().animation_control.is_some() {
        return Ok(None);
    }
    let (color, _) = reader.output_color_type();
    let channels = color.samples();
    let mut thumb = Thumbnail::new(out_width, out_height);
    let sample = |pos: u32, input: u32, output: u32| ((pos * input + input / 2) / output) as usize;
    let mut y = 0;
    for src_y in 0..height as usize {
        let row = reader
            .next_row()
            .map_err(png_error)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PNG row"))?;
        if y >= thumb.height() || src_y != sample(y, height, thumb.height()) {
            continue;
        }
        for x in 0..thumb.width() {
            let start = sample(x, width, thumb.width()) * channels;
            let pixel = match &row.data()[start..start + channels] {
                [g] => [*g, *g, *g, 255],
                [g, a] => [*g, *g, *g, *a],
                [r, g, b] => [*r, *g, *b, 255],
                [r, g, b, a] => [*r, *g, *b, *a],
                _ => unreachable!("PNG channel count"),
            };
            thumb.put_pixel(x, y, image::Rgba(pixel));
        }
        y += 1;
    }
    reader.finish().map_err(png_error)?;
    Ok(Some(thumb))
}

/// Fit RGBA pixels within `max` pixels per side, preserving the aspect ratio without upscaling.
pub fn fit_thumbnail(image: Thumbnail, max: u32) -> io::Result<Thumbnail> {
    let (width, height) = (image.width(), image.height());
    if max == 0 || width == 0 || height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "zero thumbnail dimension",
        ));
    }
    Ok(fit_image(DynamicImage::ImageRgba8(image), max, max))
}

fn fit_image(image: DynamicImage, max_width: u32, max_height: u32) -> Thumbnail {
    let fitted = if image.width() > max_width || image.height() > max_height {
        image.thumbnail(max_width, max_height)
    } else {
        image
    };
    fitted.into_rgba8()
}

fn invalid_image(error: image::ImageError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

/// The immediate outcome of a nonblocking thumbnail request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
    Queued,
    InFlight,
    Skipped,
    Full,
    Closed,
}

struct Job {
    item_id: ItemId,
    source_path: PathBuf,
}

#[derive(Default)]
struct WorkerState {
    pending: Mutex<HashSet<ItemId>>,
    stopping: AtomicBool,
    cancelled: AtomicBool,
}

/// One FIFO thumbnail worker with space for 32 waiting items. Create one per thumbnails directory.
/// Dropping the cache discards queued work and waits for the current job, if any.
pub struct ThumbCache {
    sender: Option<SyncSender<Job>>,
    state: Arc<WorkerState>,
    worker: Option<JoinHandle<()>>,
}

impl ThumbCache {
    /// Start the worker. `thumbnailer` receives the source path and the maximum pixel dimension.
    /// `on_ready` runs after the PNG is published and should update the item's thumbnail path in
    /// the store so subscribers receive its change event. If the callback returns `false`, the
    /// worker removes the PNG. This handles items deleted while thumbnailing.
    /// Generation errors leave the item's placeholder in place and allow a later request.
    pub fn new(
        thumbs_dir: PathBuf,
        mut thumbnailer: impl FnMut(&Path, u32) -> anyhow::Result<Thumbnail> + Send + 'static,
        mut on_ready: impl FnMut(&ItemId, &Path) -> bool + Send + 'static,
    ) -> io::Result<Self> {
        fs::create_dir_all(&thumbs_dir)?;
        let (sender, receiver) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let state = Arc::new(WorkerState::default());
        let worker_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("shelf-thumbnails".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    if worker_state.stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        let thumbnail = thumbnailer(&job.source_path, MAX_THUMBNAIL_DIMENSION)?;
                        let thumbnail = fit_thumbnail(thumbnail, MAX_THUMBNAIL_DIMENSION)?;
                        if worker_state.cancelled.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        let path = write_thumbnail(&thumbs_dir, &job.item_id, &thumbnail)?;
                        if !on_ready(&job.item_id, &path) {
                            let _ = fs::remove_file(path);
                        }
                        Ok::<(), anyhow::Error>(())
                    }));
                    let mut pending = worker_state
                        .pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    pending.remove(&job.item_id);
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            state,
            worker: Some(worker),
        })
    }

    /// Cancel pending work. Dropping after cancellation detaches an in-flight OS provider call.
    pub fn cancel_pending(&self) {
        self.state.cancelled.store(true, Ordering::Release);
        self.state.stopping.store(true, Ordering::Release);
    }

    /// Queue a file-backed item. A full queue can be retried later. IDs must be nonempty ASCII
    /// letters, digits, dashes or underscores so they can be used as cache file names.
    pub fn request(&self, item_id: ItemId, source_path: PathBuf, kind: Kind) -> RequestStatus {
        if self.state.stopping.load(Ordering::Acquire) {
            return RequestStatus::Closed;
        }
        if !kind.is_file_backed()
            || source_path.as_os_str().len() > 128 * 1024
            || !crate::model::valid_thumbnail_id(&item_id.0)
        {
            return RequestStatus::Skipped;
        }
        let Some(sender) = &self.sender else {
            return RequestStatus::Closed;
        };
        let mut pending = self.state.pending.lock().unwrap_or_else(|e| e.into_inner());
        if !pending.insert(item_id.clone()) {
            return RequestStatus::InFlight;
        }
        let status = match sender.try_send(Job {
            item_id: item_id.clone(),
            source_path,
        }) {
            Ok(()) => return RequestStatus::Queued,
            Err(TrySendError::Full(_)) => RequestStatus::Full,
            Err(TrySendError::Disconnected(_)) => RequestStatus::Closed,
        };
        pending.remove(&item_id);
        status
    }
}

impl Drop for ThumbCache {
    fn drop(&mut self) {
        self.state.stopping.store(true, Ordering::Release);
        let cancelled = self.state.cancelled.load(Ordering::Acquire);
        drop(self.sender.take());
        if let Some(worker) = self.worker.take() {
            if !cancelled && worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

fn write_thumbnail(dir: &Path, item_id: &ItemId, thumbnail: &Thumbnail) -> io::Result<PathBuf> {
    let path = dir.join(format!("{}.png", item_id.0));
    // SqliteStore's startup cleanup also recognizes this temporary-file suffix.
    let mut temp = tempfile::Builder::new()
        .prefix("thumb-")
        .suffix(".part")
        .tempfile_in(dir)?;
    PngEncoder::new(temp.as_file_mut())
        .write_image(
            thumbnail.as_raw(),
            thumbnail.width(),
            thumbnail.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(invalid_image)?;
    temp.as_file().sync_all()?;
    temp.persist(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn fits_aspect_ratio_without_upscaling_or_rounding_to_zero() {
        for (width, height, expected) in [
            (400, 200, (256, 128)),
            (200, 400, (128, 256)),
            (600, 1, (256, 1)),
            (10, 12, (10, 12)),
        ] {
            let thumbnail = fit_thumbnail(Thumbnail::new(width, height), 256).unwrap();
            assert_eq!(thumbnail.dimensions(), expected);
        }
    }

    #[test]
    fn decodes_image_by_contents_and_rejects_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.dat");
        Thumbnail::from_pixel(160, 80, image::Rgba([20, 40, 60, 128]))
            .save_with_format(&path, ImageFormat::Png)
            .unwrap();
        let thumb = decode_thumbnail(&path, 32).unwrap();
        assert_eq!(thumb.dimensions(), (32, 16));
        assert_eq!(thumb.get_pixel(0, 0).0, [20, 40, 60, 128]);

        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_SOURCE_BYTES + 1)
            .unwrap();
        assert_eq!(
            decode_thumbnail(&path, 32).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn writes_pngs_in_order_and_deduplicates_running_and_queued_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            move |path, max| {
                assert_eq!(max, MAX_THUMBNAIL_DIMENSION);
                if path == Path::new("first") {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(TIMEOUT).unwrap();
                }
                Ok(Thumbnail::new(512, 256))
            },
            move |id, path| {
                ready_tx.send((id.0.clone(), path.to_owned())).unwrap();
                true
            },
        )
        .unwrap();

        assert_eq!(
            request(&cache, "text", "unused", Kind::Text),
            RequestStatus::Skipped
        );
        assert_eq!(
            request(&cache, "../escape", "unused", Kind::File),
            RequestStatus::Skipped
        );
        assert_eq!(
            request(&cache, "first", "first", Kind::Image),
            RequestStatus::Queued
        );
        started_rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(
            request(&cache, "second", "second", Kind::Video),
            RequestStatus::Queued
        );
        for id in ["first", "second"] {
            assert_eq!(
                request(&cache, id, "duplicate", Kind::Image),
                RequestStatus::InFlight
            );
        }
        release_tx.send(()).unwrap();

        for id in ["first", "second"] {
            let (ready_id, path) = ready_rx.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(ready_id, id);
            assert_eq!(path, dir.path().join(format!("{id}.png")));
            assert_eq!(
                image::open(path).unwrap().into_rgba8().dimensions(),
                (256, 128)
            );
        }
        drop(cache);
        assert_eq!(dir.path().read_dir().unwrap().count(), 2);
        assert!(ready_rx.try_recv().is_err());
    }

    #[test]
    fn errors_and_panics_leave_worker_available_and_jobs_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            |path, _| match path.to_str() {
                Some("error") => Err(anyhow::anyhow!("decoder failed")),
                Some("panic") => panic!("decoder panicked"),
                _ => Ok(Thumbnail::new(1, 1)),
            },
            move |id, _| {
                match id.0.as_str() {
                    "callback-panic" => panic!("completion callback panicked"),
                    "removed" => return false,
                    _ => ready_tx.send(id.0.clone()).unwrap(),
                }
                true
            },
        )
        .unwrap();

        for (id, path) in [
            ("retry", "error"),
            ("panic", "panic"),
            ("callback-panic", "valid"),
            ("removed", "valid"),
            ("ready", "valid"),
        ] {
            assert_eq!(request(&cache, id, path, Kind::File), RequestStatus::Queued);
        }
        assert_eq!(ready_rx.recv_timeout(TIMEOUT).unwrap(), "ready");
        for id in ["retry", "panic", "removed"] {
            assert!(!dir.path().join(format!("{id}.png")).exists());
        }
        assert_eq!(
            request(&cache, "retry", "valid", Kind::File),
            RequestStatus::Queued
        );
        assert_eq!(ready_rx.recv_timeout(TIMEOUT).unwrap(), "retry");
        assert!(dir.path().join("retry.png").is_file());
    }

    #[test]
    fn bounds_the_queue_and_joins_the_worker_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            move |path, _| {
                if path == Path::new("active") {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(TIMEOUT).unwrap();
                }
                Ok(Thumbnail::new(1, 1))
            },
            move |id, _| {
                ready_tx.send(id.0.clone()).unwrap();
                true
            },
        )
        .unwrap();

        assert_eq!(
            request(&cache, "active", "active", Kind::Image),
            RequestStatus::Queued
        );
        started_rx.recv_timeout(TIMEOUT).unwrap();
        for n in 0..QUEUE_CAPACITY {
            assert_eq!(
                request(&cache, &format!("queued-{n}"), "unused", Kind::Image),
                RequestStatus::Queued
            );
        }
        for _ in 0..2 {
            assert_eq!(
                request(&cache, "overflow", "unused", Kind::Image),
                RequestStatus::Full
            );
        }
        // Wait for drop to begin before unblocking the active job, so queued jobs are discarded.
        let state = Arc::clone(&cache.state);
        let release = thread::spawn(move || {
            let deadline = std::time::Instant::now() + TIMEOUT;
            while !state.stopping.load(Ordering::Acquire) {
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
            release_tx.send(()).unwrap();
        });
        drop(cache);
        release.join().unwrap();
        assert_eq!(ready_rx.try_recv().unwrap(), "active");
        assert!(matches!(
            ready_rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn cancelling_thumbnails_releases_shutdown_with_an_active_provider() {
        let dir = tempfile::tempdir().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            move |_, _| {
                started_tx.send(()).unwrap();
                release_rx.recv_timeout(TIMEOUT).unwrap();
                Ok(Thumbnail::new(1, 1))
            },
            move |_, _| ready_tx.send(()).is_ok(),
        )
        .unwrap();
        assert_eq!(
            request(&cache, "active", "active", Kind::Image),
            RequestStatus::Queued
        );
        started_rx.recv_timeout(TIMEOUT).unwrap();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let dropper = thread::spawn(move || {
            cache.cancel_pending();
            drop(cache);
            dropped_tx.send(()).unwrap();
        });
        let dropped = dropped_rx.recv_timeout(TIMEOUT / 2);
        release_tx.send(()).unwrap();
        dropper.join().unwrap();
        dropped.unwrap();
        assert_eq!(
            ready_rx.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(!dir.path().join("active.png").exists());
    }

    fn request(cache: &ThumbCache, id: &str, path: &str, kind: Kind) -> RequestStatus {
        cache.request(ItemId(id.into()), path.into(), kind)
    }
}
