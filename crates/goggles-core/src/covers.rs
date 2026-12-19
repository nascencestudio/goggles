//! On-disk cache of cover art. The webview never talks to the network: it
//! asks for `cover://localhost/<game id>` and we serve bytes from here.

use std::path::PathBuf;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::error::{Error, Result};
use crate::{fsutil, http};

pub struct CoverCache {
    dir: PathBuf,
    http: reqwest::Client,
    limit: Arc<Semaphore>,
}

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

impl CoverCache {
    pub fn new(dir: PathBuf, http: reqwest::Client) -> Self {
        CoverCache {
            dir,
            http,
            limit: Arc::new(Semaphore::new(8)),
        }
    }

    /// `image` is the library's image base ("//images-N.gog-statics.com/<hash>").
    pub async fn get(&self, image: &str) -> Result<Vec<u8>> {
        let url = http::parse_https(&format!("{image}_392.jpg"))?;
        if !http::is_gog_image_host(&url) {
            return Err(Error::UntrustedUrl);
        }
        let key = hex::encode(Sha256::digest(url.as_str().as_bytes()));
        let path = self.dir.join(format!("{key}.jpg"));
        if let Ok(bytes) = tokio::fs::read(&path).await {
            return Ok(bytes);
        }
        let _permit = self.limit.acquire().await.map_err(|_| Error::Cancelled)?;
        let resp = self.http.get(url).send().await?;
        if !resp.status().is_success() {
            return Err(Error::Status(resp.status().as_u16()));
        }
        let bytes = resp.bytes().await?;
        if bytes.len() > MAX_IMAGE_BYTES || !looks_like_image(&bytes) {
            return Err(Error::Api("cover is not an image".into()));
        }
        let to_write = bytes.to_vec();
        let p = path.clone();
        tokio::task::spawn_blocking(move || fsutil::write_atomic(&p, &to_write)).await??;
        Ok(bytes.to_vec())
    }
}

fn looks_like_image(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0xD8, 0xFF])
        || b.starts_with(b"\x89PNG")
        || (b.len() > 12 && &b[8..12] == b"WEBP")
}
