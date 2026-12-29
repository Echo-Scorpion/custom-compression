//! Static, oriented RGBA8 images. Keep the source for metadata and native fidelity.
use crate::{Error, FormatLimits, Result};
use custom_compression::{
    Identity,
    library::{Authorize, Fidelity, Library, Piece, Pin, Prepared, Store, ViewKind, ViewSpec},
};
use image::{
    ColorType, DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, RgbaImage,
    codecs::{
        jpeg::JpegDecoder,
        png::{PngDecoder, PngEncoder},
        webp::WebPDecoder,
    },
};
use std::io::{self, Cursor, Write};

const PRODUCER: &[u8] = b"oriented-rgba8-image-0.25.10-v1";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    fn check(self, (w, h): (u32, u32)) -> Result<()> {
        if self.width == 0
            || self.height == 0
            || self.x >= w
            || self.y >= h
            || self.width > w - self.x
            || self.height > h - self.y
        {
            return Err(Error::Invalid("image rectangle"));
        }
        Ok(())
    }
    fn key(self) -> [u8; 16] {
        let mut buf = [0; 16];
        for (slot, v) in buf
            .chunks_exact_mut(4)
            .zip([self.x, self.y, self.width, self.height])
        {
            slot.copy_from_slice(&v.to_le_bytes());
        }
        buf
    }
}

pub struct Raster {
    source: Identity,
    pixels: RgbaImage,
    limits: FormatLimits,
}

pub struct ImageView {
    source: Identity,
    spec: ViewSpec,
    size: (u32, u32),
    png: Vec<u8>,
}

impl ImageView {
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
    pub fn spec(&self) -> ViewSpec {
        self.spec
    }
    pub fn png(&self) -> &[u8] {
        &self.png
    }
    /// Store an independently approved, self-contained result. No original metadata is copied.
    pub fn prepare<S: Store>(
        &self,
        library: &mut Library<S>,
        pin: Pin,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        if pin.original != self.source {
            return Err(Error::Integrity);
        }
        library.prepare_view(
            pin,
            self.spec,
            Identity::of(&self.png),
            &[Piece::Literal(&self.png)],
            authorize,
        )
    }
}

struct Sink {
    bytes: Vec<u8>,
    cap: usize,
}
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.cap - self.bytes.len() {
            return Err(io::Error::other("output budget"));
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn png(p: &RgbaImage, limits: FormatLimits) -> Result<Vec<u8>> {
    let mut sink = Sink {
        bytes: Vec::new(),
        cap: limits.max_output_bytes,
    };
    PngEncoder::new(&mut sink)
        .write_image(p, p.width(), p.height(), ColorType::Rgba8.into())
        .map_err(|_| Error::Codec("PNG encoding or output limit"))?;
    Ok(sink.bytes)
}

fn invalid(_: image::ImageError) -> Error {
    Error::Invalid("image decoding")
}

fn area((w, h): (u32, u32), limits: FormatLimits) -> Result<u64> {
    let n = u64::from(w) * u64::from(h);
    if n == 0
        || w > 65535
        || h > 65535
        || n > limits.max_pixels
        || n > limits.max_decoded_bytes / 8
        || n > isize::MAX as u64 / 4
    {
        return Err(Error::Limit("decoded image area"));
    }
    Ok(n)
}

fn decode_static(
    mut d: impl ImageDecoder,
    limits: FormatLimits,
    caps: image::Limits,
) -> Result<RgbaImage> {
    area(d.dimensions(), limits)?;
    d.set_limits(caps).map_err(invalid)?;
    if !matches!(
        d.color_type(),
        ColorType::L8 | ColorType::La8 | ColorType::Rgb8 | ColorType::Rgba8
    ) || d.icc_profile().map_err(invalid)?.is_some()
    {
        return Err(Error::Invalid("unsupported color depth or profile"));
    }
    let orientation = d.orientation().map_err(invalid)?;
    let mut pixels = DynamicImage::from_decoder(d).map_err(invalid)?;
    pixels.apply_orientation(orientation);
    Ok(pixels.into_rgba8())
}

impl Raster {
    /// The canonical pixel plane is the oriented result from this exact decoder build.
    /// No animation, 16-bit down-conversion or ICC color conversion is attempted.
    pub fn decode(input: &[u8], limits: FormatLimits) -> Result<Self> {
        limits.check_input(input)?;
        let mut caps = image::Limits::default();
        caps.max_alloc = Some(limits.max_decoded_bytes);
        caps.max_image_height = Some(65535);
        caps.max_image_width = Some(65535);
        let reader = Cursor::new(input);
        let pixels = match image::guess_format(input).map_err(invalid)? {
            ImageFormat::Jpeg if input.ends_with(&[0xff, 0xd9]) => {
                decode_static(JpegDecoder::new(reader).map_err(invalid)?, limits, caps)?
            }
            ImageFormat::Png if input.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") => {
                let decoder = PngDecoder::with_limits(reader, caps.clone()).map_err(invalid)?;
                if decoder.is_apng().map_err(invalid)? {
                    return Err(Error::Invalid("animated PNG"));
                }
                decode_static(decoder, limits, caps)?
            }
            ImageFormat::WebP
                if input.len() >= 12
                    && u32::from_le_bytes(input[4..8].try_into().unwrap()) as usize
                        == input.len() - 8 =>
            {
                let frame = webp::preflight(&input[12..], limits)?;
                let decoder = WebPDecoder::new(reader).map_err(invalid)?;
                if frame != decoder.dimensions() {
                    return Err(Error::Invalid("WebP dimensions"));
                }
                if decoder.has_animation() {
                    return Err(Error::Invalid("animated WebP"));
                }
                decode_static(decoder, limits, caps)?
            }
            _ => return Err(Error::Invalid("unsupported image")),
        };
        Ok(Self {
            source: Identity::of(input),
            pixels,
            limits,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        self.pixels.dimensions()
    }
    pub fn source(&self) -> Identity {
        self.source
    }
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        self.pixels.get_pixel_checked(x, y).map(|p| p.0)
    }
    fn view(&self, pixels: &RgbaImage, spec: ViewSpec) -> Result<ImageView> {
        Ok(ImageView {
            source: self.source,
            spec,
            size: pixels.dimensions(),
            png: png(pixels, self.limits)?,
        })
    }
    fn crop(&self, r: Rect, kind: ViewKind) -> Result<ImageView> {
        r.check(self.size())?;
        let p = image::imageops::crop_imm(&self.pixels, r.x, r.y, r.width, r.height).to_image();
        self.view(
            &p,
            ViewSpec::new(kind, Fidelity::ExactPixels, &r.key(), PRODUCER),
        )
    }
    /// Preserves every channel, including RGB under transparent pixels.
    pub fn region(&self, r: Rect) -> Result<ImageView> {
        self.crop(r, ViewKind::REGION)
    }

    /// Downscale without upscaling. Average samples in premultiplied alpha space.
    /// This is a navigation preview, with no colorimetric guarantee.
    pub fn thumbnail(&self, max_w: u32, max_h: u32) -> Result<ImageView> {
        if max_w == 0 || max_h == 0 {
            return Err(Error::Invalid("thumbnail size"));
        }
        let (w, h) = self.size();
        let scale = |a, b, c| {
            ((u64::from(a) * u64::from(b) + u64::from(c) / 2) / u64::from(c)).max(1) as u32
        };
        let (x, y) = if w <= max_w && h <= max_h {
            (w, h)
        } else if u64::from(w) * u64::from(max_h) > u64::from(h) * u64::from(max_w) {
            (max_w, scale(h, max_w, w))
        } else {
            (scale(w, max_h, h), max_h)
        };
        let resized = RgbaImage::from_fn(x, y, |i, j| {
            let mut sum = [0u64; 4];
            let mut count = 0;
            for v in j * h / y..(j + 1) * h / y {
                for u in i * w / x..(i + 1) * w / x {
                    let p = self.pixels.get_pixel(u, v);
                    let a = u64::from(p[3]);
                    for k in 0..3 {
                        sum[k] += u64::from(p[k]) * a;
                    }
                    sum[3] += a;
                    count += 1;
                }
            }
            let a = sum[3];
            let alpha = ((a + count / 2) / count) as u8;
            let component = |k: usize| {
                if alpha == 0 {
                    0
                } else {
                    ((sum[k] + a / 2) / a) as u8
                }
            };
            image::Rgba([component(0), component(1), component(2), alpha])
        });
        self.view(
            &resized,
            ViewSpec::new(
                ViewKind::THUMBNAIL,
                Fidelity::Preview,
                &Rect::new(0, 0, max_w, max_h).key(),
                PRODUCER,
            )
            .with_quality(x.max(y)),
        )
    }
}

impl Raster {
    /// A display-only result with a fixed opaque background and no invisible color samples.
    /// Compositing is in stored sample space. The host still approves the visible content.
    pub fn visible_region(&self, r: Rect, background: [u8; 3]) -> Result<ImageView> {
        r.check(self.size())?;
        let pixels = RgbaImage::from_fn(r.width, r.height, |x, y| {
            let p = self.pixels.get_pixel(r.x + x, r.y + y);
            let alpha = u32::from(p[3]);
            let over = |c: usize| {
                ((alpha * u32::from(p[c]) + (255 - alpha) * u32::from(background[c]) + 127) / 255)
                    as u8
            };
            image::Rgba([over(0), over(1), over(2), 255])
        });
        let mut request = r.key().to_vec();
        request.extend_from_slice(&background);
        self.view(
            &pixels,
            ViewSpec::new(ViewKind::REGION, Fidelity::Preview, &request, PRODUCER),
        )
    }
}

mod tiles;
mod webp;
pub use tiles::{TileBuild, TileGrid, TileRead};

#[cfg(feature = "jpeg-recovery")]
mod jpeg;
#[cfg(feature = "jpeg-recovery")]
pub use jpeg::{ExactJpeg, JPEG};
