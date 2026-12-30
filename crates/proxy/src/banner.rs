//! The user's own picture for the head of the pawcord page. Phoenix loads it by a link to Discord's CDN, as all its
//! pictures, but we answer that ourselves: Discord never sees the link.

use std::fs::Metadata;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use bytes::Bytes;
use http::{HeaderValue, Response, StatusCode, header};
use pawcord_plugin_api::empty_response;

/// All below it on the CDN is ours, and never goes to Discord.
const FOLDER: &str = "/pawcord/";
const HOST: &str = "https://cdn.discordapp.com";
const MOST_BYTES: u64 = 16 << 20;

#[derive(Debug, thiserror::Error)]
enum BannerError {
    #[error("{0}")]
    File(#[from] std::io::Error),
    #[error("it is larger than 16 MB")]
    TooLarge,
    #[error("it is no PNG, JPEG, GIF or WebP")]
    Kind,
}

struct Picture {
    /// Its name in the link, made from what is in it, since Phoenix keeps what it has loaded once.
    name: String,
    kind: &'static str,
    bytes: Bytes,
}

/// By which a change of the file is noticed. `None` if it isn't there.
type Stamp = Option<(SystemTime, u64)>;

#[derive(Default)]
struct State {
    file: Option<PathBuf>,
    /// Of the file that was read last, if any was.
    seen: Option<Stamp>,
    picture: Option<Picture>,
}

#[derive(Clone, Default)]
pub struct Banner(Arc<Mutex<State>>);

impl Banner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set(&self, file: Option<PathBuf>) {
        let mut state = self.state();
        if state.file != file {
            *state = State {
                file,
                ..State::default()
            };
        }
    }

    /// Where Phoenix finds the picture. Reads the file if it has changed. `None` without a usable one.
    pub fn link(&self) -> Option<String> {
        let mut state = self.state();
        let file = state.file.clone()?;
        let stamp = |file: Metadata| Some((file.modified().ok()?, file.len()));
        let now = std::fs::metadata(&file).ok().and_then(stamp);
        if state.seen != Some(now) {
            state.seen = Some(now);
            state.picture = read(&file)
                .inspect_err(|error| {
                    tracing::warn!("no banner from {}: {error}", file.display());
                })
                .ok();
        }
        let name = &state.picture.as_ref()?.name;
        Some(format!("{HOST}{FOLDER}{name}"))
    }

    /// `None` for what is Discord's to answer.
    pub fn answer(&self, path: &str) -> Option<Response<Bytes>> {
        let asked = path.strip_prefix(FOLDER)?;
        // Phoenix may ask for another format by another ending. It looks at the content to tell them apart.
        let stem = |name: &str| name.split('.').next().map(str::to_owned);
        let state = self.state();
        let picture = state.picture.as_ref();
        let Some(picture) = picture.filter(|picture| stem(&picture.name) == stem(asked)) else {
            return Some(empty_response(StatusCode::NOT_FOUND));
        };
        let mut response = Response::new(picture.bytes.clone());
        let kind = HeaderValue::from_static(picture.kind);
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
        Some(response)
    }
}

fn read(file: &Path) -> Result<Picture, BannerError> {
    if std::fs::metadata(file)?.len() > MOST_BYTES {
        return Err(BannerError::TooLarge);
    }
    let bytes = std::fs::read(file)?;
    let (kind, ending) = kind(&bytes).ok_or(BannerError::Kind)?;
    let mut hash = DefaultHasher::new();
    bytes.hash(&mut hash);
    Ok(Picture {
        name: format!("{:016x}.{ending}", hash.finish()),
        kind,
        bytes: bytes.into(),
    })
}

fn kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(("image/jpeg", "jpg"))
    } else if bytes.starts_with(b"GIF8") {
        Some(("image/gif", "gif"))
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(("image/webp", "webp"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n and more";

    fn path_of(link: &str) -> &str {
        link.strip_prefix(HOST).unwrap()
    }

    #[test]
    fn a_picture_is_served_until_it_is_gone() {
        let file = std::env::temp_dir().join(format!("pawcord-banner-{}", std::process::id()));
        std::fs::write(&file, PNG).unwrap();
        let banner = Banner::default();
        assert_eq!(banner.link(), None);
        banner.set(Some(file.clone()));
        let first = banner.link().unwrap();
        assert!(first.ends_with(".png"));
        assert_eq!(banner.link().as_ref(), Some(&first));
        let answer = banner.answer(path_of(&first)).unwrap();
        assert_eq!(answer.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(answer.body(), PNG);
        let other = path_of(&first).replace(".png", ".webp");
        assert_eq!(banner.answer(&other).unwrap().body(), PNG);

        // Another picture has another link, or Phoenix would show the old one.
        std::fs::write(&file, b"GIF89a, a longer one than before").unwrap();
        let second = banner.link().unwrap();
        assert!(second != first && second.ends_with(".gif"));
        let old = banner.answer(path_of(&first)).unwrap();
        assert_eq!(old.status(), StatusCode::NOT_FOUND);

        std::fs::write(&file, "text").unwrap();
        assert_eq!(banner.link(), None);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(banner.link(), None);
        std::fs::write(&file, PNG).unwrap();
        assert_eq!(banner.link(), Some(first));
        banner.set(None);
        assert_eq!(banner.link(), None);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn only_our_folder_is_answered() {
        let banner = Banner::default();
        assert!(banner.answer("/icons/1/a.png").is_none());
        let nothing = banner.answer("/pawcord/a.png").unwrap();
        assert_eq!(nothing.status(), StatusCode::NOT_FOUND);
    }
}
