use rf_player::{Frame, Planes, to_bgra};
use filmcraft_frame::Chroma;
use filmcraft_color::{ColorInfo, Matrix, Range};
use std::{sync::Arc, time::Instant, hint::black_box};
mod prior;
fn make(w:u32,h:u32,chroma:Chroma,bits:u32,matrix:Matrix,range:Range)->Frame {
    let (x,y)=chroma.shifts();
    let cw=w.div_ceil(1<<x);let ch=h.div_ceil(1<<y);
    let mut seed=3672u32;
    let mut next=move || {seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);seed>>8};
    let planes=if bits==8 {
        Planes::Yuv8{planes:[w*h,cw*ch,cw*ch].map(|n|Arc::new((0..n).map(|_| next() as u8).collect())),chroma,alpha:None}
    } else {
        Planes::Yuv16{planes:[w*h,cw*ch,cw*ch].map(|n|Arc::new((0..n).map(|_|(next() & ((1<<bits)-1)) as u16).collect())),chroma,alpha:None,bits}
    };
    let mut color=ColorInfo::REC709; color.matrix=matrix;color.range=range;
    Frame{width:w,height:h,planes,color,pts:0.}
}
fn main(){
  let mut tests=0;
  for (w,h) in [(1,1),(12,7),(65,39),(127,64)]{
    for chroma in [Chroma::C420,Chroma::C422,Chroma::C444] {
      for bits in [8,10,12]{
        for matrix in [Matrix::Bt601,Matrix::Bt709,Matrix::Bt2020Ncl]{
          for range in [Range::Limited,Range::Full]{
            let f=make(w,h,chroma,bits,matrix,range);
            for (ow,oh) in [(w,h),(23,31),(w/2+1,h/2+1),(w+5,h+7)]{
                assert_eq!(prior::to_bgra(&f,ow,oh),to_bgra(&f,ow,oh));
                tests+=1;
            }
          }
        }
      }
    }
  }
  println!("{tests} byte-exact color/geometry combinations");
  let f=make(3840,2160,Chroma::C420,10,Matrix::Bt709,Range::Limited);
  for (w,h) in [(1280,720),(1920,1080),(3840,2160)]{
    let mut a=Vec::new();let mut b=Vec::new();
    assert_eq!(prior::to_bgra(&f,w,h),to_bgra(&f,w,h));
    for n in 0..18{
      let time=|fcn:fn(&Frame,u32,u32)->Vec<u8>|{
        let t=Instant::now();black_box(fcn(black_box(&f),w,h));t.elapsed().as_secs_f64()*1000.
      };
      if n%2==0{a.push(time(prior::to_bgra));b.push(time(to_bgra));}
      else{b.push(time(to_bgra));a.push(time(prior::to_bgra));}
    }
    a.sort_by(f64::total_cmp);b.sort_by(f64::total_cmp);
    println!("{w}x{h} prior {:.3} ms candidate {:.3} ms",a[9],b[9]);
  }
}
