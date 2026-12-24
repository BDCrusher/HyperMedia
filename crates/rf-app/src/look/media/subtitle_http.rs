//! Read the subtitle metadata and payload of an explicitly opened direct media URL.
//! No playlists, redirects, URL discovery, credentials, or whole-file fallback.
use std::{cell::{Cell, RefCell}, collections::VecDeque, io::{self, Read}, time::{Duration, Instant}};
use anyhow::{Result, bail, ensure};
use ureq::{Agent, Body, http::{HeaderValue, Response}};

const PAGE: u64 = 64 * 1024;
const CACHED: usize = 16;
const MAX_REQUESTS: u32 = 1024;
const MAX_PROBE_REQUESTS: u32 = 128;

struct Page { first: u64, bytes: Vec<u8> }

pub(super) struct Source {
    client: Agent,
    url: ureq::http::Uri,
    len: u64,
    expires: Instant,
    left: Cell<u32>,
    etag: Option<HeaderValue>,
    pages: RefCell<VecDeque<Page>>,
}

fn err(message: &'static str) -> io::Error { io::Error::other(message) }

fn content_range(value: &str) -> Option<(u64,u64,u64)> {
    let (unit, rest) = value.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") { return None; }
    let (range, len) = rest.trim().split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let (first, last, len) = (first.parse().ok()?, last.parse().ok()?, len.parse().ok()?);
    (first <= last && last < len).then_some((first, last, len))
}

fn response_range(response: &Response<Body>) -> io::Result<(u64,u64,u64)> {
    if response.status().as_u16() != 206
        || response.headers().get("content-encoding").is_some_and(|x| !x.as_bytes().eq_ignore_ascii_case(b"identity")) {
        return Err(err("Subtitle requests require identity byte ranges."));
    }
    response.headers().get("content-range").and_then(|x| x.to_str().ok())
        .and_then(content_range).ok_or_else(|| err("Invalid subtitle content range."))
}

fn body(response: Response<Body>, size: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::with_capacity(size as usize);
    response.into_body().into_reader().take(size + 1).read_to_end(&mut data)?;
    if data.len() as u64 != size { return Err(err("Subtitle response size does not match its range.")); }
    Ok(data)
}

fn get(
    client: &Agent, url: &ureq::http::Uri, start: u64, end: u64, expires: Instant, etag: Option<&HeaderValue>,
) -> io::Result<Response<Body>> {
    let time = expires.saturating_duration_since(Instant::now()).min(Duration::from_secs(4));
    if time.is_zero() { return Err(err("Subtitle network read timed out.")); }
    let mut request = client.get(url.clone()).header("Range", format!("bytes={start}-{end}"))
        .header("Accept-Encoding", "identity")
        .config().timeout_global(Some(time)).build();
    if let Some(tag) = etag { request = request.header("If-Range", tag); }
    // Do not include signed query strings in errors or logs.
    request.call().map_err(|_| err("Could not request a subtitle byte range."))
}

impl Source {
    pub(super) fn open(url: &str, expires: Instant, selecting: bool) -> Result<Self> {
        if url.len() > 8192 || url.contains(['\\','#']) || url.chars().any(char::is_control) {
            bail!("Invalid subtitle media URL.");
        }
        let url: ureq::http::Uri = url.parse().map_err(|_| err("Invalid subtitle media URL."))?;
        ensure!(matches!(url.scheme_str(), Some("http" | "https"))
            && url.authority().is_some_and(|s| !s.as_str().contains('@'))
            && url.host().is_some_and(|s| !s.is_empty()), "Invalid subtitle media URL.");
        let client: Agent = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(3))).http_status_as_error(false)
            .max_redirects(0).build().into();
        let initial = get(&client, &url, 0, PAGE-1, expires, None)?;
        let (first,last,len) = response_range(&initial)?;
        ensure!(first == 0 && last == PAGE.min(len)-1, "Unexpected initial subtitle byte range.");
        let etag = initial.headers().get("etag")
            .filter(|tag| tag.as_bytes().starts_with(b"\"") && tag.as_bytes().ends_with(b"\"")
                && tag.as_bytes().len() <= 1024).cloned();
        let bytes = body(initial, last + 1)?;
        Ok(Self { client, url, len, expires,
            left: Cell::new(if selecting { MAX_REQUESTS } else { MAX_PROBE_REQUESTS } - 1),
            etag, pages: RefCell::new(VecDeque::from([Page { first: 0, bytes }])) })
    }

    pub(super) fn len(&self) -> u64 { self.len }

    fn fetch(&self, first: u64) -> io::Result<Page> {
        let budget = self.left.get().checked_sub(1).ok_or_else(|| err("Subtitle network read budget exceeded."))?;
        self.left.set(budget);
        let last = first.saturating_add(PAGE).min(self.len) - 1;
        let response = get(&self.client, &self.url, first, last, self.expires, self.etag.as_ref())?;
        if response_range(&response)? != (first,last,self.len)
            || self.etag.as_ref().zip(response.headers().get("etag")).is_some_and(|(a,b)| a != b)
        {
            return Err(err("The subtitle media changed or returned a different byte range."));
        }
        Ok(Page { first, bytes: body(response, last + 1 - first)? })
    }

    pub(super) fn read_at(&self, mut at: u64, mut output: &mut [u8]) -> io::Result<()> {
        if at.checked_add(output.len() as u64).is_none_or(|n| n > self.len) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        while !output.is_empty() {
            if Instant::now() >= self.expires { return Err(err("Subtitle network read timed out.")); }
            let first = at - at % PAGE;
            let mut pages = self.pages.borrow_mut();
            let hit = pages.iter().position(|p| p.first == first).and_then(|i| pages.remove(i));
            let page = match hit { Some(page) => page, None => self.fetch(first)? };
            let data = &page.bytes[(at-first) as usize..];
            let count = data.len().min(output.len());
            output[..count].copy_from_slice(&data[..count]);
            output = &mut output[count..];
            at += count as u64;
            pages.push_front(page);
            if pages.len() > CACHED { pages.pop_back(); }
        }
        Ok(())
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader, Write}, net::TcpListener, sync::{Arc,atomic::{AtomicBool,Ordering}}, thread};

    #[derive(Clone, Copy)]
    enum Fault { None, WrongFirst, Redirect, Changed }
    fn serve(bytes: Vec<u8>, fault: Fault) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let socket=TcpListener::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let url=format!("http://{}/captions.mp4",socket.local_addr().unwrap());
        let stop=Arc::new(AtomicBool::new(false));
        let finished=stop.clone();
        let job=thread::spawn(move || {
            while !finished.load(Ordering::Relaxed) {
                let Ok((mut client,_))=socket.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                client.set_nonblocking(false).unwrap();
                let _ = client.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = client.set_write_timeout(Some(Duration::from_secs(2)));
                let mut request=BufReader::new(&mut client);
                let mut range=None;
                let mut if_range=false;
                for _ in 0..32 {
                    let mut line=String::new();
                    if request.read_line(&mut line).unwrap_or_default()==0 || line.trim().is_empty() { break; }
                    let Some((key,value))=line.trim().split_once(':') else {continue};
                    if key.eq_ignore_ascii_case("range") {
                        range=value.trim().strip_prefix("bytes=").and_then(|s| s.split_once('-'))
                            .and_then(|(a,b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)));
                    }
                    if key.eq_ignore_ascii_case("if-range") && value.trim()=="\"test\"" { if_range=true; }
                }
                let Some((first,last))=range else {continue};
                let last=last.min(bytes.len()-1);
                if matches!(fault,Fault::Redirect) {
                    let _=client.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://unit.invalid/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                }
                let range_first=match fault { Fault::WrongFirst => first+1, _=>first };
                let etag=if matches!(fault,Fault::Changed) && first>0 && if_range {"changed"} else {"test"};
                let _=write!(client,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range_first}-{last}/{}\r\nContent-Length: {}\r\nETag: \"{etag}\"\r\nConnection: close\r\n\r\n",bytes.len(),last+1-first);
                let _=client.write_all(&bytes[first..=last]);
            }
        });
        (url,stop,job)
    }

    #[test]
    fn network_mp4_discovers_languages_and_captions_on_the_video_clock() {
        use super::super::{discover_network,read_network};
        use super::super::super::subtitles::{self, Captions};
        let fixtures=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles");
        for path in ["timed-text.mp4","fragmented-text.mp4","webvtt.mp4"] {
            let (url,stop,job)=serve(std::fs::read(fixtures.join(path)).unwrap(), Fault::None);
            let tracks=discover_network(&url,path);
            let parsed=read_network(&url,path,0);
            stop.store(true,Ordering::Relaxed); job.join().unwrap();
            assert_eq!(tracks.len(),2,"{path}: {parsed:?}", parsed=parsed.as_ref().err());
            assert_eq!(tracks[0].codec,if path=="webvtt.mp4" {"webvtt"} else {"mov_text"});
            let Captions::Text(cues)=parsed.unwrap() else {panic!("expected timed text");};
            let caption=subtitles::at(&cues,0.75).unwrap();
            assert_eq!(caption.text,if path=="webvtt.mp4" {"MP4 WebVTT caption one"} else {"Native caption one"});
        }
    }

    #[test]
    fn fragmented_stpp_captions_over_http_use_sample_validity() {
        use super::super::{discover_network,read_network};
        use super::super::super::subtitles::{self, Captions};
        let path=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles/stpp-sample-window.mp4");
        let (url,stop,job)=serve(std::fs::read(&path).unwrap(), Fault::None);
        let tracks=discover_network(&url,"remote.mp4");
        let parsed=read_network(&url,"remote.mp4",0);
        stop.store(true,Ordering::Relaxed);job.join().unwrap();
        assert_eq!(tracks.len(),1,"{url}: {:?}",parsed.as_ref().err());
        assert_eq!(tracks[0].codec,"ttml");
        let Captions::Text(cues)=parsed.unwrap() else {panic!("expected TTML");};
        assert!(subtitles::at(&cues,0.6).is_none());
        assert_eq!(subtitles::at(&cues,0.7).unwrap().text,"Native TTML captions in an MP4 track");
        assert!(subtitles::at(&cues,1.0).is_none());
    }

    #[test]
    fn reads_multiple_pages_and_rejects_inconsistent_ranges_redirects_and_validators() {
        let data:Vec<u8>=(0..(PAGE*3+100)).map(|i|(i%255) as u8).collect();
        for fault in [Fault::None, Fault::WrongFirst, Fault::Redirect, Fault::Changed] {
            let (url,stop,job)=serve(data.clone(),fault);
            let source=Source::open(&url,Instant::now()+Duration::from_secs(3),true);
            let mut output=[0u8;32];
            let read=source.and_then(|r| Ok(r.read_at(PAGE-8,&mut output)?));
            stop.store(true,Ordering::Relaxed); job.join().unwrap();
            assert_eq!(read.is_ok(), matches!(fault,Fault::None));
            if read.is_ok() { assert_eq!(&output,&data[PAGE as usize-8..PAGE as usize+24]); }
        }
    }
}

