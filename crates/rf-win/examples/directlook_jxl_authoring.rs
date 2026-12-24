//! Exercise resize using the production native JXL API, followed by independent djxl readback.
use anyhow::{Context,Result,ensure};
use rf_win::look::jxl_animation_export::{JxlAnimationTransform,save_resized_jxl_still};
use std::{path::PathBuf,process::Command};

fn read_pfm(path:&std::path::Path)->Result<image::Rgb32FImage> {
    let bytes=std::fs::read(path)?;
    let mut h=bytes.splitn(4,|&b|b==b'\n');
    ensure!(h.next()==Some(b"PF".as_slice()),"Expected RGB reference PFM");
    let dims=std::str::from_utf8(h.next().context("Missing PFM dimensions")?)?;
    let (w,height)=dims.split_once(' ').context("Invalid PFM dimensions")?;
    let (w,height):(u32,u32)=(w.parse()?,height.parse()?);
    let scale:f32=std::str::from_utf8(h.next().context("Missing PFM scale")?)?.parse()?;
    let raw=h.next().context("Missing PFM samples")?;
    ensure!(raw.len()==w as usize*height as usize*12 && scale.abs()==1.,"Unexpected PFM sample layout");
    let mut decoded=Vec::new();
    for row in raw.chunks_exact(w as usize*12).rev() {
        for bits in row.chunks_exact(4) {
            let v=bits.try_into()?;
            decoded.push(if scale<0.{f32::from_le_bytes(v)}else{f32::from_be_bytes(v)});
        }
    }
    image::Rgb32FImage::from_raw(w,height,decoded).context("Can't construct PFM image")
}

fn main()->Result<()>{
    let mut args=std::env::args_os().skip(1);
    let root=PathBuf::from(args.next().context("Missing fixture folder")?).canonicalize()?;
    let bin=PathBuf::from(args.next().context("Missing pinned JXL folder")?).canonicalize()?;
    let resize=|name:&str,size:(u32,u32),t:JxlAnimationTransform| {
        let output=root.join(format!("{name}-resized.jxl"));
        save_resized_jxl_still(&root.join(format!("{name}.jxl")),&output,&bin,t,size)?;
        Ok::<_,anyhow::Error>(output)
    };
    let a=resize("alpha",(2,1),Default::default())?;
    let raw=root.join("alpha-resized.png");
    ensure!(Command::new(bin.join("djxl.exe")).arg(a).arg(&raw).arg("--quiet").status()?.success());
    let out=image::open(raw)?.into_rgba8();
    ensure!(out.dimensions()==(2,1));
    ensure!(out.get_pixel(0,0).0==[255,0,0,128] && out.get_pixel(1,0).0==[0,255,0,255],"Incorrect antialias or straight-alpha color");
    let t=JxlAnimationTransform{clockwise_turns:1,..Default::default()};
    let f=resize("native-float",(1,2),t)?;
    let raw=root.join("native-float-resized.pfm");
    ensure!(Command::new(bin.join("djxl.exe")).arg(f).arg(&raw).arg("--quiet").status()?.success());
    let out=read_pfm(&raw)?;
    ensure!(out.dimensions()==(1,2));
    let lhs=out.get_pixel(0,0).0;
    let rhs=out.get_pixel(0,1).0;
    for (nums,guess) in [(lhs,[-1.0,0.0,2.0]),(rhs,[4.0,6.0,12.0])]{
        ensure!(nums.into_iter().zip(guess).all(|(a,b)|(a-b).abs()<0.0001),"Incorrect HDR resize samples: {nums:?}, expected {guess:?}");
    }
    let gain=root.join("reverse-map.jxl");
    let protected=root.join("gain-must-not-resize.jxl");
    ensure!(save_resized_jxl_still(&gain,&protected,&bin,Default::default(),(2,2)).is_err()
        && !protected.exists(),"An incompatible gain map was discarded");
    let exr=root.join("flat-float.exr");
    let exr_jxl=root.join("flat-float.jxl");
    let exr_pfm=root.join("flat-float.pfm");
    let samples=vec![-2.0,0.25,100.25, 0.125,1.0,12.0, 65536.0,-1.25,0.0, 1.0000001,1.5,2.5];
    let pix=image::Rgb32FImage::from_raw(2,2,samples.clone()).context("Invalid EXR sample fixture")?;
    image::DynamicImage::ImageRgb32F(pix).save(&exr)?;
    rf_win::look::jxl_animation_export::save_flat_exr_jxl(&exr,&exr_jxl,&bin)?;
    ensure!(Command::new(bin.join("djxl.exe")).arg(exr_jxl).arg(&exr_pfm).arg("--quiet").status()?.success());
    let out=read_pfm(&exr_pfm)?;
    ensure!(out.dimensions()==(2,2) && out.into_raw()==samples,"Flat EXR float bits changed");
    println!("Flat RGB OpenEXR to JPEG XL: signed and out-of-range Float32 samples bit-exact");
    println!("Production resize: exact box/straight-alpha result; signed and extended HDR color retained; misaligned gain maps refused");
    Ok(())
}

