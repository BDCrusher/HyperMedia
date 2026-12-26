use std::{path::Path,io::Write,time::Instant};
fn main()->anyhow::Result<()> {
    let a:Vec<String>=std::env::args().collect();
    let max:u32=a[2].parse()?;let n:usize=a[3].parse()?;
    let path=Path::new(&a[1]);let t=Instant::now();
    let mut shape=(0,0,0);
    for i in 0..n {
        let d=rf_win::look::decode::decode_picture(path,max)?;
        let frame=&d.frames[0].0;
        shape=(frame.width,frame.height,d.frames.len());
        if i==0 && a[4]!="-" {std::fs::File::create(&a[4])?.write_all(&frame.data)?;}
        std::hint::black_box(d);
    }
    println!("ok w={} h={} frames={} ms={:.3}",shape.0,shape.1,shape.2,t.elapsed().as_secs_f64()*1000.0);
    Ok(())
}
