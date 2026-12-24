//! WebVTT renditions for the bounded same-origin HLS VOD reader.
use std::time::{Duration,Instant};
use anyhow::{Context as _,Result,bail,ensure};
use super::subtitles::{self,Captions,Cue,EmbeddedTrack};
use crate::look::hls_vod;

const PLAYLIST:usize=512*1024;
const SEGMENT:usize=128*1024;
const MPEG_CLOCK:u64=90_000;
const WRAP:u64=1<<33;

pub(super) fn discover(url:&str)->Vec<EmbeddedTrack> {
    let client=hls_vod::client();
    let Ok(p)=hls_vod::program(&client,url,Instant::now()+Duration::from_secs(6)) else {return Vec::new()};
    p.captions.into_iter().enumerate().map(|(index,r)|EmbeddedTrack{
        index,codec:"webvtt".into(),language:r.language,title:Some(r.name),native:true,forced:r.forced,default:r.default,
    }).collect()
}

fn timestamp_map(header:&str)->Result<Option<(f64,u64)>> {
    let mut found=None;
    for line in header.lines().skip(1).take_while(|l|!l.trim().is_empty()).take(64) {
        if let Some(m)=line.trim().strip_prefix("X-TIMESTAMP-MAP=") {
            ensure!(found.is_none(),"Ambiguous HLS caption clock.");
            let (mut local,mut ticks)=(None,None);
            for pair in m.split(',') {
                if let Some(v)=pair.trim().strip_prefix("LOCAL:") {local=subtitles::time(v);}
                if let Some(v)=pair.trim().strip_prefix("MPEGTS:") {ticks=v.parse::<u64>().ok().filter(|n|*n<WRAP);}
            }
            found=Some(local.zip(ticks).context("Malformed HLS caption clock.")?);
        }
    }
    Ok(found)
}
fn project(text:&str,origin:f64,segment:f64,duration:f64)->Result<Vec<Cue>> {
    let text=text.strip_prefix('\u{feff}').unwrap_or(text);
    let header=text.lines().next().unwrap_or_default();
    ensure!(header=="WEBVTT" || header.starts_with("WEBVTT ") || header.starts_with("WEBVTT\t"),
        "The HLS caption is not a standalone WebVTT segment.");
    let map=timestamp_map(text)?;
    let mut cues=subtitles::parse(text).unwrap_or_default();
    if let Some((local,ticks))=map {
        let wrap=WRAP as f64/MPEG_CLOCK as f64;
        let pts=ticks as f64/MPEG_CLOCK as f64;
        let delta=pts-local-origin;
        // Resolve the 33-bit wrap against the expected segment window, not wall time.
        for cue in &mut cues {
            let shift=delta+((segment-cue.start-delta)/wrap).round()*wrap;
            cue.start+=shift;
            cue.end+=shift;
        }
    }
    for cue in &mut cues {cue.start=cue.start.max(0.);}
    // A cue may be split across or duplicated in adjacent WebVTT parts. Keep
    // its authored window, but don't display text mapped to an unrelated part.
    cues.retain(|cue|cue.end>cue.start && cue.end>segment-0.05 && cue.start<segment+duration+0.05);
    Ok(cues)
}

pub(super) fn read(url:&str,ordinal:usize)->Result<Captions> {
    let client=hls_vod::client();
    let expires=Instant::now()+Duration::from_secs(20);
    let hls_vod::Program {video,captions,..}=hls_vod::program(&client,url,expires)?;
    let rendition=captions.get(ordinal).context("This HLS subtitle track is unavailable.")?;
    let (effective,source)=hls_vod::text(&client,&rendition.url,PLAYLIST,expires)?;
    let source=hls_vod::segment_list(&effective,&source,false)?;
    let mut cues=Vec::new();
    let mut offset=0.;
    let mut bytes=0usize;
    let mut video=Some(video);
    let mut clock=None;
    for (url,duration) in source.segments {
        let vtt=hls_vod::segment_text(&client,&url,SEGMENT,expires)?;
        bytes+=vtt.len();
        ensure!(bytes<=subtitles::MAX_BYTES,"HLS subtitle stream exceeds its data budget.");
        if clock.is_none() && timestamp_map(vtt.strip_prefix('\u{feff}').unwrap_or(&vtt))?.is_some() {
            clock=Some(hls_vod::clock_origin(client.clone(),video.take().context("Missing HLS video timeline.")?,expires)?);
        }
        cues.extend(project(&vtt,clock.unwrap_or(0.),offset,duration)?);
        if cues.len()>subtitles::MAX_CUES {bail!("Too many HLS subtitle cues.");}
        offset+=duration;
    }
    cues.sort_by(|a,b|a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)).then(a.text.cmp(&b.text)));
    cues.dedup_by(|a,b|(a.start-b.start).abs()<0.002 && (a.end-b.end).abs()<0.002 && a.text==b.text);
    subtitles::finish_cues(cues).map(Captions::Text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playlist_vtt_windows_use_program_time_and_mpeg_clock() {
        let first="WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:900000\n\n00:00:00.500 --> 00:00:01.000\nHLS cue\n";
        let cues=project(first,10.,0.,2.).unwrap();
        assert_eq!(cues[0].start,0.5);
        assert_eq!(cues[0].end,1.);
        let later="WEBVTT\n\n00:00:03.000 --> 00:00:03.500\nAbsolute HLS cue\n";
        let cues=project(later,0.,2.,2.).unwrap();
        assert_eq!(cues[0].start,3.);
        assert!(project(later,0.,10.,2.).unwrap().is_empty());
        assert!(project("<xml>",0.,0.,1.).is_err());
    }
}

