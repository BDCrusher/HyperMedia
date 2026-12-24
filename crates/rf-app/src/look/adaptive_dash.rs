//! Conservative MPD projection for Windows' adaptive player. Only approved
//! same-origin initialization/segment URLs leave the 127.0.0.1 relay.
use anyhow::{Context as _, Result, bail, ensure};
use rf_player::network_http::{resolve, url};
use roxmltree::{Document, Node, ParsingOptions};
use std::{fmt::Write as _,sync::Arc};
use ureq::http::Uri;

const NS: &str = "urn:mpeg:dash:schema:mpd:2011";
const MAX_MANIFEST: usize = 512 * 1024;
const MAX_REPRESENTATIONS: usize = 48;
const MAX_TIMELINE: usize = 384;
const MAX_NUMBERED_SEGMENTS:u64 = 4096;
const MAX_REF: usize = 8192;
const MARKER: &str = "__DL_DASH_VALUE__";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Key { Number, Time }

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Run { tick:u64, duration:u64, count:u64, number:u64 }

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Template {
    uri: Uri,
    parameter: Option<(Key, usize)>,
    numbered: Option<Arc<[Run]>>,
}

impl Template {
    pub(super) fn variable(&self) -> Option<&'static str> {
        if self.numbered.is_some() {return Some("$Time$");}
        self.parameter.map(|(k, _)| match k { Key::Number => "$Number$", Key::Time => "$Time$" })
    }

    pub(super) fn resolve(&self, value: Option<&str>) -> Result<Uri> {
        match (self.parameter, value) {
            (None, None) => Ok(self.uri.clone()),
            (Some((_, width)), Some(text)) => {
                let value=decimal(text)?;
                let number=if let Some(runs)=&self.numbered {
                    let i=runs.partition_point(|r|r.tick<=value)
                        .checked_sub(1).context("DASH time precedes its announced window.")?;
                    let r=runs[i];
                    let delta=value-r.tick;
                    let index=delta/r.duration;
                    ensure!(delta%r.duration==0 && index<r.count,
                        "DASH time is not an announced segment start.");
                    r.number.checked_add(index).context("DASH segment number overflow.")?
                } else {value};
                let uri = self.uri.to_string();
                let (head, tail) = uri.split_once(MARKER).context("Missing DASH route placeholder.")?;
                url(&format!("{head}{number:0width$}{tail}")).context("Invalid expanded DASH route.")
            }
            _ => bail!("Wrong number of DASH route arguments."),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Target {
    Init(Uri),
    Segment(Template),
}

type Element<'a> = Node<'a, 'a>;
fn children<'a>(n: Element<'a>, name: &'static str) -> impl Iterator<Item = Element<'a>> {
    n.children().filter(move |c| c.has_tag_name((NS, name)))
}

fn one<'a>(n: Element<'a>, name: &'static str) -> Result<Option<Element<'a>>> {
    let mut rows = children(n, name);
    let first = rows.next();
    ensure!(rows.next().is_none(), "Conflicting DASH elements.");
    Ok(first)
}

fn decimal(s: &str) -> Result<u64> {
    ensure!(!s.is_empty() && s.len() <= 20 && s.bytes().all(|v| v.is_ascii_digit()), "Invalid DASH decimal.");
    Ok(s.parse()?)
}

fn simple(n: &str) -> bool {
    !n.is_empty() && n.len() <= 128 && !matches!(n, "." | "..")
        && n.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn addressing(base: &Uri, mut source: &str, id: Option<&str>, bandwidth: u64, dynamic: bool) -> Result<Template> {
    ensure!(!source.is_empty() && source.len() <= MAX_REF && !source.contains(MARKER),
        "Invalid DASH URL template size.");
    let mut remote = String::new();
    let mut parameter = None;
    loop {
        let Some((before, tail)) = source.split_once('$') else { remote.push_str(source); break; };
        remote.push_str(before);
        let (token, rest) = tail.split_once('$').context("Unclosed DASH URL variable.")?;
        source = rest;
        if token.is_empty() { remote.push('$'); continue; }
        if token == "RepresentationID" {
            let id = id.filter(|s| simple(s)).context("Invalid DASH representation ID.")?;
            remote.push_str(id);
            continue;
        }
        let (name, width) = if let Some((name, fmt)) = token.split_once('%') {
            let width = fmt.strip_prefix('0').and_then(|s| s.strip_suffix('d')).context("Unsupported DASH URL number format.")?;
            (name, usize::try_from(decimal(width)?).ok().filter(|n|(1..=20).contains(n)).context("DASH URL padding too large.")?)
        } else { (token, 0) };
        match name {
            "Bandwidth" => write!(&mut remote,"{bandwidth:0width$}")?,
            "Number" | "Time" if dynamic => {
                ensure!(parameter.is_none(), "Repeated DASH route variables are not supported.");
                parameter = Some((if name == "Number" { Key::Number } else { Key::Time }, width));
                remote.push_str(MARKER);
            }
            _ => bail!("Unsupported DASH URL variable."),
        }
        ensure!(remote.len() <= MAX_REF, "Expanded DASH URL exceeds its budget.");
    }
    let uri = resolve(base, &remote)?;
    let markers = uri.to_string().matches(MARKER).count();
    ensure!(markers == usize::from(parameter.is_some()) && !uri.authority().is_some_and(|a| a.as_str().contains(MARKER)),
        "The DASH URL template contains an invalid route variable.");
    Ok(Template { uri, parameter, numbered:None })
}

fn base_at(base: &Uri, n: Element<'_>) -> Result<Uri> {
    let Some(node) = one(n, "BaseURL")? else { return Ok(base.clone()); };
    ensure!(!node.children().any(|n| n.is_element()), "Nested DASH URL element.");
    let raw = node.text().map(str::trim).filter(|s| !s.is_empty()).context("Empty DASH base URL.")?;
    resolve(base, raw).map_err(Into::into)
}

fn escape(dst: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '<' => dst.push_str("&lt;"),
            '>' => dst.push_str("&gt;"),
            '&' => dst.push_str("&amp;"),
            '"' => dst.push_str("&quot;"),
            '\'' => dst.push_str("&apos;"),
            _ => dst.push(c),
        }
    }
}

fn attribute(out: &mut String, name: &str, value: &str) -> Result<()> {
    ensure!(value.len() <= MAX_REF && !value.chars().any(|c| c.is_control()), "Invalid DASH attribute.");
    write!(out, " {name}=\"")?;
    escape(out, value);
    out.push('"');
    ensure!(out.len() <= MAX_MANIFEST, "Projected DASH MPD is too large.");
    Ok(())
}

fn attrs(out: &mut String, n: Element<'_>, allowed: &[&str]) -> Result<()> {
    for &name in allowed {
        if let Some(value) = n.attribute(name) {
            attribute(out, name, value)?;
        }
    }
    Ok(())
}

fn inherited<'a>(nodes: &[Element<'a>], attr: &str) -> Option<&'a str> {
    nodes.iter().rev().find_map(|n| n.attribute(attr))
}

const MPD_ATTRS: &[&str] = &["id", "profiles", "type", "availabilityStartTime", "availabilityEndTime",
    "publishTime", "mediaPresentationDuration", "minimumUpdatePeriod", "minBufferTime", "timeShiftBufferDepth",
    "suggestedPresentationDelay", "maxSegmentDuration", "maxSubsegmentDuration"];
const PERIOD_ATTRS: &[&str] = &["id", "start", "duration"];
const COMMON_ATTRS: &[&str] = &["id", "contentType", "mimeType", "codecs", "lang", "width", "height", "sar",
    "frameRate", "audioSamplingRate", "segmentAlignment", "subsegmentAlignment", "startWithSAP",
    "par", "minBandwidth", "maxBandwidth", "maxWidth", "maxHeight", "maxFrameRate", "bandwidth"];

fn clock_duration_millis(s: &str) -> Result<u64> {
    let mut rest = s.strip_prefix("PT").context("Invalid DASH update interval.")?;
    let mut last = 3;
    let mut total = 0u64;
    ensure!(!rest.is_empty() && rest.len() < 48, "Invalid DASH update interval.");
    while !rest.is_empty() {
        let end = rest.find(['H', 'M', 'S']).context("Invalid DASH update interval.")?;
        let unit = match rest.as_bytes()[end] { b'H'=>2, b'M'=>1, _=>0 };
        ensure!(unit<last,"Invalid DASH update interval.");
        last=unit;
        let (n, frac) = rest[..end].split_once('.').map_or((&rest[..end],None), |(n,f)|(n,Some(f)));
        let n=decimal(n)?;
        ensure!(n<100_000,"DASH update interval exceeds its budget.");
        total+=n*[1_000,60_000,3_600_000][unit];
        if let Some(frac)=frac {
            ensure!(unit==0 && !frac.is_empty() && frac.len()<=3,"Invalid DASH update interval.");
            total+=decimal(frac)?*10u64.pow(3-frac.len() as u32);
        }
        rest=&rest[end+1..];
    }
    Ok(total)
}

fn sanitize_timeline(out:&mut String, node:Element<'_>, scale:u64)->Result<()> {
    out.push_str("<SegmentTimeline>");
    let mut count=0;
    let mut time=0u64;
    for row in children(node,"S") {
        count+=1;
        ensure!(count<=MAX_TIMELINE,"DASH segment timeline exceeds its budget.");
        let n=row.attribute("t").map(decimal).transpose()?.unwrap_or(time);
        let d=decimal(row.attribute("d").context("DASH timeline entry has no duration.")?)?;
        ensure!(d>0 && d<=3600*scale,"DASH timeline segment duration is out of range.");
        let repeat=row.attribute("r").unwrap_or("0");
        let repeats=if repeat=="-1" { 1 } else {
            decimal(repeat)?.checked_add(1).filter(|r|*r<=100_000).context("DASH timeline repeat is out of range.")?
        };
        time=d.checked_mul(repeats).and_then(|x|n.checked_add(x)).context("DASH timeline overflow.")?;
        ensure!(row.attribute("n").is_none() && row.attribute("k").is_none(),"Unsupported DASH timeline attributes.");
        out.push_str("<S");
        attrs(out,row,&["t","d","r"])?;
        out.push_str("/>");
    }
    ensure!(count>0,"Empty DASH segment timeline.");
    out.push_str("</SegmentTimeline>");
    Ok(())
}

// Windows requests DASH live segments by their raw sample timeline start.
// Match that start exactly, without adding the Period offset or
// presentationTimeOffset. The latter affects presentation, not addressing.
fn numbered_timeline(node:Element<'_>,scale:u64,first:u64,last:Option<u64>)->Result<Arc<[Run]>> {
    let mut input=children(node,"S").peekable();
    let mut runs=Vec::new();
    let (mut end,mut consumed)=(0u64,0u64);
    ensure!(last.is_none_or(|last|last>=first),"Invalid DASH numbering window.");
    while let Some(row)=input.next() {
        ensure!(runs.len()<MAX_TIMELINE,"DASH segment timeline exceeds its budget.");
        let tick=row.attribute("t").map(decimal).transpose()?.unwrap_or(end);
        ensure!(tick>=end,"Overlapping DASH segment timeline.");
        let duration=decimal(row.attribute("d").context("DASH timeline entry has no duration.")?)?;
        ensure!(duration>0 && duration<=3600*scale,"DASH timeline segment duration is out of range.");
        ensure!(row.attribute("n").is_none() && row.attribute("k").is_none(),"Unsupported DASH timeline attributes.");
        let number=first.checked_add(consumed).context("DASH start number overflow.")?;
        let repeat=row.attribute("r").unwrap_or("0");
        let count=if repeat=="-1" {
            if let Some(next)=input.peek() {
                let until=decimal(next.attribute("t").context("Repeating DASH run has no next start time.")?)?;
                let span=until.checked_sub(tick).filter(|v|*v>0 && *v%duration==0)
                    .context("Repeating DASH run does not end on the next segment boundary.")?;
                span/duration
            } else {
                last.and_then(|last|last.checked_sub(number)).and_then(|v|v.checked_add(1))
                    .context("Open-ended numbered DASH requires an explicit endNumber.")?
            }
        } else {
            decimal(repeat)?.checked_add(1).context("DASH segment repeat overflow.")?
        };
        consumed=consumed.checked_add(count).filter(|n|*n<=MAX_NUMBERED_SEGMENTS)
            .context("DASH timeline announces too many segments.")?;
        let last_number=number.checked_add(count-1).context("DASH segment number overflow.")?;
        ensure!(last.is_none_or(|last|last>=last_number),"DASH timeline exceeds endNumber.");
        end=duration.checked_mul(count).and_then(|span|tick.checked_add(span))
            .context("DASH timeline overflow.")?;
        runs.push(Run {tick,duration,count,number});
    }
    ensure!(!runs.is_empty(),"Empty DASH segment timeline.");
    Ok(runs.into())
}

fn write_numbered_timeline(out:&mut String,runs:&[Run])->Result<()> {
    out.push_str("<SegmentTimeline>");
    for r in runs {
        write!(out,"<S t=\"{}\" d=\"{}\" r=\"{}\"/>",r.tick,r.duration,r.count-1)?;
    }
    out.push_str("</SegmentTimeline>");
    Ok(())
}

fn map_route(kind: Target, assign: &mut impl FnMut(Target) -> Result<String>) -> Result<String> {
    let name=assign(kind)?;
    // Require a simple root-relative path, never another scheme/authority. The
    // relay owns the prefix and generates these; this is defense in depth.
    ensure!(name.starts_with('/') && !name.starts_with("//") && name.len()<=MAX_REF &&
        !name.split('/').any(|part|matches!(part,"."|"..")) &&
        name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c,b'/'|b'-'|b'.'|b'_'|b'$')),
        "Invalid projected DASH route name.");
    Ok(name)
}

fn write_representation(
    out:&mut String, period:Element<'_>, adaptation:Element<'_>, rep:Element<'_>, base:&Uri, dynamic:bool,
    assign:&mut impl FnMut(Target)->Result<String>,
)->Result<()> {
    let stack=[period,adaptation,rep];
    let mut templates=Vec::new();
    let mut timeline=None;
    for node in stack {
        ensure!(one(node,"SegmentList")?.is_none() && one(node,"SegmentBase")?.is_none(),
            "Adaptive DASH requires SegmentTemplate addressing.");
        if let Some(template)=one(node,"SegmentTemplate")? {
            ensure!(template.attribute("availabilityTimeOffset").is_none() &&
                template.attribute("availabilityTimeComplete").is_none_or(|s|s=="true"),
                "Low-latency chunked DASH is not supported.");
            ensure!(template.attribute("index").is_none() && template.attribute("bitstreamSwitching").is_none(),
                "DASH index or switching URLs are not supported.");
            if let Some(form)=one(template,"SegmentTimeline")? {timeline=Some(form);}
            templates.push(template);
        }
    }
    let duration=inherited(&templates,"duration").map(decimal).transpose()?;
    let timescale=inherited(&templates,"timescale").map(decimal).transpose()?.unwrap_or(1);
    ensure!((1..=1_000_000_000).contains(&timescale),"Unsupported DASH timescale.");
    ensure!(timeline.is_some() || duration.is_some_and(|d|d>0 && d<=3600*timescale),
        "DASH templates need bounded segment timing.");
    for name in ["startNumber","endNumber","presentationTimeOffset"] {
        if let Some(v)=inherited(&templates,name) { decimal(v)?; }
    }
    let bandwidth=decimal(rep.attribute("bandwidth").context("DASH representation has no bandwidth.")?)?;
    ensure!(bandwidth>0,"Invalid DASH representation bandwidth.");
    let id=rep.attribute("id");
    ensure!(id.is_none_or(simple),"Unsupported DASH representation ID.");
    let init=inherited(&templates,"initialization").context("Missing adaptive DASH initialization URL.")?;
    let media=inherited(&templates,"media").context("Missing adaptive DASH segment URL.")?;
    let init=addressing(base,init,id,bandwidth,false)?;
    let mut media=addressing(base,media,id,bandwidth,true)?;
    if dynamic {
        let authored=timeline.context("Live DASH needs an explicit SegmentTimeline; duration-only timelines are not yet supported.")?;
        match media.variable() {
            Some("$Time$")=>(),
            Some("$Number$")=>{
                let first=inherited(&templates,"startNumber").map(decimal).transpose()?.unwrap_or(1);
                let last=inherited(&templates,"endNumber").map(decimal).transpose()?;
                media.numbered=Some(numbered_timeline(authored,timescale,first,last)?);
            }
            _=>bail!("Live DASH needs a $Time$ or $Number$ media template."),
        }
    }
    let translated=media.numbered.clone();
    let expected=media.variable();
    let init=map_route(Target::Init(init.resolve(None)?),assign)?;
    let media=map_route(Target::Segment(media),assign)?;
    ensure!(expected.map_or(!media.contains('$'),|var|media.matches(var).count()==1),
        "Adaptive DASH route omitted its template variable.");
    out.push_str("<Representation");
    attrs(out,rep,COMMON_ATTRS)?;
    if let Some(a)=one(rep,"AudioChannelConfiguration")? {
        out.push('>');
        out.push_str("<AudioChannelConfiguration");
        attrs(out,a,&["schemeIdUri","value"])?;
        out.push_str("/>");
    } else { out.push('>'); }
    out.push_str("<SegmentTemplate");
    for name in ["timescale","duration","startNumber","endNumber","presentationTimeOffset"] {
        if translated.is_some() && matches!(name,"duration"|"startNumber"|"endNumber") {continue;}
        if let Some(v)=inherited(&templates,name) { attribute(out,name,v)?; }
    }
    attribute(out,"initialization",&init)?;
    attribute(out,"media",&media)?;
    if let Some(t)=timeline {
        out.push('>');
        if let Some(runs)=translated {write_numbered_timeline(out,&runs)?;}
        else {sanitize_timeline(out,t,timescale)?;}
        out.push_str("</SegmentTemplate>");
    } else {
        out.push_str("/>");
    }
    out.push_str("</Representation>");
    ensure!(out.len()<=MAX_MANIFEST,"Projected DASH MPD is too large.");
    Ok(())
}

pub(super) fn rewrite(xml:&str, mpd_url:&Uri, mut assign:impl FnMut(Target)->Result<String>)->Result<String> {
    ensure!(xml.len()<=MAX_MANIFEST,"DASH MPD exceeds its read budget.");
    let doc=Document::parse_with_options(xml,ParsingOptions {allow_dtd:false,nodes_limit:12_000})
        .context("Invalid DASH MPD XML.")?;
    let mpd=doc.root_element();
    ensure!(mpd.has_tag_name((NS,"MPD")),"Not a DASH manifest.");
    let dynamic=match mpd.attribute("type").unwrap_or("static") {
        "dynamic"=>true, "static"=>false, _=>bail!("Unsupported DASH manifest type."),
    };
    ensure!(!mpd.descendants().filter(Node::is_element).any(|n| {
        let name=n.tag_name().name();
        (n.tag_name().namespace()==Some(NS) && matches!(name,
            "ContentProtection"|"Location"|"PatchLocation"|"ContentSteering")) ||
            n.attributes().any(|a|a.namespace()==Some("http://www.w3.org/1999/xlink") ||
                (a.namespace()==Some("http://www.w3.org/XML/1998/namespace") && a.name()=="base"))
    }),"Protected or externally addressed DASH is not supported.");
    ensure!(!children(mpd,"UTCTiming").any(|n| !matches!(n.attribute("schemeIdUri"),
        Some("urn:mpeg:dash:utc:direct:2014"|"urn:mpeg:dash:utc:direct:2012"))),
        "DASH clock requests outside the manifest are not supported.");
    if dynamic {
        ensure!(mpd.attribute("availabilityStartTime").is_some(),"Live DASH must declare its availability start time.");
        if let Some(v)=mpd.attribute("minimumUpdatePeriod") {
            ensure!(clock_duration_millis(v)? >= 500,"DASH manifest requests updates too frequently.");
        }
    }
    let period=one(mpd,"Period")?.context("DASH requires one Period.")?;
    let mpd_base=base_at(mpd_url,mpd)?;
    let period_base=base_at(&mpd_base,period)?;
    let mut out=format!("<MPD xmlns=\"{NS}\"");
    attrs(&mut out,mpd,MPD_ATTRS)?;
    out.push('>');
    for utc in children(mpd,"UTCTiming").take(1) {
        out.push_str("<UTCTiming");
        attrs(&mut out,utc,&["schemeIdUri","value"])?;
        out.push_str("/>");
    }
    out.push_str("<Period");
    attrs(&mut out,period,PERIOD_ATTRS)?;
    out.push('>');
    let mut count=0;
    for ad in children(period,"AdaptationSet") {
        let ad_mime=ad.attribute("mimeType");
        let ad_type=ad.attribute("contentType");
        if ad_type.is_some_and(|v| !matches!(v,"audio"|"video")) { continue; }
        let eligible:Vec<_>=children(ad,"Representation").filter(|r|
            matches!(r.attribute("mimeType").or(ad_mime),Some("audio/mp4"|"video/mp4"))
        ).take(MAX_REPRESENTATIONS+1).collect();
        if eligible.is_empty() { continue; }
        let ad_base=base_at(&period_base,ad)?;
        count+=eligible.len();
        ensure!(count<=MAX_REPRESENTATIONS,"Too many DASH video/audio renditions.");
        out.push_str("<AdaptationSet");
        attrs(&mut out,ad,COMMON_ATTRS)?;
        out.push('>');
        if let Some(a)=one(ad,"AudioChannelConfiguration")? {
            out.push_str("<AudioChannelConfiguration");
            attrs(&mut out,a,&["schemeIdUri","value"])?;
            out.push_str("/>");
        }
        for rep in eligible {
            let base=base_at(&ad_base,rep)?;
            write_representation(&mut out,period,ad,rep,&base,dynamic,&mut assign)?;
        }
        out.push_str("</AdaptationSet>");
    }
    ensure!(count>0,"No supported MP4 renditions in this DASH manifest.");
    out.push_str("</Period></MPD>");
    ensure!(out.len()<=MAX_MANIFEST,"Projected DASH MPD is too large.");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(template:&str)->String {
        format!(r#"<MPD xmlns="{NS}" type="dynamic" profiles="urn:mpeg:dash:profile:isoff-live:2011"
            availabilityStartTime="2026-12-13T22:00:00Z" minimumUpdatePeriod="PT1S">
          <Period id="live"><AdaptationSet mimeType="video/mp4" segmentAlignment="true">
            <BaseURL>media/</BaseURL>
            {template}
            <Representation id="by-480" bandwidth="800010"><SegmentTemplate startNumber="41"/></Representation>
          </AdaptationSet></Period></MPD>"#)
    }

    fn origin()->Uri { url("https://dash.test/live/index.mpd").unwrap() }

    #[test]
    fn clean_rewrite_preserves_clock_and_expands_numeric_routes() {
        let xml=input(r#"<SegmentTemplate timescale="10" duration="10"
            initialization="$RepresentationID$/init.mp4?v=$Bandwidth$"
            media="$RepresentationID$/chunk-$Time%04d$.m4s?sig=a&amp;x=b"><SegmentTimeline><S d="10" r="3"/></SegmentTimeline></SegmentTemplate>"#);
        let mut assigned=Vec::new();
        let result=rewrite(&xml,&origin(),|target|{
            let path=match &target { Target::Init(_) => "/relay/1.mp4".into(),
                Target::Segment(t)=>format!("/relay/2.{}.m4s",t.variable().unwrap()) };
            assigned.push(target);Ok(path)
        }).unwrap();
        assert!(!result.contains("dash.test") && !result.contains("sig="));
        assert!(result.contains("minimumUpdatePeriod=\"PT1S\"") && result.contains("startNumber=\"41\""));
        assert!(result.contains("/relay/2.$Time$.m4s"));
        let Target::Init(init)=&assigned[0] else { panic!() };
        assert_eq!(init,"https://dash.test/live/media/by-480/init.mp4?v=800010");
        let Target::Segment(segments)=&assigned[1] else { panic!() };
        assert_eq!(segments.resolve(Some("49")).unwrap(),"https://dash.test/live/media/by-480/chunk-0049.m4s?sig=a&x=b");
        for value in ["","-1","+2","../../x","1/other","18446744073709551616"] { assert!(segments.resolve(Some(value)).is_err()); }
        assert!(segments.resolve(None).is_err());
    }

    #[test]
    fn translates_numbered_live_timeline_with_gaps_and_padding() {
        let doc=input(r#"<SegmentTemplate timescale="10" presentationTimeOffset="100" duration="10" endNumber="47"
            initialization="init.mp4" media="seg-$Number%04d$.m4s">
            <SegmentTimeline><S t="110" d="10" r="-1"/><S t="140" d="5" r="1"/><S t="155" d="5" r="-1"/></SegmentTimeline>
            </SegmentTemplate>"#);
        let mut segment=None;
        let projected=rewrite(&doc,&origin(),|t|Ok(match t {
            Target::Init(_)=>"/a/init.mp4".into(),
            Target::Segment(t)=>{assert_eq!(t.variable(),Some("$Time$"));segment=Some(t);"/a/seg-$Time$.m4s".into()},
        })).unwrap();
        let route=segment.unwrap();
        assert!(projected.contains("presentationTimeOffset=\"100\""));
        assert!(!projected.contains("startNumber") && !projected.contains("endNumber"));
        assert!(projected.contains("<S t=\"110\" d=\"10\" r=\"2\"/><S t=\"140\" d=\"5\" r=\"1\"/><S t=\"155\" d=\"5\" r=\"1\"/>"));
        for (t,n) in [("110",41),("120",42),("130",43),("140",44),("145",45),("155",46),("160",47)] {
            assert_eq!(route.resolve(Some(t)).unwrap().path(),format!("/live/media/seg-{n:04}.m4s"));
        }
        for t in ["0","100","111","150","161","165","18446744073709551615"] {
            assert!(route.resolve(Some(t)).is_err(),"{t}");
        }
        let new_doc=doc.replace("startNumber=\"41\"","startNumber=\"42\"")
            .replace("t=\"110\"","t=\"120\"");
        let mut changed=None;
        assert!(rewrite(&new_doc,&origin(),|t|Ok(match t {
            Target::Init(_)=>"/a/init.mp4".into(),
            Target::Segment(t)=>{changed=Some(t);"/a/new-$Time$.m4s".into()},
        })).is_ok());
        let next=changed.unwrap();
        assert_ne!(route,next);
        assert!(next.resolve(Some("110")).is_err());
        assert_eq!(route.resolve(Some("145")).unwrap(),next.resolve(Some("145")).unwrap());
    }

    #[test]
    fn rejects_unsafe_numbered_windows() {
        let atom=r#"<SegmentTemplate timescale="1" duration="1" initialization="i.m4s" media="$Number$.m4s"><SegmentTimeline><S t="6" d="2" r="2"/></SegmentTimeline></SegmentTemplate>"#;
        let ok=|text:&str| rewrite(&input(text),&origin(),|t| Ok(match t {
            Target::Init(_)=>"/x/init.mp4".into(), Target::Segment(_)=>"/x/seg-$Time$.m4s".into(),
        }));
        assert!(ok(atom).is_ok());
        for invalid in [
            atom.replace("r=\"2\"","r=\"-1\""),
            atom.replace("r=\"2\"","r=\"4096\""),
            atom.replace("r=\"2\"","n=\"42\""),
            atom.replace("r=\"2\"/>","r=\"2\"/><S t=\"7\" d=\"1\"/>"),
            atom.replace("r=\"2\"/>","r=\"-1\"/><S t=\"9\" d=\"1\"/>"),
            atom.replace("><SegmentTimeline><S t=\"6\" d=\"2\" r=\"2\"/></SegmentTimeline></SegmentTemplate>","/>"),
        ] { assert!(ok(&invalid).is_err(),"{invalid}"); }
    }

    #[test]
    fn rejects_remote_instructions_and_ambiguous_urls() {
        let clean=input(r#"<SegmentTemplate initialization="i.m4s" media="$Time$.m4s">
            <SegmentTimeline><S t="5000" d="2" r="-1"/></SegmentTimeline></SegmentTemplate>"#);
        let rewrite_safe=|s:&str| rewrite(s,&origin(),|t| Ok(match t {
            Target::Init(_)=>"/x/1.mp4".into(), Target::Segment(t)=>format!("/x/2.{}.m4s",t.variable().unwrap()),
        }));
        assert!(rewrite_safe(&clean).is_ok());
        for bad in [
            clean.replace("media/","//other.test/"),
            clean.replace("i.m4s","https://other.test/init.m4s"),
            clean.replace("$Time$.m4s","$Time$/$Number$.m4s"),
            clean.replace("$Time$.m4s","$Number$.m4s"), // no finite end for the last run
            clean.replace("$Time$.m4s","$Time$/../no-time.m4s"),
            clean.replace("$Time$.m4s","__DL_DASH_VALUE__-$Time$.m4s"),
            clean.replace("PT1S","PT0S"),
            clean.replace("<Period",r#"<UTCTiming schemeIdUri="urn:mpeg:dash:utc:http-xsdate:2014" value="http://someclock.test/"/><Period"#),
            clean.replace("<Period",r#"<Location>https://evil.test/s.mpd</Location><Period"#),
            clean.replace("<BaseURL",r#"<ContentProtection schemeIdUri="urn:dashif:foo"/><BaseURL"#),
        ] { assert!(rewrite_safe(&bad).is_err(),"{bad}"); }
    }
}

