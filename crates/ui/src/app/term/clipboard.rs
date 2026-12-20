//! Clipboard and dropped files/images: copied immediately into inline base64 or an owned file in
//! the session node's private paste directory so the original file can be deleted right away,
//! and reported with filename and byte size.

use super::*;
use anyhow::Context as _;
use std::io::Read as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum bytes read from a pasted or dropped file or image.
pub(in crate::app) const MAX_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;

static PASTE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Result of copying/uploading clipboard or dropped files for a PTY session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedUpload {
    pub paste_text: String,
    pub files: Vec<(String, u64)>,
}

/// Format metadata for a recognized image file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct ImageFileSpec {
    pub inline_media_type: Option<&'static str>,
    pub ext: &'static str,
}

/// Formats a user-facing event/status notice naming the added file(s) and size(s).
pub(in crate::app) fn format_upload_notice(files: &[(String, u64)]) -> String {
    match files {
        [] => "Added 0 files".to_string(),
        [(label, bytes)] => format!(
            "Added {label} ({})",
            protoagent_core::feed::format_byte_size(*bytes)
        ),
        many => {
            let total: u64 = many.iter().map(|(_, b)| *b).sum();
            let labels: Vec<&str> = many.iter().map(|(l, _)| l.as_str()).collect();
            format!(
                "Added {} files ({}): {}",
                many.len(),
                protoagent_core::feed::format_byte_size(total),
                labels.join(", ")
            )
        }
    }
}

/// Classifies a file path by extension for image attachment/copy handling.
pub(in crate::app) fn image_file_spec(path: &std::path::Path) -> Option<ImageFileSpec> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let (inline_media_type, norm_ext) = match ext.as_str() {
        "png" => (Some("image/png"), "png"),
        "jpg" | "jpeg" => (Some("image/jpeg"), "jpg"),
        "gif" => (Some("image/gif"), "gif"),
        "webp" => (Some("image/webp"), "webp"),
        "bmp" => (None, "bmp"),
        "tif" | "tiff" => (None, "tiff"),
        "heic" => (None, "heic"),
        "heif" => (None, "heif"),
        "svg" => (None, "svg"),
        _ => return None,
    };
    Some(ImageFileSpec {
        inline_media_type,
        ext: norm_ext,
    })
}

/// Returns clipboard file paths whenever the clipboard holds one or more copied files.
pub(in crate::app) fn files_from_clipboard(
    cb: &mut arboard::Clipboard,
) -> Option<Vec<std::path::PathBuf>> {
    let paths = cb.get().file_list().ok()?;
    (!paths.is_empty()).then_some(paths)
}

/// Reads a regular file into memory with a hard size bound (`MAX_UPLOAD_BYTES`).
pub(in crate::app) fn read_file_bytes(
    path: &std::path::Path,
    allow_empty: bool,
) -> anyhow::Result<Vec<u8>> {
    let file =
        std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let meta = file
        .metadata()
        .with_context(|| format!("cannot stat {}", path.display()))?;
    if !meta.is_file() {
        anyhow::bail!("not a regular file: {}", path.display());
    }
    if meta.len() > MAX_UPLOAD_BYTES {
        anyhow::bail!(
            "file exceeds {} MiB limit: {}",
            MAX_UPLOAD_BYTES / (1024 * 1024),
            path.display()
        );
    }
    let mut data = Vec::with_capacity(meta.len().min(MAX_UPLOAD_BYTES) as usize);
    file.take(MAX_UPLOAD_BYTES + 1)
        .read_to_end(&mut data)
        .with_context(|| format!("cannot read {}", path.display()))?;
    if !allow_empty && data.is_empty() {
        anyhow::bail!("file is empty: {}", path.display());
    }
    if data.len() as u64 > MAX_UPLOAD_BYTES {
        anyhow::bail!(
            "file exceeds {} MiB limit: {}",
            MAX_UPLOAD_BYTES / (1024 * 1024),
            path.display()
        );
    }
    Ok(data)
}

/// Encodes an RGBA clipboard image as PNG bytes.
pub(in crate::app) fn encode_rgba_to_png(img: &arboard::ImageData) -> anyhow::Result<Vec<u8>> {
    let width = u32::try_from(img.width).context("image width overflow")?;
    let height = u32::try_from(img.height).context("image height overflow")?;
    let mut data = Vec::new();
    let mut enc = png::Encoder::new(&mut data, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&img.bytes)?;
    Ok(data)
}

/// Builds a unique ASCII-safe filename (`[A-Za-z0-9._-]`) for `nodes::upload`, splitting any
/// extension before sanitizing so non-ASCII names like `"скриншот.png"` always keep `.png`.
pub(in crate::app) fn build_upload_filename(
    millis: u128,
    seq: u64,
    hint_name: Option<&str>,
    fallback_ext: &str,
) -> String {
    let Some(hint) = hint_name.filter(|s| !s.is_empty()) else {
        return format!("paste-{millis}-{seq}.{fallback_ext}");
    };
    let (raw_stem, raw_ext) = match hint.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (hint, None),
    };
    let mut mapped_stem = String::with_capacity(raw_stem.len());
    let mut last_dash = false;
    for ch in raw_stem.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            mapped_stem.push(ch);
            last_dash = false;
        } else if !last_dash {
            mapped_stem.push('-');
            last_dash = true;
        }
    }
    let stem_trimmed = mapped_stem.trim_matches(['.', '-']);
    let stem_capped = stem_trimmed.get(..36).unwrap_or(stem_trimmed);
    let safe_stem = stem_capped.trim_end_matches(['.', '-']);

    let safe_ext = raw_ext
        .map(|ext| {
            ext.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .take(10)
                .collect::<String>()
        })
        .filter(|e| !e.is_empty());

    match (safe_stem.is_empty(), safe_ext) {
        (false, Some(ext)) => format!("paste-{millis}-{seq}-{safe_stem}.{ext}"),
        (true, Some(ext)) => format!("paste-{millis}-{seq}.{ext}"),
        (false, None) => format!("paste-{millis}-{seq}-{safe_stem}"),
        (true, None) => format!("paste-{millis}-{seq}.{fallback_ext}"),
    }
}

/// Saves `data` as a uniquely named file in the session node's private paste directory and
/// returns its path on that node.
pub(in crate::app) fn save_bytes(
    node: &NodeId,
    hint_name: Option<&str>,
    fallback_ext: &str,
    data: &[u8],
) -> anyhow::Result<String> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = PASTE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file = build_upload_filename(millis, seq, hint_name, fallback_ext);
    if node.is_local() {
        let dir = std::env::temp_dir().join("protoagent-paste");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(file);
        std::fs::write(&path, data)?;
        return Ok(path.display().to_string());
    }
    let tunnel = crate::daemon::tunnel(node)
        .ok_or_else(|| anyhow::anyhow!("node {node} is not connected"))?;
    protoagent_core::client::nodes::upload(tunnel.host(), &file, data)
}

/// Formats a compact chip label for an attached file, keeping the extension readable.
pub(in crate::app) fn file_attachment_label(path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string());
    if name.chars().count() <= 32 {
        return name;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if !ext.is_empty() && ext.chars().count() <= 10 {
            let ext_len = ext.chars().count();
            let prefix_budget = 30usize.saturating_sub(ext_len);
            let raw_prefix: String = name.chars().take(prefix_budget).collect();
            let prefix = raw_prefix.trim_end_matches([' ', '.']);
            return format!("{prefix}….{ext}");
        }
    }
    let prefix: String = name.chars().take(31).collect();
    format!("{prefix}…")
}

/// Builds a feed attachment from RGBA clipboard image data: inline base64 when supported,
/// otherwise saved/uploaded to the session node's private paste directory.
pub(in crate::app) fn build_clipboard_attachment(
    node: &NodeId,
    img: &arboard::ImageData,
    inline_images: bool,
) -> anyhow::Result<crate::workspace::AttachedFile> {
    let data = encode_rgba_to_png(img)?;
    let size_bytes = data.len() as u64;
    let payload = if inline_images {
        crate::workspace::AttachmentPayload::Inline {
            media_type: "image/png".to_string(),
            base64: base64_encode(&data),
        }
    } else {
        crate::workspace::AttachmentPayload::NodePath(save_bytes(node, None, "png", &data)?)
    };
    Ok(crate::workspace::AttachedFile {
        label: format!("{}×{} PNG", img.width, img.height),
        payload,
        size_bytes,
        is_image: true,
    })
}

/// Builds a feed attachment from any local file path (image or non-image), reading bytes into
/// memory first so the source file can be deleted immediately even while uploading remotely.
pub(in crate::app) fn build_file_attachment(
    node: &NodeId,
    path: &std::path::Path,
    inline_images: bool,
) -> anyhow::Result<crate::workspace::AttachedFile> {
    let spec = image_file_spec(path);
    let data = read_file_bytes(path, spec.is_none())?;
    let size_bytes = data.len() as u64;
    let raw_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty());
    let label = file_attachment_label(path);
    let (payload, is_image) = if let Some(spec) = spec {
        let payload = if inline_images {
            if let Some(media_type) = spec.inline_media_type {
                crate::workspace::AttachmentPayload::Inline {
                    media_type: media_type.to_string(),
                    base64: base64_encode(&data),
                }
            } else {
                crate::workspace::AttachmentPayload::NodePath(save_bytes(
                    node,
                    raw_name.as_deref(),
                    spec.ext,
                    &data,
                )?)
            }
        } else {
            crate::workspace::AttachmentPayload::NodePath(save_bytes(
                node,
                raw_name.as_deref(),
                spec.ext,
                &data,
            )?)
        };
        (payload, true)
    } else {
        let saved = save_bytes(node, raw_name.as_deref(), "bin", &data)?;
        (crate::workspace::AttachmentPayload::NodePath(saved), false)
    };
    Ok(crate::workspace::AttachedFile {
        label,
        payload,
        size_bytes,
        is_image,
    })
}

pub(in crate::app) fn attach_clipboard_image(
    session: SessionKey,
    upload_id: u64,
    img: arboard::ImageData<'static>,
    inline_images: bool,
) -> Task<Msg> {
    let node = session.node.clone();
    perform(
        move || {
            build_clipboard_attachment(&node, &img, inline_images).map_err(|e| format!("{e:#}"))
        },
        move |result| {
            Msg::Term(TermMsg::FeedAttachmentReady {
                session,
                upload_id,
                result,
            })
        },
    )
}

pub(in crate::app) fn attach_file(
    session: SessionKey,
    upload_id: u64,
    path: std::path::PathBuf,
    inline_images: bool,
) -> Task<Msg> {
    let node = session.node.clone();
    perform(
        move || build_file_attachment(&node, &path, inline_images).map_err(|e| format!("{e:#}")),
        move |result| {
            Msg::Term(TermMsg::FeedAttachmentReady {
                session,
                upload_id,
                result,
            })
        },
    )
}

pub(in crate::app) fn paste_image(
    session: SessionKey,
    img: arboard::ImageData<'static>,
) -> Task<Msg> {
    let node = session.node.clone();
    perform(
        move || {
            let data = encode_rgba_to_png(&img)?;
            let size = data.len() as u64;
            let dest = save_bytes(&node, None, "png", &data)?;
            let label = format!("{}×{} PNG", img.width, img.height);
            Ok::<PastedUpload, anyhow::Error>(PastedUpload {
                paste_text: dest,
                files: vec![(label, size)],
            })
        },
        move |r| Msg::Term(TermMsg::PastePath(session, r.map_err(|e| format!("{e:#}")))),
    )
}

/// Copies one or more local files into the session node's private paste directory and returns
/// their quoted node paths plus `(label, size_bytes)` metadata. Reads every file into memory
/// before uploading any of them so source files can be deleted right away.
pub(in crate::app) fn paste_files(
    session: SessionKey,
    paths: Vec<std::path::PathBuf>,
    trailing_space: bool,
) -> Task<Msg> {
    let node = session.node.clone();
    perform(
        move || {
            let mut buffered = Vec::with_capacity(paths.len());
            for path in &paths {
                let spec = image_file_spec(path);
                let data = read_file_bytes(path, spec.is_none())?;
                let raw_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty());
                let label = file_attachment_label(path);
                let fallback_ext = spec.map_or("bin", |s| s.ext);
                buffered.push((raw_name, label, fallback_ext, data));
            }
            let mut saved = Vec::with_capacity(buffered.len());
            let mut files = Vec::with_capacity(buffered.len());
            for (raw_name, label, fallback_ext, data) in buffered {
                let size = data.len() as u64;
                let dest = save_bytes(&node, raw_name.as_deref(), fallback_ext, &data)?;
                saved.push(quote_path(&dest));
                files.push((label, size));
            }
            let mut paste_text = saved.join(" ");
            if trailing_space && !paste_text.is_empty() {
                paste_text.push(' ');
            }
            Ok::<PastedUpload, anyhow::Error>(PastedUpload { paste_text, files })
        },
        move |r| Msg::Term(TermMsg::PastePath(session, r.map_err(|e| format!("{e:#}")))),
    )
}

/// Standard RFC 4648 base64 encoding without adding an extra crate dependency.
pub(in crate::app) fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}
