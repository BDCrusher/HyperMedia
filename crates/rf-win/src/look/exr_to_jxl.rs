//! Pixel-exact JPEG XL export for a deliberately narrow flat OpenEXR layout.
use super::*;
pub fn save(source:&Path,target:&Path,bin:&Path)->Result<()> {
    use exr::meta::{BlockDescription,attribute::{Chromaticities,SampleType,LevelMode}};
    use exr::math::Vec2;
    use std::io::Cursor;
    ensure!(source.is_absolute() && target.is_absolute() && target.symlink_metadata().is_err(),"Choose a new JPEG XL output");
    let mut bytes=Vec::new();
    let file=File::open(source)?;
    ensure!(file.metadata()?.len()<=MAX_FILE,"EXR exceeds input budget");
    file.take(MAX_FILE+1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64<=MAX_FILE,"EXR exceeds input budget");
    let r=exr::block::read(Cursor::new(bytes.as_slice()),false)?;
    let [header]=&r.headers()[..] else {bail!("Exact OpenEXR export requires one flat RGB or RGBA part");};
    let display=header.shared_attributes.display_window;
    let data=header.data_window();
    let simple=match header.blocks {BlockDescription::ScanLines=>true,BlockDescription::Tiles(t)=>matches!(t.level_mode,LevelMode::Singular)};
    ensure!(!header.deep && simple
        && display.position==Vec2(0,0) && data.position==display.position && data.size==display.size
        && header.shared_attributes.pixel_aspect==1.,"Exact OpenEXR export needs a flat, single-resolution, square-pixel canvas without overscan");
    let c=&header.channels.list;
    let samples=c.first().context("Missing EXR channels")?.sample_type;
    let alpha=c.len()==4;
    ensure!(matches!(c.len(),3|4) && matches!(samples,SampleType::F16|SampleType::F32)
        && c.iter().all(|ch|ch.sample_type==samples && ch.sampling==Vec2(1,1))
        && [b"R",b"G",b"B"].iter().all(|n|c.iter().any(|ch|ch.name.as_slice()==*n))
        && (!alpha || c.iter().any(|ch|ch.name.as_slice()==b"A")),
        "Exact OpenEXR export supports only homogeneous half/full Float RGB(A); no other planes");
    ensure!(header.own_attributes.adopted_neutral.is_none()
        && header.own_attributes.white_luminance.is_none_or(|n| n==80.),
        "This EXR has a custom reference white or adopted neutral; keep it as EXR");
    let (w,h)=(display.size.width(),display.size.height());
    ensure!(resize_samples::size_ok((w,h)),"EXR exceeds exact JPEG XL canvas budget");
    let chroma=header.shared_attributes.chromaticities.unwrap_or(Chromaticities{
        red:Vec2(0.640,0.330),green:Vec2(0.300,0.600),blue:Vec2(0.150,0.060),white:Vec2(0.3127,0.3290),
    });
    crate::look::hdr_viewer::chromaticities_to_rec709(chroma,chroma.white)
        .context("Unsupported OpenEXR chromaticities")?;
    drop(r);
    let (rgb,_,a)=crate::look::hdr_viewer::exr_layout::decode(&bytes,alpha,8_388_608)?;
    let samples_buf=if let Some(a)=a {
        ensure!(alpha && a.as_raw().iter().all(|&v|(0. ..=1.).contains(&v)),"EXR needs finite normalized alpha");
        let mut v=Vec::new();v.try_reserve_exact(w*h*4)?;
        for (p,&a) in rgb.as_raw().chunks_exact(3).zip(a.as_raw()) {
            v.extend_from_slice(p);v.push(a);
        }
        v
    } else {
        ensure!(!alpha,"EXR alpha channel missing");
        rgb.into_raw()
    };
    ensure!(samples_buf.iter().all(|v|v.is_finite()),"Exact JPEG XL import rejects nonfinite OpenEXR samples");
    drop(bytes);
    let lib=Api::open(bin)?;
    let e=Encoder::new(&lib)?;
    let mut info=mem::MaybeUninit::<Basic>::zeroed();
    unsafe{(e.api.init_basic)(info.as_mut_ptr())};
    let mut info=unsafe{info.assume_init()};
    let (bits,exp)=if samples==SampleType::F16{(16,5)}else{(32,8)};
    info.w=w as u32;info.h=h as u32;info.bits=bits;info.exp=exp;
    info.original=1;info.colors=3;info.orient=1;
    if alpha {info.extras=1;info.alpha_bits=bits;info.alpha_exp=exp;info.alpha_associated=1;}
    e.ok(unsafe{(e.api.set_level)(e.raw,10)},"Set level 10 for native float")?;
    e.ok(unsafe{(e.api.set_basic)(e.raw,&info)},"Preserve OpenEXR geometry and bit depth")?;
    if alpha {
        let extra=super::associated_alpha(bits,exp);
        super::install_alpha(&e,&extra)?;
    }
    let pair=|p:Vec2<f32>|[f64::from(p.0),f64::from(p.1)];
    let [rx,ry]=pair(chroma.red);let [gx,gy]=pair(chroma.green);let [bx,by]=pair(chroma.blue);
    let color=Color{space:0,white:2,white_xy:pair(chroma.white),primaries:2,
        rgb_xy:[rx,ry,gx,gy,bx,by],transfer:8,gamma:0.,intent:1};
    e.ok(unsafe{(e.api.set_color)(e.raw,&color)},"Preserve OpenEXR linear chromaticities")?;
    let pix=PixelFormat{channels:3+u32::from(alpha),kind:0,endian:0,align:0};
    let data=unsafe{std::slice::from_raw_parts(samples_buf.as_ptr().cast::<u8>(),samples_buf.len()*4)};
    e.add_named(&pix,data,0,0,None,bits==32)?;
    e.save(target)
}

