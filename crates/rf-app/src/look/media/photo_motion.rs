
use super::*;
use anyhow::{Context as _, ensure};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Mutex;

/// Immutable file handle plus a bounded view of the declared video payload.
/// The decoder cannot seek into the accompanying still image.
pub(super) struct MotionClip {
    file: Mutex<File>,
    start: u64,
    length: u64,
}

impl MotionClip {
    pub(super) fn open(path: &Path) -> anyhow::Result<Self> {
        let mut file=File::open(path)?;
        let len=file.metadata()?.len();
        let jpeg_prefix=read_jpeg_xmp(&mut file)?;
        let xml=String::from_utf8_lossy(&jpeg_prefix);
        let length=motion_video_length(&xml).context("No supported embedded Motion Photo video")?;
        ensure!((24..=128*1024*1024).contains(&length) && len>length+2,"Invalid motion clip size");
        let clip=Self {file:Mutex::new(file),start:len-length,length};
        ensure!(valid_mp4_layout(length,|offset,buf|clip.read_at(offset,buf)),"Embedded video has invalid MP4 boundaries");
        Ok(clip)
    }

    fn read_at(&self, offset:u64, out:&mut [u8])->io::Result<()> {
        if offset.checked_add(out.len() as u64).is_none_or(|end|end>self.length) {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof,"Outside Motion Photo video"));
        }
        let mut file=self.file.lock().map_err(|_|io::Error::other("Motion Photo read lock failed"))?;
        file.seek(SeekFrom::Start(self.start+offset))?;
        file.read_exact(out)
    }

    pub(super) fn bytes(self)->anyhow::Result<Vec<u8>> {
        let mut out=vec![0;self.length as usize];
        self.read_at(0,&mut out)?;
        Ok(out)
    }

    fn into_media(self)->anyhow::Result<rf_player::Media> {
        let media=rf_player::open_random_access("Motion Photo.mp4",self.length,move |offset,out|self.read_at(offset,out))?;
        let track=media.info().video.as_ref().context("Motion Photo has no video track")?;
        ensure!(track.width>0 && track.height>0 && track.width<=4096 && track.height<=4096,
            "Motion Photo dimensions exceed the 4096-pixel playback limit");
        let seconds=media.info().duration.seconds();
        ensure!(seconds.is_finite() && seconds>0. && seconds<=120.,"Motion Photo video exceeds the two-minute playback limit");
        Ok(media)
    }
}

fn valid_mp4_layout(length:u64,mut read:impl FnMut(u64,&mut [u8])->io::Result<()>)->bool {
    let(mut at,mut moov,mut mdat)=(0u64,false,false);
    // Limit atom walks even for files made of only tiny boxes.
    for _ in 0..4096 {
        if at==length {return moov && mdat;}
        let mut header=[0;8];
        if length-at<8 || read(at,&mut header).is_err() {return false;}
        let tag=&header[4..];
        if at==0 && tag!=b"ftyp" { return false; }
        let mut size=u64::from(u32::from_be_bytes(header[..4].try_into().unwrap()));
        let mut base=8;
        if size==1 {
            let mut bytes=[0;8];
            if length-at<16 || read(at+8,&mut bytes).is_err(){return false;}
            size=u64::from_be_bytes(bytes);
            base=16;
        }else if size==0{size=length-at;}
        if !(base..=length-at).contains(&size){return false;}
        moov|=tag==b"moov" && size>base;
        mdat|=tag==b"mdat" && size>base;
        at+=size;
    }
    false
}

impl MediaApp {
    pub(super) fn play_motion_photo(&mut self,cx:&mut Context<Self>) {
        use crate::look::viewers::video;
        if self.photo_view.tools.stop_motion() {cx.notify();return;}
        let Some((path,Photo::Ready(_)))=&self.photo else{return;};
        if !path.is_absolute() || crate::look::stream::is_network(path) {return;}
        let path=path.clone();
        let input=path.clone();
        let job=cx.background_spawn(async move{MotionClip::open(&input)?.into_media()});
        let tools=&mut self.photo_view.tools;
        tools.close();
        tools.slideshow=None;
        tools.frameless=false;
        tools.motion_loading=Some(cx.spawn(async move |this,cx| {
            let result=job.await;
            let _=this.update(cx,|this,cx| {
                if !this.photo.as_ref().is_some_and(|(current,_)|current==&path)
                    || this.page!=super::super::super::Page::Images || this.expanded {return;}
                let tools=&mut this.photo_view.tools;
                tools.motion_loading=None;
                match result {
                    Ok(media)=>{
                        let opened=video::open_virtual_media(Ok(media),"Motion Photo".into());
                        tools.motion_muted=true;
                        tools.motion_video=Some(cx.new(|cx|video::MediaView::embedded(path,opened,0.75,true,false,cx)));
                    }
                    Err(error)=>this.message=Some(format!("Motion Photo: {error}").into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn motion_photo_bar(&self,p:Palette,cx:&mut Context<Self>)->Option<AnyElement> {
        let tools=&self.photo_view.tools;
        let loading=tools.motion_loading.is_some();
        let clip=tools.motion_video.as_ref().cloned();
        if !loading && clip.is_none(){return None;}
        let mut row=h_flex().w_full().flex_shrink_0().items_center().gap_2().px_2().py_1().bg(p.toolbar_bg)
            .child(div().flex_1().child(if loading {"Opening Motion Photo…"} else {"Motion Photo"}));
        if clip.is_some(){
            row=row.child(press_button("photo-motion-toggle",self,cx).small().label("Play / pause")
                .on_click(cx.listener(|this,_,_,cx|if let Some(clip)=&this.photo_view.tools.motion_video {
                    clip.update(cx,|clip,cx|clip.toggle_play(cx));
                })))
                .child(press_button("photo-motion-restart",self,cx).small().label("Replay")
                    .on_click(cx.listener(|this,_,_,cx|if let Some(clip)=&this.photo_view.tools.motion_video {
                        clip.update(cx,|clip,cx|clip.resume_from(0.,cx));
                    })))
                .child(press_button("photo-motion-mute",self,cx).small().label(if tools.motion_muted {"Unmute"} else {"Mute"})
                    .on_click(cx.listener(|this,_,_,cx|{
                        let tools=&mut this.photo_view.tools;
                        tools.motion_muted^=true;
                        if let Some(clip)=&tools.motion_video {
                            clip.update(cx,|clip,cx|clip.set_embedded_audio(0.75,tools.motion_muted,cx));
                        }
                        cx.notify();
                    })));
        }
        Some(row.child(press_button("photo-motion-stop",self,cx).small().label("Back to still image")
            .on_click(cx.listener(|this,_,_,cx|{this.photo_view.tools.stop_motion();cx.notify();}))).into_any_element())
    }
}

fn read_jpeg_xmp(file:&mut File)->anyhow::Result<Vec<u8>> {
    const MAX_HEADER:u64=1024*1024;
    let mut start=[0;2];
    file.read_exact(&mut start)?;
    ensure!(start==[0xff,0xd8],"Source is not a JPEG");
    let mut at=2;
    let mut output=Vec::new();
    let mut byte=[0;1];
    for _ in 0..4096 {
        if at>=MAX_HEADER{break;}
        file.read_exact(&mut byte)?;
        at+=1;
        if byte[0]!=0xff {break;}
        while byte[0]==0xff {
            if at>=MAX_HEADER{return Ok(output);}
            file.read_exact(&mut byte)?;
            at+=1;
        }
        let marker=byte[0];
        if matches!(marker,0xda|0xd9) {break;}
        let mut size=[0;2];
        file.read_exact(&mut size)?;
        let size=u16::from_be_bytes(size) as u64;
        ensure!(size>=2,"Malformed JPEG segments");
        at+=size;
        if at>MAX_HEADER{break;}
        let payload=(size-2) as usize;
        if marker==0xe1 {
            let mut segment=vec![0;payload];
            file.read_exact(&mut segment)?;
            if let Some(xmp)=segment.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0") {
                output.extend_from_slice(xmp);
                output.push(b'\n');
            }
        } else {
            file.seek(SeekFrom::Current(payload as i64))?;
        }
    }
    Ok(output)
}

pub(super) fn motion_video_length(text:&str)->Option<u64> {
    fn attr<'a>(text:&'a str, name:&str)->Option<&'a str> {
        let rest=text.split_once(name)?.1.trim_start().strip_prefix('=')?.trim_start();
        let quote=rest.chars().next().filter(|&c|c=='\''||c=='"')?;
        rest[1..].split_once(quote).map(|x|x.0)
    }
    let old=attr(text,"GCamera:MicroVideoOffset").or_else(||attr(text,"Camera:MicroVideoOffset"))
        .and_then(|n|n.parse().ok());
    old.or_else(|| text.split('<').filter_map(|item|item.split_once('>').map(|x|x.0)).find_map(|tag| {
        (attr(tag,"Item:Mime")==Some("video/mp4")).then(||attr(tag,"Item:Length")?.parse().ok()).flatten()
    }))
}

#[cfg(test)]
pub(super) fn valid_motion_mp4(clip:&[u8])->bool {
    valid_mp4_layout(clip.len() as u64,|offset,buf|{
        buf.copy_from_slice(&clip[offset as usize..offset as usize+buf.len()]);
        Ok(())
    })
}
