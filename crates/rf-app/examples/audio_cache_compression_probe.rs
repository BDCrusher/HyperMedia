use std::{path::Path,time::Instant};
#[derive(Clone,Copy,Debug)]
enum Method { Raw, Shuffle, XorShuffle }
fn encode(samples:&[f32],method:Method,buf:&mut Vec<u8>){
    let n=samples.len();buf.resize(n*4,0);
    let mut prev=0u32;
    for (i,&v) in samples.iter().enumerate(){
        let bits=v.to_bits();
        let code=if matches!(method,Method::XorShuffle){let c=bits^prev;prev=bits;c}else{bits};
        let bytes=code.to_le_bytes();
        if matches!(method,Method::Raw){buf[i*4..i*4+4].copy_from_slice(&bytes)}
        else{for j in 0..4{buf[j*n+i]=bytes[j]}}
    }
}
fn verify(samples:&[f32],method:Method,buf:&[u8])->bool{
    let n=samples.len();if buf.len()!=n*4{return false}
    let mut prev=0u32;
    for (i,&v) in samples.iter().enumerate(){
        let bytes=if matches!(method,Method::Raw){[buf[i*4],buf[i*4+1],buf[i*4+2],buf[i*4+3]]}else{[buf[i],buf[n+i],buf[2*n+i],buf[3*n+i]]};
        let mut code=u32::from_le_bytes(bytes);
        if matches!(method,Method::XorShuffle){code^=prev;prev=code;}
        if code!=v.to_bits(){return false}
    }
    true
}
fn main()->anyhow::Result<()> {
    for file in std::env::args().skip(1){
        let media=rf_player::open(Path::new(&file))?;
        for method in [Method::Raw,Method::Shuffle,Method::XorShuffle]{
            let mut c=zstd::bulk::Compressor::new(1)?;
            let mut d=zstd::bulk::Decompressor::new()?;
            let mut temp=Vec::new();let mut raw=0usize;let mut stored=0usize;let mut blocks=0usize;
            let mut encode_ms=0.;let mut decode_ms=0.;let mut max_ms=0.0f64;
            let n=(media.duration().min(120.0)*48000.0) as i64;
            for at in (0..n).step_by(960){
                let pcm=media.audio(at,960.min((n-at) as usize),48000)?;
                let t=Instant::now();encode(&pcm,method,&mut temp);let compressed=c.compress(&temp)?;
                let e=t.elapsed().as_secs_f64()*1000.;encode_ms+=e;max_ms=max_ms.max(e);
                let t=Instant::now();let decoded=d.decompress(&compressed,temp.len())?;
                anyhow::ensure!(verify(&pcm,method,&decoded),"non-exact block");
                decode_ms+=t.elapsed().as_secs_f64()*1000.;
                raw+=temp.len();stored+=compressed.len().min(temp.len());blocks+=1;
            }
            println!("{},{:?},{},{:.3},{:.3},{:.2},{:.2},{:.3}",Path::new(&file).file_name().unwrap_or_default().to_string_lossy(),method,blocks,raw as f64/1048576.,stored as f64/1048576.,encode_ms,decode_ms,max_ms);
        }
    }
    Ok(())
}
