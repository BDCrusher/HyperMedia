//! Streaming PCM -> Ogg Opus. The source decoder is the same one used for local playback.
use anyhow::{Context, Result, ensure};
use opus_pure::{Application, MAX_PACKET_BYTES, OggOpusWriter, OpusEncoder, OpusHead, OpusTags};
use std::{fs, io::{BufWriter, Write}, path::Path, time::{Duration, Instant}};

const RATE: u32 = 48_000;
const FRAME: usize = RATE as usize / 50;
const READ_FRAMES: usize = FRAME * 25;
const MAX_AUDIO_FRAMES: usize = RATE as usize * 2 * 60 * 60;

struct AudioSpec {
    large:bool,
    bitrate:Option<u16>,
    samples: usize,
    channels: usize,
    source_rate: u32,
}

fn encode<W: Write>(
    sink: W, spec: AudioSpec, tags: OpusTags,
    mut read: impl FnMut(usize, usize) -> Result<Vec<f32>>,
) -> Result<W> {
    ensure!(spec.samples>0 && (spec.large || spec.samples<=MAX_AUDIO_FRAMES), "Opus export needs a nonempty audio file up to two hours");
    ensure!((1..=2).contains(&spec.channels), "Built-in Opus export supports mono and stereo");
    ensure!((8_000..=384_000).contains(&spec.source_rate), "Unsupported source audio sample rate");
    let channels=spec.channels;
    let mut encoder=OpusEncoder::new(RATE as i32,channels,Application::Audio)?;
    encoder.bitrate_bps=spec.bitrate.map_or(if channels==1 {80_000}else{144_000},|v|i32::from(v.clamp(24,256))*1000);
    let head=OpusHead::for_encoder(&encoder,spec.source_rate);
    let skip=usize::from(head.pre_skip);
    let mut writer=OggOpusWriter::with_tags(sink,head,tags)?;
    let mut packet=vec![0;MAX_PACKET_BYTES];
    let stride=FRAME*channels;
    let mut partial=vec![0.0;stride];
    let mut tail_samples=0;
    let mut start=0;
    let deadline=Instant::now()+Duration::from_secs(45*60);

    while start<spec.samples {
        ensure!(spec.large || Instant::now()<deadline,"Opus export exceeded its time limit");
        let wanted=(spec.samples-start).min(READ_FRAMES);
        let mut chunk=read(start,wanted).context("Couldn't decode source audio for Opus export")?;
        ensure!(chunk.len()%channels==0 && chunk.len()<=wanted*channels,"Decoder returned invalid audio");
        let frames=chunk.len()/channels;
        // Except for a short final buffer, report a decoder gap rather than advertising
        // a successful encode of truncated audio. READ_FRAMES is an exact frame multiple.
        ensure!(frames==wanted || (wanted==spec.samples-start && wanted-frames<=FRAME),"Decoder returned incomplete audio");
        for x in &mut chunk {
            *x=if x.is_finite(){x.clamp(-1.,1.)}else{0.};
        }
        let mut blocks=chunk.chunks_exact(stride);
        for block in &mut blocks {
            let n=encoder.encode(block,FRAME,&mut packet)?;
            writer.write_packet(&packet[..n])?;
        }
        let tail=blocks.remainder();
        if !tail.is_empty(){
            tail_samples=tail.len();
            partial[..tail_samples].copy_from_slice(tail);
        }
        start+=frames;
        if frames<wanted {break;}
    }
    ensure!(start>0,"Decoded no source audio");
    // Ogg granules count decoded output at 48 kHz, including the encoder's delay.
    // Flush its final delayed audio, then mark the actual final granule so the
    // decoder removes only padding, not music. (RFC 7845 §4.2 and §4.4.)
    let final_granule=(start+skip) as i64;
    let mut left=tail_samples/channels+skip;
    while left>0 {
        let n=encoder.encode(&partial,FRAME,&mut packet)?;
        if left<=FRAME {
            let tail=u32::try_from(final_granule-writer.granule())?;
            ensure!((1..=FRAME as u32).contains(&tail),"Invalid Opus ending sample count");
            writer.write_packet_with_duration(&packet[..n],tail)?;
        } else {
            writer.write_packet(&packet[..n])?;
        }
        left=left.saturating_sub(FRAME);
        partial.fill(0.0);
    }
    ensure!(writer.granule()==final_granule,"Opus export ended at the wrong position");
    Ok(writer.finish()?)
}

fn comments(mut result:OpusTags, metadata:&[(String,String)]) -> OpusTags {
    for (name,value) in metadata.iter().take(24) {
        let text:String=value.trim().chars().filter(|c|!c.is_control()).take(1024).collect();
        if !text.is_empty(){let _=result.push(name,&text);}
    }
    result
}

pub(super) fn export(source:&Path,output:&Path,metadata:&[(String,String)],large:bool,bitrate:Option<u16>)->Result<()> {
    let media=rf_player::open(source).context("The built-in audio decoder could not open this file")?;
    let info=media.info().audio().context("This file has no readable audio stream")?;
    let length=(media.duration()*RATE as f64).round();
    ensure!(length.is_finite() && length>=1. && length<(i64::MAX as f64-5000.) && (large || length<=MAX_AUDIO_FRAMES as f64),"Opus export needs a nonempty audio file up to two hours");
    let spec=AudioSpec{large,bitrate,samples:length as usize,channels:info.channels as usize,source_rate:info.sample_rate};
    let sink=BufWriter::new(fs::OpenOptions::new().write(true).create_new(true).open(output)?);
    super::conversion_ui::check_conversion_disk(output)?;
    let mut disk_checked=Instant::now();
    let mut sink=encode(sink,spec,comments(OpusTags::new(),metadata),|start,frames|{
        if disk_checked.elapsed()>=Duration::from_secs(1){super::conversion_ui::check_conversion_disk(output)?;disk_checked=Instant::now();}
        media.audio(start as i64,frames,RATE)
    })?;
    sink.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{MAX_PACKET_SAMPLES,OggOpusReader,Trim};
    use std::io::Cursor;

    fn decode(bytes:Vec<u8>)->(Vec<f32>,usize,OpusTags){
        let mut ogg=OggOpusReader::new(Cursor::new(bytes)).unwrap();
        let ch=ogg.head().channel_count as usize;
        let mut trim=Trim::new(ogg.head(), RATE as i32,ch).unwrap();
        let mut d=ogg.head().decoder(RATE as i32).unwrap();
        let tags=ogg.tags().clone();
        let mut buffer=vec![0.;MAX_PACKET_SAMPLES*ch];
        let mut out=Vec::new();
        for packet in ogg.packets(){
            let packet=packet.unwrap();
            let frames=d.decode(&packet.data,MAX_PACKET_SAMPLES,&mut buffer).unwrap();
            out.extend_from_slice(trim.keep(&packet,&buffer[..frames*ch]));
        }
        (out,ch,tags)
    }

    #[test]
    fn gapless_odd_short_and_stream_chunk_lengths() {
        for n in [1,137,647,648,649,959,960,961,READ_FRAMES-1,READ_FRAMES,READ_FRAMES+113] {
            let spec=AudioSpec{large:false,bitrate:None,samples:n,channels:1,source_rate:44_100};
            let tags=comments(OpusTags::new(),&[("TITLE".into(),"Cold \0 Night".into())]);
            let bytes=encode(Vec::new(),spec,tags,|s,f|Ok((s..s+f).map(|i|(i as f32*0.07).sin()*0.5).collect())).unwrap();
            let (out,ch,tags)=decode(bytes);
            assert_eq!(ch,1);
            assert_eq!(out.len(),n,"audio length must be exact");
            assert_eq!(tags.get("TITLE"),Some("Cold  Night"));
        }
    }

    #[test]
    fn stable_stereo_channels_and_short_final_read() {
        let spec=AudioSpec{large:false,bitrate:None,samples:READ_FRAMES+31,channels:2,source_rate:48_000};
        let bytes=encode(Vec::new(),spec,OpusTags::new(),|s,f|{
            let actual=if s>0 {f-4}else{f};
            Ok((s..s+actual).flat_map(|i|[(i as f32*0.04).sin()*0.6,0.]).collect())
        }).unwrap();
        let (out,ch,_)=decode(bytes);
        assert_eq!(ch,2);
        assert_eq!(out.len(),(READ_FRAMES+27)*2);
        let energy=|offset|out.chunks_exact(2).map(|c|c[offset]*c[offset]).sum::<f32>();
        assert!(energy(0)>3000. && energy(1)<energy(0)*0.02);
    }

    #[test]
    fn rejects_surround_and_does_not_report_a_truncated_intermediate_read() {
        let spec=AudioSpec{large:false,bitrate:None,samples:READ_FRAMES+200,channels:1,source_rate:48_000};
        assert!(encode(Vec::new(),spec,OpusTags::new(),|_,f|Ok(vec![0.;f-2])).is_err());
        let spec=AudioSpec{large:false,bitrate:None,samples:33,channels:6,source_rate:48_000};
        assert!(encode(Vec::new(),spec,OpusTags::new(),|_,_|unreachable!()).is_err());
    }
}

