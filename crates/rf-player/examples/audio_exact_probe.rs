use std::{path::Path, time::Instant};
fn hash(h:&mut u64,s:&[f32]) {
    for x in s { *h^=u64::from(x.to_bits()); *h=h.wrapping_mul(0x100000001b3); }
}
fn main()->anyhow::Result<()>{
    for file in std::env::args().skip(1) {
        let m=rf_player::open(Path::new(&file))?;
        let name=Path::new(&file).file_name().unwrap().to_string_lossy();
        for rate in [48000,44100,96000,32000] {
            let end=(m.duration()*f64::from(rate)).ceil() as i64;
            let mut sums=Vec::new();
            let mut times=Vec::new();
            for mode in 0..2 {
                let mut h=0xcbf29ce484222325u64;
                let mut elapsed=0.0;let mut count=0usize;
                let requests:Vec<_>=if mode==0{
                    (0..end.min(i64::from(rate)*10)).step_by(1024).map(|i|(i,1024)).collect()
                }else{vec![(-77,1024),(0,17),(1,1024),(959,2001),(960,1024),(30700,1024),
                    (end/2,2048),(end/2-500,1024),(1024,1024),(end-300,1024),(end-1,2048),
                    (end+5,240),(0,1024),(end/4,4096),(0,1024)]};
                for (start,frames) in requests{
                    let t=Instant::now();let a=m.audio(start,frames,rate)?;elapsed+=t.elapsed().as_secs_f64()*1000.;
                    count+=a.len();hash(&mut h,&a);
                }
                sums.push(format!("{h:016x}/{count}"));times.push(format!("{elapsed:.4}"));
            }
            println!("{name},{rate},{},{},{}",sums.join(","),times[0],times[1]);
        }
    }
    Ok(())
}
