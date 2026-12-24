//! Uncompressed DNG Bayer fallback: decode the actual sensor mosaic when no OS codec is installed.
//! Compressed, tiled, packed-width, and non-RGB CFA variations use existing WIC/preview routes.
use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy)]
struct Tiff<'a> { data:&'a [u8], le:bool }
impl<'a> Tiff<'a> {
    fn slice(self, off:usize, n:usize)->Option<&'a [u8]> {self.data.get(off..off.checked_add(n)?)}
    fn u16(self, off:usize)->Option<u16> {
        let a=self.slice(off,2)?.try_into().ok()?; Some(if self.le {u16::from_le_bytes(a)}else{u16::from_be_bytes(a)})
    }
    fn u32(self, off:usize)->Option<u32> {
        let a=self.slice(off,4)?.try_into().ok()?; Some(if self.le {u32::from_le_bytes(a)}else{u32::from_be_bytes(a)})
    }
    fn entry(self, off:usize)->Option<Entry> {
        let ty=self.u16(off+2)?;
        let n=self.u32(off+4)? as usize;
        let unit=match ty {1|6|7=>1,3=>2,4|9|13=>4,5|10=>8,_=>return None};
        let len=n.checked_mul(unit)?;
        let data=if len<=4 {off+8}else{self.u32(off+8)? as usize};
        self.slice(data,len)?;
        Some(Entry{ty,n,data,unit})
    }
    fn number(self,e:Entry,i:usize)->Option<f32>{
        if i>=e.n {return None}
        let p=e.data+i*e.unit;
        Some(match e.ty {
            1|7=>*self.data.get(p)? as f32,
            3=>self.u16(p)? as f32,
            4|13=>self.u32(p)? as f32,
            9=>(self.u32(p)? as i32)as f32,
            5=>self.u32(p)? as f32 / self.u32(p+4)? as f32,
            10=>(self.u32(p)? as i32)as f32 /(self.u32(p+4)? as i32)as f32,
            _=>return None,
        })
    }
    fn integer(self,e:Entry,i:usize)->Option<usize> {
        if i>=e.n {return None}
        let p=e.data+i*e.unit;
        match e.ty {1|7=>Some(*self.data.get(p)? as usize),3=>Some(self.u16(p)? as usize),
            4|13=>Some(self.u32(p)? as usize),_=>None}
    }
    fn parse_ifd(self, off:usize)->Option<(BTreeMap<u16,Entry>,usize)> {
        let n=self.u16(off)? as usize;
        if n>512{return None;}
        self.slice(off,6+n*12)?;
        let mut tags=BTreeMap::new();
        for i in 0..n {
            let p=off+2+i*12;
            if let Some(e)=self.entry(p){tags.entry(self.u16(p)?).or_insert(e);}
        }
        Some((tags,self.u32(off+2+n*12)? as usize))
    }
}
#[derive(Clone, Copy)]
struct Entry {ty:u16,n:usize,data:usize,unit:usize}
type Tags=BTreeMap<u16,Entry>;

fn inv(m:[f32;9])->Option<[f32;9]> {
    let [a,b,c,d,e,f,g,h,i]=m;
    let cof=[e*i-f*h,c*h-b*i,b*f-c*e,f*g-d*i,a*i-c*g,c*d-a*f,d*h-e*g,b*g-a*h,a*e-b*d];
    let det=a*cof[0]+b*cof[3]+c*cof[6];
    (det.is_finite() && det.abs()>1e-7).then(||cof.map(|v|v/det))
}
fn matvec(m:[f32;9], p:[f32;3])->[f32;3] {
    std::array::from_fn(|r|m[r*3]*p[0]+m[r*3+1]*p[1]+m[r*3+2]*p[2])
}

pub(super) fn decode(data:&[u8],max_side:u32) -> Result<(RgbaImage,u32,u32,u8)> {
    let le=match data.get(..4) {Some(b"II\x2a\0")=>true,Some(b"MM\0\x2a")=>false,_=>anyhow::bail!("Not TIFF/DNG")};
    let t=Tiff{data,le};
    let first=t.u32(4).context("DNG first directory")? as usize;
    let mut pending=VecDeque::from([first]);
    let mut dirs=Vec::<Tags>::new();
    let mut visited=std::collections::BTreeSet::new();
    while let Some(offset)=pending.pop_front() {
        if offset==0 || !visited.insert(offset){continue;}
        if visited.len()>24{break;}
        let Some((tags,next))=t.parse_ifd(offset) else{continue;};
        pending.push_back(next);
        if let Some(e)=tags.get(&330).copied() {
            for i in 0..e.n.min(12) {if let Some(sub)=t.integer(e,i){pending.push_back(sub);}}
        }
        dirs.push(tags);
    }
    let meta=dirs.first().context("Missing TIFF directory")?;
    ensure!(meta.contains_key(&50706),"No DNG version metadata");
    let tag=|d:&Tags,id|d.get(&id).copied().and_then(|e|t.integer(e,0));
    let eligible=|d:&Tags| tag(d,262)==Some(32803) && tag(d,259).unwrap_or(1)==1
        && tag(d,277).unwrap_or(1)==1 && matches!(tag(d,258),Some(8|16)) && d.contains_key(&273) && d.contains_key(&279);
    let raw=dirs.iter().filter(|d|eligible(d)).max_by_key(|d|tag(d,256).unwrap_or(0).saturating_mul(tag(d,257).unwrap_or(0))).context("No uncompressed 8/16-bit sensor strips")?;
    let w=tag(raw,256).context("DNG width")?;
    let h=tag(raw,257).context("DNG height")?;
    let bits=tag(raw,258).context("DNG bit depth")?;
    let bytes=bits/8;
    ensure!(w>=2 && h>=2 && w.saturating_mul(h)<=64_000_000,"DNG sensor size limit");
    let rows=tag(raw,278).unwrap_or(h);
    ensure!(rows>0 && rows<=u32::MAX as usize,"Invalid DNG rows per strip");
    let offsets=*raw.get(&273).context("Missing strip offsets")?;
    let counts=*raw.get(&279).context("Missing strip byte counts")?;
    let n=h.div_ceil(rows);
    ensure!(n<=100_000 && offsets.n==n && counts.n==n,"Invalid DNG strip count");
    let mut strips=Vec::with_capacity(n);
    for i in 0..n {
        let off=t.integer(offsets,i).context("Invalid strip offset")?;
        let count=t.integer(counts,i).context("Invalid strip byte count")?;
        let expected=(h-i*rows).min(rows)*w*bytes;
        ensure!(count>=expected,"Truncated DNG strip");
        t.slice(off,expected).context("DNG strip outside source")?;
        strips.push(off);
    }

    let repeat=raw.get(&33421).copied().context("Missing CFA pattern dimensions")?;
    let pattern=raw.get(&33422).copied().context("Missing CFA pattern")?;
    ensure!(repeat.n==2 && t.integer(repeat,0)==Some(2) && t.integer(repeat,1)==Some(2) && pattern.n==4,"Non-Bayer DNG");
    if let Some(colors)=raw.get(&50710).or_else(||meta.get(&50710)).copied() {
        ensure!(colors.n==3 && (0..3).all(|i|t.integer(colors,i)==Some(i)),"Non-RGB DNG CFA planes");
    }
    let pattern:Vec<_>=(0..4).map(|i|t.integer(pattern,i).unwrap_or(9)).collect();
    ensure!(pattern.iter().all(|&c|c<3) && (0..3).all(|c| pattern.contains(&c)),"Invalid DNG CFA colors");
    let entry=|id|raw.get(&id).or_else(||meta.get(&id)).copied();
    let level=|id:u16,i:usize| entry(id).and_then(|e|t.number(e,i.min(e.n.saturating_sub(1)))).filter(|v|v.is_finite());
    let white=level(50717,0).unwrap_or(((1u32<<bits)-1)as f32).max(1.);
    let black:[f32;4]=std::array::from_fn(|i|level(50714,i).unwrap_or(0.).clamp(0.,white-1.));
    let wb:[f32;3]=std::array::from_fn(|i|1./level(50728,i).unwrap_or(1.).clamp(0.05,20.));
    let matrix=entry(50721).filter(|e|e.n==9).and_then(|e|{
        let m=std::array::from_fn(|i|t.number(e,i).unwrap_or(f32::NAN)); inv(m)
    });
    let eye=|x:usize,y:usize| -> (usize,f32) {
        let offset=strips[y/rows]+((y%rows)*w+x)*bytes;
        let raw=if bytes==1 {data[offset]as f32}else{t.u16(offset).unwrap_or(0)as f32};
        let i=(y%2)*2+x%2;
        (pattern[i],((raw-black[i])/(white-black[i])).clamp(0.,1.))
    };
    let rect=entry(50829).and_then(|e|Some([t.integer(e,0)?,t.integer(e,1)?,t.integer(e,2)?,t.integer(e,3)?]))
        .filter(|&[top,left,bottom,right]|top<bottom && left<right && bottom<=h && right<=w && bottom-top>=2 && right-left>=2);
    let [top,left,bottom,right]=rect.unwrap_or([0,0,h,w]);
    let (cw,ch)=(right-left,bottom-top);
    let longest=cw.max(ch);
    let edge=max_side.clamp(1,4096)as usize;
    let (ow,oh)=if longest>edge{((cw*edge/longest).max(1),(ch*edge/longest).max(1))}else{(cw,ch)};
    let mut out=RgbaImage::new(ow as u32,oh as u32);
    let encode=|v:f32| {let v=v.clamp(0.,1.); ((if v<=0.0031308 {12.92*v}else{1.055*v.powf(1./2.4)-0.055})*255.).round()as u8};
    for (x,y,pixel) in out.enumerate_pixels_mut() {
        let x=left+((x as usize*2+1)*cw/(2*ow)).min(cw-1);
        let y=top+((y as usize*2+1)*ch/(2*oh)).min(ch-1);
        let mut sum=[0.;3];
        let mut n=[0.;3];
        for sy in (y.saturating_sub(1).max(top))..=(y+1).min(bottom-1) {
            for sx in (x.saturating_sub(1).max(left))..=(x+1).min(right-1) {
                let (c,v)=eye(sx,sy);
                let weight=1. / ((sx.abs_diff(x)+sy.abs_diff(y)+1) as f32);
                sum[c]+=v*weight; n[c]+=weight;
            }
        }
        let (channel,sample)=eye(x,y);
        let rgb=std::array::from_fn(|c|if c==channel {sample}else{sum[c]/n[c].max(1e-8)});
        let rgb=if let Some(m)=matrix {
            let [x,y,z]=matvec(m,rgb);
            // Neutralize the camera's recorded white point towards display D65.
            let q=matvec(m,wb.map(|v|1./v));
            matvec([3.2404542,-1.5371385,-0.4985314,-0.969266,1.8760108,0.041556,0.0556434,-0.2040259,1.0572252],
                [x*0.95047/q[0].max(0.01),y/q[1].max(0.01),z*1.08883/q[2].max(0.01)])
        }else{std::array::from_fn(|i|rgb[i]*wb[i])};
        *pixel=image::Rgba([encode(rgb[0]),encode(rgb[1]),encode(rgb[2]),255]);
    }
    let orientation=tag(meta,274).or_else(||tag(raw,274)).filter(|x|(1..=8).contains(x)).unwrap_or(1)as u8;
    Ok((out,cw as u32,ch as u32,orientation))
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_bayer_strips_and_ignores_bad_strips() {
        let entries: [(u16,u16,u32,[u8;4]);13]=[
            (256,4,1,4u32.to_le_bytes()),(257,4,1,4u32.to_le_bytes()),(258,3,1,[16,0,0,0]),
            (259,3,1,[1,0,0,0]),(262,3,1,[35,128,0,0]),(273,4,1,170u32.to_le_bytes()),
            (274,3,1,[6,0,0,0]),(277,3,1,[1,0,0,0]),(278,4,1,4u32.to_le_bytes()),
            (279,4,1,32u32.to_le_bytes()),(33421,3,2,[2,0,2,0]),(33422,1,4,[0,1,1,2]),
            (50706,1,4,[1,4,0,0]),
        ];
        let mut d=b"II\x2a\0\x08\0\0\0".to_vec();
        d.extend_from_slice(&(entries.len()as u16).to_le_bytes());
        for (id,ty,count,value) in entries {
            d.extend_from_slice(&id.to_le_bytes());
            d.extend_from_slice(&ty.to_le_bytes());
            d.extend_from_slice(&count.to_le_bytes());
            d.extend_from_slice(&value);
        }
        d.extend_from_slice(&[0;4]);
        assert_eq!(d.len(),170);
        for y in 0..4 {
            for x in 0..4 {
                let value:u16=if (x%2,y%2)==(0,0) {65_535}else{0};
                d.extend_from_slice(&value.to_le_bytes());
            }
        }
        let (pixels,w,h,orientation)=decode(&d,4).unwrap();
        assert_eq!((w,h,orientation),(4,4,6));
        assert!(pixels.pixels().all(|p|p.0==[255,0,0,255]));
        d.pop();
        assert!(decode(&d,4).is_err());
    }
}

