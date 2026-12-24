//! Antialiased resampling in the original encoded color space. Never use
//! thumbnail pixels or clamp finite floating-point HDR samples to SDR.
use anyhow::{Result,ensure};

const MAX_PIXELS:usize=8_388_608;
pub(super) fn size_ok((w,h):(usize,usize))->bool {
    (1..=8192).contains(&w) && (1..=8192).contains(&h)
        && w.checked_mul(h).is_some_and(|n|n<=MAX_PIXELS)
}

fn taps(i:usize,src:usize,dst:usize,mut take:impl FnMut(usize,f64)) {
    if src==dst {take(i,1.);return;}
    if src>dst {
        let step=src as f64/dst as f64;
        let (left,right)=(i as f64 * step,(i+1) as f64 * step);
        for j in (left.floor() as usize)..(right.ceil() as usize).min(src) {
            take(j,(right.min((j+1) as f64)-left.max(j as f64))/step);
        }
    } else {
        let point=((i as f64+0.5)*src as f64/dst as f64-0.5).clamp(0.,(src-1) as f64);
        let j=point.floor() as usize;
        take(j,1.-point.fract());
        if point.fract()>0. {take(j+1,point.fract());}
    }
}
fn zero(n:usize)->Result<Vec<[f32;4]>> {
    let mut output=Vec::new();
    output.try_reserve_exact(n)?;
    output.resize(n,[0.;4]);
    Ok(output)
}
pub(super) fn resize(
    data:&[u8], (w,h):(usize,usize), (ow,oh):(usize,usize),
    channels:usize, bytes:usize, alpha:bool,
) -> Result<Vec<u8>> {
    ensure!(size_ok((w,h)) && size_ok((ow,oh)) && matches!(bytes,1|2|4)
        && matches!((channels,alpha),(1,false)|(2,true)|(3,false)|(4,true))
        && data.len()==w*h*channels*bytes,"Unsupported JPEG XL resize geometry or raster");
    let sx_first=ow*h<=w*oh;
    let (mw,mh)=if sx_first{(ow,h)}else{(w,oh)};
    let mut tmp=zero(mw*mh)?;
    let color=channels-usize::from(alpha);
    let read=|x:usize,y:usize| {
        let offset=(y*w+x)*bytes*channels;
        let mut p=[0f32;4];
        for (c,s) in p.iter_mut().enumerate().take(channels) {
            let at=offset+c*bytes;
            *s=match bytes {
                1=>f32::from(data[at])/255.,
                2=>f32::from(u16::from_ne_bytes(data[at..at+2].try_into().unwrap()))/65535.,
                _=>f32::from_ne_bytes(data[at..at+4].try_into().unwrap()),
            };
        }
        p
    };
    for y in 0..mh {
        for x in 0..mw {
            let mut accum=[0f64;4];
            let mut valid=true;
            let mut add=|j:usize,weight:f64| {
                let p=if sx_first{read(j,y)}else{read(x,j)};
                let a=if alpha{p[color]}else{1.};
                if !(0. ..=1.).contains(&a) || p[..color].iter().any(|v|!v.is_finite()) {valid=false;return;}
                for c in 0..color{ accum[c]+=f64::from(p[c])*f64::from(a)*weight; }
                if alpha { accum[color]+=f64::from(a)*weight; }
            };
            if sx_first {taps(x,w,ow,&mut add);}else{taps(y,h,oh,&mut add);}
            ensure!(valid,"JPEG XL resize needs finite colors and normalized alpha");
            tmp[y*mw+x]=accum.map(|v|v as f32);
        }
    }
    let mut out=Vec::new();
    out.try_reserve_exact(ow*oh*channels*bytes)?;
    for y in 0..oh {
        for x in 0..ow {
            let mut sum=[0f64;4];
            let mut add=|j:usize,weight:f64| {
                let p=if sx_first{tmp[j*mw+x]}else{tmp[y*mw+j]};
                for c in 0..channels {sum[c]+=f64::from(p[c])*weight;}
            };
            if sx_first {taps(y,h,oh,&mut add);}else{taps(x,w,ow,&mut add);}
            let a=if alpha{sum[color].clamp(0.,1.)}else{1.};
            for (c,v) in sum.iter().enumerate().take(channels) {
                let v=if alpha && c==color {a} else if a>0. {*v/a} else {0.};
                match bytes {
                    1=>out.push((v.clamp(0.,1.)*255.).round() as u8),
                    2=>out.extend_from_slice(&((v.clamp(0.,1.)*65535.).round() as u16).to_ne_bytes()),
                    _=>{
                        let v=v as f32;
                        ensure!(v.is_finite(),"JPEG XL resize exceeded finite Float32 color");
                        out.extend_from_slice(&v.to_ne_bytes());
                    }
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn shrinks_in_hdr_precision_and_filters_straight_alpha_without_fringe()->Result<()>{
        let f=[-1.,1.,3.,5.].map(f32::to_ne_bytes).concat();
        let v=resize(&f,(4,1),(2,1),1,4,false)?;
        assert_eq!(v,[0.,4.].map(f32::to_ne_bytes).concat());
        let rgba=[255,0,0,255,0,0,255,0];
        assert_eq!(resize(&rgba,(2,1),(1,1),4,1,true)?,[255,0,0,128]);
        Ok(())
    }
}

