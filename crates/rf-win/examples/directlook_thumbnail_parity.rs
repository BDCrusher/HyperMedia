//! Compare the catalog thumbnail route with its previous scalar Triangle reference.
use image::{Rgba, RgbaImage, imageops::{crop_imm, resize, FilterType}};
use std::{env, path::Path};

fn reference(image: &RgbaImage, side: u32) -> RgbaImage {
    let (w, h) = image.dimensions();
    let target = (u64::from(side) * u64::from(w.max(h))).div_ceil(u64::from(w.min(h))).min(256) as u32;
    let scaled = if w.max(h) <= target {
        image.clone()
    } else {
        let ratio = f64::from(target) / f64::from(w.max(h));
        resize(image, (f64::from(w) * ratio).round().max(1.) as u32,
            (f64::from(h) * ratio).round().max(1.) as u32, FilterType::Triangle)
    };
    let (w, h) = scaled.dimensions();
    let edge = w.min(h);
    let x = ((w - edge) / 2).saturating_sub(1);
    let y = ((h - edge) / 2).saturating_sub(1);
    crop_imm(&scaled, x, y, w - 2*x, h - 2*y).to_image()
}

fn verify(dir: &Path, w: u32, h: u32, side: u32, has_alpha: bool) {
    let rgba = RgbaImage::from_fn(w, h, |x, y| {
        let a = if !has_alpha || x < w / 3 { 255 } else { ((x * 9 + y * 7) & 255) as u8 };
        Rgba([((x * 11 + y * 13) & 255) as u8, ((x ^ y) & 255) as u8, ((x * 3 + y * 83) & 255) as u8, a])
    });
    let file = dir.join(format!("{w}x{h}-{side}-{has_alpha}.png"));
    rgba.save(&file).unwrap();
    let expect = reference(&rgba, side);
    let actual = rf_win::look::decode::decode_thumbnail(&file, side).unwrap();
    assert_eq!((actual.width, actual.height), expect.dimensions());
    let mut max = 0u8;
    let mut sum = 0u64;
    for (a, b) in actual.data.chunks_exact(4).zip(expect.pixels()) {
        for (got, want) in a.iter().zip([b[2],b[1],b[0],b[3]]) {
            let d = got.abs_diff(want);
            sum += u64::from(d);
            max = max.max(d);
        }
    }
    let mean = sum as f64 / actual.data.len() as f64;
    println!("{w}x{h} side={side} alpha={has_alpha}: max={max} mean={mean:.4}");
    if has_alpha { assert_eq!(max, 0); } else { assert!(max <= 2 && mean < 0.55); }
}

fn main() {
    let path = env::args_os().nth(1).expect("dedicated fixture directory");
    let dir = Path::new(&path);
    std::fs::create_dir_all(dir).unwrap();
    for (w,h,side) in [(640,400,144), (1013,759,160), (1201,193,156), (257,259,128), (127,63,160)] {
        for alpha in [false,true] { verify(dir, w, h, side, alpha); }
    }
}
