//! Clipboard images: pasted into a session as a PNG file where its agent can read it.

use super::*;

pub(in crate::app) fn paste_image(
    session: SessionKey,
    img: arboard::ImageData<'static>,
) -> Task<Msg> {
    let node = session.node.clone();
    perform(
        move || save_png(&node, &img).map_err(|e| format!("{e:#}")),
        move |r| Msg::Term(TermMsg::PastePath(session, r)),
    )
}

pub(in crate::app) fn save_png(node: &NodeId, img: &arboard::ImageData) -> anyhow::Result<String> {
    let mut data = Vec::new();
    let mut enc = png::Encoder::new(&mut data, img.width as u32, img.height as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&img.bytes)?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let file = format!("paste-{millis}.png");
    if node.is_local() {
        let dir = std::env::temp_dir().join("protoagent-paste");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(file);
        std::fs::write(&path, data)?;
        return Ok(path.display().to_string());
    }
    let tunnel = crate::daemon::tunnel(node)
        .ok_or_else(|| anyhow::anyhow!("node {node} is not connected"))?;
    protoagent_core::client::nodes::upload(tunnel.host(), &file, &data)
}

/// Encode an RGBA clipboard image as PNG + base64 for an Anthropic multimodal message block.
pub(in crate::app) fn encode_clipboard_png(
    img: &arboard::ImageData,
) -> anyhow::Result<crate::workspace::AttachedImage> {
    let mut data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut data, img.width as u32, img.height as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&img.bytes)?;
    }
    let size_kb = data.len().div_ceil(1024);
    Ok(crate::workspace::AttachedImage {
        label: format!("{}×{} PNG", img.width, img.height),
        media_type: "image/png".to_string(),
        base64: base64_encode(&data),
        size_kb,
    })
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
