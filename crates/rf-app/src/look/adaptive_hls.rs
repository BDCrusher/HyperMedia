//! Same-origin, unencrypted HLS projection for the Windows adaptive engine.
use std::{io::{self,BufRead,BufReader,Read,Write},net::{Ipv4Addr,TcpListener,TcpStream},
    sync::{Arc,Mutex,atomic::{AtomicBool,AtomicUsize,Ordering}},collections::{HashMap,VecDeque},
    time::{Duration,Instant}};
use anyhow::{Context,Result,bail,ensure};
use ureq::{Agent,http::Uri};
use super::{hls_vod,adaptive_dash::{self,Target,Template}};
use rf_player::network_http;

const TEXT:usize=512*1024;
const MAX_BODY:u64=64<<20;
const ROUTES:usize=2048;
const WORKERS:usize=8;
const MANIFEST_MIME:&str="application/vnd.apple.mpegurl";
const DASH_MIME:&str="application/dash+xml";

#[derive(Clone,Copy,Debug,Eq,Hash,PartialEq)]
enum Kind {Playlist,CaptionPlaylist,Dash,Media,Caption,Init}
impl Kind {
    fn extension(self)->&'static str {match self {Self::Playlist|Self::CaptionPlaylist=>"m3u8",Self::Dash=>"mpd",Self::Media=>"bin",Self::Init=>"mp4",Self::Caption=>"vtt"}}
    fn mime(self,uri:&Uri)->&'static str {match self {
        Self::Playlist|Self::CaptionPlaylist=>MANIFEST_MIME, Self::Dash=>DASH_MIME, Self::Caption=>"text/vtt", Self::Init=>"video/mp4",
        Self::Media=>match uri.path().rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
            "ts"=>"video/mp2t","mp4"|"m4s"|"cmfv"|"cmfa"=>"video/mp4","aac"=>"audio/aac","mp3"=>"audio/mpeg",
            _=>"application/octet-stream",
        }
    }}
}

struct RouteMap {
    next:u64,
    by_key:HashMap<(Uri,Kind),String>,
    by_name:HashMap<String,(Uri,Kind)>,
    media:VecDeque<String>,
    dash:HashMap<String,Template>,
    dash_names:HashMap<Template,String>,
    dash_age:VecDeque<String>,
}
impl RouteMap {
    fn new(root:Uri,dash:bool)->Self {
        let (name,kind)=if dash {("master.mpd",Kind::Dash)} else {("master.m3u8",Kind::Playlist)};
        Self {next:0,by_key:HashMap::new(),by_name:HashMap::from([(name.into(),(root,kind))]),media:VecDeque::new(),
            dash:HashMap::new(),dash_names:HashMap::new(),dash_age:VecDeque::new()}
    }
    fn dash_path(&mut self,target:Target,prefix:&str)->Result<String> {
        match target {
            Target::Init(uri)=>self.register(uri,Kind::Init,prefix),
            Target::Segment(template)=>{
                let id=if let Some(id)=self.dash_names.get(&template) {id.clone()} else {
                    if self.dash.len()>=256 {
                        // Keep a finite history of rolling MPD snapshots so outstanding
                        // requests can finish; never reuse IDs for a different mapping.
                        let old=self.dash_age.pop_front().context("DASH template cache unavailable.")?;
                        if let Some(template)=self.dash.remove(&old){self.dash_names.remove(&template);}
                    }
                    let id=format!("d{}",self.next);
                    self.next=self.next.checked_add(1).context("Exhausted DASH route IDs.")?;
                    self.dash_age.push_back(id.clone());
                    self.dash.insert(id.clone(),template.clone());
                    self.dash_names.insert(template.clone(),id.clone());
                    id
                };
                Ok(format!("{prefix}{id}.{}.m4s",template.variable().unwrap_or("fixed")))
            }
        }
    }
    fn find(&self,name:&str)->Option<(Uri,Kind)> {
        if let Some(route)=self.by_name.get(name) {return Some(route.clone());}
        let (id,value)=name.strip_suffix(".m4s")?.split_once('.')?;
        let template=self.dash.get(id)?;
        let value=(value!="fixed").then_some(value);
        template.resolve(value).ok().map(|u|(u,Kind::Media))
    }
    fn register(&mut self,uri:Uri,kind:Kind,prefix:&str)->Result<String> {
        if let Some(name)=self.by_key.get(&(uri.clone(),kind)) {return Ok(format!("{prefix}{name}"));}
        if self.by_name.len()>=ROUTES {
            let oldest=self.media.pop_front().context("Too many adaptive playlist routes.")?;
            if let Some(key)=self.by_name.remove(&oldest){self.by_key.remove(&key);}
        }
        // Keep playlist URLs stable. Limit alternate renditions independently of long-running segments.
        if matches!(kind,Kind::Playlist|Kind::CaptionPlaylist) {
            ensure!(self.by_name.len().saturating_sub(self.media.len())<64,"Too many HLS renditions.");
        }
        let name=format!("{}.{}",self.next,kind.extension());
        self.next=self.next.checked_add(1).context("Exhausted live route IDs.")?;
        if !matches!(kind,Kind::Playlist|Kind::CaptionPlaylist) {self.media.push_back(name.clone());}
        self.by_key.insert((uri.clone(),kind),name.clone());
        self.by_name.insert(name.clone(),(uri,kind));
        Ok(format!("{prefix}{name}"))
    }
}
struct Shared {
    routes:Mutex<RouteMap>, prefix:String, port:u16, agent:Agent,
    stop:AtomicBool, active:AtomicUsize,
}
pub(super) struct Projection(Arc<Shared>);
impl Projection {
    pub(super) fn start(raw:&str,dash:bool)->Result<Self> {
        let root=network_http::url(raw).context("Invalid HTTP(S) HLS URL.")?;
        let mut key=[0u8;24];
        use windows::Win32::Security::Cryptography::{BCryptGenRandom,BCRYPT_USE_SYSTEM_PREFERRED_RNG};
        unsafe {BCryptGenRandom(None,&mut key,BCRYPT_USE_SYSTEM_PREFERRED_RNG)}.ok()?;
        let key:String=key.iter().map(|v|format!("{v:02x}")).collect();
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0))?;
        listener.set_nonblocking(true)?;
        let shared=Arc::new(Shared {
            routes:Mutex::new(RouteMap::new(root,dash)), prefix:format!("/live/{key}/"), port:listener.local_addr()?.port(),
            agent:hls_vod::client(), stop:AtomicBool::new(false), active:AtomicUsize::new(0),
        });
        let worker=shared.clone();
        std::thread::Builder::new().name("directlook-adaptive-relay".into()).spawn(move || {
            while !worker.stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket,peer))=>{
                        if !peer.ip().is_loopback() || worker.active.load(Ordering::Relaxed)>=WORKERS {continue;}
                        worker.active.fetch_add(1,Ordering::Relaxed);
                        let state=worker.clone();
                        if std::thread::Builder::new().name("directlook-adaptive-read".into()).spawn(move ||{
                            let _=serve(&state,&mut socket);
                            state.active.fetch_sub(1,Ordering::Relaxed);
                        }).is_err(){worker.active.fetch_sub(1,Ordering::Relaxed);}
                    }
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock=>std::thread::sleep(Duration::from_millis(15)),
                    Err(_)=>break,
                }
            }
        })?;
        Ok(Self(shared))
    }
    pub(super) fn port(&self)->u16 {self.0.port}
    pub(super) fn prefix(&self)->&str {&self.0.prefix}
}
impl Drop for Projection {fn drop(&mut self){self.0.stop.store(true,Ordering::Relaxed);}}

fn rewrite(body:&str,base:&Uri,caption:bool,mut assign:impl FnMut(Uri,Kind)->Result<String>)->Result<String> {
    let mut lines=body.lines().map(str::trim).filter(|l|!l.is_empty());
    ensure!(lines.next()==Some("#EXTM3U"),"Not an HLS playlist.");
    let mut out=String::from("#EXTM3U\n");
    let (mut variant,mut segment)=(false,false);
    let (mut masters,mut media)=(0usize,0usize);
    for (index,line) in lines.enumerate() {
        ensure!(index<2048 && line.len()<=8192 && !line.chars().any(char::is_control),"HLS text exceeds its parsing budget.");
        let (tag,value)=line.split_once(':').unwrap_or((line,""));
        if !line.starts_with('#') {
            let kind=if variant {masters+=1;Kind::Playlist}
                else if segment {media+=1;if caption {Kind::Caption} else {Kind::Media}}
                else {bail!("Unclassified HLS URI.")};
            variant=false; segment=false;
            ensure!(masters<=32 && media<=384,"HLS listing exceeds its route budget.");
            out.push_str(&assign(network_http::resolve(base,line)?,kind)?);
        } else {
            match tag {
                "#EXT-X-KEY"|"#EXT-X-SESSION-KEY"=>{
                    ensure!(value=="METHOD=NONE","Encrypted HLS is not supported.");
                    continue;
                }
                "#EXT-X-PART"|"#EXT-X-PRELOAD-HINT"|"#EXT-X-PART-INF"|"#EXT-X-SERVER-CONTROL"
                |"#EXT-X-RENDITION-REPORT" => continue, // Play complete segments, not the low-latency parts.
                "#EXT-X-DEFINE"|"#EXT-X-SKIP"|"#EXT-X-GAP"
                |"#EXT-X-I-FRAMES-ONLY" => bail!("This HLS playlist uses an unsupported mode."),
                "#EXT-X-STREAM-INF"=>{
                    ensure!(!variant && !segment && hls_vod::attrs(value).is_some(),"Invalid HLS stream declaration.");
                    variant=true;
                    out.push_str(line);
                }
                "#EXTINF"=>{
                    ensure!(!variant && !segment,"Missing HLS segment URL.");
                    segment=true;
                    out.push_str(line);
                }
                "#EXT-X-MAP"|"#EXT-X-MEDIA"=>{
                    let fields=hls_vod::attrs(value).context("Invalid HLS attributes.")?;
                    let uri=fields.iter().find(|(k,_)|*k=="URI").map(|(_,v)|*v);
                    if let Some(uri)=uri {
                        let kind=if tag=="#EXT-X-MAP" {Kind::Init}
                            else if fields.iter().any(|(k,v)|*k=="TYPE" && *v=="SUBTITLES") {Kind::CaptionPlaylist}
                            else {Kind::Playlist};
                        let url=assign(network_http::resolve(base,uri)?,kind)?;
                        let at=uri.as_ptr() as usize-line.as_ptr() as usize;
                        out.push_str(&line[..at]);out.push_str(&url);out.push_str(&line[at+uri.len()..]);
                    } else {
                        ensure!(tag=="#EXT-X-MEDIA","HLS initialization is missing its URL.");
                        out.push_str(line);
                    }
                }
                "#EXT-X-VERSION"|"#EXT-X-TARGETDURATION"|"#EXT-X-MEDIA-SEQUENCE"|"#EXT-X-DISCONTINUITY"
                |"#EXT-X-DISCONTINUITY-SEQUENCE"|"#EXT-X-PROGRAM-DATE-TIME"|"#EXT-X-ENDLIST"
                |"#EXT-X-PLAYLIST-TYPE"|"#EXT-X-INDEPENDENT-SEGMENTS"|"#EXT-X-START"|"#EXT-X-BYTERANGE"=>{
                    out.push_str(line);
                }
                // Don't expose unknown network directives or metadata URL attributes to WinRT.
                _=>continue,
            }
        }
        out.push('\n');
        ensure!(out.len()<=TEXT,"The projected HLS listing is too large.");
    }
    ensure!(!variant && !segment && (masters>0) != (media>0),"Incomplete or mixed HLS listing.");
    Ok(out)
}

fn input(socket:&TcpStream, shared:&Shared)->Result<(String,Option<(u64,u64)>,bool)> {
    let mut reader=BufReader::new(socket).take(16*1024);
    let mut line=String::new();
    reader.read_line(&mut line)?;
    let mut request=line.split_whitespace();
    let method=request.next();
    ensure!(matches!(method,Some("GET"|"HEAD")),"Unsupported relay verb.");
    let head=method==Some("HEAD");
    let route=request.next().and_then(|p|p.strip_prefix(&shared.prefix)).context("Invalid live session route.")?;
    ensure!(!route.contains('/') && route.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b==b'.'),
        "Invalid live session path.");
    ensure!(matches!(request.next(),Some("HTTP/1.0"|"HTTP/1.1")) && request.next().is_none(),"Invalid HTTP request.");
    let route=route.to_owned();
    let mut range=None;
    loop {
        line.clear();
        ensure!(reader.read_line(&mut line)?>0,"Truncated relay headers.");
        if line=="\r\n" || line=="\n" {break;}
        let (key,value)=line.split_once(':').context("Invalid relay header.")?;
        if key.eq_ignore_ascii_case("range") {
            ensure!(range.is_none(),"Duplicate range request.");
            let (a,b)=value.trim().strip_prefix("bytes=").and_then(|r|r.split_once('-')).context("Invalid range request.")?;
            let a=a.parse::<u64>()?;
            let b=if b.is_empty(){a.checked_add(MAX_BODY-1).context("Invalid range")?}else{b.parse::<u64>()?};
            ensure!(b>=a && b-a<MAX_BODY,"Range exceeds the adaptive read budget.");
            range=Some((a,b));
        }
    }
    Ok((route,range,head))
}

fn serve(shared:&Shared,socket:&mut TcpStream)->Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(3)))?;
    let Ok((name,range,head))=input(socket,shared) else {
        socket.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    };
    let route=shared.routes.lock().map_err(|_|anyhow::anyhow!("Live route state unavailable."))?.find(&name);
    let Some((uri,kind))=route else {
        socket.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    };
    let until=Instant::now()+Duration::from_secs(16);
    if matches!(kind,Kind::Playlist|Kind::CaptionPlaylist|Kind::Dash) {
        let projected=(|| -> Result<String> {
            let (base,text)=hls_vod::text(&shared.agent,&uri,TEXT,until)?;
            let mut routes=shared.routes.lock().map_err(|_|anyhow::anyhow!("Live route state unavailable."))?;
            if kind==Kind::Dash {
                adaptive_dash::rewrite(&text,&base,|target|routes.dash_path(target,&shared.prefix))
            } else {
                rewrite(&text,&base,kind==Kind::CaptionPlaylist,|u,k|routes.register(u,k,&shared.prefix))
            }
        })();
        let Ok(text)=projected else {
            socket.write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")?;
            return Ok(());
        };
        let mime=kind.mime(&uri);
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n",text.len())?;
        if !head {socket.write_all(text.as_bytes())?;}
        return Ok(());
    }
    let (_,response)=network_http::get(&shared.agent,&uri,range,None,until,Duration::from_secs(15))?;
    let status=response.status().as_u16();
    let cl=response.headers().get("content-length").and_then(|v|v.to_str().ok()).and_then(|v|v.parse::<u64>().ok());
    ensure!(cl.is_none_or(|n|n<=MAX_BODY) && response.headers().get("content-encoding")
        .is_none_or(|v|v.as_bytes().eq_ignore_ascii_case(b"identity")),"Unsupported HLS response.");
    let content_range=if let Some((requested,end))=range {
        let field=response.headers().get("content-range").and_then(|v|v.to_str().ok()).context("Missing media range.")?;
        let (ab,total)=field.strip_prefix("bytes ").and_then(|s|s.split_once('/')).context("Invalid media range.")?;
        let (a,b)=ab.split_once('-').context("Invalid media range.")?;
        let (a,b,total)=(a.parse::<u64>()?,b.parse::<u64>()?,total.parse::<u64>()?);
        ensure!(status==206 && a==requested && a<=b && b<total && b==end.min(total-1)
            && cl.is_none_or(|n|n==b-a+1),"Mismatched HLS media range.");
        Some(format!("Content-Range: bytes {a}-{b}/{total}\r\n"))
    } else {ensure!(status==200,"Unexpected HLS media status.");None};
    let mime=kind.mime(&uri);
    write!(socket,"HTTP/1.1 {status} {}\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: {mime}\r\n",
        if status==206 {"Partial Content"}else{"OK"})?;
    if let Some(header)=content_range {socket.write_all(header.as_bytes())?;}
    if let Some(size)=cl {write!(socket,"Content-Length: {size}\r\n")?;}
    socket.write_all(b"\r\n")?;
    if head {return Ok(());}
    let mut input=response.into_body().into_reader();
    let mut buf=[0u8;16384];
    let mut left=cl.unwrap_or(MAX_BODY);
    while left>0 && !shared.stop.load(Ordering::Relaxed) && Instant::now()<until {
        let max=left.min(buf.len() as u64) as usize;
        let got=input.read(&mut buf[..max])?;
        if got==0 {break;}
        socket.write_all(&buf[..got])?;
        left-=got as u64;
    }
    Ok(())
}


