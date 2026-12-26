//! Exact Triangle thumbnail filtering with a single floating-point scanline.
//! Same coefficient calculation and accumulation order as image 0.25.10,
//! but contiguous vertical source rows instead of strided per-pixel reads.
use image::RgbaImage;

fn weights(src: u32, dst: u32, out: u32) -> (usize, Vec<f32>) {
    let ratio = src as f32 / dst as f32;
    let scale = ratio.max(1.0);
    let center = (out as f32 + 0.5) * ratio;
    let left = ((center - scale).floor() as i64).clamp(0, i64::from(src)-1) as u32;
    let right = ((center + scale).ceil() as i64).clamp(i64::from(left)+1,i64::from(src)) as u32;
    let center = center - 0.5;
    let mut ws = Vec::with_capacity((right-left) as usize);
    let mut sum = 0.0f32;
    for i in left..right {
        let x = ((i as f32 - center)/scale).abs();
        let w = if x < 1.0 {1.0-x} else {0.0};
        ws.push(w); sum += w;
    }
    for w in &mut ws { *w /= sum; }
    (left as usize,ws)
}
pub(super) fn resize(src: &RgbaImage, nw: u32, nh: u32) -> Option<RgbaImage> {
    let (w,h)=src.dimensions();
    resize_bytes(src.as_raw(),w,h,nw,nh)
}
pub(super) fn resize_bytes(src: &[u8],w:u32,h:u32,nw:u32,nh:u32)->Option<RgbaImage>{
    if w==0||h==0||nw==0||nh==0||nw>w||nh>h||nw.max(nh)>256||w.max(h)>8192 {return None}
    let stride=w as usize*4;
    if src.len()!=stride.checked_mul(h as usize)?{return None}
    #[cfg(target_arch="x86_64")]
    let simd=std::is_x86_feature_detected!("avx2") && std::env::var_os("HYPERMEDIA_TEST_THUMB_SIMD").as_deref()!=Some(std::ffi::OsStr::new("0"));
    let mut row=vec![0f32;stride];
    let mut dst=RgbaImage::new(nw,nh);
    let xweights=(0..nw).map(|x|weights(w,nw,x)).collect::<Vec<_>>();
    for y in 0..nh {
        row.fill(0.0);
        let (top,wy)=weights(h,nh,y);
        for (i,weight) in wy.into_iter().enumerate() {
            let offset=(top+i)*stride;
            let src_row=&src[offset..offset+stride];
            #[cfg(target_arch="x86_64")]
            if simd {
                // CPU capability and equal slice lengths checked. No FMA:
                // separate mul/add preserves scalar rounding.
                unsafe{accumulate_avx2(&mut row,src_row,weight);}
                continue;
            }
            for (acc,&v) in row.iter_mut().zip(src_row) { *acc += f32::from(v)*weight; }
        }
        for (x,(left,wx)) in xweights.iter().enumerate() {
            let mut sums=[0.0f32;4];
            for (i,&weight) in wx.iter().enumerate() {
                let k=(left+i)*4;
                for c in 0..4 { sums[c]+=row[k+c]*weight; }
            }
            let pixel=sums.map(|v|v.clamp(0.0,255.0).round() as u8);
            dst.put_pixel(x as u32,y,image::Rgba(pixel));
        }
    }
    Some(dst)
}
#[cfg(target_arch="x86_64")]
#[target_feature(enable="avx2")]
unsafe fn accumulate_avx2(dst:&mut [f32],src:&[u8],weight:f32){
    use std::arch::x86_64::*;
    let n=src.len()/8*8;
    let ww=_mm256_set1_ps(weight);
    unsafe {
        for i in (0..n).step_by(8){
            let bytes=_mm_loadl_epi64(src.as_ptr().add(i).cast());
            let values=_mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(bytes));
            let acc=_mm256_loadu_ps(dst.as_ptr().add(i));
            _mm256_storeu_ps(dst.as_mut_ptr().add(i),_mm256_add_ps(acc,_mm256_mul_ps(values,ww)));
        }
    }
    for i in n..src.len(){dst[i]+=f32::from(src[i])*weight;}
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn exact_alpha_triangle() {
        for (w,h,nw,nh) in [(11,17,5,7),(3840,2160,256,144),(7,7,1,1),(1,32,1,12),(256,128,144,72),(257,255,256,254)] {
            let img=RgbaImage::from_fn(w,h,|x,y|image::Rgba([((x*19+y*31)%256)as u8,((x*71+y*3)%256)as u8,((x^y)%256)as u8,((x*7+y*17)%256)as u8]));
            assert_eq!(resize(&img,nw,nh).unwrap().as_raw(),image::imageops::resize(&img,nw,nh,image::imageops::FilterType::Triangle).as_raw());
        }
    }
}

// Only compute the center-crop rectangle, retaining the exact coefficients
// and per-channel addition order of the original vertical-first filter.
pub(super) struct CenterRows {
    w: u32,
    h: u32,
    from: usize,
    len: usize,
    xweights: Vec<(usize, Vec<f32>)>,
    yweights: Vec<(usize, Vec<f32>)>,
    active: std::collections::VecDeque<(usize, Vec<f32>)>,
    spare: Vec<Vec<f32>>,
    next: usize,
    row: usize,
    out: RgbaImage,
    simd: bool,
}
impl CenterRows {
    pub(super) fn new(w:u32,h:u32,nw:u32,nh:u32)->Option<Self>{
        if w==0||h==0||nw==0||nh==0||nw>w||nh>h||nw.max(nh)>256||w.max(h)>8192{return None}
        if (w,h)==(nw,nh){return None}
        let edge=nw.min(nh);
        let xs=((nw-edge)/2).saturating_sub(1);
        let ys=((nh-edge)/2).saturating_sub(1);
        let cw=nw-2*xs; let ch=nh-2*ys;
        let mut xweights=(xs..xs+cw).map(|x|weights(w,nw,x)).collect::<Vec<_>>();
        let yweights=(ys..ys+ch).map(|y|weights(h,nh,y)).collect::<Vec<_>>();
        let from=xweights.iter().map(|(l,_)|*l).min()?;
        let end=xweights.iter().map(|(l,ws)|*l+ws.len()).max()?;
        for (l,_) in &mut xweights{*l-=from;}
        #[cfg(target_arch="x86_64")]
        let simd=std::is_x86_feature_detected!("avx2") && std::env::var_os("HYPERMEDIA_TEST_THUMB_SIMD").as_deref()!=Some(std::ffi::OsStr::new("0"));
        #[cfg(not(target_arch="x86_64"))]
        let simd=false;
        Some(Self{w,h,from:from*4,len:(end-from)*4,xweights,yweights,active:Default::default(),spare:vec![],next:0,row:0,out:RgbaImage::new(cw,ch),simd})
    }
    pub(super) fn push(&mut self,src:&[u8])->Option<()>{
        if self.row>=self.h as usize||src.len()!=self.w as usize*4{return None}
        let sy=self.row;
        while self.next<self.yweights.len() && self.yweights[self.next].0==sy{
            let mut a=self.spare.pop().unwrap_or_else(||vec![0.0;self.len]);a.fill(0.0);
            self.active.push_back((self.next,a));self.next+=1;
        }
        let src=&src[self.from..self.from+self.len];
        for (i,a) in &mut self.active{
            let (top,ws)=&self.yweights[*i];
            let weight=ws[sy-*top];
            #[cfg(target_arch="x86_64")]
            if self.simd{unsafe{accumulate_avx2(a,src,weight);}continue;}
            for (acc,&v) in a.iter_mut().zip(src){*acc+=f32::from(v)*weight;}
        }
        while self.active.front().is_some_and(|(i,_)|{let(t,w)=&self.yweights[*i];*t+w.len()==sy+1}){
            let (i,a)=self.active.pop_front()?;
            for (x,(l,ws)) in self.xweights.iter().enumerate(){
                let mut sums=[0.0f32;4];for (j,&weight) in ws.iter().enumerate(){let k=(l+j)*4;for c in 0..4{sums[c]+=a[k+c]*weight;}}
                self.out.put_pixel(x as u32,i as u32,image::Rgba(sums.map(|v|v.clamp(0.0,255.0).round() as u8)));
            }
            self.spare.push(a);
        }
        self.row+=1;Some(())
    }
    pub(super) fn finish(self)->Option<RgbaImage>{
        (self.row==self.h as usize && self.next==self.yweights.len() && self.active.is_empty()).then_some(self.out)
    }
}
pub(super) fn center_resize(img:&RgbaImage,nw:u32,nh:u32)->Option<RgbaImage>{
    let (w,h)=img.dimensions();let mut rows=CenterRows::new(w,h,nw,nh)?;
    for r in img.as_raw().chunks_exact(w as usize*4){rows.push(r)?;}
    rows.finish()
}

// Exact opacity predicate without a scalar full-image alpha scan on AVX2.
pub(super) fn opaque(bytes:&[u8])->bool{
    debug_assert_eq!(bytes.len()%4,0);
    #[cfg(target_arch="x86_64")]
    if std::is_x86_feature_detected!("avx2"){return unsafe{opaque_avx2(bytes)}}
    bytes.iter().skip(3).step_by(4).all(|&a|a==255)
}
#[cfg(target_arch="x86_64")]
#[target_feature(enable="avx2")]
unsafe fn opaque_avx2(bytes:&[u8])->bool{
    use std::arch::x86_64::*;
    let n=bytes.len()/32*32;
    unsafe{
        let mask=_mm256_set1_epi32(0xff000000u32 as i32);
        for i in (0..n).step_by(32){
            let v=_mm256_loadu_si256(bytes.as_ptr().add(i).cast());
            let eq=_mm256_cmpeq_epi32(_mm256_and_si256(v,mask),mask);
            if _mm256_movemask_epi8(eq)!=-1{return false}
        }
    }
    bytes[n..].iter().skip(3).step_by(4).all(|&a|a==255)
}
