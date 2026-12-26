//! File-type icons: artwork borrowed from the Material Icon
//! Theme (material-extensions/vscode-material-icon-theme, MIT —
//! see `assets/material-icons/LICENSE.txt`). Association tables
//! are generated into [`crate::material_icons`]; this module
//! resolves a path to an icon stem and rasterizes the SVG to a
//! small RGBA bitmap (cached, on first use) for packing into the
//! glyph atlas by `app.rs`.
//!
//! Resolution order mirrors upstream: exact file name, then
//! longest dotted suffix (`schema.json`), then plain extension,
//! then the generic document icon. Folders resolve by name with
//! a plain-folder fallback. Light-theme variants (`<icon>_light`)
//! are selected when the caller reports a light theme.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Rasterized icon edge length in texels (downscaled by the GPU
/// sampler to the on-screen mini size).
pub const ICON_PIXELS: u32 = 64;

/// Generic file icon used when nothing matches (`document.svg`
/// upstream is the plain-text icon).
pub const FALLBACK_FILE_ICON: &str = "document";
/// Generic folder icon used when no themed folder matches.
pub const FALLBACK_FOLDER_ICON: &str = "folder-base";

type IconLookup = (&'static str, bool);

fn lookup(table: &'static [(&str, &str, bool)], key: &str) -> Option<IconLookup> {
    table
        .binary_search_by(|(k, _, _)| (*k).cmp(key))
        .ok()
        .map(|i| (table[i].1, table[i].2))
}

/// The `(icon stem, has_light_variant)` for a file path.
pub fn resolve_file_icon(path: &std::path::Path) -> IconLookup {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if let Some(found) = lookup(crate::material_icons::FILE_BY_NAME, &file_name) {
        return found;
    }
    // Longest dotted suffix first (`prompt.md`, `schema.json`),
    // then the plain final extension.
    for (idx, ch) in file_name.char_indices() {
        if ch == '.'
            && idx > 0
            && let Some(found) = lookup(
                crate::material_icons::FILE_BY_EXTENSION,
                &file_name[idx + 1..],
            )
        {
            return found;
        }
    }
    (FALLBACK_FILE_ICON, false)
}

/// The `(icon stem, has_light_variant)` for a folder name.
pub fn resolve_folder_icon(name: &str) -> IconLookup {
    lookup(
        crate::material_icons::FOLDER_BY_NAME,
        &name.to_ascii_lowercase(),
    )
    .unwrap_or((FALLBACK_FOLDER_ICON, false))
}

/// Picks the SVG stem to rasterize for `icon`, honouring the
/// light variant when the theme is light and one exists in the
/// vendored set.
pub fn svg_stem(icon: &str, has_light: bool, light_theme: bool) -> String {
    if light_theme && has_light {
        let light = format!("{icon}_light");
        if svg_bytes(&light).is_some() {
            return light;
        }
    }
    icon.to_string()
}

/// Full resolution for a file path: the SVG stem to draw.
pub fn file_icon_stem(path: &std::path::Path, light_theme: bool) -> String {
    let (icon, has_light) = resolve_file_icon(path);
    svg_stem(icon, has_light, light_theme)
}

/// Full resolution for a folder: the SVG stem to draw.
pub fn folder_icon_stem(name: &str, light_theme: bool) -> String {
    let (icon, has_light) = resolve_folder_icon(name);
    svg_stem(icon, has_light, light_theme)
}

/// The vendored SVG bytes for `stem`, if present.
pub fn svg_bytes(stem: &str) -> Option<&'static [u8]> {
    static BY_STEM: OnceLock<HashMap<&'static str, &'static [u8]>> = OnceLock::new();
    let map = BY_STEM.get_or_init(|| crate::material_icons::ICON_SVGS.iter().copied().collect());
    map.get(stem).copied()
}

fn raster_cache() -> &'static Mutex<HashMap<String, Arc<Vec<u8>>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Vec<u8>>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Rasterizes `stem`'s SVG to a straight-alpha RGBA bitmap of
/// [`ICON_PIXELS`]² texels (cached; `None` when the stem is
/// unknown or the SVG fails to parse).
pub fn rasterize(stem: &str) -> Option<Arc<Vec<u8>>> {
    if let Ok(cache) = raster_cache().lock()
        && let Some(pixels) = cache.get(stem)
    {
        return Some(pixels.clone());
    }
    let pixels = Arc::new(rasterize_uncached(stem)?);
    if let Ok(mut cache) = raster_cache().lock() {
        cache.insert(stem.to_string(), pixels.clone());
    }
    Some(pixels)
}

fn rasterize_uncached(stem: &str) -> Option<Vec<u8>> {
    let svg = svg_bytes(stem)?;
    let text = std::str::from_utf8(svg).ok()?;
    let tree = resvg::usvg::Tree::from_str(
        text,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .ok()?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    let side = ICON_PIXELS as f32;
    let scale = side / w.max(h);
    let tx = (side - w * scale) / 2.0;
    let ty = (side - h * scale) / 2.0;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(ICON_PIXELS, ICON_PIXELS)?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    // tiny-skia stores premultiplied RGBA; the atlas shader
    // blends SrcAlpha/OneMinusSrcAlpha, so un-premultiply here.
    let mut data = pixmap.data().to_vec();
    for px in data.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            for ch in px.iter_mut().take(3) {
                *ch = (((*ch as u16) * 255) / a as u16).min(255) as u8;
            }
        }
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn stem(name: &str, light: bool) -> String {
        file_icon_stem(&PathBuf::from(name), light)
    }

    #[test]
    fn common_extensions_resolve() {
        assert_eq!(stem("main.rs", false), "rust");
        assert_eq!(stem("script.py", false), "python");
        assert_eq!(stem("app.JS", false), "javascript");
        assert_eq!(stem("index.html", false), "html");
        assert_eq!(stem("data.json", false), "json");
        assert_eq!(stem("photo.JPG", false), "image");
        assert_eq!(stem("archive.tar.gz", false), "zip");
    }

    #[test]
    fn filenames_beat_extensions() {
        assert_eq!(stem("Dockerfile", false), "docker");
        assert_eq!(stem("docker-compose.yml", false), "docker");
        // Upstream has no Cargo.toml name rule; the toml icon wins.
        assert_eq!(stem("Cargo.toml", false), "toml");
        assert_eq!(stem("package.json", false), "nodejs");
        assert_eq!(stem(".gitignore", false), "git");
        assert_eq!(stem("Makefile", false), "makefile");
        assert_eq!(stem("notes.xyzq", false), FALLBACK_FILE_ICON);
    }

    #[test]
    fn folders_resolve_with_fallback() {
        assert_eq!(folder_icon_stem("node_modules", false), "folder-node");
        assert_eq!(folder_icon_stem("src", false), "folder-src");
        assert_eq!(
            folder_icon_stem("somewhere-else", false),
            FALLBACK_FOLDER_ICON
        );
    }

    #[test]
    fn rasterize_produces_visible_pixels() {
        let pixels = rasterize("rust").expect("rust icon rasterizes");
        assert_eq!(pixels.len(), (ICON_PIXELS * ICON_PIXELS * 4) as usize);
        let visible = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count();
        assert!(visible > 100, "icon has painted texels: {visible}");
        // Cached second call returns the same buffer.
        let again = rasterize("rust").expect("cached");
        assert_eq!(pixels.len(), again.len());
        assert!(rasterize("no-such-icon-stem").is_none());
    }
}
