//! Thumbnail loading, PNG icon decoding, and procedural placeholders for items without files.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    collections::{HashMap, VecDeque},
    io::{Cursor, Read},
    path::Path,
};

use cloudwind_shelf_core::{thumbs::MAX_THUMBNAIL_DIMENSION, Item, ItemId, Kind, Payload};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

const THUMB_W: u32 = 288;
const THUMB_H: u32 = 224;
const MAX_CACHED_THUMBS: usize = 64;
const MAX_PREVIEW_PNG_BYTES: usize = 512 * 1024;

/// Bounded LRU-style cache of decoded / generated `slint::Image` thumbnails.
/// Keeps memory bounded even when the shelf holds 500+ items.
#[derive(Default)]
pub struct ThumbnailCache {
    map: HashMap<String, Image>,
    order: VecDeque<String>,
}

impl ThumbnailCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Return the thumbnail for `item` (loading `Item.thumb` or `LinkMeta.image` when present on
    /// disk, otherwise generating a deterministic high-contrast procedural preview).
    pub fn get_or_load(&mut self, item: &Item) -> Option<Image> {
        let needs_thumb = match item.kind {
            Kind::Image | Kind::Video => true,
            Kind::Link => {
                item.link_meta
                    .as_ref()
                    .is_some_and(|m| m.image.is_some() || m.title.is_some())
            }
            Kind::File | Kind::Text | Kind::Color => false,
        };
        if !needs_thumb {
            return None;
        }

        let key = cache_key(item);
        if let Some(img) = self.map.get(&key) {
            return Some(img.clone());
        }

        let img = load_real_thumb(item).unwrap_or_else(|| generate_placeholder(item));
        self.insert(key, img.clone());
        Some(img)
    }

    /// Decode a `SourceApp.icon_png` payload (cached by image content).
    pub fn get_or_decode_icon(&mut self, png_bytes: &[u8]) -> Option<Image> {
        let mut hash = DefaultHasher::new();
        png_bytes.hash(&mut hash);
        let key = format!("icon:{}", hash.finish());
        if let Some(img) = self.map.get(&key) {
            return Some(img.clone());
        }
        let img = decode_png_image(png_bytes)?;
        self.insert(key, img.clone());
        Some(img)
    }

    fn insert(&mut self, key: String, img: Image) {
        if self.map.len() >= MAX_CACHED_THUMBS {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, img);
    }
}

fn cache_key(item: &Item) -> String {
    let ItemId(id) = &item.id;
    let thumb_path = preview_path(item)
        .map(Path::to_string_lossy)
        .unwrap_or_default();
    format!("thumb:{id}:{}:{thumb_path}", item.kind.as_str())
}

fn preview_path(item: &Item) -> Option<&Path> {
    match item.kind {
        Kind::Link => item
            .link_meta
            .as_ref()
            .and_then(|meta| meta.image.as_deref())
            .or(item.thumb.as_deref()),
        Kind::Image | Kind::Video => item.thumb.as_deref(),
        _ => None,
    }
}

fn load_real_thumb(item: &Item) -> Option<Image> {
    let preview = preview_path(item);
    let path = preview.or_else(|| match (&item.kind, &item.payload) {
        (Kind::Image, Payload::File { path, .. }) => Some(path.as_path()),
        _ => None,
    })?;
    if !path.is_file() {
        return None;
    }
    if preview.is_some()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        if let Some(image) = load_small_png(path) {
            return Some(image);
        }
    }
    let thumb = cloudwind_shelf_core::thumbs::decode_bounded_image(
        path,
        MAX_THUMBNAIL_DIMENSION,
        MAX_THUMBNAIL_DIMENSION,
    )
    .ok()?;
    let pixel_buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        thumb.as_raw(),
        thumb.width(),
        thumb.height(),
    );
    Some(Image::from_rgba8(pixel_buf))
}

fn load_small_png(path: &Path) -> Option<Image> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_PREVIEW_PNG_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_PREVIEW_PNG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    decode_png_image(&bytes)
}

/// Decode in-memory PNG bytes into a `slint::Image`.
pub fn decode_png_image(bytes: &[u8]) -> Option<Image> {
    if bytes.len() > MAX_PREVIEW_PNG_BYTES {
        return None;
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    let header = decoder.read_header_info().ok()?;
    if header.width.max(header.height) > MAX_THUMBNAIL_DIMENSION {
        return None;
    }
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let data = &buf[..info.buffer_size()];

    let mut rgba = Vec::with_capacity((info.width * info.height * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(data),
        png::ColorType::Rgb => {
            for px in data.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in data.chunks_exact(2) {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in data {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return None,
    }

    let pixel_buf =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, info.width, info.height);
    Some(Image::from_rgba8(pixel_buf))
}

#[derive(Clone, Copy)]
struct PaletteSpec {
    top_left: [f32; 3],
    bottom_right: [f32; 3],
    orb_a: [f32; 3],
    orb_b: [f32; 3],
    motif: Motif,
}

#[derive(Clone, Copy)]
enum Motif {
    Landscape,
    WindowMock,
    StudioWaves,
    VideoFrame,
    LinkEditorial,
    VectorEmblem,
}

fn hash_str(s: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    h
}

fn spec_for_item(item: &Item) -> PaletteSpec {
    let seed_text = match &item.payload {
        Payload::File { name, .. } => name.as_str(),
        Payload::Url(u) => u.as_str(),
        Payload::Text(t) => t.as_str(),
        Payload::Hex(h) => h.as_str(),
    };
    let lower = seed_text.to_ascii_lowercase();
    let h = hash_str(seed_text);

    match item.kind {
        Kind::Video => {
            if h % 2 == 0 {
                PaletteSpec {
                    top_left: [24.0, 32.0, 64.0],
                    bottom_right: [128.0, 58.0, 92.0],
                    orb_a: [245.0, 158.0, 82.0],
                    orb_b: [56.0, 189.0, 248.0],
                    motif: Motif::VideoFrame,
                }
            } else {
                PaletteSpec {
                    top_left: [16.0, 40.0, 56.0],
                    bottom_right: [48.0, 92.0, 134.0],
                    orb_a: [99.0, 102.0, 241.0],
                    orb_b: [45.0, 212.0, 191.0],
                    motif: Motif::VideoFrame,
                }
            }
        }
        Kind::Link => {
            if lower.contains("slint") {
                PaletteSpec {
                    top_left: [18.0, 44.0, 98.0],
                    bottom_right: [14.0, 116.0, 144.0],
                    orb_a: [56.0, 189.0, 248.0],
                    orb_b: [99.0, 102.0, 241.0],
                    motif: Motif::LinkEditorial,
                }
            } else if lower.contains("rust-lang") {
                PaletteSpec {
                    top_left: [58.0, 26.0, 22.0],
                    bottom_right: [142.0, 68.0, 38.0],
                    orb_a: [249.0, 115.0, 22.0],
                    orb_b: [234.0, 179.0, 8.0],
                    motif: Motif::LinkEditorial,
                }
            } else if lower.contains("github") {
                PaletteSpec {
                    top_left: [22.0, 27.0, 42.0],
                    bottom_right: [56.0, 42.0, 92.0],
                    orb_a: [139.0, 92.0, 246.0],
                    orb_b: [59.0, 130.0, 246.0],
                    motif: Motif::LinkEditorial,
                }
            } else if lower.contains("awwwards") {
                PaletteSpec {
                    top_left: [34.0, 28.0, 44.0],
                    bottom_right: [118.0, 44.0, 74.0],
                    orb_a: [244.0, 114.0, 182.0],
                    orb_b: [251.0, 146.0, 60.0],
                    motif: Motif::LinkEditorial,
                }
            } else {
                PaletteSpec {
                    top_left: [26.0, 34.0, 56.0],
                    bottom_right: [30.0, 78.0, 96.0],
                    orb_a: [59.0, 130.0, 246.0],
                    orb_b: [16.0, 185.0, 129.0],
                    motif: Motif::LinkEditorial,
                }
            }
        }
        Kind::Image => {
            if lower.ends_with(".svg") || lower.contains("logo") {
                PaletteSpec {
                    top_left: [24.0, 26.0, 34.0],
                    bottom_right: [44.0, 48.0, 64.0],
                    orb_a: [56.0, 189.0, 248.0],
                    orb_b: [129.0, 140.0, 248.0],
                    motif: Motif::VectorEmblem,
                }
            } else if lower.contains("screenshot") || lower.contains("clip-") {
                PaletteSpec {
                    top_left: [32.0, 46.0, 74.0],
                    bottom_right: [58.0, 88.0, 126.0],
                    orb_a: [96.0, 165.0, 250.0],
                    orb_b: [167.0, 139.0, 250.0],
                    motif: Motif::WindowMock,
                }
            } else if lower.contains("landscape") || lower.contains("img_") {
                if h % 2 == 0 {
                    // Warm coastal golden hour
                    PaletteSpec {
                        top_left: [68.0, 58.0, 112.0],
                        bottom_right: [224.0, 122.0, 84.0],
                        orb_a: [252.0, 200.0, 124.0],
                        orb_b: [184.0, 86.0, 124.0],
                        motif: Motif::Landscape,
                    }
                } else {
                    // Alpine dusk
                    PaletteSpec {
                        top_left: [28.0, 52.0, 92.0],
                        bottom_right: [110.0, 136.0, 166.0],
                        orb_a: [244.0, 162.0, 126.0],
                        orb_b: [74.0, 144.0, 204.0],
                        motif: Motif::Landscape,
                    }
                }
            } else {
                // Studio editorial mesh
                let palettes: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 3] = [
                    (
                        [38.0, 30.0, 84.0],
                        [116.0, 52.0, 156.0],
                        [56.0, 189.0, 248.0],
                        [244.0, 114.0, 182.0],
                    ),
                    (
                        [20.0, 58.0, 68.0],
                        [32.0, 122.0, 112.0],
                        [110.0, 231.0, 183.0],
                        [56.0, 189.0, 248.0],
                    ),
                    (
                        [74.0, 34.0, 54.0],
                        [178.0, 88.0, 68.0],
                        [251.0, 191.0, 36.0],
                        [244.0, 114.0, 182.0],
                    ),
                ];
                let p = palettes[(h as usize) % palettes.len()];
                PaletteSpec {
                    top_left: p.0,
                    bottom_right: p.1,
                    orb_a: p.2,
                    orb_b: p.3,
                    motif: Motif::StudioWaves,
                }
            }
        }
        _ => PaletteSpec {
            top_left: [32.0, 32.0, 38.0],
            bottom_right: [52.0, 52.0, 62.0],
            orb_a: [99.0, 102.0, 241.0],
            orb_b: [56.0, 189.0, 248.0],
            motif: Motif::StudioWaves,
        },
    }
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn add_glow(base: [f32; 3], orb: [f32; 3], strength: f32) -> [f32; 3] {
    let s = strength.clamp(0.0, 1.0);
    [
        (base[0] + orb[0] * s).min(255.0),
        (base[1] + orb[1] * s).min(255.0),
        (base[2] + orb[2] * s).min(255.0),
    ]
}

/// Generate a crisp deterministic procedural preview image for `item`.
pub fn generate_placeholder(item: &Item) -> Image {
    let spec = spec_for_item(item);
    let mut pixels = vec![0u8; (THUMB_W * THUMB_H * 4) as usize];
    let w_f = THUMB_W as f32;
    let h_f = THUMB_H as f32;

    for y in 0..THUMB_H {
        let ny = y as f32 / h_f;
        for x in 0..THUMB_W {
            let nx = x as f32 / w_f;
            let diag = (nx * 0.65 + ny * 0.85).clamp(0.0, 1.0);
            let mut rgb = lerp3(spec.top_left, spec.bottom_right, diag);

            // Soft radial glows
            let d1 = ((nx - 0.24).powi(2) + (ny - 0.28).powi(2)).sqrt();
            let g1 = (1.0 - d1 * 1.45).max(0.0).powi(2) * 0.42;
            rgb = add_glow(rgb, spec.orb_a, g1);

            let d2 = ((nx - 0.82).powi(2) + (ny - 0.72).powi(2)).sqrt();
            let g2 = (1.0 - d2 * 1.35).max(0.0).powi(2) * 0.34;
            rgb = add_glow(rgb, spec.orb_b, g2);

            match spec.motif {
                Motif::Landscape => {
                    // Sun / moon glow near upper-right
                    let sun_d = ((nx - 0.72).powi(2) * 1.6 + (ny - 0.32).powi(2)).sqrt();
                    if sun_d < 0.14 {
                        let k = (1.0 - sun_d / 0.14).powf(0.5);
                        rgb = lerp3(rgb, [255.0, 240.0, 212.0], k * 0.78);
                    }
                    // Distant ridge
                    let ridge1 = 0.60
                        + 0.09 * (nx * 5.2 + 0.4).sin()
                        + 0.045 * (nx * 11.0).cos();
                    if ny > ridge1 {
                        rgb = lerp3(rgb, [22.0, 24.0, 42.0], 0.58);
                    }
                    // Foreground ridge
                    let ridge2 = 0.74
                        + 0.065 * (nx * 4.1 + 2.1).sin()
                        + 0.03 * (nx * 9.3).cos();
                    if ny > ridge2 {
                        rgb = lerp3(rgb, [12.0, 14.0, 22.0], 0.78);
                    }
                }
                Motif::WindowMock => {
                    // Subtle floating mini-window card inside screenshot preview
                    if nx > 0.11 && nx < 0.89 && ny > 0.14 && ny < 0.78 {
                        let in_bar = ny < 0.24;
                        let overlay = if in_bar {
                            [255.0, 255.0, 255.0]
                        } else {
                            [18.0, 22.0, 32.0]
                        };
                        let alpha = if in_bar { 0.20 } else { 0.46 };
                        rgb = lerp3(rgb, overlay, alpha);
                        // Faint content lines
                        if !in_bar
                            && nx > 0.17
                            && nx < 0.62
                            && ((ny > 0.32 && ny < 0.37) || (ny > 0.43 && ny < 0.47))
                        {
                            rgb = lerp3(rgb, [235.0, 242.0, 255.0], 0.32);
                        }
                        if !in_bar && nx > 0.17 && nx < 0.48 && ny > 0.54 && ny < 0.58 {
                            rgb = lerp3(rgb, spec.orb_a, 0.48);
                        }
                    }
                }
                Motif::StudioWaves => {
                    let wave = 0.52 + 0.14 * (nx * 4.5 + ny * 1.4).sin();
                    let band = (1.0 - (ny - wave).abs() * 5.5).max(0.0);
                    rgb = add_glow(rgb, [255.0, 255.0, 255.0], band * 0.14);
                }
                Motif::VideoFrame => {
                    // Subtle cinematic vignette & diagonal highlight
                    let v = ((nx - 0.5).powi(2) + (ny - 0.5).powi(2)).sqrt();
                    rgb = lerp3(rgb, [8.0, 10.0, 16.0], (v * 0.75).clamp(0.0, 0.55));
                }
                Motif::LinkEditorial => {
                    // Subtle diagonal light stripe + bottom darkening for crisp title text
                    let stripe = ((nx * 0.9 - ny * 0.6 + 0.15).abs() * 6.0).min(1.0);
                    rgb = add_glow(rgb, [255.0, 255.0, 255.0], (1.0 - stripe) * 0.08);
                    let bottom_fade = ((ny - 0.25) / 0.75).clamp(0.0, 1.0);
                    rgb = lerp3(rgb, [10.0, 12.0, 18.0], bottom_fade * 0.52);
                }
                Motif::VectorEmblem => {
                    // Crisp geometric ring emblem centered in upper half
                    let cx = (nx - 0.5) * (w_f / h_f);
                    let cy = ny - 0.44;
                    let r = (cx * cx + cy * cy).sqrt();
                    if (r - 0.20).abs() < 0.032 {
                        rgb = lerp3(rgb, [240.0, 248.0, 255.0], 0.85);
                    } else if r < 0.095 {
                        rgb = lerp3(rgb, spec.orb_a, 0.90);
                    }
                }
            }

            let idx = ((y * THUMB_W + x) * 4) as usize;
            pixels[idx] = rgb[0].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = 255;
        }
    }

    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, THUMB_W, THUMB_H);
    Image::from_rgba8(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloudwind_shelf_core::{Lane, NewItem, Origin};

    fn write_png(path: &Path, width: u32, height: u32) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&vec![42; (width * height * 4) as usize])
            .unwrap();
    }

    #[test]
    fn large_png_fallback_is_bounded_and_refreshes_when_the_thumbnail_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.png");
        write_png(&original, 3840, 2160);
        assert!(load_small_png(&original).is_none());
        let fitted = cloudwind_shelf_core::thumbs::decode_bounded_image(&original, 256, 90).unwrap();
        assert_eq!(fitted.dimensions(), (160, 90));
        let mut item = Item::from_new(
            "screenshot".into(),
            NewItem::from_file(
                Lane::Clipboard,
                original.clone(),
                original.metadata().unwrap().len(),
                "image/png",
                None,
                Origin::pc(None),
                1,
            ),
        );
        let mut cache = ThumbnailCache::new();
        let fallback = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        assert_eq!((fallback.width(), fallback.height()), (256, 144));
        assert_eq!(fallback.as_bytes().len(), 256 * 144 * 4);

        let generated = dir.path().join("screenshot.png");
        write_png(&generated, 16, 9);
        item.thumb = Some(generated);
        let refreshed = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        assert_eq!((refreshed.width(), refreshed.height()), (16, 9));
    }
}
