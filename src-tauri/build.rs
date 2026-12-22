use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn main() {
    generate_default_icons();
    tauri_build::build();
}

fn generate_default_icons() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()));
    let icons_dir = manifest_dir.join("icons");
    if fs::create_dir_all(&icons_dir).is_err() {
        return;
    }
    write_png_if_missing(&icons_dir.join("32x32.png"), 32);
    write_png_if_missing(&icons_dir.join("128x128.png"), 128);
    write_png_if_missing(&icons_dir.join("256x256.png"), 256);
    write_png_if_missing(&icons_dir.join("icon.png"), 512);
    write_ico_if_missing(&icons_dir.join("icon.ico"));
    write_icns_if_missing(&icons_dir.join("icon.icns"));
}

fn write_png_if_missing(path: &Path, size: u32) {
    if path.exists() {
        return;
    }
    let png = encode_png(size, size, &render_icon_rgba(size));
    let _ = fs::write(path, png);
}

fn write_ico_if_missing(path: &Path) {
    if path.exists() {
        return;
    }
    let png32 = encode_png(32, 32, &render_icon_rgba(32));
    let png256 = encode_png(256, 256, &render_icon_rgba(256));
    let ico = encode_ico(&[
        IcoImage {
            width: 32,
            height: 32,
            png: png32,
        },
        IcoImage {
            width: 0,
            height: 0,
            png: png256,
        },
    ]);
    let _ = fs::write(path, ico);
}

fn write_icns_if_missing(path: &Path) {
    if path.exists() {
        return;
    }
    let entries = [
        (*b"icp4", encode_png(16, 16, &render_icon_rgba(16))),
        (*b"icp5", encode_png(32, 32, &render_icon_rgba(32))),
        (*b"icp6", encode_png(64, 64, &render_icon_rgba(64))),
        (*b"ic07", encode_png(128, 128, &render_icon_rgba(128))),
        (*b"ic08", encode_png(256, 256, &render_icon_rgba(256))),
        (*b"ic09", encode_png(512, 512, &render_icon_rgba(512))),
        (*b"ic11", encode_png(32, 32, &render_icon_rgba(32))),
        (*b"ic12", encode_png(64, 64, &render_icon_rgba(64))),
        (*b"ic13", encode_png(256, 256, &render_icon_rgba(256))),
        (*b"ic14", encode_png(512, 512, &render_icon_rgba(512))),
    ];
    let mut body = Vec::new();
    for (ostype, png) in entries {
        let chunk_len = 8 + png.len() as u32;
        body.extend_from_slice(&ostype);
        body.extend_from_slice(&chunk_len.to_be_bytes());
        body.extend_from_slice(&png);
    }
    let mut icns = Vec::with_capacity(8 + body.len());
    icns.extend_from_slice(b"icns");
    icns.extend_from_slice(&(8 + body.len() as u32).to_be_bytes());
    icns.extend_from_slice(&body);
    let _ = fs::write(path, icns);
}

fn render_icon_rgba(size: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let radius = (size as f32) * 0.18;
    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            let inside = rounded_rect_contains(x, y, size, radius);
            if !inside {
                pixels[idx] = 0;
                pixels[idx + 1] = 0;
                pixels[idx + 2] = 0;
                pixels[idx + 3] = 0;
                continue;
            }
            let t = y as f32 / size.max(1) as f32;
            let r = (18.0 + 22.0 * t) as u8;
            let g = (78.0 + 40.0 * (1.0 - t)) as u8;
            let b = (168.0 + 40.0 * (1.0 - t)) as u8;
            pixels[idx] = r;
            pixels[idx + 1] = g;
            pixels[idx + 2] = b;
            pixels[idx + 3] = 255;
            if is_lens_pixel(x, y, size) {
                pixels[idx] = 236;
                pixels[idx + 1] = 244;
                pixels[idx + 2] = 255;
                pixels[idx + 3] = 255;
            }
        }
    }
    pixels
}

fn rounded_rect_contains(x: u32, y: u32, size: u32, radius: f32) -> bool {
    let max = size.saturating_sub(1) as f32;
    let px = x as f32;
    let py = y as f32;
    let r = radius.min(max / 2.0);
    let cx = if px < r {
        r
    } else if px > max - r {
        max - r
    } else {
        px
    };
    let cy = if py < r {
        r
    } else if py > max - r {
        max - r
    } else {
        py
    };
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r + 0.5
}

fn is_lens_pixel(x: u32, y: u32, size: u32) -> bool {
    let s = size as f32;
    let cx = s * 0.44;
    let cy = s * 0.44;
    let outer = s * 0.22;
    let inner = s * 0.13;
    let dx = x as f32 - cx;
    let dy = y as f32 - cy;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist <= outer && dist >= inner {
        return true;
    }
    let hx0 = s * 0.58;
    let hy0 = s * 0.58;
    let hx1 = s * 0.78;
    let hy1 = s * 0.78;
    let px = x as f32;
    let py = y as f32;
    let vx = hx1 - hx0;
    let vy = hy1 - hy0;
    let len2 = vx * vx + vy * vy;
    if len2 <= 0.0 {
        return false;
    }
    let t = ((px - hx0) * vx + (py - hy0) * vy) / len2;
    if t < 0.0 || t > 1.0 {
        return false;
    }
    let proj_x = hx0 + t * vx;
    let proj_y = hy0 + t * vy;
    let ddx = px - proj_x;
    let ddy = py - proj_y;
    (ddx * ddx + ddy * ddy).sqrt() <= (s * 0.045).max(1.2)
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(((width * 4 + 1) * height) as usize);
    for y in 0..height {
        raw.push(0);
        let start = (y * width * 4) as usize;
        let end = start + (width * 4) as usize;
        raw.extend_from_slice(&rgba[start..end]);
    }
    let compressed = zlib_store(&raw);
    let mut png = Vec::new();
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &compressed);
    write_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_src = Vec::with_capacity(4 + data.len());
    crc_src.extend_from_slice(kind);
    crc_src.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_src).to_be_bytes());
}

fn zlib_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0x78);
    out.push(0x01);
    let mut offset = 0;
    while offset < data.len() {
        let remaining = data.len() - offset;
        let block = remaining.min(65535);
        let is_last = offset + block == data.len();
        out.push(if is_last { 0x01 } else { 0x00 });
        let len = block as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + block]);
        offset += block;
    }
    if data.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = if crc & 1 == 1 { 0xFFFF_FFFF } else { 0 };
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in data {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

struct IcoImage {
    width: u8,
    height: u8,
    png: Vec<u8>,
}

fn encode_ico(images: &[IcoImage]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + images.len() * 16;
    for image in images {
        out.push(image.width);
        out.push(image.height);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(image.png.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += image.png.len();
    }
    for image in images {
        let _ = out.write_all(&image.png);
    }
    out
}
