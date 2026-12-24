//! Legacy still-image formats that are small enough to decode without a native helper.
use anyhow::{Context,Result,ensure};
use image::{RgbaImage,Rgba};
const MAX_PX:u64=16_777_216;

fn checked(w:u32,h:u32)->Result<()>{
    ensure!(w<=16_384 && h<=16_384&&(1..=MAX_PX).contains(&(u64::from(w)*u64::from(h))),"Legacy image size limit");
    Ok(())
}
pub(super) fn decode(bytes:&[u8], ext:&str)->Result<RgbaImage>{
    ensure!(bytes.len()<=128*1024*1024,"Legacy image input limit");
    match ext {
        "pcx"=>pcx(bytes),
        "xbm"=>xbm(bytes),
        "fits"|"fit"|"fts"=>fits(bytes),
        _=>anyhow::bail!("No internal legacy decoder"),
    }
}
fn pcx(bytes:&[u8])->Result<RgbaImage>{
    let h=bytes.get(..128).context("PCX header")?;
    ensure!(h[0]==0x0a && h[2]<=1,"Invalid PCX header");
    let u=|i|u16::from_le_bytes(h[i..i+2].try_into().unwrap())as u32;
    let (w,ht)=(u(8).checked_sub(u(4)).context("PCX width")?+1,u(10).checked_sub(u(6)).context("PCX height")?+1);
    checked(w,ht)?;
    let (bits,planes,pitch)=(h[3] as usize,h[65]as usize,u(66)as usize);
    ensure!((bits==8 && (1..=4).contains(&planes))||(matches!(bits,1|2|4) && planes==1)||(bits==1 && (1..=4).contains(&planes)),"Unsupported PCX plane layout");
    ensure!(pitch>=(w as usize*bits).div_ceil(8) && pitch<=32_768 && pitch.saturating_mul(planes).saturating_mul(ht as usize)<=84_000_000,"PCX scanline limit");
    let external=bits==8 && planes==1 && bytes.len()>=897 && bytes[bytes.len()-769]==0x0c;
    let end=bytes.len()-if external{769}else{0};
    let pal=if external{&bytes[end+1..]}else{&h[16..64]};
    let mut cursor=128;
    let mut pending=0;
    let mut sample=0;
    let mut row=vec![0;pitch*planes];
    let mut dst=RgbaImage::new(w,ht);
    for y in 0..ht {
        for b in &mut row {
            if pending==0{
                ensure!(cursor<end,"Truncated PCX scanline");
                sample=bytes[cursor];cursor+=1;
                pending=1;
                if h[2]==1 && sample&0xc0==0xc0{
                    pending=usize::from(sample&0x3f);
                    ensure!(pending!=0 && cursor<end,"Invalid PCX run");
                    sample=bytes[cursor];cursor+=1;
                }
            }
            *b=sample;pending-=1;
        }
        for x in 0..w as usize{
            let rgb=if bits==8&&planes>=3{[row[x],row[pitch+x],row[pitch*2+x]]}else{
                let idx=(0..planes).fold(0,|a,p|{
                    let shift=8-bits-(x*bits)%8;
                    let b=(usize::from(row[p*pitch+x*bits/8])>>shift)&((1<<bits)-1);
                    a|(b<<(p*bits))
                });
                if let Some(rgb)=pal.get(3*idx..3*idx+3){[rgb[0],rgb[1],rgb[2]]}
                else{[idx as u8;3]}
            };
            dst.put_pixel(x as u32,y,Rgba([rgb[0],rgb[1],rgb[2],255]));
        }
    }
    ensure!(pending==0,"PCX run exceeds decoded image");
    Ok(dst)
}
fn xbm(bytes:&[u8])->Result<RgbaImage>{
    ensure!(bytes.len()<=16*1024*1024,"XBM source limit");
    let s=std::str::from_utf8(bytes)?;
    let dimensions=|suffix:&str|s.lines().find_map(|line|{
        let mut words=line.split_whitespace();
        if words.next()?=="#define" && words.next()?.ends_with(suffix){words.next()?.parse::<u32>().ok()}else{None}
    });
    let (w,h)=(dimensions("_width").context("XBM width")?,dimensions("_height").context("XBM height")?);
    checked(w,h)?;
    let (prefix,body)=s.split_once('{').context("Missing XBM bit data")?;
    let body=body.split_once('}').context("Missing XBM bit data end")?.0;
    let words=prefix.split_whitespace().any(|word|word=="short");
    let bits=if words{16}else{8};
    let count=(w as usize).div_ceil(bits)*h as usize;
    let mut indexed=Vec::with_capacity(count);
    for value in body.split(|c:char|c==','||c.is_ascii_whitespace()).filter(|v|!v.is_empty()).take(count){
        let n=if let Some(s)=value.strip_prefix("0x").or_else(||value.strip_prefix("0X")){u16::from_str_radix(s,16)?}else{value.parse::<u16>()?};
        ensure!(words||n<=255,"Invalid XBM data byte");
        indexed.push(n);
    }
    ensure!(indexed.len()==count,"Truncated XBM mask");
    let stride=(w as usize).div_ceil(bits);
    Ok(RgbaImage::from_fn(w,h,|x,y|{
        let gray=if indexed[y as usize*stride+x as usize/bits]&(1<<(x as usize%bits))!=0{0}else{255};
        Rgba([gray,gray,gray,255])
    }))
}
fn fits(bytes:&[u8])->Result<RgbaImage>{
    ensure!(bytes.starts_with(b"SIMPLE  ="),"Not primary FITS");
    let(mut bit,mut axis,mut w,mut h,mut scale,mut zero,mut header)=(0,0,0,0,1.,0.,None);
    let mut blank = None;
    for (i,c) in bytes.chunks_exact(80).take(8192).enumerate(){
        let key=std::str::from_utf8(&c[..8])?.trim();
        if key=="END"{header=Some((80*(i+1)).div_ceil(2880)*2880);break;}
        if c[8]!=b'='{continue;}
        let val=std::str::from_utf8(&c[10..])?.split('/').next().unwrap_or("").trim();
        match key{
            "BITPIX"=>bit=val.parse::<i32>()?,
            "NAXIS"=>axis=val.parse::<u32>()?,
            "NAXIS1"=>w=val.parse::<u32>()?,
            "NAXIS2"=>h=val.parse::<u32>()?,
            "BSCALE"=>scale=val.replace(['d','D'],"E").parse::<f64>()?,
            "BZERO"=>zero=val.replace(['d','D'],"E").parse::<f64>()?,
            "BLANK"=>blank=val.parse::<i64>().ok(),
            _=>(),
        }
    }
    ensure!(axis==2 && matches!(bit,8|16|32|64|-32|-64) && scale.is_finite() && zero.is_finite(),"Unsupported FITS primary image");
    checked(w,h)?;
    let b=bit.unsigned_abs()as usize/8;
    let n=w as usize*h as usize;
    let start=header.context("Missing FITS END card")?;
    let pix=bytes.get(start..start+n*b).context("Truncated FITS pixels")?;
    let number=|s:&[u8]|{
        let v = match bit {
            -32 => f32::from_be_bytes(s.try_into().unwrap()) as f64,
            -64 => f64::from_be_bytes(s.try_into().unwrap()),
            _ => {
                let raw = match bit {
                    8 => i64::from(s[0]),
                    16 => i64::from(i16::from_be_bytes(s.try_into().unwrap())),
                    32 => i64::from(i32::from_be_bytes(s.try_into().unwrap())),
                    _ => i64::from_be_bytes(s.try_into().unwrap()),
                };
                // BLANK describes the stored integer before BZERO/BSCALE.
                // Compare exactly, even for BITPIX=64, before casting to f64.
                if blank == Some(raw) { return f64::NAN; }
                raw as f64
            }
        };
        v*scale+zero
    };
    let (mut low,mut high)=(f64::INFINITY,f64::NEG_INFINITY);
    for raw in pix.chunks_exact(b){let v=number(raw);if v.is_finite(){low=low.min(v);high=high.max(v);}}
    ensure!(low.is_finite()&&high.is_finite(),"FITS contains no finite pixels");
    let range=(high-low).max(f64::EPSILON);
    Ok(RgbaImage::from_fn(w,h,|x,y|{
        let i=((h-y-1)as usize*w as usize+x as usize)*b;
        let v=number(&pix[i..i+b]);let value=((v-low)/range*255.).clamp(0.,255.).round()as u8;
        Rgba([value,value,value,if v.is_finite(){255}else{0}])
    }))
}
#[cfg(test)]
mod tests{
 use super::*;
 #[test]fn xbm_small(){
  let img=xbm(b"#define img_width 3\n#define img_height 1\nstatic unsigned char img_bits[] = { 0x05 };").unwrap();
  assert_eq!(img.pixels().map(|p|p[0]).collect::<Vec<_>>(),[0,255,0]);
 }
 #[test]fn pcx_rgb(){
  let mut b=vec![0;128];b[0]=10;b[2]=1;b[3]=8;b[8]=1;b[65]=3;b[66]=2;
  b.extend([11,22,33,44,55,66]);let img=pcx(&b).unwrap();
  assert_eq!(img.into_raw(),[11,33,55,255,22,44,66,255]);
 }
 #[test]fn fits_blank_does_not_affect_contrast(){
  let mut b=Vec::new();
  for c in ["SIMPLE  =                    T","BITPIX  =                   16","NAXIS   =                    2",
    "NAXIS1  =                    3","NAXIS2  =                    1","BLANK   =               -32768",
    "BSCALE  =                    2","BZERO   =                  100","END"] {
   b.extend(format!("{c:80}").bytes());
  }
  b.resize(2880,b' ');b.extend([0x80,0,0,10,0,11]);
  assert_eq!(fits(&b).unwrap().into_raw(),[0,0,0,0,0,0,0,255,255,255,255,255]);
 }
 #[test]fn fits_scale(){
  let mut b=Vec::new();for c in ["SIMPLE  =                    T","BITPIX  =                   16","NAXIS   =                    2","NAXIS1  =                    2","NAXIS2  =                    1","END"]{b.extend(format!("{c:80}").bytes());}
  b.resize(2880,b' ');b.extend([0xff,0xff,0,1]);let img=fits(&b).unwrap();
  assert_eq!(img.into_raw(),[0,0,0,255,255,255,255,255]);
 }
}

