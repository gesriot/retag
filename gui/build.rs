//! Desktop app icon preparation for `Retag`:
//! Decodes `assets/icon.png`, removes outer white background cleanly with anti-aliased edge
//! un-blending, crops to the icon squircle silhouette, generates `logo-96.png` (header logo)
//! and `macos-icon.png` (1024×1024 Finder/Dock icon with standard Apple macOS grid margin).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon_png = manifest.join("..").join("assets").join("icon.png");
    println!("cargo:rerun-if-changed={}", icon_png.display());
    println!("cargo:rerun-if-changed=build.rs");

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let (w, h, mut rgba) = load_rgba(&icon_png);
    cut_white_background(w, h, &mut rgba);

    // Crop tight to the non-transparent silhouette so the header logo fills its 32px box crisply
    let (cw, ch, cropped) = crop_alpha_bounds(w, h, &rgba);
    let (side_tight, square_tight) = pad_square(cw, ch, &cropped, 0);

    // Header logo (96 px covers 300% retina display at 32 CSS px)
    fs::write(
        out.join("logo-96.png"),
        encode_png(&resize(&square_tight, side_tight, side_tight, 96, 96), 96),
    )
    .unwrap();

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_icon(&out, side_tight, &square_tight);
        return;
    }

    // macOS Finder/Dock icon: 1024x1024 with ~9.7% margin (824px squircle inside 1024px canvas)
    let margin = ((side_tight as f64) * 0.115).round() as u32;
    let (side_padded, square_padded) = pad_square(cw, ch, &cropped, margin);
    let mac_1024 = resize(&square_padded, side_padded, side_padded, 1024, 1024);
    fs::write(out.join("macos-icon.png"), encode_png(&mac_1024, 1024)).unwrap();
}

fn load_rgba(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut dec = png::Decoder::new(std::io::BufReader::new(file));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().expect("icon.png: bad PNG");
    let mut buf = vec![0; reader.output_buffer_size().expect("icon.png: too large")];
    let info = reader.next_frame(&mut buf).expect("icon.png: bad PNG data");
    buf.truncate(info.buffer_size());
    let (w, h) = (info.width, info.height);
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => {
            buf.chunks(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => unreachable!("expanded by normalize_to_color8"),
    };
    (w, h, rgba)
}

fn cut_white_background(w: u32, h: u32, rgba: &mut [u8]) {
    if rgba.chunks(4).any(|p| p[3] != 255) {
        return;
    }
    let (w, h) = (w as usize, h as usize);
    // Threshold 145 cleanly strips both pure white and the soft outer drop shadow
    // while stopping cleanly at the dark navy squircle rim (~20..60).
    let near_white = |p: &[u8]| p[0].min(p[1]).min(p[2]) >= 145;
    let mut bg = vec![false; w * h];
    let mut stack: Vec<usize> = Vec::new();
    for x in 0..w {
        stack.push(x);
        stack.push((h - 1) * w + x);
    }
    for y in 0..h {
        stack.push(y * w);
        stack.push(y * w + w - 1);
    }
    while let Some(i) = stack.pop() {
        if bg[i] || !near_white(&rgba[i * 4..i * 4 + 4]) {
            continue;
        }
        bg[i] = true;
        let (x, y) = (i % w, i / w);
        if x > 0 {
            stack.push(i - 1);
        }
        if x + 1 < w {
            stack.push(i + 1);
        }
        if y > 0 {
            stack.push(i - w);
        }
        if y + 1 < h {
            stack.push(i + w);
        }
    }
    for i in 0..w * h {
        let o = i * 4;
        if bg[i] {
            rgba[o..o + 4].copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let (x, y) = (i % w, i / w);
        let touches_bg = (x > 0 && bg[i - 1])
            || (x + 1 < w && bg[i + 1])
            || (y > 0 && bg[i - w])
            || (y + 1 < h && bg[i + w]);
        if touches_bg {
            const RIM: f32 = 35.0;
            let m = rgba[o].min(rgba[o + 1]).min(rgba[o + 2]) as f32;
            let a = ((255.0 - m) / (255.0 - RIM)).clamp(0.0, 1.0);
            if a <= 0.0 {
                rgba[o..o + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            for c in 0..3 {
                let v = (rgba[o + c] as f32 - (1.0 - a) * 255.0) / a;
                rgba[o + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            rgba[o + 3] = (a * 255.0).round() as u8;
        }
    }
}

fn crop_alpha_bounds(w: u32, h: u32, rgba: &[u8]) -> (u32, u32, Vec<u8>) {
    let (w, h) = (w as usize, h as usize);
    let (mut minx, mut miny, mut maxx, mut maxy) = (w, h, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            if rgba[(y * w + x) * 4 + 3] > 24 {
                minx = minx.min(x);
                miny = miny.min(y);
                maxx = maxx.max(x);
                maxy = maxy.max(y);
            }
        }
    }
    if minx > maxx || miny > maxy {
        return (w as u32, h as u32, rgba.to_vec());
    }
    let cw = maxx - minx + 1;
    let ch = maxy - miny + 1;
    let mut out = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        let src = ((y + miny) * w + minx) * 4;
        let dst = y * cw * 4;
        out[dst..dst + cw * 4].copy_from_slice(&rgba[src..src + cw * 4]);
    }
    (cw as u32, ch as u32, out)
}

fn pad_square(w: u32, h: u32, rgba: &[u8], extra_margin: u32) -> (u32, Vec<u8>) {
    let side = w.max(h) + extra_margin * 2;
    let mut out = vec![0u8; (side * side * 4) as usize];
    let (ox, oy) = ((side - w) / 2, (side - h) / 2);
    for y in 0..h {
        let src = (y * w * 4) as usize;
        let dst = (((y + oy) * side + ox) * 4) as usize;
        out[dst..dst + (w * 4) as usize].copy_from_slice(&rgba[src..src + (w * 4) as usize]);
    }
    (side, out)
}

fn lanczos3(x: f64) -> f64 {
    let x = x.abs();
    if x < 1e-12 {
        1.0
    } else if x < 3.0 {
        let px = std::f64::consts::PI * x;
        3.0 * px.sin() * (px / 3.0).sin() / (px * px)
    } else {
        0.0
    }
}

fn weights(src: u32, dst: u32) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f64 / dst as f64;
    let support = 3.0 * scale.max(1.0);
    (0..dst)
        .map(|i| {
            let center = (i as f64 + 0.5) * scale;
            let lo = ((center - support).floor().max(0.0)) as usize;
            let hi = ((center + support).ceil() as usize).min(src as usize);
            let mut ws: Vec<f64> = (lo..hi)
                .map(|j| lanczos3((j as f64 + 0.5 - center) / scale.max(1.0)))
                .collect();
            let sum: f64 = ws.iter().sum();
            for v in &mut ws {
                *v /= sum;
            }
            (lo, ws.into_iter().map(|v| v as f32).collect())
        })
        .collect()
}

fn resize(rgba: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let pre: Vec<[f32; 4]> = rgba
        .chunks(4)
        .map(|p| {
            let a = p[3] as f32 / 255.0;
            [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, p[3] as f32]
        })
        .collect();
    let wx = weights(sw, dw);
    let wy = weights(sh, dh);
    let mut tmp = vec![[0f32; 4]; (dw * sh) as usize];
    for y in 0..sh as usize {
        let row = &pre[y * sw as usize..(y + 1) * sw as usize];
        for (x, (lo, ws)) in wx.iter().enumerate() {
            let mut acc = [0f32; 4];
            for (k, &wgt) in ws.iter().enumerate() {
                let p = row[lo + k];
                for c in 0..4 {
                    acc[c] += p[c] * wgt;
                }
            }
            tmp[y * dw as usize + x] = acc;
        }
    }
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    for (y, (lo, ws)) in wy.iter().enumerate() {
        for x in 0..dw as usize {
            let mut acc = [0f32; 4];
            for (k, &wgt) in ws.iter().enumerate() {
                let p = tmp[(lo + k) * dw as usize + x];
                for c in 0..4 {
                    acc[c] += p[c] * wgt;
                }
            }
            let a = acc[3].clamp(0.0, 255.0);
            let o = (y * dw as usize + x) * 4;
            for c in 0..3 {
                let v = if a > 0.0 { acc[c] / (a / 255.0) } else { 0.0 };
                out[o + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            out[o + 3] = a.round() as u8;
        }
    }
    out
}

fn encode_png(rgba: &[u8], size: u32) -> Vec<u8> {
    let mut data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut data, size, size);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::High);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(rgba).unwrap();
    }
    data
}

fn windows_icon(out: &Path, side: u32, rgba: &[u8]) {
    // ICONDIR followed by one ICONDIRENTRY per PNG. ICO encodes 256 as zero.
    let sizes = [16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 72, 80, 96, 128, 256];
    let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let data_start = 6 + 16 * sizes.len();
    let mut images = Vec::<u8>::new();
    for size in sizes {
        let png = encode_png(&resize(rgba, side, side, size, size), size);
        ico.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        ico.extend((png.len() as u32).to_le_bytes());
        ico.extend(((data_start + images.len()) as u32).to_le_bytes());
        images.extend(png);
    }
    ico.extend(images);
    fs::write(out.join("Retag.ico"), ico).unwrap();
    fs::write(out.join("Retag.rc"), r#"1 ICON "Retag.ico""#).unwrap();

    // A standard MSVC installation need not put the SDK tools on PATH.
    println!("cargo:rerun-if-env-changed=WindowsSdkDir");
    let sdk = env::var_os("WindowsSdkDir").map(PathBuf::from).or_else(|| {
        env::var_os("ProgramFiles(x86)").map(|p| PathBuf::from(p).join("Windows Kits/10"))
    });
    let rc = sdk
        .and_then(|root| fs::read_dir(root.join("bin")).ok())
        .and_then(|dirs| {
            dirs.flatten()
                .map(|dir| dir.path().join("x64/rc.exe"))
                .filter(|path| path.is_file())
                .max()
        })
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let status = std::process::Command::new(rc)
        .current_dir(out)
        .args(["/nologo", "/fo", "Retag.res", "Retag.rc"])
        .status()
        .expect("Install the Windows SDK with rc.exe");
    assert!(status.success(), "Failed to compile Retag.rc");
    println!("cargo:rustc-link-arg-bin=Retag={}", out.join("Retag.res").display());
}
