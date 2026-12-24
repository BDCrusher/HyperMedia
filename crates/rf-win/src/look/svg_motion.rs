//! A bounded SVG SMIL sampler. No browser, script, or external resources are executed.
//! Unsupported, event-driven, or CSS animations keep the static rendering.
use std::ops::Range;

const NS: &str = "http://www.w3.org/2000/svg";
const ATTRS: &[&str] = &["x","y","cx","cy","r","rx","ry","x1","x2","y1","y2","width","height",
    "opacity","fill-opacity","stroke-opacity","stroke-width","stroke-dashoffset","offset",
    "stop-opacity","fill","stroke","stop-color"];
const MAX_XML: usize = 512 * 1024;
const MAX_TRACKS: usize = 32;

struct Track {
    name: String,
    range: Range<usize>,
    write_name: bool,
    values: Vec<Value>,
    keys: Vec<f32>,
    start: f32,
    duration: f32,
    repeat: Option<f32>,
    freeze: bool,
    discrete: bool,
    transform: Option<String>,
}

#[derive(Clone)]
enum Value { Numeric(Vec<f32>, String), Color([u8;3]) }

pub(super) struct Motion<'a> {
    xml: &'a str,
    tracks: Vec<Track>,
    pub(super) seconds: f32,
}

fn time(input: &str) -> Option<f32> {
    let input = input.trim();
    let (input, factor) = if let Some(s)=input.strip_suffix("ms") {(s,0.001)}
        else if let Some(s)=input.strip_suffix('s') {(s,1.)}
        else if let Some(s)=input.strip_suffix("min") {(s,60.)}
        else {(input,1.)};
    let seconds=input.parse::<f32>().ok()? * factor;
    (seconds.is_finite() && seconds>=0. && seconds<=60.).then_some(seconds)
}

fn numbers(raw: &str) -> Option<Vec<f32>> {
    let value=raw.split(|c: char| c.is_whitespace() || c==',').filter(|x| !x.is_empty())
        .map(|s| s.parse::<f32>().ok().filter(|x|x.is_finite() && x.abs()<=1_000_000.))
        .collect::<Option<Vec<_>>>()?;
    (!value.is_empty() && value.len()<=6).then_some(value)
}

fn value(raw: &str, transform: bool) -> Option<Value> {
    let raw=raw.trim();
    if transform { return Some(Value::Numeric(numbers(raw)?,String::new())); }
    if let Some(hex) = raw.strip_prefix('#') {
        let color = u32::from_str_radix(hex,16).ok()?;
        return match hex.len() {
            3 => Some(Value::Color([((color>>8)&15)as u8*17,((color>>4)&15)as u8*17,(color&15)as u8*17])),
            6 => Some(Value::Color([(color>>16)as u8,(color>>8)as u8,color as u8])),
            _ => None,
        };
    }
    let color = match raw {
        "black"=>Some([0,0,0]),"white"=>Some([255,255,255]),"red"=>Some([255,0,0]),
        "green"=>Some([0,128,0]),"blue"=>Some([0,0,255]),"yellow"=>Some([255,255,0]),_=>None,
    };
    if let Some(c)=color {return Some(Value::Color(c));}
    for unit in ["px","%",""] {
        if let Some(n)=raw.strip_suffix(unit).and_then(numbers).filter(|x|x.len()==1) {
            return Some(Value::Numeric(n,unit.to_string()));
        }
    }
    None
}

fn compatible(a: &Value, b: &Value) -> bool {
    match (a,b) {
        (Value::Numeric(a,x),Value::Numeric(b,y)) => a.len()==b.len() && x==y,
        (Value::Color(_),Value::Color(_)) => true,
        _ => false,
    }
}

fn mix(a: &Value, b: &Value, t: f32) -> String {
    let mix=|a:f32,b:f32| a+(b-a)*t;
    match (a,b) {
        (Value::Numeric(a,unit),Value::Numeric(b,_)) =>
            a.iter().zip(b).map(|(&a,&b)|format!("{:.5}",mix(a,b))).collect::<Vec<_>>().join(" ")+unit,
        (Value::Color(a),Value::Color(b)) => {
            let ch=|i:usize| mix(a[i].into(),b[i].into()).round() as u8;
            format!("#{:02x}{:02x}{:02x}",ch(0),ch(1),ch(2))
        }
        _ => String::new(),
    }
}

impl<'a> Motion<'a> {
    pub(super) fn read(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len()>MAX_XML || !bytes.windows(8).any(|b|b==b"<animate") {return None;}
        let xml=std::str::from_utf8(bytes).ok()?;
        let doc=roxmltree::Document::parse_with_options(xml,roxmltree::ParsingOptions {
            allow_dtd:false, nodes_limit: 20_000, ..Default::default()
        }).ok()?;
        let mut tracks=Vec::<Track>::new();
        let mut seconds=0f32;
        for n in doc.descendants().filter(|n|n.has_tag_name((NS,"animate")) || n.has_tag_name((NS,"animateTransform"))) {
            let Some(parent)=n.parent_element() else {continue};
            if n.attributes().any(|a|a.name()=="href")
                || n.attribute("additive").is_some_and(|v|v!="replace")
                || n.attribute("accumulate").is_some_and(|v|v!="none")
                || n.attribute("end").is_some() || n.attribute("repeatDur").is_some() {continue}
            let transform_node=n.has_tag_name((NS,"animateTransform"));
            let name=if transform_node {"transform"} else if let Some(a)=n.attribute("attributeName").filter(|a|ATTRS.contains(a)) {a} else {continue};
            if parent.attribute("style").is_some_and(|style|style.split(';').any(|decl|decl.split_once(':').is_some_and(|(prop,_)|prop.trim()==name))) {continue;}
            let transform=if transform_node {
                let Some(t)=n.attribute("type").filter(|t| ["translate","scale","rotate","skewX","skewY"].contains(t)) else{continue};
                Some(t.to_string())
            }else{None};
            let Some(duration)=n.attribute("dur").and_then(time).filter(|x|*x>=0.04) else{continue};
            let Some(start)=time(n.attribute("begin").unwrap_or("0")) else{continue};
            if start>=10. {continue;}
            let repeat=match n.attribute("repeatCount").unwrap_or("1") {
                "indefinite"=>None,
                raw=>if let Some(n)=raw.parse::<f32>().ok().filter(|n|n.is_finite() && *n>=1.) {Some(n)}else{continue},
            };
            let mode=n.attribute("calcMode").unwrap_or("linear");
            if !["linear","discrete"].contains(&mode){continue;}
            let discrete=mode=="discrete";
            let base=parent.attribute(name).unwrap_or(match name {"opacity"|"fill-opacity"|"stroke-opacity"|"stop-opacity"=>"1", "fill"|"stop-color"=>"black", "transform"=>"0", _=>"0"});
            let values=if let Some(raw)=n.attribute("values") {
                raw.split(';').take(33).map(|s|value(s,transform_node)).collect::<Option<Vec<_>>>()
            } else {
                n.attribute("to").and_then(|to|Some(vec![value(n.attribute("from").unwrap_or(base),transform_node)?,value(to,transform_node)?]))
            };
            let Some(values)=values.filter(|v|(2..=32).contains(&v.len()) && v.windows(2).all(|v|compatible(&v[0],&v[1]))) else {continue;};
            let keys=if let Some(raw)=n.attribute("keyTimes") {
                let parsed=raw.split(';').take(33).map(|s|s.trim().parse::<f32>().ok()).collect::<Option<Vec<_>>>();
                let Some(keys)=parsed.filter(|k| k.len()==values.len() && k.first()==Some(&0.) &&
                    k.last().is_some_and(|x|if discrete {*x<=1.}else{*x==1.}) &&
                    k.windows(2).all(|k|k[0]<=k[1])) else{continue;};
                keys
            } else {
                let denom=(values.len()-usize::from(!discrete))as f32;
                (0..values.len()).map(|i|i as f32/denom).collect()
            };
            let (range,write_name)=if let Some(a)=parent.attributes().find(|a|a.name()==name) {
                (a.range_value(),false)
            }else{
                let begin=parent.range().start+1;
                let offset=xml.get(begin..)?.find(|ch:char|ch.is_ascii_whitespace() || ch=='>' || ch=='/')?;
                (begin+offset..begin+offset,true)
            };
            if tracks.iter().any(|t|t.name==name && t.range==range){continue;}
            seconds=seconds.max(start+duration*repeat.unwrap_or(1.));
            tracks.push(Track{name:name.to_string(),range,write_name,values,keys,start,duration,repeat,
                freeze:n.attribute("fill")==Some("freeze"),discrete,transform});
            if tracks.len()>=MAX_TRACKS {break;}
        }
        if tracks.is_empty() {return None;}
        tracks.sort_by_key(|t|(t.range.start,t.range.end));
        Some(Self{xml,tracks,seconds:seconds.min(10.)})
    }

    pub(super) fn sample(&self, seconds:f32) -> String {
        let mut output=String::with_capacity(self.xml.len()+self.tracks.len()*32);
        let mut cursor=0;
        for tr in &self.tracks {
            if seconds<tr.start {continue;}
            let age=(seconds-tr.start)/tr.duration;
            let t=if tr.repeat.is_some_and(|n|age>=n) {
                if !tr.freeze{continue;}
                tr.repeat.map_or(1.,|n|if n.fract()==0. {1.}else{n.fract()})
            }else{age.fract()};
            let left=tr.keys.partition_point(|&x|x<=t).saturating_sub(1);
            let right=(left+1).min(tr.values.len()-1);
            let spread=tr.keys[right]-tr.keys[left];
            let f=if tr.discrete || spread<=0. {0.}else{(t-tr.keys[left])/spread};
            let mut val=mix(&tr.values[left],&tr.values[right],f);
            if let Some(t)=&tr.transform {val=format!("{t}({val})");}
            output.push_str(&self.xml[cursor..tr.range.start]);
            if tr.write_name {output.push_str(&format!(" {}=\"{val}\"",tr.name));}
            else {output.push_str(&val);}
            cursor=tr.range.end;
        }
        output.push_str(&self.xml[cursor..]);
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn samples_numeric_and_transform_tracks() {
        let s=br##"<svg xmlns="http://www.w3.org/2000/svg"><rect x="1" width="5">
        <animate attributeName="x" values="1;9;3" keyTimes="0;0.5;1" dur="2s" fill="freeze"/>
        <animateTransform attributeName="transform" type="rotate" from="0 1 1" to="90 1 1" dur="1000ms"/>
        </rect></svg>"##;
        let plan=Motion::read(s).unwrap();
        assert!(plan.sample(0.5).contains("x=\"5.00000\""));
        assert!(plan.sample(0.5).contains("rotate(45.00000 1.00000 1.00000)"));
        assert!(plan.sample(2.5).contains("x=\"3.00000\""));
    }
    #[test]
    fn ignores_events_and_nonlocal_target() {
        assert!(Motion::read(br#"<svg xmlns="http://www.w3.org/2000/svg"><rect><animate attributeName="x" to="50" begin="click" dur="1s"/></rect></svg>"#).is_none());
        assert!(Motion::read(br#"<svg xmlns="http://www.w3.org/2000/svg"><rect><animate href="bad.svg" attributeName="x" to="50" dur="1s"/></rect></svg>"#).is_none());
    }
}

