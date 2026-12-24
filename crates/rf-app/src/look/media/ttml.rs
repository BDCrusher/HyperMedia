//! Common TTML/IMSC text styling and bounded media-clock timing.
use std::{cell::RefCell, collections::HashMap, path::Path, sync::Arc};
use anyhow::{Context as _, Result, bail};
use roxmltree::{Document, Node, NodeId, ParsingOptions};
use super::{Cue, MAX_CUES, MAX_CUE_CHARS, finish_cues};
use super::super::ass::{GlyphShape, Look, Run};
use unicode_segmentation::UnicodeSegmentation as _;

const TT: &str = "http://www.w3.org/ns/ttml";
const TTP: &str = "http://www.w3.org/ns/ttml#parameter";
const TTS: &str = "http://www.w3.org/ns/ttml#styling";
const XML: &str = "http://www.w3.org/XML/1998/namespace";
const PROPS: [&str; 28] = [
    "color", "backgroundColor", "fontFamily", "fontSize", "fontWeight", "fontStyle",
    "textDecoration", "textAlign", "displayAlign", "origin", "extent", "padding",
    "textOutline", "opacity", "display", "visibility", "overflow", "writingMode", "ruby", "rubyPosition", "rubyAlign",
    "position", "lineHeight", "textCombine", "rubyReserve", "textOrientation", "wrapOption", "direction"
];
const MAX_TEXT_BYTES: usize = MAX_CUE_CHARS * 4;
const MAX_PIECES: usize = 256;
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

#[path = "ttml_image.rs"]
mod ttml_image;
pub(crate) use ttml_image::TtmlImage;
use ttml_image::{ImageBook, background_reference};
#[path = "ttml_animation.rs"]
pub(in crate::look::media) mod animation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Writing { Horizontal, VerticalRightToLeft, VerticalLeftToRight }

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RubyAnnotation {
    pub(crate) bytes: std::ops::Range<usize>,
    pub(crate) text: String,
    pub(crate) after: bool,
    pub(crate) color: Option<u32>,
    // Relative to the base glyph size, rather than the video height.
    pub(crate) ratio: f32,
    pub(crate) align: RubyAlign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RubyAlign { Start, Center, End, SpaceBetween }

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TtmlLayout {
    pub(crate) writing: Writing,
    pub(crate) ruby: Vec<RubyAnnotation>,
    pub(crate) combined: Vec<std::ops::Range<usize>>,
    pub(in crate::look::media) sideways: Vec<Sideways>,
    pub(in crate::look::media) vertical_outlines: std::collections::HashMap<usize,std::sync::Arc<GlyphShape>>,
    pub(in crate::look::media) nowrap: bool,
    pub(in crate::look::media) animations: Arc<[animation::Track]>,
    pub(in crate::look::media) motion_base: [f32; 2],
    pub(in crate::look::media) motion_hidden: bool,
    pub(in crate::look::media) motion_clock: f64,
    /// Relative to the root canvas height, same basis as Look::size.
    pub(crate) line_height: Option<f32>,
    /// Reserved before/after space as a multiple of the paragraph font.
    pub(crate) reserve: [f32;2],
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::look::media) struct Sideways {
    pub(in crate::look::media) bytes: std::ops::Range<usize>,
    pub(in crate::look::media) outline: Option<Arc<GlyphShape>>,
    pub(in crate::look::media) colors: Vec<u32>,
}

impl TtmlLayout {
    fn from_style(style: Style<'_>) -> Self {
        let writing=match style.get("writingMode") {
            Some("tb"|"tbrl"|"vertical-rl")=>Writing::VerticalRightToLeft,
            Some("tblr"|"vertical-lr")=>Writing::VerticalLeftToRight,
            _=>Writing::Horizontal,
        };
        Self {writing, ruby:Vec::new(), combined:Vec::new(), sideways:Vec::new(), vertical_outlines:Default::default(), animations:Arc::default(), motion_base:[1.;2], motion_hidden:false, motion_clock:0., nowrap:style.get("wrapOption")==Some("noWrap"), line_height:None, reserve:[0.;2]}
    }
    fn visible(&self) -> bool {
        self.writing!=Writing::Horizontal || !self.ruby.is_empty() || self.line_height.is_some() || self.reserve!=[0.;2] || self.nowrap || !self.animations.is_empty()
    }
}

#[derive(Default, Clone, Copy)]
struct Style<'a>([Option<&'a str>; PROPS.len()]);
impl<'a> Style<'a> {
    fn get(&self, key: &str) -> Option<&'a str> {
        self.0[PROPS.iter().position(|p| *p == key)?]
    }
    fn merge(&mut self, other: Self) {
        for (x,y) in self.0.iter_mut().zip(other.0) { if y.is_some() { *x=y; } }
    }
    fn any(&self) -> bool { self.0.iter().any(Option::is_some) }
}
fn style_attr<'a>(node: Node<'a,'_>, key: &str) -> Option<&'a str> {
    node.attribute((TTS,key)).or_else(|| node.attribute(("http://www.w3.org/2006/10/ttaf1#styling",key)))
}
fn own<'a>(node: Node<'a,'_>) -> Style<'a> { Style(PROPS.map(|k| style_attr(node,k))) }
fn id<'a>(node: Node<'a,'_>) -> Option<&'a str> { node.attribute((XML,"id")) }

struct Books<'a,'b> {
    styles: HashMap<&'a str,Node<'a,'b>>,
    regions: HashMap<&'a str,Node<'a,'b>>,
    animations: HashMap<&'a str,Node<'a,'b>>,
    dims: [f32;2],
    cells: [f32;2],
    ns: Option<&'a str>,
    images: RefCell<ImageBook<'a,'b>>,
    initial: Style<'a>,
}
impl<'a,'b> Books<'a,'b> {
    fn resolve(&self, node: Node<'a,'b>) -> Style<'a> {
        // Bound multi-reference graphs, including cyclic styles.
        fn apply<'a,'b>(book: &Books<'a,'b>, node: Node<'a,'b>, result: &mut Style<'a>, depth: u8, steps: &mut u8) {
            if depth>=12 || *steps>=32 { return; }
            *steps+=1;
            for key in node.attribute("style").unwrap_or("").split_ascii_whitespace().take(8) {
                if let Some(&from)=book.styles.get(key) { apply(book,from,result,depth+1,steps); }
            }
            if book.element(node,"region") {
                for child in node.children().filter(|n|book.element(*n,"style")).take(16) {
                    apply(book,child,result,depth+1,steps);
                }
            }
            result.merge(own(node));
        }
        let mut style=Style::default();
        apply(self,node,&mut style,0,&mut 0);
        style
    }
    fn element(&self, node: Node<'a,'b>, name: &str) -> bool {
        node.is_element() && node.tag_name().namespace()==self.ns && node.tag_name().name()==name
    }
    fn length(&self, value: &str, axis: usize, relative_to: f32) -> Option<f32> {
        let by_width=if axis==0 {0.01} else {0.01*self.dims[0]/self.dims[1]};
        let by_height=if axis==1 {0.01} else {0.01*self.dims[1]/self.dims[0]};
        for (unit, scale) in [("px", self.dims[axis].recip()), ("%", relative_to * 0.01),
            ("c", self.cells[axis].recip()), ("em", relative_to),
            ("rw",by_width),("rh",by_height),("vw",by_width),("vh",by_height)] {
            if let Some(raw)=value.strip_suffix(unit) { return numeric(raw).map(|v| v*scale); }
        }
        (value=="0").then_some(0.)
    }
    fn pair(&self, input: &str) -> Option<[f32;2]> {
        let mut p=input.split_ascii_whitespace();
        let x=self.length(p.next()?,0,1.)?;
        let y=self.length(p.next()?,1,1.)?;
        p.next().is_none().then_some([x,y])
    }
}
fn numeric(raw: &str) -> Option<f32> { raw.parse::<f32>().ok().filter(|x| x.is_finite() && x.abs()<=100_000.) }
fn numbers(raw: &str, parse: impl Fn(&str)->Option<f32>) -> Option<[f32;2]> {
    let mut tokens=raw.split_ascii_whitespace();
    let pair=[parse(tokens.next()?)?,parse(tokens.next()?)?];
    (tokens.next().is_none() && pair.iter().all(|n| *n>0.)).then_some(pair)
}
fn color(s: &str) -> Option<u32> {
    if let Some(hex)=s.strip_prefix('#') {
        return match hex.len() {
            6 => u32::from_str_radix(hex,16).ok().map(|x| (x<<8)|255),
            8 => u32::from_str_radix(hex,16).ok(),
            _ => None,
        };
    }
    if let Some(open)=s.find('(') {
        let count=match &s[..open] { "rgb"=>3, "rgba"=>4, _=>return None };
        let mut components=s[open+1..].strip_suffix(')')?.split(',');
        let mut rgb=[255u8;4];
        for slot in rgb.iter_mut().take(count) { *slot=components.next()?.trim().parse().ok()?; }
        return components.next().is_none().then_some(u32::from_be_bytes(rgb));
    }
    Some(match s.to_ascii_lowercase().as_str() {
        "transparent"=>0, "white"=>0xffffffff, "black"=>0x000000ff, "silver"=>0xc0c0c0ff,
        "gray"|"grey"=>0x808080ff, "red"=>0xff0000ff, "maroon"=>0x800000ff,
        "yellow"=>0xffff00ff, "olive"=>0x808000ff, "lime"=>0x00ff00ff, "green"=>0x008000ff,
        "aqua"|"cyan"=>0x00ffffff, "teal"=>0x008080ff, "blue"=>0x0000ffff,
        "navy"=>0x000080ff, "fuchsia"|"magenta"=>0xff00ffff, "purple"=>0x800080ff,
        _=>return None,
    })
}
fn family(value: &str) -> Option<String> {
    let f=value.split(',').next()?.trim().trim_matches(['\'', '"']);
    if f.is_empty() || f.len()>100 { return None; }
    Some(match f {
        "default"|"proportionalSansSerif"|"sansSerif"|"sans-serif"=>"Segoe UI",
        "proportionalSerif"|"serif"=>"Times New Roman",
        "monospaceSansSerif"|"monospace"|"monospaceSerif"=>"Consolas",
        _=>f,
    }.to_owned())
}
fn decoration(raw: &str, positive: &str, negative: &str) -> Option<bool> {
    let mut state=None;
    for word in raw.split_ascii_whitespace() {
        if word==positive { state=Some(true); }
        if word==negative || word=="none" { state=Some(false); }
    }
    state
}
fn alpha(c: u32, a: f32) -> u32 { (c & !255) | (((c & 255) as f32*a.clamp(0.,1.)).round() as u32) }

#[cfg(test)]
pub(super) fn parse_ttml(src: &str) -> Result<Vec<Cue>> {
    parse_ttml_local(src,None)
}

pub(super) fn parse_ttml_local(src: &str, parent: Option<&Path>) -> Result<Vec<Cue>> {
    parse_ttml_bounded(src,parent,f64::INFINITY)
}

/// MP4 STPP document times are media-relative; sample duration is only a bound.
pub(super) fn parse_ttml_track_sample(src: &str, composition_end: f64) -> Result<Vec<Cue>> {
    if !composition_end.is_finite() || composition_end<=0. { bail!("Invalid TTML sample end."); }
    parse_ttml_bounded(src,None,composition_end)
}

fn parse_ttml_bounded(src: &str, parent: Option<&Path>, limit:f64) -> Result<Vec<Cue>> {
    if src.len()>super::MAX_BYTES { bail!("TTML subtitle file exceeds 8 MiB."); }
    let doc = Document::parse_with_options(src, ParsingOptions {
        allow_dtd: false, nodes_limit: 150_000, ..Default::default()
    }).context("Invalid TTML subtitle XML")?;
    let root = doc.root_element();
    let ns = root.tag_name().namespace();
    if root.tag_name().name() != "tt" || !matches!(ns, None | Some(TT) | Some("http://www.w3.org/2006/10/ttaf1")) {
        bail!("This document is not TTML.");
    }
    let attr = |k| root.attribute((TTP,k)).or_else(|| root.attribute(("http://www.w3.org/2006/10/ttaf1#parameter",k)));
    if attr("timeBase").is_some_and(|x| x != "media") {
        bail!("Only media-clock TTML subtitles are supported.");
    }
    let rate = attr("frameRate").and_then(|s| s.parse::<u32>().ok()).filter(|v| (1..=10_000).contains(v));
    let ratio = attr("frameRateMultiplier").and_then(|s| {
        let mut x = s.split_ascii_whitespace();
        let a = x.next()?.parse::<u32>().ok()?;
        let b = x.next()?.parse::<u32>().ok()?;
        (a>0 && b>0).then(|| f64::from(a)/f64::from(b))
    }).unwrap_or(1.);
    let fps = f64::from(rate.unwrap_or(30))*ratio;
    let subframes = attr("subFrameRate").and_then(|v|v.parse::<u32>().ok()).filter(|v|*v > 0).unwrap_or(1);
    let ticks = attr("tickRate").and_then(|v|v.parse::<u32>().ok()).filter(|v|*v > 0).map(f64::from)
        .unwrap_or_else(|| if rate.is_some() { fps*f64::from(subframes) } else { 1. });
    let number = |s: &str| s.parse::<f64>().ok().filter(|v|v.is_finite() && *v>=0.);
    let time = |raw: &str| -> Option<f64> {
        let raw = raw.trim();
        if raw.contains(':') {
            let mut p = raw.split(':');
            let h = number(p.next()?)?;
            let m = number(p.next()?)?;
            let sec = number(p.next()?)?;
            let f = if let Some(v) = p.next() {
                let (whole, sub) = v.split_once('.').unwrap_or((v,"0"));
                (number(whole)? + number(sub)?/f64::from(subframes))/fps
            } else { 0. };
            return (p.next().is_none() && m<60. && sec<60.).then_some(h*3600.+m*60.+sec+f);
        }
        for (suffix, scale) in [("ms",0.001),("h",3600.),("m",60.),("s",1.),("f",fps.recip()),("t",ticks.recip())] {
            if let Some(v) = raw.strip_suffix(suffix) { return Some(number(v)?*scale); }
        }
        None
    };
    let dims=style_attr(root,"extent").and_then(|s| numbers(s, |x| numeric(x.strip_suffix("px")?))).unwrap_or([1920.,1080.]);
    let cells=attr("cellResolution").and_then(|s|numbers(s,numeric)).unwrap_or([32.,15.]);
    let mut book=Books { styles:HashMap::new(), regions:HashMap::new(), animations:HashMap::new(), dims, cells, ns, images:RefCell::new(ImageBook::new(parent)), initial:Style::default() };
    if let Some(head)=root.children().find(|n|book.element(*n,"head")) {
        for n in head.descendants().take(4096) {
            if book.element(n,"initial") && n.parent().is_some_and(|p|book.element(p,"styling")) {
                book.initial.merge(own(n));
            }
            if n.is_element() { book.images.get_mut().add(n, ns); }
            if let Some(name)=id(n).filter(|s|s.len()<=120) {
                if book.element(n,"style") { book.styles.insert(name,n); }
                if book.element(n,"region") { book.regions.insert(name,n); }
                if book.element(n,"animate") || book.element(n,"set") { book.animations.insert(name,n); }
            }
        }
    }
    let mut cues=Vec::new();
    let mut bytes=0;
    walk(root,0.,limit,0,Style::default(),None,false,&book,&time,&mut cues,&mut bytes)?;
    let mut cues=finish_cues(cues)?;
    super::super::ass_text::prepare_ttml_sideways(&mut cues);
    Ok(cues)
}

fn interval(node: Node<'_, '_>, base: f64, limit: f64, time: &impl Fn(&str)->Option<f64>) -> Option<(f64,f64)> {
    let start=base+node.attribute("begin").map(time).unwrap_or(Some(0.))?;
    let limit=if let Some(v)=node.attribute("end") { limit.min(base+time(v)?) } else {limit};
    let end=if let Some(v)=node.attribute("dur") { limit.min(start+time(v)?) } else {limit};
    (start.is_finite() && end>start).then_some((start,end))
}

/// TTML2 <position> uses the space left over after subtracting region extent
/// for percentage components. Physical lengths still refer to canvas units.
fn anchored_position(book:&Books<'_,'_>, input:&str, extent:[f32;2]) -> Option<[f32;2]> {
    let v:Vec<_>=input.split_ascii_whitespace().take(5).collect();
    if !(1..=4).contains(&v.len()) {return None;}
    let axes=|word:&str| match word {
        "left"|"right"=>Some(0), "top"|"bottom"=>Some(1), _=>None,
    };
    let gap=extent.map(|n|1.-n);
    let coordinate=|word:&str, axis:usize| -> Option<f32> {
        Some(match word {
            "left"|"top" if axes(word)==Some(axis)=>0.,
            "right"|"bottom" if axes(word)==Some(axis)=>gap[axis],
            "center"=>gap[axis]*0.5,
            _=>book.length(word,axis,gap[axis])?,
        })
    };
    match v.as_slice() {
        [a] => {
            let axis=axes(a).unwrap_or(0);
            let mut o=gap.map(|n|n*0.5);
            o[axis]=coordinate(a,axis)?;
            Some(o)
        }
        [a,b] if axes(a)==Some(1) || axes(b)==Some(0)=>Some([coordinate(b,0)?,coordinate(a,1)?]),
        [a,b]=>Some([coordinate(a,0)?,coordinate(b,1)?]),
        _=>{
            let mut parts:Vec<(&str,Option<&str>)>=Vec::new();
            let mut i=0;
            while i<v.len() {
                let word=v[i];
                if axes(word).is_none() && word!="center" {return None;}
                let offset=v.get(i+1).copied().filter(|n|axes(n).is_none() && *n!="center");
                if word=="center" && offset.is_some() {return None;}
                parts.push((word,offset));
                i+=if offset.is_some() {2}else{1};
            }
            if parts.len()!=2 {return None;}
            let a=axes(parts[0].0).or_else(||axes(parts[1].0).map(|b|1-b)).unwrap_or(0);
            let mut o=[0.;2];
            for (axis,(word,offset)) in [(a,parts[0]),(1-a,parts[1])] {
                let start=coordinate(word,axis)?;
                let adjust=if let Some(offset)=offset {book.length(offset,axis,gap[axis])?} else {0.};
                o[axis]=if matches!(word,"right"|"bottom"){start-adjust}else{start+adjust};
            }
            Some(o)
        }
    }
}

fn measure_layout(book:&Books<'_,'_>, style:Style<'_>, size:f32) -> TtmlLayout {
    let mut layout=TtmlLayout::from_style(style);
    let axis=usize::from(layout.writing==Writing::Horizontal);
    // Font size is measured on the canvas-height scale; convert vertical
    // columns back to the same scale after resolving physical axis lengths.
    let em=if axis==1 {size}else{size*book.dims[1]/book.dims[0]};
    let to_h=if axis==1 {1.}else{book.dims[0]/book.dims[1]};
    layout.line_height=style.get("lineHeight").and_then(|v|book.length(v,axis,em))
        .map(|n|n*to_h).filter(|n|*n>0.).map(|n|n.min(0.5));
    if let Some(raw)=style.get("rubyReserve") {
        let mut words=raw.split_ascii_whitespace();
        let side=words.next().unwrap_or("none");
        let r=words.next().and_then(|v|book.length(v,axis,em))
            .map_or(0.58,|n|(n/em.max(f32::EPSILON)).clamp(0.,2.));
        layout.reserve=match side {
            "before"|"outside"|"auto"=>[r,0.], "after"=>[0.,r], "both"=>[r,r], _=>[0.;2],
        };
    }
    layout
}

fn region(book: &Books<'_, '_>, style: Style<'_>) -> Option<super::TtmlRegion> {
    let extent=style.get("extent").and_then(|v|book.pair(v)).unwrap_or([1.,1.]);
    if extent.iter().any(|n| *n<=0.) { return None; }
    let origin=style.get("position").and_then(|v|anchored_position(book,v,extent))
        .or_else(||style.get("origin").and_then(|v|book.pair(v))).unwrap_or([0.,0.]);
    let mut padding=[0.;4];
    if let Some(p)=style.get("padding") {
        let vals:Vec<_>=p.split_ascii_whitespace().take(5).collect();
        let sides=match vals.as_slice() {
            [a]=>[*a,*a,*a,*a], [a,b]=>[*a,*b,*a,*b], [a,b,c]=>[*a,*b,*c,*b],
            [a,b,c,d]=>[*a,*b,*c,*d], _=>["0";4],
        };
        for (i,pad) in padding.iter_mut().enumerate() {
            let axis=(i+1)%2;
            *pad=book.length(sides[i],axis,extent[axis]).unwrap_or(0.).clamp(0.,extent[axis]*0.49);
        }
    }
    Some(super::TtmlRegion {
        origin:origin.map(|x|x.clamp(-2.,2.)), extent:extent.map(|x|x.min(2.)), padding,
        background:style.get("backgroundColor").and_then(color).filter(|v|v&255!=0),
        clip:style.get("overflow")!=Some("visible"),
    })
}

fn make_look(book: &Books<'_, '_>, style: Style<'_>, selected: Option<Style<'_>>) -> Look {
    let mut look=Look::default();
    look.size=style.get("fontSize").and_then(|s|book.length(s.split_ascii_whitespace().last()?,1,0.045))
        .filter(|s|*s>0.).unwrap_or(0.045);
    look.primary=style.get("color").and_then(color).unwrap_or(0xffffffff);
    let opacity=style.get("opacity").and_then(numeric).unwrap_or(1.);
    look.primary=alpha(look.primary,opacity);
    if let Some(f)=style.get("fontFamily").and_then(family) { look.font=f; }
    look.bold=style.get("fontWeight")==Some("bold");
    look.italic=matches!(style.get("fontStyle"),Some("italic"|"oblique"));
    if let Some(v)=style.get("textDecoration") {
        look.underline=decoration(v,"underline","noUnderline").unwrap_or(false);
        look.strike=decoration(v,"lineThrough","noLineThrough").unwrap_or(false);
    }
    let mut region_style=book.initial;
    if let Some(selected)=selected {region_style.merge(selected);}
    // Region geometry is resolved independently of paragraph style.
    let place=selected.is_some() || style.get("origin").is_some() || style.get("extent").is_some() || style.get("position").is_some();
    if selected.is_none() && place { region_style.merge(style); }
    if place { look.region=region(book,region_style); }
    let logical_rtl = style.get("direction")==Some("rtl") || style.get("writingMode")==Some("rltb");
    let horiz=match style.get("textAlign") {
        Some("center")=>2, Some("right")=>3, Some("left")=>1,
        Some("start") if logical_rtl=>3, Some("end") if logical_rtl=>1,
        Some("end")=>3, Some("start")=>1,
        _ if place=>1, _=>2,
    };
    let row=match style.get("displayAlign") {
        Some("before")=>6, Some("center")=>3, Some("after")=>0,
        _ if place=>6, _=>0,
    };
    look.alignment=row+horiz;
    let layout=measure_layout(book,style,look.size);
    look.ttml_layout=layout.visible().then_some(layout);
    // Legacy ASS defaults are author units, while layout consumes ratios.
    look.margin=0.045;
    look.margin_left=0.035;
    look.margin_right=0.035;
    look.outline_width=0.0015;
    if let Some(v)=style.get("textOutline") {
        look.outline_width=0.;
        let mut tokens=v.split_ascii_whitespace();
        if let Some(t)=tokens.next() {
            let thickness=if let Some(c)=color(t) {look.outline=c;tokens.next()} else {Some(t)};
            if let Some(w)=thickness.and_then(|x|book.length(x,1,look.size)) {
                look.outline_width=w.clamp(0.,0.02);
            }
        }
    }
    look.outline=alpha(look.outline,opacity);
    look.background=style.get("backgroundColor").and_then(color).map_or(0,|v|alpha(v,opacity));
    // A region's background paints its rectangle, not a duplicate box around each paragraph.
    if selected.and_then(|r|r.get("backgroundColor"))==style.get("backgroundColor") && look.region.is_some() {
        look.background=0;
    }
    look
}
const MAX_RUBY: usize = 64;

#[derive(Clone, Copy)]
struct RubyMark { group: u8, annotation: bool, hide: bool }
#[derive(Clone, Copy)]
struct RubyConfig { after: bool, align: RubyAlign }
#[derive(Default)]
struct RubyPlan {
    marks: HashMap<NodeId,RubyMark>,
    groups: Vec<RubyConfig>,
}

fn plan_ruby<'a,'b>(para: Node<'a,'b>, book: &Books<'a,'b>) -> RubyPlan {
    let mut result=RubyPlan::default();
    let mut roles=HashMap::new();
    let mut order=Vec::new();
    for node in para.descendants().filter(|n|book.element(*n,"span")).take(MAX_PIECES*2) {
        if let Some(role)=book.resolve(node).get("ruby") {
            roles.insert(node.id(),role);
            order.push((node,role));
        }
    }
    let mut pairs: HashMap<NodeId,(Vec<NodeId>,Vec<NodeId>)>=HashMap::new();
    for &(node,role) in &order {
        if role=="delimiter" {
            result.marks.insert(node.id(),RubyMark {group:0,annotation:false,hide:true});
            continue;
        }
        if !matches!(role,"base"|"text") {continue;}
        let Some(parent)=node.ancestors().skip(1).find(|n|roles.get(&n.id())==Some(&"container")) else {continue;};
        let (bases,annotations)=pairs.entry(parent.id()).or_default();
        if role=="base" {bases.push(node.id());} else {annotations.push(node.id());}
    }
    // Emit grouping in document order, not hash order. Where a producer uses
    // one annotation for a baseContainer, annotate that entire contiguous base.
    for (node,role) in order {
        if role!="container" {continue;}
        let Some((bases,annotations))=pairs.remove(&node.id()) else {continue;};
        let style=book.resolve(node);
        let config=RubyConfig {
            after:style.get("rubyPosition")==Some("after"),
            align:match style.get("rubyAlign") {
                Some("start")=>RubyAlign::Start, Some("end")=>RubyAlign::End,
                Some("spaceBetween"|"spaceAround")=>RubyAlign::SpaceBetween,
                _=>RubyAlign::Center,
            }
        };
        let first=result.groups.len().min(MAX_RUBY-1) as u8;
        if bases.len()==annotations.len() && !bases.is_empty() && result.groups.len()+bases.len()<=MAX_RUBY {
            for (base,annotation) in bases.into_iter().zip(annotations) {
                let group=result.groups.len() as u8;
                result.groups.push(config);
                result.marks.insert(base,RubyMark {group,annotation:false,hide:false});
                result.marks.insert(annotation,RubyMark {group,annotation:true,hide:false});
            }
        } else {
            let capped=result.groups.len()>=MAX_RUBY;
            if !capped {result.groups.push(config);}
            for base in bases {
                if !capped {result.marks.insert(base,RubyMark {group:first,annotation:false,hide:false});}
            }
            for annotation in annotations {
                // Excess Ruby groups still show their base reading.
                result.marks.insert(annotation,RubyMark {group:first,annotation:true,hide:capped});
            }
        }
    }
    result
}

#[derive(Clone, Copy)]
struct Piece<'a> {
    text: &'a str, start: f64, end: f64, style: Style<'a>, preserve: bool, line: bool,
    ruby: Option<RubyMark>,
    combine: Option<NodeId>,
}
fn preserve_space(node: Node<'_, '_>, inherited: bool) -> bool {
    node.attribute((XML,"space")).map_or(inherited, |v|v=="preserve")
}
fn pieces<'a,'b>(
    node: Node<'a,'b>, start: f64, end: f64, depth: u8, inherited: Style<'a>, preserve: bool,
    book: &Books<'a,'b>, time: &impl Fn(&str)->Option<f64>, out:&mut Vec<Piece<'a>>,
    plan: &RubyPlan, ruby: Option<RubyMark>,
) -> Result<()> {
    if depth>=64 || out.len()>=MAX_PIECES { bail!("TTML paragraph exceeds its inline complexity limit."); }
    let mut previous=start;
    let seq=node.attribute("timeContainer")==Some("seq");
    for child in node.children() {
        if out.len()>=MAX_PIECES { bail!("TTML paragraph exceeds its inline complexity limit."); }
        if child.is_text() {
            if let Some(text)=child.text() {
                out.push(Piece{text,start,end,style:inherited,preserve,line:false,ruby,
                    combine: (inherited.get("textCombine")==Some("all")).then_some(node.id())});
            }
        } else if book.element(child,"span") || book.element(child,"br") {
            let base=if seq {previous} else {start};
            let Some((a,b))=interval(child,base,end,time) else {continue};
            let mut style=inherited;
            style.merge(book.resolve(child));
            let space=preserve_space(child,preserve);
            let mark=plan.marks.get(&child.id()).copied().or(ruby);
            if style.get("display")!=Some("none") && style.get("visibility")!=Some("hidden") &&
                !mark.is_some_and(|m|m.hide) {
                if book.element(child,"br") {
                    out.push(Piece{text:"",start:a,end:b,style,preserve:space,line:true,ruby:mark,combine:None});
                } else {
                    pieces(child,a,b,depth+1,style,space,book,time,out,plan,mark)?;
                }
            }
            previous=b;
        }
    }
    Ok(())
}

fn run_for(style: Style<'_>, base: &Look) -> Run {
    let fg=style.get("color").and_then(color);
    let fg=fg.map(|fg|style.get("opacity").and_then(numeric).map_or(fg,|a|alpha(fg,a)));
    let deco=style.get("textDecoration");
    Run {
        primary:fg.filter(|fg|*fg!=base.primary),
        font:style.get("fontFamily").and_then(family).filter(|f|*f!=base.font),
        bold:style.get("fontWeight").map(|v|v=="bold").filter(|x|*x!=base.bold),
        italic:style.get("fontStyle").map(|v|matches!(v,"italic"|"oblique")).filter(|x|*x!=base.italic),
        underline:deco.and_then(|x|decoration(x,"underline","noUnderline")).filter(|x|*x!=base.underline),
        strike:deco.and_then(|x|decoration(x,"lineThrough","noLineThrough")).filter(|x|*x!=base.strike),
        ..Default::default()
    }
}

fn emit<'a,'b>(
    para: Node<'a,'b>, start: f64, end: f64, style: Style<'a>, selected: Option<Style<'a>>, preserve: bool,
    book: &Books<'a,'b>, time: &impl Fn(&str)->Option<f64>, cues: &mut Vec<Cue>, bytes: &mut usize,
    motion:Vec<animation::Track>, base_alpha:[f32;2], hidden:bool,
) -> Result<()> {
    *bytes=bytes.saturating_add(motion.iter().map(animation::Track::allocation).sum::<usize>());
    if *bytes>MAX_OUTPUT_BYTES {bail!("TTML output exceeds its subtitle budget.");}
    let motion:Arc<[_]>=motion.into();
    let look=make_look(book,style,selected);
    let mut runs=Vec::new();
    let plan=plan_ruby(para,book);
    pieces(para,start,end,0,style,preserve,book,time,&mut runs,&plan,None)?;
    let mut phases=vec![start,end];
    phases.extend(runs.iter().flat_map(|p|[p.start,p.end]));
    phases.sort_by(f64::total_cmp);
    phases.dedup();
    let mut rich=style.any() || selected.is_some();
    if !rich { rich=runs.iter().any(|p|p.style.any()); }
    let mut last=None::<usize>;
    for phase in phases.windows(2) {
        let (start,end)=(phase[0],phase[1]);
        let mut text=String::new();
        let mut composed=look.clone();
        let mut chars=0usize;
        let mut combined:Vec<(NodeId,std::ops::Range<usize>)>=Vec::new();
        let mut orientation=Vec::new();
        let mut ruby_ranges=vec![None::<std::ops::Range<usize>>;plan.groups.len()];
        let mut ruby_labels=vec![(String::new(),None::<u32>,0.52f32,None::<bool>);plan.groups.len()];
        for item in runs.iter().filter(|p|p.start<=start && p.end>start) {
            if let Some(mark)=item.ruby.filter(|m|m.annotation) {
                if let Some((label,ink,ratio,after))=ruby_labels.get_mut(mark.group as usize) {
                    if !item.line {
                        let chunk=item.text.trim();
                        if !label.is_empty() && !chunk.is_empty() && item.text.starts_with(char::is_whitespace) {label.push(' ');}
                        label.extend(chunk.chars().take(128usize.saturating_sub(label.chars().count())));
                    }
                    *ink=item.style.get("color").and_then(color);
                    if let Some(pos)=item.style.get("rubyPosition") {
                        *after=match pos { "after"=>Some(true), "before"=>Some(false), _=>*after };
                    }
                    if let Some(s)=item.style.get("fontSize").and_then(|s|book.length(s.split_ascii_whitespace().last()?,1,look.size)) {
                        // Paragraph size inherited by a ruby span does not
                        // override its typographic default of half size.
                        if item.style.get("fontSize")!=style.get("fontSize") {*ratio=(s/look.size).clamp(0.3,1.0);}
                    }
                }
                continue;
            }
            if item.line {
                if !item.preserve && text.ends_with(' ') {text.pop(); chars=chars.saturating_sub(1usize);}
                if chars < MAX_CUE_CHARS {text.push('\n');chars+=1;}
                continue;
            }
            let begin=text.len();
            for c in item.text.chars() {
                if chars>=MAX_CUE_CHARS || text.len()>=MAX_TEXT_BYTES {break;}
                if c.is_ascii_control() && !c.is_ascii_whitespace() {continue;}
                if c.is_ascii_whitespace() && !item.preserve {
                    if text.is_empty() || text.ends_with([' ','\t','\n']) {continue;}
                    text.push(' ');
                } else {text.push(c);}
                chars+=1;
            }
            if text.len()>begin {
                orientation.push((begin..text.len(),item.style.get("textOrientation").unwrap_or("mixed")));
            }
            if text.len()>begin && let Some(id)=item.combine {
                if let Some((_,r))=combined.last_mut().filter(|(prev,r)|*prev==id && r.end==begin) {
                    r.end=text.len();
                } else {
                    combined.push((id,begin..text.len()));
                }
            }
            if text.len()>begin && let Some(mark)=item.ruby
                && let Some(slot)=ruby_ranges.get_mut(mark.group as usize) {
                if let Some(span)=slot {span.end=text.len();}
                else {*slot=Some(begin..text.len());}
            }
            if text.len()>begin && rich {
                let mut run=run_for(item.style,&look);
                if run!=Run::default() {
                    run.bytes=begin..text.len();
                    composed.runs.push(run);
                }
            }
        }
        if !preserve { text.truncate(text.trim_end().len()); }
        if text.trim().is_empty() { continue; }
        // BR may strip collapsed trailing spaces. Clamp text-run indices to the
        // final byte length and preserve UTF-8 boundaries.
        for run in &mut composed.runs {run.bytes.end=run.bytes.end.min(text.len());}
        composed.runs.retain(|r|r.bytes.start<r.bytes.end && text.is_char_boundary(r.bytes.start) && text.is_char_boundary(r.bytes.end));
        let mut layout=composed.ttml_layout.take().unwrap_or_else(||measure_layout(book,style,look.size));
        if layout.writing!=Writing::Horizontal {
            layout.combined.extend(combined.into_iter().take(96).filter_map(|(_,mut r)| {
                r.end=r.end.min(text.len());
                let value=text.get(r.clone())?;
                let leading=value.len()-value.trim_start().len();
                r.start+=leading;
                r.end=r.start+value.trim().len();
                (r.end>r.start && !value.contains('\n')).then_some(r)
            }));
        }
        for ((base,(label,color,ratio,after)),config) in ruby_ranges.into_iter().zip(ruby_labels).zip(&plan.groups) {
            let Some(mut base)=base else {continue;};
            base.end=base.end.min(text.len());
            if label.is_empty() || base.end<=base.start || !text.is_char_boundary(base.start) || !text.is_char_boundary(base.end) {continue;}
            if text[base.clone()].contains('\n') {continue;}
            layout.ruby.push(RubyAnnotation {bytes:base,text:label,after:after.unwrap_or(config.after),color,ratio,align:config.align});
        }
        layout.ruby.sort_by_key(|r|r.bytes.start);
        let mut ruby_end=0usize;
        layout.ruby.retain(|r| {if r.bytes.start<ruby_end {return false;} ruby_end=r.bytes.end; true});
        if layout.writing!=Writing::Horizontal {
            layout.sideways=sideways_runs(&text,&orientation,&layout);
        }
        layout.animations=motion.clone();
        layout.motion_base=base_alpha;
        layout.motion_hidden=hidden;
        composed.ttml_layout=layout.visible().then_some(layout);
        let look=(rich || composed.ttml_layout.is_some()).then_some(composed);
        if let Some(i)=last {
            let previous=&mut cues[i];
            if previous.end==start && previous.text==text && previous.look==look {
                previous.end=end; previous.max_end=end;
                continue;
            }
        }
        *bytes += text.len() + look.as_ref().map_or(0,|l|l.runs.len()*64);
        if cues.len()>=MAX_CUES || *bytes>MAX_OUTPUT_BYTES {bail!("TTML output exceeds its subtitle budget.");}
        last=Some(cues.len());
        cues.push(Cue{start,end,max_end:end,text,look});
    }
    Ok(())
}

fn sideways_runs(text:&str, styles:&[(std::ops::Range<usize>,&str)], layout:&TtmlLayout)->Vec<Sideways> {
    let mut runs=Vec::<Sideways>::new();
    let mut word_len=0usize;
    let mut style_cursor=0usize;
    for (i,g) in text.grapheme_indices(true) {
        while styles.get(style_cursor).is_some_and(|(r,_)|r.end<=i){style_cursor+=1;}
        let mode=styles.get(style_cursor).filter(|(r,_)|r.contains(&i)).map_or("mixed",|(_,s)|*s);
        let end=i+g.len();
        let protected=layout.combined.iter().chain(layout.ruby.iter().map(|r|&r.bytes))
            .any(|span|span.start<end && span.end>i);
        let rotate=mode=="sideways" || (mode!="upright"
            && unicode_vo::char_orientation(g.chars().next().unwrap_or(' '))==unicode_vo::Orientation::Rotated);
        if !rotate || protected || g.chars().all(char::is_whitespace) {
            word_len=0;
            continue;
        }
        if word_len>0 && word_len<24 && let Some(prev)=runs.last_mut().filter(|r|r.bytes.end==i) {
            prev.bytes.end=end;
            word_len+=1;
        } else {
            if runs.len()>=96 {break;}
            runs.push(Sideways{bytes:i..end,outline:None,colors:Vec::new()});
            word_len=1;
        }
    }
    runs
}

fn add_bitmap(
    node: Node<'_, '_>, start: f64, end: f64, inherited: Style<'_>, selected: Option<Style<'_>>,
    book: &Books<'_, '_>, image: Arc<TtmlImage>, cues: &mut Vec<Cue>,
) -> Result<()> {
    if !start.is_finite() || !end.is_finite() || start>=end { return Ok(()); }
    let mut style=book.initial;
    if let Some(selected)=selected {style.merge(selected);}
    style.merge(inherited);
    if style.get("display")==Some("none") || style.get("visibility")==Some("hidden") { return Ok(()); }
    if cues.len()>=MAX_CUES { bail!("Too many TTML subtitle cues."); }
    let mut look=make_look(book,style,selected);
    // An image with no explicit region occupies its native dimensions on the
    // TTML root canvas. IMSC image documents normally author a region rectangle.
    if look.region.is_none() {
        look.region=Some(super::TtmlRegion{
            origin:[0.,0.], extent:[(image.width as f32/book.dims[0]).clamp(0.001,1.),
                (image.height as f32/book.dims[1]).clamp(0.001,1.)],
            padding:[0.;4], background:None, clip:true,
        });
    }
    look.ttml_image=Some(image);
    let label = node.descendants().take(32).find(|n|
        n.is_element() && n.tag_name().name()=="altText")
        .and_then(|n| n.text()).unwrap_or("").trim().chars().take(MAX_CUE_CHARS).collect();
    cues.push(Cue{start,end,max_end:end,text:label,look:Some(look)});
    Ok(())
}

fn walk<'a,'b>(
    node: Node<'a,'b>, base: f64, limit: f64, depth: u8, mut inherited: Style<'a>, inherited_region: Option<&'a str>,
    preserve: bool, book: &Books<'a,'b>, time: &impl Fn(&str)->Option<f64>, cues: &mut Vec<Cue>, bytes: &mut usize,
) -> Result<f64> {
    if depth>=64 {bail!("TTML subtitles are nested too deeply.");}
    let Some((start,end))=interval(node,base,limit,time) else {return Ok(base)};
    let explicit=node.attribute("end").is_some() || node.attribute("dur").is_some();
    // Root extent describes the coordinate reference, not a region on its own.
    if depth>0 { inherited.merge(book.resolve(node)); }
    let selected=node.attribute("region").or(inherited_region).or_else(|| {
        // Some STPP encoders wrap the whole paragraph in one region-bearing
        // span. Promote only an unambiguous sole wrapper; leave genuinely
        // multi-region paragraphs on the regular fallback.
        if !book.element(node,"p") {return None;}
        let mut children=node.children().filter(|n|n.is_element() || n.text().is_some_and(|v|!v.trim().is_empty()));
        let span=children.next()?;
        if !book.element(span,"span") || children.next().is_some() {return None;}
        span.attribute("region")
    });
    let preserve=preserve_space(node,preserve);
    if end.is_finite() && (book.element(node,"div") || book.element(node,"image")) {
        let selected_node=selected.and_then(|k|book.regions.get(k)).copied();
        let background=background_reference(node).or_else(||selected_node.and_then(background_reference));
        let bitmap={
            let mut assets=book.images.borrow_mut();
            if book.element(node,"image") {assets.for_element(node,book.ns)}
            else { background.and_then(|r|assets.resolve(r,book.ns)) }
        };
        if let Some(bitmap)=bitmap {
            add_bitmap(node,start,end,inherited,selected_node.map(|n|book.resolve(n)),book,bitmap,cues)?;
        }
        if book.element(node,"image") {return Ok(end);}
    }
    if book.element(node,"p") {
        if !end.is_finite() {return Ok(base);}
        let r_node=selected.and_then(|n|book.regions.get(n)).copied();
        let r=r_node.map(|n|book.resolve(n));
        let mut style=book.initial;
        if let Some(r)=r {style.merge(r);}
        style.merge(inherited);
        let mut motion=Vec::new();
        if let Some(r_node)=r_node {
            if let Some((a,b))=interval(r_node,0.,f64::INFINITY,time) {
                animation::tracks(book,r_node,(a,b),true,r.unwrap_or_default(),time,&mut motion);
            }
        }
        animation::tracks(book,node,(start,end),false,style,time,&mut motion);
        let hidden=style.get("display")==Some("none") || style.get("visibility")==Some("hidden");
        if !hidden || motion.iter().any(|t|t.property==animation::Property::Visible) {
            let base_alpha=if motion.iter().any(|t|t.property==animation::Property::Opacity) {
                let a=[r.and_then(|s|s.get("opacity")).and_then(numeric).unwrap_or(1.),
                    inherited.get("opacity").and_then(numeric).unwrap_or(1.)].map(|v|v.clamp(0.,1.));
                // Compose the opacity around the entire caption instead of baking it into ink.
                let idx=PROPS.iter().position(|p|*p=="opacity").unwrap();
                style.0[idx]=None;
                a
            } else {[1.;2]};
            emit(node,start,end,style,r,preserve,book,time,cues,bytes,motion,base_alpha,hidden)?;
        }
        return Ok(end);
    }
    let seq=node.attribute("timeContainer")==Some("seq");
    let mut previous=start;
    for child in node.children().filter(|n|book.element(*n,"body") || book.element(*n,"div") || book.element(*n,"p") || book.element(*n,"image")) {
        let child_end=walk(child,if seq {previous} else {start},end,depth+1,inherited,selected,preserve,book,time,cues,bytes)?;
        previous=previous.max(child_end);
    }
    Ok(if explicit {end}else{previous})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_region_motion_fades_and_sequential_repeats_on_media_clock() {
        use animation::{Property,Value};
        let src=r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling">
        <head><layout><region xml:id="r" tts:origin="10% 10%" tts:extent="20% 20%" tts:opacity="0.25" timeContainer="seq">
          <animate begin="1s" dur="2s" tts:origin="10% 10%;50% 10%" fill="freeze"/>
          <animate dur="1s" repeatCount="2" tts:opacity="0;1" fill="freeze"/>
        </region></layout></head>
        <body><div><p region="r" begin="1s" end="8s">show <span begin="3s">more</span></p></div></body>
        </tt>"#;
        let cues=parse_ttml(src).unwrap();
        assert_eq!(cues.len(),2);
        let l=cues[1].look.as_ref().unwrap().ttml_layout.as_ref().unwrap();
        let a=&l.animations;
        assert_eq!(l.motion_base,[0.25,1.]);
        assert_eq!(a[0].property,Property::Origin);
        let Some(Value::Point(x))=a[0].sample(2.) else {panic!("missing motion")};
        assert!((x[0]-0.3).abs()<0.0001);
        let Some(Value::Point(x))=a[0].sample(4.) else {panic!("missing frozen origin")};
        assert!((x[0]-0.5).abs()<0.0001);
        assert_eq!(a[1].sample(2.9),None);
        assert_eq!(a[1].sample(4.5),Some(Value::Scalar(0.5)));
        assert_eq!(a[1].sample(6.),Some(Value::Scalar(1.)));
    }

    #[test]
    fn handles_referenced_discrete_set_color_and_invalid_splines() {
        use animation::Value;
        let src=r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling">
        <head><animation><animate xml:id="test" begin="1s" dur="2s" calcMode="discrete"
          keyTimes="0;0.25;0.9" tts:color="red;green;blue"/></animation></head>
        <body><p animate="test" begin="2s" end="8s" tts:visibility="hidden">caption
          <set begin="1s" dur="3s" tts:visibility="visible"/>
          <animate begin="1s" dur="3s" calcMode="spline" tts:opacity="0;1"/>
        </p></body></tt>"#;
        let cues=parse_ttml(src).unwrap();
        let l=cues[0].look.as_ref().unwrap().ttml_layout.as_ref().unwrap();
        assert!(l.motion_hidden);
        assert_eq!(l.animations.len(),2);
        assert_eq!(l.animations[0].sample(3.0),Some(Value::Color(0xff0000ff)));
        assert_eq!(l.animations[0].sample(3.5),Some(Value::Color(0x008000ff)));
        assert_eq!(l.animations[0].sample(5.0),None);
        assert_eq!(l.animations[1].sample(3.5),Some(Value::Visible(true)));
        assert_eq!(l.animations[1].sample(6.0),None);
    }


    #[test]
    fn document_initial_styles_are_lower_precedence_than_region_and_span() {
        let doc=r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling" tts:extent="1280px 720px">
          <head><styling><initial tts:fontSize="48px" tts:color="white" tts:rubyReserve="before"/>
          <initial tts:color="yellow"/></styling><layout><region xml:id="v" tts:color="lime"/></layout></head>
          <body><div><p begin="1s" end="2s" region="v">one <span tts:color="cyan">two</span></p></div></body>
        </tt>"#;
        let cues=parse_ttml(doc).unwrap();
        let look=cues[0].look.as_ref().unwrap();
        assert!((look.size-48./720.).abs()<0.00001);
        assert_eq!(look.primary,0x00ff00ff);
        assert_eq!(look.runs[0].primary,Some(0x00ffffff));
        assert!(look.ttml_layout.as_ref().unwrap().reserve[0]>0.5);
    }

    #[test]
    fn authored_positions_nested_styles_and_ruby_reserve() {
        // TTML2's published Position example uses nested <style> with a
        // center/bottom anchor and an offset based on free space.
        let src=r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling" tts:extent="640px 480px">
         <head><layout><region xml:id="r"><style tts:extent="308px 92px"/><style tts:position="center bottom 10%"/></region></layout></head>
         <body><div><p region="r" begin="1s" end="2s" tts:fontSize="24px" tts:lineHeight="1.5em" tts:rubyReserve="both 50%">example</p></div></body></tt>"#;
        let cues=parse_ttml(src).unwrap();
        let look=cues[0].look.as_ref().unwrap();
        let r=look.region.unwrap();
        assert!((r.origin[0]-0.259375).abs()<0.00001);
        assert!((r.origin[1]-0.7275).abs()<0.00001);
        let layout=look.ttml_layout.as_ref().unwrap();
        assert!(layout.reserve.into_iter().all(|v|(v-0.5).abs()<0.00001));
        assert!((layout.line_height.unwrap()-0.075).abs()<0.00001);
    }

    #[test]
    fn tate_chu_yoko_joins_within_but_not_across_element_boundaries() {
        let src=r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling" tts:extent="1280px 720px">
          <head><layout><region xml:id="v" tts:position="right 5vw top 10vh" tts:extent="20vw 50vh" tts:writingMode="tbrl"/></layout></head>
          <body><div><p begin="1s" end="2s"><span region="v">第<span tts:textCombine="all">12</span><span tts:textCombine="all">34</span>回</span></p></div></body></tt>"#;
        let cues=parse_ttml(src).unwrap();
        let look=cues[0].look.as_ref().unwrap();
        let r=look.region.unwrap();
        assert!((r.origin[0]-0.75).abs()<0.00001);
        assert!((r.origin[1]-0.1).abs()<0.00001);
        let layout=look.ttml_layout.as_ref().unwrap();
        assert_eq!(layout.writing,Writing::VerticalRightToLeft);
        assert_eq!(layout.combined.iter().map(|r|&cues[0].text[r.clone()]).collect::<Vec<_>>(),["12","34"]);
    }

    #[test]
    fn ruby_spans_keep_unicode_base_order_and_timed_annotations() {
        let source=r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling">
          <body><div><p begin="1s" end="3s">a <span tts:ruby="container"><span tts:ruby="baseContainer"><span tts:ruby="base">日</span><span tts:ruby="base">本</span></span><span tts:ruby="textContainer"><span tts:ruby="text">に</span><span tts:ruby="text" begin="0.5s" tts:rubyPosition="after">ほん</span></span></span> b</p></div></body>
        </tt>"#;
        let cues=parse_ttml(source).unwrap();
        assert_eq!(cues.len(),2);
        for cue in &cues {assert_eq!(cue.text,"a 日本 b");}
        let first=cues[0].look.as_ref().unwrap().ttml_layout.as_ref().unwrap();
        assert_eq!(first.ruby.len(),1);
        assert_eq!(&cues[0].text[first.ruby[0].bytes.clone()],"日");
        assert_eq!(first.ruby[0].text,"に");
        let second=cues[1].look.as_ref().unwrap().ttml_layout.as_ref().unwrap();
        assert_eq!(second.ruby.len(),2);
        assert_eq!(&cues[1].text[second.ruby[1].bytes.clone()],"本");
        assert!(second.ruby[1].after);
        assert_eq!(cues[1].start,1.5);
    }

    #[test]
    fn writing_modes_are_applied_from_each_region() {
        let source=r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling">
          <head><layout><region xml:id="rl" tts:writingMode="tbrl"/><region xml:id="lr" tts:writingMode="tblr"/></layout></head>
          <body><div><p region="rl" begin="1s" end="2s">AB<br/>CD</p><p region="lr" begin="2s" end="3s">EF</p></div></body></tt>"#;
        let cues=parse_ttml(source).unwrap();
        assert_eq!(cues[0].text,"AB\nCD");
        assert_eq!(cues[0].look.as_ref().unwrap().ttml_layout.as_ref().unwrap().writing,Writing::VerticalRightToLeft);
        assert_eq!(cues[1].look.as_ref().unwrap().ttml_layout.as_ref().unwrap().writing,Writing::VerticalLeftToRight);
    }

    #[test]
    fn embedded_document_uses_sample_end_as_upper_bound() {
        let c=parse_ttml_track_sample("<tt><body><p>sample</p></body></tt>",1.25).unwrap();
        assert_eq!((c[0].start,c[0].end),(0.0,1.25));
        assert!(parse_ttml_track_sample("<tt><body><p>sample</p></body></tt>",f64::INFINITY).is_err());
    }

    #[test]
    fn imsc_base64_png_and_ttml2_source_share_decoded_frame() {
        let src=include_str!("../../../fixtures/subtitles/ttml-image.ttml");
        let cues=parse_ttml(src).unwrap();
        assert_eq!(cues.len(),2);
        assert_eq!((cues[0].start,cues[0].end),(0.45,1.35));
        assert_eq!((cues[1].start,cues[1].end),(1.55,2.25));
        let first=cues[0].look.as_ref().unwrap();
        let second=cues[1].look.as_ref().unwrap();
        let img=first.ttml_image.as_ref().unwrap();
        assert_eq!((img.width,img.height),(120,40));
        assert!(Arc::ptr_eq(img,second.ttml_image.as_ref().unwrap()));
        assert!((first.region.unwrap().origin[1]-0.1).abs()<0.0001);
        assert!((second.region.unwrap().origin[1]-0.5).abs()<0.0001);
    }

    #[test]
    fn local_png_neighbors_work_but_external_references_do_not() {
        let src=include_str!("../../../fixtures/subtitles/ttml-image.ttml");
        let root=std::env::temp_dir().join(format!("directlook-ttml-image-{}",std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file=root.join("caption.png");
        std::fs::write(&file, include_bytes!("../../../fixtures/subtitles/ttml-image.png")).unwrap();
        let local=src.replace("#graphic","caption.png");
        assert!(parse_ttml(&local).is_err());
        assert_eq!(parse_ttml_local(&local,Some(&root)).unwrap().len(),2);
        for invalid in ["../caption.png","C:/caption.png","file:///caption.png","https://example.invalid/caption.png"] {
            assert!(parse_ttml_local(&src.replace("#graphic",invalid),Some(&root)).is_err());
        }
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn imsc_region_css_and_inline_timing() {
        let input=r##"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling"
             tts:extent="1280px 720px"><head><styling>
          <style xml:id="reference" tts:color="yellow" tts:fontFamily="monospace"/>
          <style xml:id="caption" style="reference" tts:textAlign="right" tts:fontSize="36px"/>
          <style xml:id="red" tts:color="#ec1010cc" tts:fontWeight="bold" tts:textDecoration="underline"/>
          </styling><layout><region xml:id="top" style="caption" tts:displayAlign="before"
            tts:origin="128px 10%" tts:extent="60% 20%" tts:padding="2% 4%" tts:backgroundColor="rgba(0,0,0,128)"/>
          </layout></head><body region="top"><div><p begin="0.5s" end="2s">Alpha
            <span begin="250ms" end="1s" style="red">Bé</span></p></div></body></tt>"##;
        let c=parse_ttml(input).unwrap();
        assert_eq!(c.iter().map(|x|x.text.as_str()).collect::<Vec<_>>(),["Alpha","Alpha Bé","Alpha"]);
        assert_eq!((c[1].start,c[1].end),(0.75,1.5));
        let l=c[1].look.as_ref().unwrap();
        assert_eq!(l.font,"Consolas");
        assert!((l.size-0.05).abs()<0.001);
        assert_eq!(l.alignment,9);
        assert_eq!(l.background,0);
        assert_eq!(l.primary,0xffff00ff);
        let r=l.region.unwrap();
        assert_eq!(r.background,Some(128));
        assert!((r.extent[0]-0.6).abs()<0.0001 && (r.extent[1]-0.2).abs()<0.0001);
        assert!((r.origin[0]-0.1).abs()<0.0001 && (r.origin[1]-0.1).abs()<0.0001);
        let span=&l.runs[0];
        assert_eq!(&c[1].text[span.bytes.clone()],"Bé");
        assert_eq!(span.primary,Some(0xec1010cc));
        assert_eq!(span.underline,Some(true));
    }

    #[test]
    fn inherited_timing_and_whitespace_remain_backward_compatible() {
        let s=r#"<tt xmlns="http://www.w3.org/ns/ttml"><body begin="100ms" end="2s"><div begin="200ms">
            <p begin="00:00:00.200" dur="8s">Hello &amp; <span>hi</span><br/> Line two</p></div></body></tt>"#;
        let c=parse_ttml(s).unwrap();
        assert_eq!(c[0].text,"Hello & hi\nLine two");
        assert_eq!((c[0].start,c[0].end),(0.5,2.));
        assert!(c[0].look.is_none());
    }

    #[test]
    fn cyclic_style_resolution_and_invisible_spans_are_bounded() {
        let s=r#"<tt xmlns:tts="http://www.w3.org/ns/ttml#styling"><head>
            <style xml:id="loop" style="loop" tts:color="lime"/></head>
            <body><div><p begin="0.5s" end="1.5s" style="loop">OK<span tts:display="none">bad</span></p></div></body></tt>"#;
        let c=parse_ttml(s).unwrap();
        assert_eq!(c[0].text,"OK");
        assert_eq!(c[0].look.as_ref().unwrap().primary,0x00ff00ff);
    }

    #[test]
    fn sideways_groups_words_and_preserves_upright_and_combined_text() {
        let input=r#"<tt xmlns:tts="http://www.w3.org/ns/ttml#styling"><body><div>
          <p begin="1s" end="3s" tts:writingMode="tbrl">漢AV<span tts:textOrientation="upright">XYZ</span><span tts:textCombine="all">12</span>يوم</p>
        </div></body></tt>"#;
        let cues=parse_ttml(input).unwrap();
        let c=&cues[0]; let layout=c.look.as_ref().unwrap().ttml_layout.as_ref().unwrap();
        let runs:Vec<_>=layout.sideways.iter().map(|s|&c.text[s.bytes.clone()]).collect();
        assert_eq!(runs,["AV","يوم"]);
        assert_eq!(&c.text[layout.combined[0].clone()],"12");
    }

    #[test]
    fn explicit_sideways_can_rotate_upright_unicode_and_no_wrap_is_preserved() {
        let input=r#"<tt xmlns:tts="http://www.w3.org/ns/ttml#styling">
          <head><layout><region xml:id="rail" tts:writingMode="tblr" tts:wrapOption="noWrap"/></layout></head>
          <body><div><p region="rail" begin="1s" end="2s"><span tts:textOrientation="sideways">漢字</span></p>
          <p begin="2s" end="3s" tts:direction="rtl" tts:textAlign="start" tts:wrapOption="noWrap">RTL</p></div></body></tt>"#;
        let cs=parse_ttml(input).unwrap();
        let l=cs[0].look.as_ref().unwrap().ttml_layout.as_ref().unwrap();
        assert!(l.nowrap);
        assert_eq!(l.writing,Writing::VerticalLeftToRight);
        assert_eq!(&cs[0].text[l.sideways[0].bytes.clone()],"漢字");
        let look=cs[1].look.as_ref().unwrap();
        assert_eq!(look.alignment % 3,0);
        assert!(look.ttml_layout.as_ref().unwrap().nowrap);
    }

}
