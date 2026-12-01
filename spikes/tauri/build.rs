//! Generates the placeholder window icons `tauri-build` insists on, so the
//! probe stays a text-only checkout. A flat 32×32 square is enough.

use std::path::Path;

const SIZE: u32 = 32;
const RGBA: [u8; 4] = [20, 80, 60, 255];

fn main() {
    let icons = Path::new(env!("CARGO_MANIFEST_DIR")).join("icons");
    let _ = std::fs::create_dir_all(&icons);

    let ico = icons.join("icon.ico");
    if !ico.exists()
        && let Err(err) = std::fs::write(&ico, ico_bytes())
    {
        println!("cargo:warning=could not write {ico:?}: {err}");
    }

    let png = icons.join("icon.png");
    if !png.exists()
        && let Err(err) = std::fs::write(&png, png_bytes())
    {
        println!("cargo:warning=could not write {png:?}: {err}");
    }

    tauri_build::build();
}

/// A 32×32 BGRA bitmap wound into the ICO format (DIB entry, no compression).
fn ico_bytes() -> Vec<u8> {
    let pixels = (SIZE * SIZE * 4) as usize;
    let mask = (SIZE * 4) as usize;
    let dib = 40 + pixels + mask;

    let mut out = Vec::with_capacity(22 + dib);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(SIZE as u8);
    out.push(SIZE as u8);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&(dib as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());

    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(SIZE as i32).to_le_bytes());
    out.extend_from_slice(&((SIZE * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    for _ in 0..6 {
        out.extend_from_slice(&0u32.to_le_bytes());
    }

    for _ in 0..(SIZE * SIZE) {
        out.push(RGBA[2]);
        out.push(RGBA[1]);
        out.push(RGBA[0]);
        out.push(RGBA[3]);
    }
    out.resize(out.len() + mask, 0);
    out
}

/// The same square as an RGBA PNG, with stored (uncompressed) deflate blocks.
fn png_bytes() -> Vec<u8> {
    let mut row = vec![0u8];
    for _ in 0..SIZE {
        row.extend_from_slice(&RGBA);
    }

    let mut raw = Vec::with_capacity(row.len() * SIZE as usize);
    for _ in 0..SIZE {
        raw.extend_from_slice(&row);
    }

    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    zlib.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&SIZE.to_be_bytes());
    ihdr.extend_from_slice(&SIZE.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut low = 1u32;
    let mut high = 0u32;
    for &byte in data {
        low = (low + u32::from(byte)) % 65_521;
        high = (high + low) % 65_521;
    }
    (high << 16) | low
}
