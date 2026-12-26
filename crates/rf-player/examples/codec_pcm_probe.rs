use std::{path::Path,io::Write,time::Instant};
fn main()->anyhow::Result<()>{
    let a:Vec<String>=std::env::args().collect();let file=Path::new(&a[1]);let rate:u32=a[2].parse()?;let mode=&a[3];let n:usize=a[4].parse()?;
    let mut total=0.;let mut samples=0usize;let mut duration=0.;
    let mut out=if a[5]!="-" {Some(std::io::BufWriter::new(std::fs::File::create(&a[5])?))}else{None};
    for i in 0..n{let t=Instant::now();let m=rf_player::open(file)?;duration=m.duration();let end=(duration*f64::from(rate)).ceil() as i64;
        let requests:Vec<_>=if mode=="forward" {(0..end.min(i64::from(rate)*10)).step_by(1024).map(|j|(j,1024)).collect()} else if mode=="long" {let cap=end.min(i64::from(rate)*120);let mut r:Vec<_>=(0..cap).step_by(1024).map(|j|(j,1024)).collect();r.extend([(0,1024),(cap/4,2048),(cap-40000,1024),(cap/2,4096),(0,1024)]);r}
        else{vec![(-77,1024),(0,17),(1,1024),(959,2001),(960,1024),(30700,1024),(end/2,2048),(end/2-500,1024),(1024,1024),(end-300,1024),(end-1,2048),(end+5,240),(0,1024),(end/4,4096),(0,1024)]};
        samples=0;
        for (p,count) in requests {let a=m.audio(p,count,rate)?;samples+=a.len();if i==0{if let Some(ref mut f)=out {for s in &a{f.write_all(&s.to_le_bytes())?;}}}std::hint::black_box(a);}
        total+=t.elapsed().as_secs_f64();
    }
    println!("ok duration={duration} samples={samples} ms={:.3}",1000.*total);Ok(())
}
