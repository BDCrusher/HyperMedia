//! Bounded static MPEG-DASH over same-origin HTTP(S). This adapter handles
//! one Period of clear ISO BMFF media, with no live clock or adaptive switch.
use anyhow::{Context as _, Result, bail, ensure};
use roxmltree::{Document, Node, ParsingOptions};
use rf_player::network_http::{resolve, url};
use std::time::{Duration, Instant};
use ureq::http::Uri;

const NS: &str = "urn:mpeg:dash:schema:mpd:2011";
const MAX_MPD: usize = 512 * 1024;
const MAX_SEGMENTS: usize = 384;
const MAX_TEMPLATE: usize = 8192;
const MAX_CANDIDATES: usize = 48;
const MAX_SECONDS: u64 = 24 * 60 * 60;
const MAX_RANGE: u64 = 64 * 1024 * 1024;

type Element<'a> = Node<'a, 'a>;
type Part = (Uri, Option<(u64, u64)>);

#[derive(Debug)]
enum Media {
    Single(Uri),
    Fragments { init: Part, media: Vec<Part> },
}

pub(super) fn candidate(name: &str) -> bool {
    std::path::Path::new(name).extension().is_some_and(|v| v.eq_ignore_ascii_case("mpd"))
}

fn children<'a>(n: Element<'a>, name: &'static str) -> impl Iterator<Item = Element<'a>> {
    n.children().filter(move |child| child.has_tag_name((NS, name)))
}

fn child<'a>(n: Element<'a>, name: &'static str) -> Result<Option<Element<'a>>> {
    let mut candidates = children(n, name);
    let first = candidates.next();
    ensure!(candidates.next().is_none(), "Conflicting DASH elements.");
    Ok(first)
}

fn integer(s: &str) -> Result<u64> {
    ensure!(!s.is_empty() && s.len() <= 20 && s.bytes().all(|c| c.is_ascii_digit()), "Invalid DASH integer.");
    Ok(s.parse()?)
}

// Parse the time-only ISO 8601 durations used by static MPDs to nanoseconds.
// Calendar units are intentionally excluded; their length depends on a date.
fn duration(s: &str) -> Result<u64> {
    let mut rest = s.strip_prefix("PT").context("Unsupported DASH duration.")?;
    ensure!(!rest.is_empty() && rest.len() <= 60, "Invalid DASH duration.");
    let mut ns = 0u64;
    let mut previous = 3usize;
    while !rest.is_empty() {
        let mark = rest.find(['H', 'M', 'S']).context("Invalid DASH duration.")?;
        let unit = rest.as_bytes()[mark];
        let i = match unit { b'H' => 2, b'M' => 1, _ => 0 };
        ensure!(i < previous, "Invalid DASH duration order.");
        previous = i;
        let value = &rest[..mark];
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        let whole = integer(whole)?;
        ensure!(whole <= MAX_SECONDS, "DASH duration exceeds its budget.");
        let frac = if fraction.is_empty() {
            ensure!(!value.contains('.'), "Invalid DASH fractional seconds.");
            0
        } else {
            ensure!(unit == b'S' && fraction.len() <= 9, "Unsupported DASH fractional duration.");
            integer(fraction)? * 10u64.pow(9 - fraction.len() as u32)
        };
        ns += whole * [1, 60, 3600][i] * 1_000_000_000 + frac;
        rest = &rest[mark + 1..];
    }
    ensure!(ns <= MAX_SECONDS * 1_000_000_000, "DASH duration exceeds its budget.");
    Ok(ns)
}

fn range(s: &str) -> Result<(u64, u64)> {
    let (start, end) = s.split_once('-').context("Invalid DASH HTTP range.")?;
    let (start, end) = (integer(start)?, integer(end)?);
    ensure!(end < u64::MAX, "DASH HTTP range overflow.");
    let len = end.checked_sub(start).map(|d| d + 1).filter(|&v| v <= MAX_RANGE)
        .context("Invalid DASH HTTP range length.")?;
    Ok((start, len))
}

fn base(uri: &Uri, n: Element<'_>) -> Result<(Uri, bool)> {
    let Some(node) = child(n, "BaseURL")? else { return Ok((uri.clone(), false)); };
    let value = node.text().map(str::trim).filter(|s| !s.is_empty()).context("Empty DASH BaseURL.")?;
    Ok((resolve(uri, value)?, true))
}

fn inherited<'a>(nodes: &[Element<'a>], key: &str) -> Option<&'a str> {
    nodes.iter().rev().find_map(|n| n.attribute(key))
}

fn element_at<'a>(nodes: &[Element<'a>], name: &'static str) -> Result<Option<Element<'a>>> {
    for n in nodes.iter().rev() {
        if let Some(c) = child(*n, name)? { return Ok(Some(c)); }
    }
    Ok(None)
}

fn part(base: &Uri, url: Option<&str>, bytes: Option<&str>) -> Result<Part> {
    let range = bytes.map(range).transpose()?;
    ensure!(url.is_some() || range.is_some(), "DASH segment lacks an address.");
    Ok((url.map(|s| resolve(base, s)).transpose()?.unwrap_or_else(|| base.clone()), range))
}

fn from_list(base: &Uri, list: &[Element<'_>]) -> Result<Media> {
    ensure!(inherited(list, "presentationTimeOffset").map(integer).transpose()?.unwrap_or(0) == 0,
        "DASH presentation offsets are not yet supported.");
    let init = element_at(list, "Initialization")?.context("Missing DASH initialization segment.")?;
    let init = part(base, init.attribute("sourceURL"), init.attribute("range"))?;
    if let Some(timeline) = element_at(list, "SegmentTimeline")? {
        ensure!(children(timeline, "S").next().and_then(|n| n.attribute("t")).map(integer).transpose()?.unwrap_or(0) == 0,
            "Nonzero DASH presentation timelines are not supported.");
    }
    let mut media = Vec::new();
    // A SegmentList can inherit Initialization and replace the SegmentURL sequence.
    for n in list.iter().rev() {
        for seg in children(*n, "SegmentURL") {
            ensure!(media.len() < MAX_SEGMENTS, "DASH has too many segments.");
            media.push(part(base, seg.attribute("media"), seg.attribute("mediaRange"))?);
        }
        if !media.is_empty() { break; }
    }
    ensure!(!media.is_empty(), "Empty DASH segment list.");
    Ok(Media::Fragments { init, media })
}

fn expand(mut template: &str, id: Option<&str>, bandwidth: u64, number: Option<u64>, time: Option<u64>) -> Result<String> {
    ensure!(template.len() <= MAX_TEMPLATE, "DASH URL template is too long.");
    let mut out = String::new();
    loop {
        let Some((prefix, rest)) = template.split_once('$') else { out.push_str(template); break; };
        out.push_str(prefix);
        let (token, tail) = rest.split_once('$').context("Unclosed DASH URL placeholder.")?;
        template = tail;
        match token {
            "" => out.push('$'),
            "RepresentationID" => {
                let text = id.filter(|s| !s.is_empty() && s.len() <= 128 &&
                    s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')))
                    .context("Unsupported DASH representation identifier.")?;
                ensure!(!matches!(text, "." | ".."), "Invalid DASH representation identifier.");
                out.push_str(text);
            }
            _ => {
                let (key, fmt) = token.split_once('%').map_or((token, None), |(k, f)| (k, Some(f)));
                let v = match key {
                    "Number" => number,
                    "Time" => time,
                    "Bandwidth" => Some(bandwidth),
                    _ => None,
                }.context("Unsupported DASH URL placeholder.")?;
                if let Some(fmt) = fmt {
                    let w = fmt.strip_prefix('0').and_then(|f| f.strip_suffix('d'))
                        .context("Unsupported DASH numeric template format.")?;
                    let w = integer(w)?.min(21) as usize;
                    ensure!((1..=20).contains(&w), "DASH URL padding is out of range.");
                    use std::fmt::Write;
                    write!(out, "{v:0w$}")?;
                } else {
                    out.push_str(&v.to_string());
                }
            }
        }
        ensure!(out.len() <= MAX_TEMPLATE, "DASH URL expansion is too long.");
    }
    ensure!(!out.is_empty() && out.len() <= MAX_TEMPLATE, "Invalid expanded DASH URL.");
    Ok(out)
}

fn ceil_div(a: u64, b: u64) -> u64 { a / b + u64::from(a % b != 0) }

fn from_template(base: &Uri, template: &[Element<'_>], rep: Element<'_>, bandwidth: u64, duration_ns: Option<u64>) -> Result<Media> {
    let id = rep.attribute("id");
    let init = inherited(template, "initialization").context("Missing DASH initialization template.")?;
    let init = (resolve(base, &expand(init, id, bandwidth, None, None)?)?, None);
    let pattern = inherited(template, "media").context("Missing DASH segment template.")?;
    let scale = inherited(template, "timescale").map(integer).transpose()?.unwrap_or(1);
    let offset = inherited(template, "presentationTimeOffset").map(integer).transpose()?.unwrap_or(0);
    let first_number = inherited(template, "startNumber").map(integer).transpose()?.unwrap_or(1);
    ensure!(scale > 0 && scale <= 1_000_000_000, "Unsupported DASH timescale.");
    // FilmCraft presents the authored fragment clock and does not crop a Period
    // around a nonzero presentationTimeOffset; reject rather than mis-time it.
    ensure!(offset == 0, "DASH presentation offsets are not yet supported.");
    let length = duration_ns.map(|ns| ((u128::from(ns) * u128::from(scale)).div_ceil(1_000_000_000)) as u64);
    let mut media = Vec::new();
    let mut add = |time: u64| -> Result<()> {
        ensure!(media.len() < MAX_SEGMENTS, "DASH has too many segments.");
        let sequence = first_number.checked_add(media.len() as u64).context("DASH sequence overflow.")?;
        ensure!(time <= MAX_SECONDS * scale, "DASH segment clock exceeds its budget.");
        let value = expand(pattern, id, bandwidth, Some(sequence), Some(time))?;
        let uri = resolve(base, &value)?;
        ensure!(media.last().is_none_or(|prev: &Part| prev.0 != uri), "DASH template repeated a segment URL.");
        media.push((uri, None));
        Ok(())
    };
    if let Some(timeline) = element_at(template, "SegmentTimeline")? {
        let mut times = children(timeline, "S").peekable();
        let mut end = 0;
        while let Some(step) = times.next() {
            let d = step.attribute("d").map(integer).transpose()?.filter(|&v| v > 0).context("Invalid DASH segment duration.")?;
            let mut t = step.attribute("t").map(integer).transpose()?.unwrap_or(end);
            ensure!(t == end, "Nonzero or discontinuous DASH timing is not supported.");
            let r = step.attribute("r").unwrap_or("0");
            let count = if r == "-1" {
                let until = match times.peek() {
                    Some(next) => next.attribute("t").map(integer).transpose()?,
                    None => length,
                }.context("Unbounded DASH segment repetition.")?;
                ensure!(until > t, "Invalid DASH segment repeat window.");
                ceil_div(until - t, d)
            } else {
                integer(r)?.checked_add(1).context("DASH repeat overflow.")?
            };
            ensure!(count <= MAX_SEGMENTS as u64, "DASH has too many segments.");
            for _ in 0..count {
                add(t)?;
                t = t.checked_add(d).context("DASH clock overflow.")?;
            }
            ensure!(t <= MAX_SECONDS * scale, "DASH timeline exceeds its duration budget.");
            end = t;
        }
    } else {
        let d = inherited(template, "duration").map(integer).transpose()?.filter(|&v| v > 0)
            .context("DASH template needs finite timing.")?;
        let count = ceil_div(length.context("DASH template needs a Period duration.")?, d);
        ensure!(count <= MAX_SEGMENTS as u64, "DASH has too many segments.");
        for i in 0..count { add(i.checked_mul(d).context("DASH clock overflow.")?)?; }
    }
    ensure!(!media.is_empty(), "DASH has no media segments.");
    Ok(Media::Fragments { init, media })
}

#[derive(Debug)]
struct Selection { main: Vec<Media>, audio: Vec<Media> }

fn candidates(body: &str, mpd_url: &Uri) -> Result<Selection> {
    let options = ParsingOptions { allow_dtd: false, nodes_limit: 10_000 };
    let doc = Document::parse_with_options(body, options).context("Invalid DASH MPD XML.")?;
    let mpd = doc.root_element();
    ensure!(mpd.has_tag_name((NS, "MPD")), "This URL did not return a MPEG-DASH MPD.");
    ensure!(matches!(mpd.attribute("type"), None | Some("static")), "Live MPEG-DASH is not supported.");
    ensure!(!mpd.descendants().filter(Node::is_element).any(|n|
        n.has_tag_name((NS, "ContentProtection")) || n.attributes().any(|a|
            a.namespace() == Some("http://www.w3.org/1999/xlink") ||
            a.namespace() == Some("http://www.w3.org/XML/1998/namespace") && a.name() == "base")),
        "Protected DASH, XLinks, and alternate XML bases are not supported.");
    let period = child(mpd, "Period")?.context("DASH requires exactly one Period.")?;
    ensure!(period.attribute("start").map(duration).transpose()?.unwrap_or(0) == 0,
        "Nonzero DASH Period start is not supported.");
    let length = period.attribute("duration").or_else(|| mpd.attribute("mediaPresentationDuration"))
        .map(duration).transpose()?;
    let (root_base, _) = base(mpd_url, mpd)?;
    let (period_base, _) = base(&root_base, period)?;
    let mut rows = Vec::new();
    let mut audio = Vec::new();
    let mut saw_video = false;
    let mut saw_audio = false;
    let mut representations = 0;
    for ad in children(period, "AdaptationSet") {
        let ad_base = base(&period_base, ad);
        for rep in children(ad, "Representation") {
            representations += 1;
            ensure!(representations <= MAX_CANDIDATES, "DASH representation budget exceeded.");
            let stack = [period, ad, rep];
            let mime = inherited(&stack, "mimeType");
            let kind = inherited(&stack, "contentType").or_else(|| mime.and_then(|s| s.split_once('/').map(|p|p.0)));
            if kind == Some("audio") { saw_audio = true; }
            if kind == Some("video") { saw_video = true; }
            let mp4 = matches!(mime, Some("video/mp4" | "audio/mp4" | "application/mp4"));
            if !mp4 || !matches!(kind, Some("video" | "audio" | "application") | None) { continue; }
            let Some(weight) = rep.attribute("bandwidth").and_then(|v| integer(v).ok()).filter(|&v|v > 0) else { continue; };
            let supported = inherited(&stack, "codecs").is_none_or(|list| list.split(',').all(|item| matches!(
                item.trim().split('.').next(), Some("avc1" | "avc3" | "hvc1" | "hev1" | "av01" | "mp4a" | "opus")
            )));
            if !supported { continue; }
            let Ok((parent, _)) = &ad_base else { continue; };
            let (origin, explicit_base) = match base(parent, rep) { Ok(value) => value, Err(_) => continue };
            let media = (|| -> Result<Media> {
                let mut lists = Vec::new();
                let mut templates = Vec::new();
                for n in stack {
                    ensure!(child(n, "SegmentBase")?.is_none(), "DASH SegmentBase indexing is not supported.");
                    if let Some(l) = child(n, "SegmentList")? { lists.push(l); }
                    if let Some(t) = child(n, "SegmentTemplate")? { templates.push(t); }
                }
                match (lists.is_empty(), templates.is_empty()) {
                    (false, true) => from_list(&origin, &lists),
                    (true, false) => from_template(&origin, &templates, rep, weight, length),
                    (true, true) if explicit_base && !origin.path().ends_with('/') => Ok(Media::Single(origin)),
                    _ => bail!("DASH media addressing is unsupported or ambiguous."),
                }
            })();
            if let Ok(media) = media {
                if kind == Some("audio") { audio.push((weight, media)); }
                else { rows.push((weight, media)); }
            }
        }
    }
    rows.sort_by_key(|row| row.0);
    audio.sort_by_key(|row| row.0);
    if rows.is_empty() && !saw_video { rows = std::mem::take(&mut audio); }
    ensure!(!rows.is_empty(), "No supported clear MPEG-DASH representation was found.");
    ensure!(!saw_audio || !saw_video || !audio.is_empty(), "No supported separate MPEG-DASH audio representation was found.");
    Ok(Selection { main: rows.into_iter().map(|row| row.1).collect(), audio: audio.into_iter().map(|row| row.1).collect() })
}

fn open_media(entry: Media, client: &ureq::Agent, expires: Instant) -> Result<rf_player::Media> {
    match entry {
        Media::Single(uri) => rf_player::open_network_stream(&uri.to_string(), "DASH media.mp4"),
        Media::Fragments { init, media } => super::hls_vod::open_fmp4_resources(client.clone(), init, media, expires),
    }
}

#[derive(Debug)]
pub(super) struct LivePlaylist;
impl std::fmt::Display for LivePlaylist {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str("This DASH playlist is live.")}
}
impl std::error::Error for LivePlaylist {}

pub(super) fn open(raw: &str) -> Result<rf_player::Media> {
    let uri = url(raw).context("Invalid MPEG-DASH URL.")?;
    let client = super::hls_vod::client();
    let expires = Instant::now() + Duration::from_secs(18);
    let (origin, body) = super::hls_vod::text(&client, &uri, MAX_MPD, expires)
        .context("Could not read the MPEG-DASH MPD.")?;
    if Document::parse_with_options(&body, ParsingOptions{allow_dtd:false,nodes_limit:12_000}).is_ok_and(|doc|{
        let root=doc.root_element();
        root.has_tag_name((NS,"MPD")) && root.attribute("type")==Some("dynamic") && root.attribute("availabilityStartTime").is_some()
    }) {
        return Err(LivePlaylist.into());
    }
    let Selection { main, audio } = candidates(&body, &origin)?;
    let mut external_audio = None;
    let mut last = None;
    let requires_audio = !audio.is_empty();
    for entry in audio.into_iter().take(3) {
        if Instant::now() >= expires { break; }
        match open_media(entry, &client, expires) {
            Ok(media) if media.info().video.is_none() && !media.info().audio_streams.is_empty() => {
                external_audio = Some(media);
                break;
            }
            Ok(_) => {}
            Err(error) => last = Some(error),
        }
    }
    if requires_audio && external_audio.is_none() {
        return Err(last.unwrap_or_else(|| anyhow::anyhow!("No playable audio track.")))
            .context("Could not open the separate MPEG-DASH audio.");
    }
    for entry in main.into_iter().take(6) {
        if Instant::now() >= expires { break; }
        let result = open_media(entry, &client, expires).and_then(|media| {
            if let Some(audio) = &external_audio {
                media.with_external_audio(audio.clone())
            } else {
                Ok(media)
            }
        });
        match result {
            Ok(media) => return Ok(media),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("MPEG-DASH reached its opening deadline.")))
        .context("Could not open the MPEG-DASH representation.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_aligned_audio_and_video_tracks() {
        let text = input(r#"
          <AdaptationSet contentType="video" mimeType="video/mp4">
            <Representation bandwidth="5"><SegmentTemplate timescale="1" duration="1" initialization="v-init.mp4" media="v-$Number$.m4s"/></Representation>
          </AdaptationSet>
          <AdaptationSet contentType="audio" mimeType="audio/mp4">
            <Representation bandwidth="5"><SegmentTemplate timescale="1" duration="1" initialization="a-init.mp4" media="a-$Number$.m4s"/></Representation>
          </AdaptationSet>"#);
        let rows = candidates(&text,&origin()).unwrap();
        assert_eq!(rows.main.len(),1);
        assert_eq!(rows.audio.len(),1);
        let Media::Fragments {media,..}=&rows.audio[0] else {panic!()};
        assert_eq!(media[0].0.path(),"/path/a-1.m4s");
        let text=text.replace("a-init.mp4","https://elsewhere.test/a-init.mp4");
        assert!(candidates(&text,&origin()).is_err());
    }

    fn input(inner: &str) -> String {
        format!(r#"<MPD xmlns="{NS}" type="static" mediaPresentationDuration="PT3S"><Period>{inner}</Period></MPD>"#)
    }
    fn origin() -> Uri { url("http://127.0.0.1:8080/path/index.mpd").unwrap() }

    #[test]
    fn numbered_inheritance_resolves_and_pads() {
        let text = input(r#"
          <AdaptationSet mimeType="video/mp4">
            <BaseURL>media/</BaseURL>
            <SegmentTemplate timescale="10" duration="10" initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/seg-$Number%03d$-$$.m4s"/>
            <Representation id="a" bandwidth="55"><SegmentTemplate startNumber="4"/></Representation>
          </AdaptationSet>"#);
        let rows = candidates(&text, &origin()).unwrap().main;
        let Media::Fragments { init, media } = &rows[0] else { panic!() };
        assert_eq!(init.0.path(), "/path/media/a/init.mp4");
        assert_eq!(media[0].0.path(), "/path/media/a/seg-004-$.m4s");
        assert_eq!(media[2].0.path(), "/path/media/a/seg-006-$.m4s");
    }

    #[test]
    fn timeline_repetition_and_list_ranges_are_bounded() {
        let text = input(r#"<AdaptationSet mimeType="video/mp4"><SegmentTemplate timescale="10" initialization="init.mp4" media="$Time$.m4s"><SegmentTimeline><S t="0" d="10" r="-1"/></SegmentTimeline></SegmentTemplate><Representation bandwidth="99"/></AdaptationSet>"#);
        let rows = candidates(&text, &origin()).unwrap().main;
        let Media::Fragments { media, .. } = &rows[0] else { panic!() };
        assert_eq!(media.iter().map(|part| part.0.path()).collect::<Vec<_>>(), ["/path/0.m4s", "/path/10.m4s", "/path/20.m4s"]);
        let text = input(r#"<AdaptationSet mimeType="video/mp4"><Representation bandwidth="100"><BaseURL>bundle.mp4</BaseURL><SegmentList><Initialization range="0-806"/><SegmentURL mediaRange="807-1967"/></SegmentList></Representation></AdaptationSet>"#);
        let rows = candidates(&text, &origin()).unwrap().main;
        let Media::Fragments { init, media } = &rows[0] else { panic!() };
        assert_eq!(init.1, Some((0, 807)));
        assert_eq!(media[0].1, Some((807, 1161)));
    }

    #[test]
    fn rejects_other_origins_unbounded_timelines_and_protected_media() {
        let body = |addr| input(&format!(r#"<AdaptationSet mimeType="video/mp4"><Representation bandwidth="100">{addr}</Representation></AdaptationSet>"#));
        for value in [
            "<BaseURL>https://elsewhere.test/x.mp4</BaseURL>",
            "<ContentProtection schemeIdUri=\"urn:foo\"/><BaseURL>local.mp4</BaseURL>",
            "<SegmentTemplate duration=\"1\" timescale=\"10000\" initialization=\"init\" media=\"$Number$\"/>",
            "<SegmentList><Initialization sourceURL=\"init\"/><SegmentURL media=\"https://elsewhere.test/file\"/></SegmentList>",
        ] {
            assert!(candidates(&body(value), &origin()).is_err(), "{value}");
        }
        assert!(candidates(&body("<BaseURL>mine.mp4</BaseURL>").replace("static", "dynamic"), &origin()).is_err());
    }
}


