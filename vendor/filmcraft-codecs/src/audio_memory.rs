//! Audio packet cache experiment. Keep exact packet data and interpolation.
/// Verified common audio-only lossless container routes. Other profiles and
/// all video-containing files retain the previous cache and copy behavior.
pub(crate) fn lossless_default(audio_only: bool, codec: bool, channels: u32, rate: u32) -> bool {
    if !audio_only || !codec || !(1..=2).contains(&channels) || !matches!(rate,44100|48000) { return false; }
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*OFF.get_or_init(|| std::env::var_os("HYPERMEDIA_TEST_LOSSLESS_DEFAULT_OFF").as_deref() == Some(std::ffi::OsStr::new("1")))
}
/// Test a byte ceiling as well as the packet-count ceiling. This makes the
/// retained PCM budget independent of track channel count or frame size.
pub(crate) fn lossless_byte_budget(audio_only:bool, lossless:bool, channels:u32, rate:u32)->Option<usize> {
    if !audio_only || !lossless {return None;}
    static LIMIT:std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    if let Some(n)=*LIMIT.get_or_init(||std::env::var("HYPERMEDIA_TEST_AUDIO_LOSSLESS_BYTES_KIB").ok()
        .and_then(|v|v.parse::<usize>().ok()).filter(|n|(512..=4096).contains(n)).map(|n|n*1024)) {return Some(n)}
    static OFF:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    if *OFF.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_BYTE_BUDGET_DEFAULT_OFF").as_deref()==Some(std::ffi::OsStr::new("1")) || std::env::var_os("HYPERMEDIA_TEST_LOSSLESS_DEFAULT_OFF").as_deref()==Some(std::ffi::OsStr::new("1"))) {return None}
    // The tested audio-only FLAC/ALAC profiles: mono to eight channels, up to 192 kHz.
    if (1..=8).contains(&channels) && (8000..=192000).contains(&rate){Some(512*1024)}else{None}
}
pub(crate) fn decoded_packet_bytes(pcm:&Vec<Vec<f32>>)->usize {
    pcm.iter().fold(pcm.capacity().saturating_mul(std::mem::size_of::<Vec<f32>>()), |sum,c| {
        sum.saturating_add(c.capacity().saturating_mul(std::mem::size_of::<f32>()))
    })
}
pub(crate) fn packet_limit(audio_only:bool,lossless:bool)->usize {
    if !audio_only {return 4096;}
    static LOSSLESS:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    if lossless && *LOSSLESS.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_AUDIO_LOSSLESS_CAP").as_deref()==Some(std::ffi::OsStr::new("1"))){return 256;}
    static LIMIT:std::sync::OnceLock<usize>=std::sync::OnceLock::new();
    *LIMIT.get_or_init(||std::env::var("HYPERMEDIA_TEST_AUDIO_PACKET_CACHE_MAX").ok()
        .and_then(|v|v.parse::<usize>().ok()).filter(|n|(64..=4096).contains(n)).unwrap_or(4096))
}
pub(crate) fn window_copy()->bool {
    static ENABLED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    *ENABLED.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_AUDIO_WINDOW_COPY").as_deref()==Some(std::ffi::OsStr::new("1")))
}
pub(crate) fn copy_span(dst:&mut[f32],src:&[f32],packet_start:i64,window_start:i64) {
    if src.is_empty()||dst.is_empty(){return;}
    // Only take the fast path where the old saturated index arithmetic is exactly linear.
    if let Ok(last)=i64::try_from(src.len()-1)
        && let Some(end)=packet_start.checked_add(last)
        && let Some(offset)=packet_start.checked_sub(window_start)
        && end.checked_sub(window_start).is_some()
    {
        let src_start=usize::try_from(offset.saturating_neg().max(0)).unwrap_or(usize::MAX);
        let dst_start=usize::try_from(offset.max(0)).unwrap_or(usize::MAX);
        let count=src.len().saturating_sub(src_start).min(dst.len().saturating_sub(dst_start));
        if count!=0 {dst[dst_start..dst_start+count].copy_from_slice(&src[src_start..src_start+count]);}
    } else {
        for (k,v) in src.iter().enumerate(){
            let pos=packet_start.saturating_add(k as i64).saturating_sub(window_start);
            if pos>=0 && (pos as usize)<dst.len(){dst[pos as usize]=*v;}
        }
    }
}
#[cfg(test)]
mod tests {
 use super::*;
 #[test] fn span_matches_exact_bit_patterns_and_overlap(){
  let src=[f32::from_bits(0x80000000),f32::from_bits(0x7fc00001),1.,-0.5,0.75,0.0,3.];
  for start in [-20,-4,0,1,5,20,i64::MAX-2,i64::MIN] {for window in [-9,0,3,21,i64::MIN,i64::MAX]{
   let mut old=[88f32;8];let mut new=old;
   for(k,v)in src.iter().enumerate(){let pos=start.saturating_add(k as i64).saturating_sub(window);if pos>=0 &&(pos as usize)<old.len(){old[pos as usize]=*v;}}
   copy_span(&mut new,&src,start,window);assert_eq!(old.map(f32::to_bits),new.map(f32::to_bits));
  }}
 }
}

// Preserve the old interpolation exactly at a native rate, without allocating
// another planar output. The gathered window already includes the lookahead
// sample. Iterate forwards so the next raw sample has not been overwritten.
pub(crate) fn indexed_window_inplace(rate:u32,source_rate:u32,start:i64,frames:usize,lo:usize,count:usize)->bool {
    static ENABLED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    rate!=0 && rate==source_rate && start>=0
        && usize::try_from(start).ok()==Some(lo)
        && (count as u64)<=(1u64<<53)
        && i64::try_from(frames).ok().and_then(|n|start.checked_add(n)).is_some_and(|end|end<=(1i64<<53))
        && *ENABLED.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_AUDIO_INDEX_INPLACE").as_deref()==Some(std::ffi::OsStr::new("1")))
}
pub(crate) fn finish_indexed_window(mut window:Vec<Vec<f32>>,rate:u32,frames:usize)->filmcraft_frame::AudioBuffer {
    for samples in &mut window {
        let n=frames.min(samples.len());
        let pairs=n.min(samples.len().saturating_sub(1));
        for i in 0..pairs {
            let a=samples[i];
            let b=samples[i+1];
            samples[i]=a+(b-a)*0.0;
        }
        if pairs<n {
            let a=samples[pairs];
            samples[pairs]=a+(a-a)*0.0;
        }
        samples.resize(frames,0.0);
    }
    filmcraft_frame::AudioBuffer{sample_rate:rate,channels:window}
}
#[cfg(test)]
#[test]
fn indexed_window_keeps_same_rate_interpolation_and_tail() {
    let values=[0.25,-0.0,0.0,-0.75,1.0,0.5];
    for len in 1..=values.len() {
        for frames in 1..=values.len()+2 {
            let base=values[..len].to_vec();
            let expected=(0..frames).map(|i| match base.get(i) {
                Some(&a)=>{let b=base.get(i+1).copied().unwrap_or(a);(a+(b-a)*0.0f32).to_bits()},
                None=>0.0f32.to_bits(),
            }).collect::<Vec<_>>();
            let out=finish_indexed_window(vec![base],48000,frames);
            assert_eq!(out.channels[0].iter().map(|x|x.to_bits()).collect::<Vec<_>>(),expected);
        }
    }
}


