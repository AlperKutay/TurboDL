//! The screens' pictures: a grid's covers, a picker's thumbnails, a backup's cover and the large preview. In the
//! Electron app the renderer's `<img>` loaded them; here they are fetched through the platform
//! ([`super::platform::InstagramPlatform::pictures`]) by an `AppCore` command and decoded on the blocking threads,
//! so the UI only uploads pixels.

use async_trait::async_trait;
use image::imageops::FilterType;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{Headers, HttpClient};

/// The most a picture may weigh; Instagram's largest photos are a few MB.
pub const MAX_PICTURE_BYTES: usize = 16 * 1024 * 1024;

/// One picture's bytes, as the CDN serves them.
#[async_trait]
pub trait PictureFetch: Send + Sync {
    /// The bytes at `url`; `Err` with why not (an HTTP error, too large, called off).
    async fn picture(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, String>;
}

/// A picture decoded for the screens: RGBA, unmultiplied, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// Width and height in pixels.
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

/// Decodes `bytes` (JPEG, PNG or WebP), made no larger than `max_side` on either side, its shape kept.
pub fn decode(bytes: &[u8], max_side: u32) -> Result<Picture, String> {
    let mut picture = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let max_side = max_side.max(1);
    if picture.width() > max_side || picture.height() > max_side {
        picture = picture.resize(max_side, max_side, FilterType::Triangle);
    }
    let rgba = picture.to_rgba8();
    Ok(Picture {
        size: [rgba.width() as usize, rgba.height() as usize],
        rgba: rgba.into_raw(),
    })
}

/// A plain picture of one colour, as PNG (the demo's pictures, and tests').
pub fn png_of(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let picture = image::RgbImage::from_pixel(width, height, image::Rgb(rgb));
    let mut out = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("a PNG is written to memory");
    out.into_inner()
}

/// The engine's GET, the body kept as bytes up to [`MAX_PICTURE_BYTES`].
pub struct HttpPictures(pub HttpClient);

#[async_trait]
impl PictureFetch for HttpPictures {
    async fn picture(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, String> {
        let mut response = self
            .0
            .get(url, headers, None, cancel)
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(format!("The picture's server answered HTTP {status}."));
        }
        let mut body = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("The picture was called off.".into()),
                next = response.chunk() => next.map_err(|e| e.to_string())?,
            };
            let Some(chunk) = chunk else { break };
            if body.len() + chunk.len() > MAX_PICTURE_BYTES {
                return Err("The picture is too large.".into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}
