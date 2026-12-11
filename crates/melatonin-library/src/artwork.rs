//! Artwork resolution and thumbnail caching (spec §6).
//!
//! Source images are only READ. Thumbnails are written to
//! `~/.cache/melatonin/artwork/<key>-<size>.png` through `AppFs`. Keys include the
//! source's path, size and mtime, so an edited cover invalidates itself.

use std::path::{Path, PathBuf};

use image::{DynamicImage, GenericImageView, ImageFormat, imageops::FilterType};
use melatonin_core::artwork::{ArtworkSource, choose_cover_file, cover_search_dirs};
use melatonin_core::config::LibraryConfig;
use melatonin_core::fs_safety::AppFs;
use melatonin_core::model::Track;

use crate::metadata::read_embedded_picture;

/// Thumbnail sizes the UI requests (px, square). Keep this list short.
pub const THUMB_SIZES: &[u32] = &[64, 192, 384, 768];

/// Album art: override → cover file → embedded art (first track in album order with any)
/// → placeholder. `tracks` must be in album order.
pub fn resolve_album_artwork(
    override_image: Option<&Path>,
    album_dir: &Path,
    tracks: &[Track],
    cfg: &LibraryConfig,
) -> ArtworkSource {
    if let Some(o) = override_image.filter(|p| p.is_file()) {
        return ArtworkSource::Override(o.to_path_buf());
    }
    let track_dirs: Vec<PathBuf> = tracks
        .iter()
        .filter_map(|t| t.path.parent().map(Path::to_path_buf))
        .collect();
    for dir in cover_search_dirs(album_dir, &track_dirs) {
        if let Some(f) = find_cover_in_dir(&dir, cfg) {
            return ArtworkSource::File(f);
        }
    }
    tracks
        .iter()
        .find(|t| t.meta.has_embedded_artwork)
        .map(|t| ArtworkSource::Embedded(t.path.clone()))
        .unwrap_or(ArtworkSource::Placeholder)
}

/// Now-playing art: the track's embedded art → the album's art → placeholder.
pub fn resolve_track_artwork(track: &Track, album_art: impl FnOnce() -> ArtworkSource) -> ArtworkSource {
    if track.meta.has_embedded_artwork {
        ArtworkSource::Embedded(track.path.clone())
    } else {
        album_art()
    }
}

pub fn find_cover_in_dir(dir: &Path, cfg: &LibraryConfig) -> Option<PathBuf> {
    let names: Vec<std::ffi::OsString> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file() || t.is_symlink()).unwrap_or(false))
        .map(|e| e.file_name())
        .collect();
    choose_cover_file(
        names.iter().map(|n| n.as_os_str()),
        &cfg.cover_names,
        &cfg.cover_extensions,
    )
    .map(|n| dir.join(n))
}

/// Load the full-size source image bytes.
pub fn load_source_bytes(src: &ArtworkSource) -> Option<Vec<u8>> {
    match src {
        ArtworkSource::Override(p) | ArtworkSource::File(p) => std::fs::read(p).ok(),
        ArtworkSource::Embedded(track) => read_embedded_picture(track),
        ArtworkSource::Placeholder => None,
    }
}

/// Stable cache key for a source (changes when the file changes).
pub fn cache_key(src: &ArtworkSource) -> Option<String> {
    let p = match src {
        ArtworkSource::Override(p) | ArtworkSource::File(p) | ArtworkSource::Embedded(p) => p,
        ArtworkSource::Placeholder => return None,
    };
    let m = std::fs::metadata(p).ok()?;
    use std::os::unix::fs::MetadataExt;
    let kind = match src {
        ArtworkSource::Embedded(_) => "e",
        _ => "f",
    };
    let raw = format!(
        "{kind}\0{}\0{}\0{}",
        p.display(),
        m.len(),
        m.mtime_nsec() + m.mtime() * 1_000_000_000
    );
    Some(format!("{:032x}", xxhash_rust_key(&raw)))
}

fn xxhash_rust_key(s: &str) -> u128 {
    // Same hash family as AlbumId, via the core crate.
    u128::from_str_radix(melatonin_core::model::AlbumId::from_key(s).as_str(), 16).unwrap_or(0)
}

/// Return the cached thumbnail path, generating it if needed. Never call on the UI thread.
pub fn thumbnail(fs: &AppFs, cache_dir: &Path, src: &ArtworkSource, size: u32) -> Option<PathBuf> {
    let key = cache_key(src)?;
    let out = cache_dir.join(format!("{key}-{size}.png"));
    if out.is_file() {
        return Some(out);
    }
    let bytes = load_source_bytes(src)?;
    let img = decode_image(&bytes)?;
    let thumb = square_fit(&img, size);
    let mut png = Vec::new();
    thumb
        .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    fs.create_dir_all(cache_dir).ok()?;
    fs.write_atomic(&out, &png).ok()?;
    Some(out)
}

/// Decode with a size guard (malicious or corrupt embedded images must not OOM us).
pub fn decode_image(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

/// Center-crop to a square, then resize.
fn square_fit(img: &DynamicImage, size: u32) -> DynamicImage {
    let (w, h) = img.dimensions();
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    if side <= size {
        cropped
    } else {
        cropped.resize_exact(size, size, FilterType::Lanczos3)
    }
}

/// Spotify-style playlist artwork: 2×2 mosaic of the first four DISTINCT album covers in
/// custom order. Fewer than four distinct covers → the first cover full size.
/// `covers` = artwork sources in custom order (duplicates allowed, filtered here).
pub fn playlist_mosaic(fs: &AppFs, cache_dir: &Path, covers: &[ArtworkSource], size: u32) -> Option<PathBuf> {
    let mut distinct: Vec<&ArtworkSource> = Vec::new();
    for c in covers {
        if !matches!(c, ArtworkSource::Placeholder) && !distinct.contains(&c) {
            distinct.push(c);
        }
        if distinct.len() == 4 {
            break;
        }
    }
    if distinct.is_empty() {
        return None;
    }
    if distinct.len() < 4 {
        return thumbnail(fs, cache_dir, distinct[0], size);
    }
    let keys: Vec<String> = distinct.iter().filter_map(|c| cache_key(c)).collect();
    if keys.len() < 4 {
        return thumbnail(fs, cache_dir, distinct[0], size);
    }
    let key = melatonin_core::model::AlbumId::from_key(&keys.join("|"));
    let out = cache_dir.join(format!("mosaic-{key}-{size}.png"));
    if out.is_file() {
        return Some(out);
    }
    let half = size / 2;
    let mut canvas = image::RgbaImage::new(half * 2, half * 2);
    for (i, src) in distinct.iter().enumerate() {
        let tile = load_source_bytes(src)
            .and_then(|b| decode_image(&b))
            .map(|im| square_fit(&im, half))?;
        let tile = tile.resize_exact(half, half, FilterType::Triangle).to_rgba8();
        image::imageops::overlay(
            &mut canvas,
            &tile,
            ((i as u32 % 2) * half) as i64,
            ((i as u32 / 2) * half) as i64,
        );
    }
    let mut png = Vec::new();
    DynamicImage::ImageRgba8(canvas)
        .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    fs.create_dir_all(cache_dir).ok()?;
    fs.write_atomic(&out, &png).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_cover_case_insensitively_with_precedence() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("Cover.PNG"), b"x").unwrap();
        std::fs::write(t.path().join("folder.jpg"), b"x").unwrap();
        let c = find_cover_in_dir(t.path(), &LibraryConfig::default()).unwrap();
        assert_eq!(c.file_name().unwrap(), "Cover.PNG");
    }

    #[test]
    fn thumbnail_generation_writes_only_to_cache() {
        let t = tempfile::tempdir().unwrap();
        let paths = melatonin_core::paths::AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        let src_path = t.path().join("music/cover.png");
        std::fs::create_dir_all(src_path.parent().unwrap()).unwrap();
        image::RgbImage::from_pixel(100, 50, image::Rgb([200, 10, 10]))
            .save(&src_path)
            .unwrap();
        let before = std::fs::read(&src_path).unwrap();
        let src = ArtworkSource::File(src_path.clone());
        let thumb = thumbnail(&fs, &paths.artwork_cache_dir(), &src, 32).unwrap();
        assert!(thumb.starts_with(&paths.cache_dir));
        let img = image::open(&thumb).unwrap();
        assert_eq!(img.dimensions(), (32, 32));
        assert_eq!(std::fs::read(&src_path).unwrap(), before);
    }
}
