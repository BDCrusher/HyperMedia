//! Bounded HTTP GET for direct media; no credentials or cross-origin redirects.
use std::{io, time::{Duration, Instant}};
use ureq::{Agent, Body, http::{HeaderValue, Response, Uri}};

const REDIRECTS: usize = 4;
const MAX_URL: usize = 8192;

pub fn url(text: &str) -> Option<Uri> {
    if text.is_empty() || text.len()>MAX_URL || text.contains(['#','\\',' '])
        || text.chars().any(char::is_control) {
        return None;
    }
    let uri:Uri=text.parse().ok()?;
    (matches!(uri.scheme_str(),Some("http"|"https"))
        && uri.host().is_some_and(|h|!h.is_empty())
        && uri.authority().is_some_and(|a|!a.as_str().contains('@'))).then_some(uri)
}

fn effective_port(uri:&Uri)->Option<u16> {
    // Reject an unparseable explicitly specified port rather than interpreting
    // a bad authority as the scheme default.
    if uri.port().is_some() {return uri.port_u16();}
    match uri.scheme_str() {Some("http")=>Some(80),Some("https")=>Some(443),_=>None}
}

fn same_origin(a:&Uri,b:&Uri)->bool {
    a.scheme()==b.scheme() && a.host().zip(b.host()).is_some_and(|(a,b)|a.eq_ignore_ascii_case(b))
        && effective_port(a).zip(effective_port(b)).is_some_and(|(a,b)|a==b)
}

/// Resolve a server-supplied relative URI against the effective request URL.
/// Keep the query bytes and never forward credentials or leave the origin.
pub fn resolve(base:&Uri,target:&str)->io::Result<Uri> {
    let invalid=||io::Error::other("Invalid media URL or redirect.");
    if target.is_empty() || target.len()>MAX_URL || target.contains(['#','\\',' '])
        || target.chars().any(char::is_control) {return Err(invalid());}
    let base_scheme=base.scheme_str().ok_or_else(invalid)?;
    let authority=base.authority().ok_or_else(invalid)?;
    let root=format!("{base_scheme}://{authority}");
    let absolute=if target.starts_with("//") {
        format!("{base_scheme}:{target}")
    } else if target.split(['/', '?']).next().is_some_and(|p|p.contains(':')) {
        target.into()
    } else {
        let (path,query)=target.split_once('?').map_or((target,None),|(p,v)|(p,Some(v)));
        let combined=if path.is_empty() {base.path().to_owned()}
            else if path.starts_with('/') {path.to_owned()}
            else {format!("{}/{}",base.path().rsplit_once('/').map_or("",|(p,_)|p),path)};
        let combined=combined.strip_prefix('/').unwrap_or(&combined);
        let mut parts=Vec::new();
        for part in combined.split('/') {
            match part {"."=>{}, ".."=>{parts.pop();}, p=>parts.push(p)}
        }
        if (combined=="." || combined==".." || combined.ends_with("/.") || combined.ends_with("/.."))
            && !parts.last().is_some_and(|p|p.is_empty()) {parts.push("");}
        format!("{root}/{}{}",parts.join("/"),query.map_or(String::new(),|q|format!("?{q}")))
    };
    let next=url(&absolute).ok_or_else(invalid)?;
    if !same_origin(base,&next) {
        return Err(io::Error::other("Media redirects and playlist resources must stay on the original HTTP(S) origin."));
    }
    Ok(next)
}

/// Agent redirect handling must be disabled by the caller. We explicitly follow
/// only well-formed same-origin hops. Retry one transient server error when the
/// existing time budget allows it. Range validators travel on allowed hops only.
pub fn get(
    agent:&Agent,url:&Uri,range:Option<(u64,u64)>,if_range:Option<&HeaderValue>,
    expires:Instant,per_request:Duration,
)->io::Result<(Uri,Response<Body>)> {
    get_encoded(agent,url,range,if_range,expires,per_request,"identity")
}

/// Negotiate compressed text for a bounded playlist or caption read only.
/// Callers must cap the decoded size. This route never makes range requests.
pub fn get_text(
    agent:&Agent,url:&Uri,expires:Instant,per_request:Duration,
)->io::Result<(Uri,Response<Body>)> {
    get_encoded(agent,url,None,None,expires,per_request,"gzip, identity")
}

fn get_encoded(
    agent:&Agent,url:&Uri,range:Option<(u64,u64)>,if_range:Option<&HeaderValue>,
    expires:Instant,per_request:Duration,encoding:&'static str,
)->io::Result<(Uri,Response<Body>)> {
    let mut current=url.clone();
    let mut visited=vec![current.clone()];
    let mut retried=false;
    loop {
        let time=expires.saturating_duration_since(Instant::now()).min(per_request);
        if time.is_zero(){return Err(io::Error::other("The media request reached its deadline."));}
        let mut req=agent.get(current.clone()).header("Accept-Encoding",encoding)
            .config().timeout_global(Some(time)).build();
        if let Some((a,b))=range {req=req.header("Range",format!("bytes={a}-{b}"));}
        if let Some(tag)=if_range {req=req.header("If-Range",tag);}
        let resp=req.call().map_err(|_|io::Error::other("Could not reach the media server."))?;
        match resp.status().as_u16() {
            301|302|303|307|308 => {
                let mut locations=resp.headers().get_all("location").iter();
                let loc=locations.next().and_then(|v|v.to_str().ok())
                    .ok_or_else(||io::Error::other("The media server did not identify its redirect target."))?;
                if locations.next().is_some() {return Err(io::Error::other("The media server sent conflicting redirects."));}
                let next=resolve(&current,loc)?;
                if visited.len()>REDIRECTS || visited.contains(&next){
                    return Err(io::Error::other("The media server returned a redirect loop or too many redirects."));
                }
                visited.push(next.clone());
                current=next;
            }
            408|500|502|503|504 if !retried && !resp.headers().contains_key("retry-after")
                && expires.saturating_duration_since(Instant::now())>=Duration::from_millis(500) =>
            {
                retried=true;
                drop(resp);
                std::thread::sleep(Duration::from_millis(140));
            }
            _ => return Ok((current,resp)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_relative_links_without_leaving_origin() {
        let base=url("https://media.test/s/a/clip.m3u8?q=1").unwrap();
        assert_eq!(resolve(&base,"../b/clip.mp4?sig=%2B").unwrap(),"https://media.test/s/b/clip.mp4?sig=%2B");
        assert_eq!(resolve(&base,"?q=2").unwrap(),"https://media.test/s/a/clip.m3u8?q=2");
        assert!(resolve(&base,"https://MEDIA.test:443/clips/test.mp4").is_ok());
        for bad in ["//other.test/file","https://user@media.test/file","http://media.test/file",
            "https://media.test:444/file","https://media.test/file#x","file:///test.mp4","/a\\b"] {
            assert!(resolve(&base,bad).is_err(),"{bad}");
        }
    }
}

