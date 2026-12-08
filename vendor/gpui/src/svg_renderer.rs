use crate::{AssetSource, DevicePixels, IsZero, RenderImage, Result, SharedString, Size};
use http_client::Url;
use image::{Frame, ImageBuffer};
use resvg::tiny_skia::Pixmap;
use smallvec::SmallVec;
use std::{
    hash::Hash,
    path::Path,
    sync::{Arc, LazyLock},
};

/// When rendering SVGs, we render them at twice the size to get a higher-quality result.
pub const SMOOTH_SVG_SCALE_FACTOR: f32 = 2.;

static FONT_DB: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

#[derive(Clone, PartialEq, Hash, Eq)]
pub(crate) struct RenderSvgParams {
    pub(crate) path: SharedString,
    pub(crate) size: Size<DevicePixels>,
}

#[derive(Clone)]
pub struct SvgRenderer {
    asset_source: Arc<dyn AssetSource>,
}

pub enum SvgSize {
    Size(Size<DevicePixels>),
    ScaleFactor(f32),
}

impl SvgRenderer {
    pub fn new(asset_source: Arc<dyn AssetSource>) -> Self {
        Self { asset_source }
    }

    fn options(
        resources_dir: Option<std::path::PathBuf>,
        style_sheet: Option<String>,
    ) -> usvg::Options<'static> {
        let default_font_resolver = usvg::FontResolver::default_font_selector();
        let font_resolver = Box::new(
            move |font: &usvg::Font, db: &mut Arc<usvg::fontdb::Database>| {
                if db.is_empty() {
                    *db = FONT_DB.clone();
                }
                default_font_resolver(font, db)
            },
        );
        let resolve_file = usvg::ImageHrefResolver::default_string_resolver();
        usvg::Options {
            resources_dir,
            style_sheet,
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_string: Box::new(move |href, options| {
                    if href.contains(['?', '#']) || href.starts_with("//") {
                        return None;
                    }
                    let directory = options.resources_dir.as_ref()?.canonicalize().ok()?;
                    let path = if href.split('/').next()?.contains(':') {
                        let url = Url::parse(href).ok()?;
                        if url.scheme() != "file" || url.host_str().is_some() {
                            return None;
                        }
                        url.to_file_path().ok()?
                    } else {
                        let decoded = percent_encoding::percent_decode_str(href).decode_utf8().ok()?;
                        directory.join(decoded.as_ref())
                    }
                    .canonicalize().ok()?;
                    if !path.starts_with(&directory) || !path.is_file() {
                        return None;
                    }
                    resolve_file(path.to_str()?, options)
                }),
                ..Default::default()
            },
            font_resolver: usvg::FontResolver {
                select_font: font_resolver,
                select_fallback: usvg::FontResolver::default_fallback_selector(),
            },
            ..Default::default()
        }
    }

    pub(crate) fn render(
        &self,
        params: &RenderSvgParams,
    ) -> Result<Option<(Size<DevicePixels>, Vec<u8>)>> {
        anyhow::ensure!(!params.size.is_zero(), "can't render at a zero size");

        // Load the tree.
        let Some(bytes) = self.asset_source.load(&params.path)? else {
            return Ok(None);
        };

        let pixmap = self.render_pixmap(&bytes, SvgSize::Size(params.size))?;

        // Convert the pixmap's pixels into an alpha mask.
        let size = Size::new(
            DevicePixels(pixmap.width() as i32),
            DevicePixels(pixmap.height() as i32),
        );
        let alpha_mask = pixmap
            .pixels()
            .iter()
            .map(|p| p.alpha())
            .collect::<Vec<_>>();
        Ok(Some((size, alpha_mask)))
    }

    pub fn render_pixmap(&self, bytes: &[u8], size: SvgSize) -> Result<Pixmap, usvg::Error> {
        self.render_pixmap_with_base_uri(bytes, size, None)
    }

    pub fn render_pixmap_with_base_uri(
        &self,
        bytes: &[u8],
        size: SvgSize,
        base_uri: Option<&Path>,
    ) -> Result<Pixmap, usvg::Error> {
        self.render_pixmap_with_svg_options(bytes, size, base_uri, None)
    }

    pub fn render_pixmap_with_svg_options(
        &self,
        bytes: &[u8],
        size: SvgSize,
        base_uri: Option<&Path>,
        css: Option<&str>,
    ) -> Result<Pixmap, usvg::Error> {
        self.render_pixmap_with_size_limit(bytes, size, base_uri, css, None)
    }

    fn render_pixmap_with_size_limit(
        &self,
        bytes: &[u8],
        size: SvgSize,
        base_uri: Option<&Path>,
        css: Option<&str>,
        limit: Option<(u64, u64)>,
    ) -> Result<Pixmap, usvg::Error> {
        let resources_dir = base_uri
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let options = Self::options(resources_dir, css.map(str::to_owned));
        let tree = usvg::Tree::from_data(bytes, &options)?;
        let svg_size = tree.size();
        let scale = match size {
            SvgSize::Size(size) => size.width.0 as f32 / svg_size.width(),
            SvgSize::ScaleFactor(scale) => scale,
        };

        // Render the SVG to a pixmap with the specified width and height.
        let (width, height) = pixmap_dimensions(svg_size, scale);
        if limit.is_some_and(|limit| crate::image_exceeds_limit(width, height, limit)) {
            return Err(usvg::Error::InvalidSize);
        }
        let mut pixmap = Pixmap::new(width, height).ok_or(usvg::Error::InvalidSize)?;

        let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);

        resvg::render(&tree, transform, &mut pixmap.as_mut());

        Ok(pixmap)
    }

    pub(crate) fn render_image(
        &self,
        bytes: &[u8],
        base_uri: Option<&Path>,
        css: Option<&str>,
        limit: Option<(u64, u64)>,
    ) -> Result<RenderImage, usvg::Error> {
        let pixmap = self.render_pixmap_with_size_limit(
            bytes,
            SvgSize::ScaleFactor(SMOOTH_SVG_SCALE_FACTOR),
            base_uri,
            css,
            limit,
        )?;
        let mut buffer =
            ImageBuffer::from_raw(pixmap.width(), pixmap.height(), pixmap.take()).unwrap();
        for pixel in buffer.chunks_exact_mut(4) {
            crate::swap_rgba_pa_to_bgra(pixel);
        }
        let mut image = RenderImage::new(SmallVec::from_elem(Frame::new(buffer), 1));
        image.scale_factor = SMOOTH_SVG_SCALE_FACTOR;
        Ok(image)
    }

    pub(crate) fn pixmap_dimensions_with_svg_options(
        &self,
        bytes: &[u8],
        base_uri: Option<&Path>,
        css: Option<&str>,
    ) -> Result<(u32, u32), usvg::Error> {
        let resources_dir = base_uri.and_then(Path::parent).map(Path::to_path_buf);
        let options = Self::options(resources_dir, css.map(str::to_owned));
        let tree = usvg::Tree::from_data(bytes, &options)?;
        Ok(pixmap_dimensions(tree.size(), SMOOTH_SVG_SCALE_FACTOR))
    }
}


fn pixmap_dimensions(size: usvg::Size, scale: f32) -> (u32, u32) {
    ((size.width() * scale) as u32, (size.height() * scale) as u32)
}
