//! Bounded direct-URL HLS VOD. Fragmented MP4 or ordinary MPEG-TS,
//! multiplexed audio, no live playlist, encryption or origin changes.
use std::{collections::{HashMap, VecDeque}, io::{self, Read}, sync::{Arc, Mutex, atomic::{AtomicU32, Ordering}}, time::{Duration, Instant}};
use anyhow::{Context as _, Result, bail, ensure};
use rf_player::network_http::{resolve as link, url as base_url};
use ureq::{Agent, http::{Uri, Response, HeaderValue}, Body};

const PLAYLIST: usize = 512 * 1024;
const PARTS: usize = 384;
const BLOCK: u64 = 512 * 1024;
const CACHE_BYTES: usize = 12 * 1024 * 1024;
// Merge the size probe with the first useful block while it will fit in the
// existing cache. Leave headroom for validation to read subsequent ranges.
const OPEN_PREFETCH_BYTES: usize = 8 * 1024 * 1024;
const MAX_WHOLE: u64 = 8 * 1024 * 1024;
// The transport index scans network bytes once. Leave a finite time and size cap.
const MAX_TS: u64 = 128 * 1024 * 1024;
const MAX_SEGMENT: u64 = 64 * 1024 * 1024;
const REQUESTS: u32 = 16384;

#[derive(Clone)]
pub(super) struct Rendition {
    pub(super) url: Uri,
    pub(super) name: String,
    pub(super) language: Option<String>,
    pub(super) default: bool,
    pub(super) forced: bool,
}
#[derive(Clone)]
pub(super) struct Resource {
    url: Uri,
    // Physical byte offset and declared length inside the same HTTP resource.
    range: Option<(u64,u64)>,
}

pub(super) struct List {
    init: Option<Resource>,
    pub(super) segments: Vec<(Resource,f64)>,
}
pub(super) struct Program {
    pub(super) video: List,
    audio: Option<List>,
    pub(super) captions: Vec<Rendition>,
}

#[derive(Debug)]
pub(super) struct LivePlaylist;
impl std::fmt::Display for LivePlaylist {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str("This HLS playlist is live.")}
}
impl std::error::Error for LivePlaylist {}

pub(super) fn candidate(name: &str) -> bool {
    std::path::Path::new(name).extension().is_some_and(|s| s.eq_ignore_ascii_case("m3u8"))
}

pub(super) fn client()->Agent {
    Agent::config_builder().max_redirects(0).http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(3))).build().into()
}
fn err(s:&'static str)->io::Error { io::Error::other(s) }
fn request(client:&Agent, url:&Uri, range:Option<(u64,u64)>, tag: Option<&HeaderValue>, expires:Instant)
    ->io::Result<(Uri,Response<Body>)> {
    let (effective,resp)=rf_player::network_http::get(client,url,range,tag,expires,Duration::from_secs(5))?;
    if resp.headers().get("content-encoding").is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity")) {
        return Err(err("A compressed HLS HTTP response is not supported."));
    }
    Ok((effective,resp))
}
pub(super) fn text(client:&Agent,url:&Uri,limit:usize,expires:Instant)->Result<(Uri,String)> {
    let (effective,resp)=rf_player::network_http::get_text(client,url,expires,Duration::from_secs(5))?;
    // ureq removes the headers only after deciding to transparently decode
    // gzip; reject any content coding it left unsupported.
    ensure!(resp.headers().get("content-encoding").is_none_or(|v|v.as_bytes().eq_ignore_ascii_case(b"identity")),
        "Unsupported compression for an HLS playlist or caption.");
    ensure!(resp.status().as_u16()==200,"The HLS server did not return a playlist or caption file.");
    let mut raw=Vec::new();
    resp.into_body().into_reader().take(limit as u64+1).read_to_end(&mut raw)?;
    ensure!(raw.len()<=limit,"An HLS playlist or caption exceeds its read budget.");
    let body=String::from_utf8(raw).context("HLS playlists and WebVTT captions must use UTF-8.")?;
    Ok((effective,body))
}
pub(super) fn attrs(mut tail:&str)->Option<Vec<(&str,&str)>> {
    let mut out=Vec::new();
    while !tail.is_empty() {
        if out.len()>=48 {return None;}
        let (key,value)=tail.split_once('=')?;
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_uppercase()||b.is_ascii_digit()||b==b'-') ||
            out.iter().any(|&(k,_)|k==key) {return None;}
        if let Some(value)=value.strip_prefix('"') {
            let (v,rest)=value.split_once('"')?;
            out.push((key,v));
            tail=if rest.is_empty() {""} else {rest.strip_prefix(',')?};
        } else {
            let (v,rest)=value.split_once(',').unwrap_or((value,""));
            if v.is_empty() {return None;}
            out.push((key,v));
            tail=rest;
        }
    }
    Some(out)
}
fn get<'a>(attr:&[(&'a str,&'a str)],key:&str)->Option<&'a str> {
    attr.iter().find(|(k,_)|*k==key).map(|(_,v)|*v)
}
fn lines(text:&str)->Result<Vec<&str>> {
    let mut read=text.lines().map(str::trim).filter(|line|!line.is_empty());
    ensure!(read.next()==Some("#EXTM3U"),"This URL did not return an HLS playlist.");
    let lines:Vec<_>=read.take(8193).collect();
    ensure!(lines.len()<=8192 && lines.iter().all(|l|l.len()<=8192),"HLS playlist exceeds its parsing budget.");
    for &line in &lines {
        if line.starts_with("#EXT-X-KEY:") || line.starts_with("#EXT-X-SESSION-KEY:") {
            let crypt=attrs(line.split_once(':').unwrap().1).and_then(|a|get(&a,"METHOD"));
            ensure!(crypt==Some("NONE"),"Encrypted HLS playlists are not supported.");
        }
        if ["#EXT-X-DISCONTINUITY","#EXT-X-I-FRAMES-ONLY","#EXT-X-SKIP",
            "#EXT-X-GAP","#EXT-X-DEFINE"].iter().any(|t|line.starts_with(t)) {
            // DISCONTINUITY-SEQUENCE is harmless at zero, but changes the allowed timeline.
            if line=="#EXT-X-DISCONTINUITY-SEQUENCE:0" {continue;}
            bail!("This HLS playlist uses a mode DirectLook does not support.");
        }
    }
    Ok(lines)
}
fn extent(text: &str) -> Result<(u64, Option<u64>)> {
    let (len, position) = text.split_once('@').map_or((text,None), |(l,p)|(l,Some(p)));
    let decimal=|n:&str| (n.len()<=20 && !n.is_empty() && n.bytes().all(|b|b.is_ascii_digit()))
        .then(||n.parse::<u64>().ok()).flatten();
    let len=decimal(len).filter(|&n|n>0 && n<=MAX_SEGMENT).context("Invalid HLS byte-range length.")?;
    let position=position.map(|p|decimal(p).context("Invalid HLS byte-range offset.")).transpose()?;
    Ok((len,position))
}

pub(super) fn segment_list(url:&Uri,body:&str,video:bool)->Result<List> {
    let mut init=None;
    let mut segments:Vec<(Resource,f64)>=Vec::new();
    let mut waiting=None;
    let mut range=None;
    let mut duration=0.0;
    let mut ended=false;
    let mut target=false;
    for line in lines(body)? {
        if line=="#EXT-X-ENDLIST" {
            ensure!(waiting.is_none() && range.is_none(),"HLS playlist ends before a segment URI.");
            ended=true;
        } else if let Some(t)=line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target=t.parse::<u32>().is_ok_and(|v|(1..=3600).contains(&v));
        } else if let Some(t)=line.strip_prefix("#EXTINF:") {
            ensure!(waiting.is_none() && !ended,"HLS segment is missing its URI.");
            let secs=t.split(',').next().and_then(|n|n.parse::<f64>().ok())
                .filter(|n|n.is_finite() && *n>0. && *n<=3600.).context("Invalid HLS segment duration.")?;
            duration+=secs;
            ensure!(duration<=24.*3600.,"HLS playlist exceeds its duration budget.");
            waiting=Some(secs);
        } else if let Some(t)=line.strip_prefix("#EXT-X-BYTERANGE:") {
            ensure!(range.is_none() && !ended,"Conflicting HLS segment byte ranges.");
            range=Some(extent(t)?);
        } else if let Some(t)=line.strip_prefix("#EXT-X-MAP:") {
            ensure!(init.is_none() && segments.is_empty() && !ended,"Changing the HLS initialization segment is not supported.");
            let a=attrs(t).context("Invalid HLS init attributes.")?;
            let range=get(&a,"BYTERANGE").map(extent).transpose()?.map(|(len,at)|(at.unwrap_or(0),len));
            if let Some((at,len))=range {
                ensure!(len<=2*1024*1024 && at.checked_add(len).is_some(),"Invalid HLS initialization byte range.");
            }
            init=Some(Resource {url:link(url,get(&a,"URI").context("HLS init segment is missing its URI.")?)?,range});
        } else if !line.starts_with('#') {
            ensure!(segments.len()<PARTS && !ended,"HLS playlist exceeds its segment budget.");
            let uri=link(url,line)?;
            let duration=waiting.take().context("HLS segment needs an EXTINF duration.")?;
            let range=if let Some((len,at))=range.take() {
                let start=at.or_else(|| {
                    let prev=&segments.last()?.0;
                    if prev.url!=uri {return None;}
                    let (at,len)=prev.range?;
                    at.checked_add(len)
                }).context("An implicit HLS byte range must follow a range in the same file.")?;
                ensure!(start.checked_add(len).is_some(),"HLS segment byte range overflows.");
                Some((start,len))
            } else {None};
            segments.push((Resource {url:uri,range},duration));
        }
    }
    if video && !ended && target && !segments.is_empty() && waiting.is_none() && range.is_none() {
        return Err(LivePlaylist.into());
    }
    ensure!(ended && !segments.is_empty() && waiting.is_none() && range.is_none(),
        "Only complete HLS video-on-demand playlists are supported.");
    if !video {ensure!(init.is_none(),"HLS subtitles must be standalone WebVTT fragments.");}
    Ok(List {init,segments})
}

pub(super) fn segment_text(client:&Agent,resource:&Resource,limit:usize,expires:Instant)->Result<String> {
    let Some((at,len))=resource.range else {return text(client,&resource.url,limit,expires).map(|(_,body)|body);};
    ensure!(len<=limit as u64,"An HLS caption exceeds its read budget.");
    let end=at+len-1;
    let (_,resp)=request(client,&resource.url,Some((at,end)),None,expires)?;
    ensure!(content_range(&resp).is_some_and(|(a,b,_)|(a,b)==(at,end)),
        "An HLS caption server returned a different byte range.");
    let mut buf=Vec::new();
    resp.into_body().into_reader().take(len+1).read_to_end(&mut buf)?;
    ensure!(buf.len() as u64==len,"An HLS caption byte range was truncated.");
    String::from_utf8(buf).context("HLS captions must use UTF-8.")
}

pub(super) fn program(client:&Agent, raw:&str, expires:Instant)->Result<Program> {
    let url=base_url(raw).context("Invalid HLS URL.")?;
    let (url,body)=text(client,&url,PLAYLIST,expires)?;
    let tags=lines(&body)?;
    if !tags.iter().any(|l|l.starts_with("#EXT-X-STREAM-INF:")) {
        return Ok(Program {video:segment_list(&url,&body,true)?,audio:None,captions:Vec::new()});
    }
    let mut variants=Vec::<(u64,&str,Option<&str>,Option<&str>)>::new();
    let muxed_audio:Vec<_>=tags.iter().filter_map(|line|line.strip_prefix("#EXT-X-MEDIA:").and_then(attrs))
        .filter(|a|get(a,"TYPE")==Some("AUDIO") && get(a,"URI").is_none())
        .filter_map(|a|get(&a,"GROUP-ID")).collect();
    let mut pending=None;
    for line in &tags {
        if let Some(raw)=line.strip_prefix("#EXT-X-STREAM-INF:") {
            ensure!(pending.is_none(),"HLS variant is missing its URI.");
            let a=attrs(raw).context("Invalid HLS variant attributes.")?;
            let bandwidth=get(&a,"BANDWIDTH").and_then(|s|s.parse::<u64>().ok()).filter(|x|*x>0)
                .context("HLS variant is missing a bandwidth.")?;
            let supported=get(&a,"CODECS").is_none_or(|s|s.split(',').any(|code|
                matches!(code.trim().split('.').next(),Some("avc1"|"avc3"|"hvc1"|"hev1"|"av01"|"mp2v"))));
            let external=get(&a,"AUDIO").filter(|group|!muxed_audio.contains(group));
            pending=Some((bandwidth,get(&a,"SUBTITLES"),external,supported && get(&a,"VIDEO").is_none()));
        } else if !line.starts_with('#') && let Some((weight,sub,audio,true))=pending.take() {
            variants.push((weight,line,sub,audio));
        }
    }
    ensure!(pending.is_none(),"HLS variant is missing its URI.");
    variants.sort_by_key(|v|v.0);
    let mut selected=None;
    let mut live_found=false;
    for (_,which,group,audio_group) in variants.into_iter().take(6) {
        if let Ok(media)=link(&url,which)
            && let Ok((effective,body))=text(client,&media,PLAYLIST,expires)
        {
            let video=match segment_list(&effective,&body,true) {
                Ok(video)=>video,
                Err(e)=>{live_found|=e.is::<LivePlaylist>();continue;}
            };
            let audio=if let Some(id)=audio_group {
                if video.init.is_none() {continue;}
                let Some(audio)=external_audio(client,&url,&tags,id,&video,expires) else {continue;};
                Some(audio)
            } else {None};
            selected=Some((video,group,audio));
            break;
        }
    }
    if selected.is_none() && live_found {return Err(LivePlaylist.into());}
    let (video,group,audio)=selected.context("No supported unencrypted, same-origin HLS video and audio variant was found.")?;
    let mut captions=Vec::new();
    if let Some(group)=group {
        for line in tags {
            if captions.len()>=32 {break;}
            let Some(a)=line.strip_prefix("#EXT-X-MEDIA:").and_then(attrs) else {continue};
            if get(&a,"TYPE")!=Some("SUBTITLES") || get(&a,"GROUP-ID")!=Some(group) {continue;}
            let Some(target)=get(&a,"URI").and_then(|uri|link(&url,uri).ok()) else {continue;};
            let safe=|s:&str|s.trim().chars().filter(|c|!c.is_control()).take(100).collect::<String>();
            let name=get(&a,"NAME").map(safe).filter(|s|!s.is_empty()).unwrap_or_else(||"WebVTT".into());
            let language=get(&a,"LANGUAGE").map(safe).filter(|s|!s.is_empty());
            captions.push(Rendition {url:target,name,language,default:get(&a,"DEFAULT")==Some("YES"),forced:get(&a,"FORCED")==Some("YES")});
        }
    }
    Ok(Program {video,audio,captions})
}

// For separate tracks, only open complete parallel fMP4 presentations with
// matching segment boundaries. Reject drifting timelines rather than play mute.
fn external_audio(client:&Agent,base:&Uri,tags:&[&str],id:&str,video:&List,expires:Instant)->Option<List> {
    let mut choices:Vec<_>=tags.iter().filter_map(|line|line.strip_prefix("#EXT-X-MEDIA:").and_then(attrs))
        .filter(|a|get(a,"TYPE")==Some("AUDIO") && get(a,"GROUP-ID")==Some(id))
        .filter_map(|a|Some((get(&a,"DEFAULT")==Some("YES"),get(&a,"AUTOSELECT")==Some("YES"),get(&a,"URI")?))).collect();
    choices.sort_by_key(|&(default,auto,_)|(!default,!auto));
    for (_,_,uri) in choices.into_iter().take(4) {
        if let Ok(uri)=link(base,uri)
            && let Ok((effective,body))=text(client,&uri,PLAYLIST,expires)
            && let Ok(list)=segment_list(&effective,&body,true)
            && list.init.is_some() && list.segments.len()==video.segments.len()
        {
            let mut drift=0.0_f64;
            if list.segments.iter().zip(&video.segments).all(|((_,a),(_,v))| {drift+=a-v;drift.abs()<=0.20}) {
                return Some(list);
            }
        }
    }
    None
}
fn content_range(resp:&Response<Body>)->Option<(u64,u64,u64)> {
    if resp.status().as_u16()!=206 {return None;}
    let (unit,rest)=resp.headers().get("content-range")?.to_str().ok()?.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {return None;}
    let (ab,total)=rest.trim().split_once('/')?;
    let (a,b)=ab.split_once('-')?;
    let tuple=(a.parse().ok()?,b.parse().ok()?,total.parse().ok()?);
    (tuple.0<=tuple.1 && tuple.1<tuple.2).then_some(tuple)
}
struct Part {
    url:Uri,start:u64,size:u64,
    physical:u64,total:u64,
    whole:bool,etag:Option<HeaderValue>,
}
type Block = (u64,u64,Arc<Vec<u8>>);
#[derive(Default)]
struct Cache {
    blocks:VecDeque<Block>,
    bytes:usize,
}
impl Cache {
    fn put(&mut self,part:u64,offset:u64,data:Arc<Vec<u8>>) {
        while self.bytes+data.len()>CACHE_BYTES {
            let Some((_,_,old))=self.blocks.pop_back() else {break;};
            self.bytes-=old.len();
        }
        self.bytes+=data.len();
        self.blocks.push_front((part,offset,data));
    }
}
struct Source {
    client:Agent, parts:Vec<Part>, size:u64,
    cache:Mutex<Cache>,
    remaining:AtomicU32,
}
fn exact_body(resp:Response<Body>,size:u64)->io::Result<Vec<u8>> {
    let mut buf=Vec::new();
    resp.into_body().into_reader().take(size+1).read_to_end(&mut buf)?;
    if buf.len() as u64!=size {return Err(err("An HLS video segment did not match its advertised length."));}
    Ok(buf)
}
impl Source {
    fn open(client:Agent,list:List,expires:Instant)->Result<Self> {
        let fragmented=list.init.is_some();
        let resources=list.init.into_iter().chain(list.segments.into_iter().map(|(u,_)|u));
        let mut parts=Vec::new();
        let mut size=0u64;
        let mut cache=Cache::default();
        let mut prefetch_remaining=OPEN_PREFETCH_BYTES;
        let mut known=HashMap::<Uri,(Uri,u64,Option<HeaderValue>)>::new();
        for (i,resource) in resources.enumerate() {
            let Resource {url,range}=resource;
            let limit=if fragmented && i==0 {2*1024*1024} else {MAX_SEGMENT};
            let physical=range.map_or(0,|r|r.0);
            if let Some((_,len))=range
                && let Some((effective,total,etag))=known.get(&url)
            {
                ensure!(len<=limit && physical.checked_add(len).is_some_and(|end|end<=*total),
                    "The HLS segment range exceeds the available bytes or read budget.");
                parts.push(Part {url:effective.clone(),start:size,size:len,physical,total:*total,whole:false,etag:etag.clone()});
                size=size.checked_add(len).context("HLS virtual length overflow.")?;
                ensure!(fragmented || size<=MAX_TS,"MPEG-TS HLS exceeds the 128 MiB indexing limit.");
                continue;
            }
            let available=range.map_or(BLOCK,|(_,len)|len.min(BLOCK));
            let prefetch=available>1 && available<=prefetch_remaining as u64;
            let requested=if prefetch {available} else {1};
            let requested_end=physical+requested-1;
            let (effective,resp)=request(&client,&url,Some((physical,requested_end)),None,expires)?;
            let etag=resp.headers().get("etag").filter(|v|v.as_bytes().first()==Some(&b'"') && v.as_bytes().len()<=1024).cloned();
            let (n,total,whole)=if let Some((a,b,total))=content_range(&resp) {
                // A server can clip a bounded range to the physical end of the resource.
                ensure!(a==physical && b==requested_end.min(total-1),
                    "The HLS server did not return the requested byte-range probe.");
                let n=range.map_or(total,|r|r.1);
                ensure!(n<=limit && physical.checked_add(n).is_some_and(|end|end<=total),
                    "The HLS segment range exceeds the available bytes or read budget.");
                let received=b-a+1;
                if prefetch {
                    let data=exact_body(resp,received)?;
                    prefetch_remaining-=data.len();
                    cache.put(size,0,Arc::new(data));
                } else {
                    exact_body(resp,1)?;
                }
                if range.is_some() {
                    known.insert(url,(effective.clone(),total,etag.clone()));
                }
                (n,total,false)
            } else {
                ensure!(range.is_none() && resp.status().as_u16()==200,
                    "The HLS server did not honor a required byte range.");
                // Some servers ignore Range on individual fragments. Buffer at most
                // 8 MiB, and learn the length even on chunked HTTP/1.1 responses.
                let max=limit.min(MAX_WHOLE);
                let reported=resp.headers().get("content-length").and_then(|h|h.to_str().ok()).and_then(|h|h.parse::<u64>().ok());
                ensure!(reported.is_none_or(|n|n>0 && n<=max),
                    "A server without byte ranges returned an oversized HLS fragment.");
                let mut body=Vec::new();
                resp.into_body().into_reader().take(max+1).read_to_end(&mut body)?;
                let n=body.len() as u64;
                ensure!(n>0 && n<=max && reported.is_none_or(|length|length==n),
                    "The full HLS fragment is invalid or exceeds its read budget.");
                cache.put(size,0,Arc::new(body));
                (n,n,true)
            };
            parts.push(Part {url:effective,start:size,size:n,physical,total,whole,etag});
            size=size.checked_add(n).context("HLS virtual length overflow.")?;
            ensure!(fragmented || size<=MAX_TS,"MPEG-TS HLS exceeds the 128 MiB indexing limit.");
        }
        Ok(Self {client,parts,size,cache:Mutex::new(cache),remaining:AtomicU32::new(REQUESTS)})
    }
    fn block(&self,part:&Part,offset:u64)->io::Result<Arc<Vec<u8>>> {
        let mut cache=self.cache.lock().map_err(|_|err("HLS cache unavailable."))?;
        if let Some(i)=cache.blocks.iter().position(|p|p.0==part.start && p.1==offset)
            && let Some(p)=cache.blocks.remove(i)
        {
            let out=p.2.clone();cache.blocks.push_front(p);return Ok(out);
        }
        // Single-flight access for the same movie keeps memory and seeks bounded.
        self.remaining.try_update(Ordering::Relaxed,Ordering::Relaxed,|v|v.checked_sub(1))
            .map_err(|_|err("This HLS playback exceeded its request budget."))?;
        let len=if part.whole {part.size} else {(part.size-offset).min(BLOCK)};
        let start=part.physical+offset;
        let end=start+len-1;
        let range=(!part.whole).then_some((start,end));
        let tag=if part.whole {None} else {part.etag.as_ref()};
        let (_,resp)=request(&self.client,&part.url,range,tag,Instant::now()+Duration::from_secs(5))?;
        if (!part.whole && content_range(&resp)!=Some((start,end,part.total)))
            || (part.whole && resp.status().as_u16()!=200)
            || part.etag.as_ref().zip(resp.headers().get("etag")).is_some_and(|(a,b)|a!=b)
        {
            return Err(err("The HLS media changed or did not return the requested bytes."));
        }
        let data=Arc::new(exact_body(resp,len)?);
        cache.put(part.start,offset,data.clone());
        Ok(data)
    }
    fn read(&self,mut offset:u64,mut output:&mut [u8])->io::Result<()> {
        if offset.checked_add(output.len() as u64).is_none_or(|end|end>self.size) {
            return Err(io::ErrorKind::UnexpectedEof.into())
        }
        while !output.is_empty() {
            let idx=self.parts.partition_point(|p|p.start<=offset).checked_sub(1).ok_or(io::ErrorKind::UnexpectedEof)?;
            let part=&self.parts[idx];
            let rel=offset-part.start;
            let base=if part.whole {0} else {rel-rel%BLOCK};
            let data=self.block(part,base)?;
            let data=&data[(rel-base) as usize..];
            let n=data.len().min(output.len());
            output[..n].copy_from_slice(&data[..n]);
            offset+=n as u64;output=&mut output[n..];
        }
        Ok(())
    }
}
pub(super) fn open(url:&str)->Result<rf_player::Media> {
    let client=client();
    let expires=Instant::now()+Duration::from_secs(18);
    let Program {video,audio,..}=program(&client,url,expires)?;
    let picture=open_list(client.clone(),video,expires)?;
    let Some(audio)=audio else {return Ok(picture);};
    let sound=open_list(client,audio,expires)?;
    ensure!((picture.duration()-sound.duration()).abs()<=0.25,"The HLS video and audio durations do not match.");
    picture.with_external_audio(sound)
}

pub(super) type FragmentAddress=(Uri,Option<(u64,u64)>);

pub(super) fn open_fmp4_resources(
    client:Agent, init:FragmentAddress, segments:Vec<FragmentAddress>, expires:Instant,
)->Result<rf_player::Media> {
    ensure!(!segments.is_empty() && segments.len()<=PARTS,"Unsupported number of fragmented media segments.");
    let convert=|(url,range):FragmentAddress|->Result<Resource> {
        ensure!(range.is_none_or(|(start,len)|len>0 && len<=MAX_SEGMENT && start.checked_add(len).is_some()),
            "Invalid fragmented media byte range.");
        Ok(Resource {url,range})
    };
    let init=Some(convert(init)?);
    let segments=segments.into_iter().map(|a|convert(a).map(|r|(r,0.0))).collect::<Result<Vec<_>>>()?;
    open_list(client,List {init,segments},expires)
}

fn open_list(client:Agent,list:List,expires:Instant)->Result<rf_player::Media> {
    let fragmented=list.init.is_some();
    let source=Source::open(client,list,expires)?;
    if fragmented {validate(&source,expires)?;}
    else {validate_ts(&source,expires)?;}
    let name=if fragmented {"HLS video.mp4"} else {"HLS video.ts"};
    rf_player::open_random_access(name,source.size,move |at,output|source.read(at,output))
        .map_err(|_|anyhow::anyhow!("DirectLook could not decode this HLS video variant."))
}

fn validate_ts(source:&Source,expires:Instant)->Result<()> {
    // Only standard 188-byte MPEG transport packets, with a sync octet at
    // the segment boundary. The bounded MPEG indexer handles program tables.
    for part in &source.parts {
        ensure!(Instant::now()<expires,"MPEG-TS HLS reached its opening deadline.");
        ensure!(part.size>=376 && part.size%188==0,
            "This HLS segment without an initialization map is not MPEG-TS.");
        let mut head=[0;189];
        source.read(part.start,&mut head)?;
        ensure!(head[0]==0x47 && head[188]==0x47,"Invalid MPEG-TS HLS packet boundary.");
    }
    Ok(())
}


const METADATA_TOTAL:u64=32*1024*1024;
const SAMPLES:u64=4_000_000;
#[derive(Clone,Copy)]
struct BoxAt {tag:[u8;4],body:u64,end:u64}
fn bytes<const N:usize>(source:&Source,at:u64,end:u64)->Result<[u8;N]> {
    ensure!(at.checked_add(N as u64).is_some_and(|i|i<=end),"Truncated HLS MP4 metadata.");
    let mut buf=[0;N];source.read(at,&mut buf)?;Ok(buf)
}
fn boxes(source:&Source,mut at:u64,end:u64,expires:Instant)->Result<Vec<BoxAt>> {
    let mut list=Vec::new();
    while at<end {
        ensure!(Instant::now()<expires && list.len()<128,"HLS MP4 metadata scan reached its bound.");
        let head=bytes::<8>(source,at,end)?;
        let size=u64::from(u32::from_be_bytes(head[0..4].try_into()?));
        let (size,width)=match size {0=>(end-at,8),1=>(u64::from_be_bytes(bytes::<8>(source,at+8,end)?),16),n=>(n,8)};
        let next=at.checked_add(size).filter(|v|*v<=end && size>=width).context("Invalid HLS MP4 box length.")?;
        list.push(BoxAt{tag:head[4..8].try_into()?,body:at+width,end:next});
        at=next;
    }
    Ok(list)
}
fn children(source:&Source,b:BoxAt,expires:Instant)->Result<Vec<BoxAt>> { boxes(source,b.body,b.end,expires) }
fn pick(list:&[BoxAt],tag:&[u8;4])->Option<BoxAt> {list.iter().copied().find(|v|&v.tag==tag)}
fn validate_init(source:&Source,moov:BoxAt,expires:Instant)->Result<()> {
    let movie=children(source,moov,expires)?;
    ensure!(pick(&movie,b"mvex").is_some(),"HLS requires an fMP4 initialization segment.");
    for track in movie.iter().filter(|b|b.tag==*b"trak") {
        let t=children(source,*track,expires)?;
        let mdia=pick(&t,b"mdia").context("Malformed HLS track.")?;
        let m=children(source,mdia,expires)?;
        let minf=pick(&m,b"minf").context("Malformed HLS track.")?;
        let minf=children(source,minf,expires)?;
        let stbl=pick(&minf,b"stbl").context("Malformed HLS track.")?;
        let stbl=children(source,stbl,expires)?;
        for table in stbl.iter().filter(|b|matches!(&b.tag,b"stsz"|b"stz2")) {
            ensure!(bytes::<4>(source,table.body+8,table.end)?==[0;4],"HLS begins with non-fragmented media samples.");
        }
        let entries=pick(&stbl,b"stsd").context("Malformed HLS track.")?;
        for entry in boxes(source,entries.body+8,entries.end,expires)? {
            ensure!(!matches!(&entry.tag,b"enca"|b"encv"|b"encs"|b"enct"),"Encrypted HLS tracks are not supported.");
            ensure!(bytes::<2>(source,entry.body+6,entry.end)?==[0,1],"HLS track references external media.");
        }
    }
    Ok(())
}
fn validate(source:&Source,expires:Instant)->Result<()> {
    let mut metadata=0u64;
    let mut samples=0u64;
    for (i,p) in source.parts.iter().enumerate() {
        let atoms=boxes(source,p.start,p.start+p.size,expires)?;
        if i==0 {
            let moov=pick(&atoms,b"moov").context("Missing HLS fMP4 initialization metadata.")?;
            ensure!(moov.end-moov.body<=2*1024*1024,"HLS init metadata exceeds its budget.");
            ensure!(!atoms.iter().any(|v|matches!(&v.tag,b"moof"|b"mdat")),"HLS init contains video data.");
            validate_init(source,moov,expires)?;
            continue;
        }
        ensure!(pick(&atoms,b"moof").is_some() && pick(&atoms,b"mdat").is_some()
            && pick(&atoms,b"moov").is_none(),"This HLS video segment is not independent fragmented MP4.");
        for moof in atoms.into_iter().filter(|v|v.tag==*b"moof") {
            metadata+=moof.end-moof.body;
            ensure!(metadata<=METADATA_TOTAL && moof.end-moof.body<=512*1024,"HLS fragments exceed their metadata budget.");
            let moof=children(source,moof,expires)?;
            for traf in moof.into_iter().filter(|v|v.tag==*b"traf") {
                let traf=children(source,traf,expires)?;
                let tfhd=pick(&traf,b"tfhd").context("HLS fragment track header is missing.")?;
                let flags=u32::from_be_bytes(bytes::<4>(source,tfhd.body,tfhd.end)?);
                ensure!(flags&1==0 && pick(&traf,b"tfdt").is_some(),"HLS requires fragment-relative media with decode timestamps.");
                for trun in traf.into_iter().filter(|v|v.tag==*b"trun") {
                    samples+=u64::from(u32::from_be_bytes(bytes::<4>(source,trun.body+4,trun.end)?));
                    ensure!(samples<=SAMPLES,"HLS video exceeds its sample budget.");
                }
            }
        }
    }
    Ok(())
}

pub(super) fn clock_origin(client:Agent,mut list:List,expires:Instant)->Result<f64> {
    use filmcraft_isobmff::{ByteSource,TrackKind};
    list.segments.truncate(1);
    let fragmented=list.init.is_some();
    let source=Source::open(client,list,expires)?;
    if !fragmented {
        validate_ts(&source,expires)?;
        use filmcraft_mpegts::{ByteSource,Kind,Codec};
        struct Transport<'a>(&'a Source);
        impl ByteSource for Transport<'_> {
            fn len(&self)->u64 {self.0.size}
            fn read_at(&self,at:u64,out:&mut [u8])->io::Result<()> {self.0.read(at,out)}
        }
        let ts=filmcraft_mpegts::open(&Transport(&source))?;
        let i=ts.find(Kind::Video,|c|matches!(c,Codec::H264|Codec::Hevc|Codec::Mpeg1Video|Codec::Mpeg2Video))
            .context("MPEG-TS HLS variant does not have a supported video clock.")?;
        let units=&ts.streams[i].units;
        let first=units.iter().position(|u|u.key).context("MPEG-TS HLS has no keyframe.")?;
        let pts=units[first..].iter().filter_map(|u|u.pts).min().context("MPEG-TS HLS has no presentation timestamp.")?;
        return Ok(pts as f64/90_000.);
    }
    validate(&source,expires)?;
    struct ReadFirst<'a>(&'a Source);
    impl ByteSource for ReadFirst<'_> {
        fn len(&self)->u64 { self.0.size }
        fn read_at(&self,at:u64,b:&mut [u8])->io::Result<()> { self.0.read(at,b) }
    }
    let movie=filmcraft_isobmff::open(&ReadFirst(&source))?;
    let v=movie.tracks.iter().find(|t|t.kind==TrackKind::Video && t.timescale>0)
        .context("HLS variant has no video clock.")?;
    if !v.edits.is_empty() {return Ok(0.)}
    let first=v.samples.iter().map(|s|s.pts).min().unwrap_or(0).saturating_add(v.edit_offset).max(0) as f64/f64::from(v.timescale);
    // Use the same origin rule as the MP4 player: an earlier audio edit offset limits rebasing.
    let origin=movie.tracks.iter().filter(|t|t.kind==TrackKind::Audio && t.timescale>0)
        .fold(first,|shift,t|shift.min(t.edit_offset.max(0) as f64/f64::from(t.timescale)));
    Ok(origin)
}






