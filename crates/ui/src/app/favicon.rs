//! Site icons of the link artifacts in the projects opened in this window: fetched off the UI
//! thread (`core::favicon`), decoded once, kept by host for the session.

use crate::*;
use iced::widget::image::Handle;

/// Hosts asked per tick: a session with many new links does not open them all at once.
const PER_TICK: usize = 4;

/// The host of an `http(s)` URL, without `www.`.
pub fn host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    (!host.is_empty()).then_some(host)
}

/// A decoded site icon; `dark`: a dark shape on transparency (GitHub's octocat), which needs
/// a light tile to be seen on the dark UI.
#[derive(Debug, Clone)]
pub struct Icon {
    pub handle: Handle,
    pub dark: bool,
}

/// Mean luminance (0–255) of the opaque pixels below this, with enough transparency around
/// them, reads as a dark silhouette.
const DARK_LUMA: u32 = 60;

/// Decodes an icon (ICO picks its largest image, PNG, …) to RGBA; None if it is not one.
pub fn decode(bytes: &[u8]) -> Option<Icon> {
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    let (mut n, mut luma) = (0u32, 0u32);
    for p in img.pixels() {
        if p[3] > 128 {
            n += 1;
            luma += (299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32) / 1000;
        }
    }
    // a tracking pixel or a blank placeholder is no icon: the tile shows the initial
    if w < 8 || h < 8 || n < w * h / 20 {
        return None;
    }
    let see_through = n < w * h * 7 / 10;
    let dark = see_through && luma / n < DARK_LUMA;
    Some(Icon {
        handle: Handle::from_rgba(w, h, img.into_raw()),
        dark,
    })
}

/// Decodes a user avatar image to RGBA and applies an anti-aliased circular alpha mask.
pub fn decode_avatar(bytes: &[u8]) -> Option<Handle> {
    let mut img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    if w < 8 || h < 8 {
        return None;
    }
    let cx = w as f32 / 2.0;
    let cy = h as f32 / 2.0;
    let r = (w.min(h) as f32) / 2.0;
    for (x, y, p) in img.enumerate_pixels_mut() {
        let dx = x as f32 + 0.5 - cx;
        let dy = y as f32 + 0.5 - cy;
        let dist = (dx * dx + dy * dy).sqrt();
        let cov = (r - dist + 0.5).clamp(0.0, 1.0);
        p[3] = ((p[3] as f32) * cov).round() as u8;
    }
    Some(Handle::from_rgba(w, h, img.into_raw()))
}

/// Maximum number of host favicon entries kept in memory.
const FAVICONS_MAX: usize = 256;
/// Maximum number of GitHub avatar entries kept in memory.
const AVATARS_MAX: usize = 256;

impl App {
    fn insert_favicon(&mut self, host: String, icon: Option<Icon>) {
        self.favicons_lru.retain(|h| h != &host);
        self.favicons_lru.push_back(host.clone());
        self.favicons.insert(host, icon);
        while self.favicons.len() > FAVICONS_MAX {
            let Some(old) = self.favicons_lru.pop_front() else {
                break;
            };
            self.favicons.remove(&old);
        }
    }

    /// Starts fetching the icons of hosts not asked yet; a host in flight is marked None until
    /// its answer.
    pub(crate) fn favicon_poll(&mut self) -> Task<Msg> {
        let mut hosts: Vec<String> = Vec::new();
        for x in self.states.values().flat_map(|p| &p.artifacts) {
            if x.kind != "link" {
                continue;
            }
            let Some(h) = host(&x.url) else { continue };
            if !self.favicons.contains_key(h) && !hosts.iter().any(|o| o == h) {
                hosts.push(h.to_string());
            }
            if hosts.len() == PER_TICK {
                break;
            }
        }
        let home = protoagent_core::paths::home();
        Task::batch(hosts.into_iter().map(|h| {
            self.insert_favicon(h.clone(), None);
            let home = home.clone();
            perform(
                move || {
                    let icon = protoagent_core::favicon::get(&home, &h);
                    (icon.as_deref().and_then(decode), h)
                },
                |(icon, h)| Msg::Favicon(h, icon),
            )
        }))
    }

    pub(crate) fn handle_favicon(&mut self, host: String, icon: Option<Icon>) -> Task<Msg> {
        self.insert_favicon(host, icon);
        Task::none()
    }

    fn insert_avatar(&mut self, login: String, handle: Option<Handle>) {
        self.avatars_lru.retain(|l| l != &login);
        self.avatars_lru.push_back(login.clone());
        self.avatars.insert(login, handle);
        while self.avatars.len() > AVATARS_MAX {
            let Some(old) = self.avatars_lru.pop_front() else {
                break;
            };
            self.avatars.remove(&old);
        }
    }

    /// Starts fetching GitHub avatars for logins seen in open PR viewers.
    pub(crate) fn avatar_poll(&mut self) -> Task<Msg> {
        let mut logins: Vec<String> = Vec::new();
        for st in self.pr_viewer.open.values() {
            let Some(ov) = &st.overview else { continue };
            let mut try_push = |raw: &str| {
                if logins.len() >= PER_TICK {
                    return;
                }
                let Some(key) = protoagent_core::favicon::avatar_key(raw) else {
                    return;
                };
                if !self.avatars.contains_key(&key) && !logins.iter().any(|o| o == &key) {
                    logins.push(key);
                }
            };
            try_push(&ov.author);
            for rv in &ov.reviews {
                try_push(&rv.author);
            }
            for req in &ov.requested_reviewers {
                try_push(req);
            }
            for c in &ov.comments {
                try_push(&c.author);
            }
            for th in &ov.threads {
                for c in &th.comments {
                    try_push(&c.author);
                }
            }
            if logins.len() >= PER_TICK {
                break;
            }
        }
        let home = protoagent_core::paths::home();
        Task::batch(logins.into_iter().map(|login| {
            self.insert_avatar(login.clone(), None);
            let home = home.clone();
            perform(
                move || {
                    let bytes = protoagent_core::favicon::github_avatar(&home, &login);
                    (bytes.as_deref().and_then(decode_avatar), login)
                },
                |(handle, login)| Msg::Avatar(login, handle),
            )
        }))
    }

    pub(crate) fn handle_avatar(&mut self, login: String, handle: Option<Handle>) -> Task<Msg> {
        self.insert_avatar(login, handle);
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(f: impl Fn(u32, u32) -> image::Rgba<u8>) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_fn(16, 16, f)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("PNG encodes");
        out.into_inner()
    }

    #[test]
    fn decode_tells_dark_silhouettes_from_tiles_and_bright_icons() {
        let shape = |rgb: [u8; 3]| {
            png(move |x, _| match x < 8 {
                true => image::Rgba([rgb[0], rgb[1], rgb[2], 255]),
                false => image::Rgba([0, 0, 0, 0]),
            })
        };
        let dark = |b: &[u8]| decode(b).map(|i| i.dark);
        assert_eq!(dark(&shape([20, 20, 20])), Some(true), "octocat");
        assert_eq!(dark(&shape([240, 200, 0])), Some(false), "bright shape");
        // a dark square tile fills the box: it is seen on its own border
        assert_eq!(
            dark(&png(|_, _| image::Rgba([10, 10, 10, 255]))),
            Some(false)
        );
        assert!(decode(b"<html>").is_none());
        assert!(
            decode(&png(|_, _| image::Rgba([0, 0, 0, 0]))).is_none(),
            "blank"
        );
    }

    #[test]
    fn host_drops_scheme_www_and_path() {
        assert_eq!(host("https://www.medium.com/@a/b?x"), Some("medium.com"));
        assert_eq!(host("http://upd.dev"), Some("upd.dev"));
        assert_eq!(host("file:///x"), None);
    }

    #[test]
    fn decode_avatar_applies_circular_alpha_mask() {
        let raw = png(|_, _| image::Rgba([200, 120, 80, 255]));
        let Some(Handle::Rgba {
            width,
            height,
            pixels,
            ..
        }) = decode_avatar(&raw)
        else {
            panic!("expected decoded RGBA avatar");
        };
        assert_eq!((width, height), (16, 16));
        assert_eq!(pixels[3], 0, "top-left corner should be transparent");
        let center = ((8 * width + 8) * 4 + 3) as usize;
        assert_eq!(pixels[center], 255, "center should stay opaque");
    }
}
