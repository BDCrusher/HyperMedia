//! Bounded TTML2 animation evaluated using the same media clock as cue lookup.
use super::{Books, Node, Style, color, numeric};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::look::media) enum Property { Opacity, Ink, Background, Origin, Extent, Position, Visible }
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::look::media) enum Value { Scalar(f32), Color(u32), Point([f32;2]), Visible(bool) }
#[derive(Clone, Debug, PartialEq)]
pub(in crate::look::media) struct Track {
    pub property: Property,
    pub region: bool,
    start: f64,
    end: f64,
    duration: f64,
    freeze: bool,
    discrete: bool,
    keys: Vec<(f32,Value)>,
}
impl Track {
    pub(in crate::look::media) fn allocation(&self)->usize { std::mem::size_of::<Self>()+self.keys.capacity()*std::mem::size_of::<(f32,Value)>() }
    pub(in crate::look::media) fn sample(&self, now:f64)->Option<Value> {
        if now < self.start || (now>=self.end && !self.freeze) { return None; }
        let passed=(now.min(self.end)-self.start)/self.duration;
        let t=if now>=self.end && passed.fract()<1e-8 {1.} else {passed.fract() as f32};
        let i=self.keys.partition_point(|(k,_)|*k<=t).saturating_sub(1);
        let (a,v)=self.keys[i];
        if self.discrete {return Some(v);}
        let Some(&(b,w))=self.keys.get(i+1) else {return Some(v)};
        let part=((t-a)/(b-a)).clamp(0.,1.);
        let mix=|x:f32,y:f32| x+(y-x)*part;
        Some(match (v,w) {
            (Value::Scalar(a),Value::Scalar(b))=>Value::Scalar(mix(a,b)),
            (Value::Point(a),Value::Point(b))=>Value::Point([mix(a[0],b[0]),mix(a[1],b[1])]),
            (Value::Color(a),Value::Color(b))=>Value::Color(u32::from_be_bytes(std::array::from_fn(|i| {
                mix(f32::from(a.to_be_bytes()[i]),f32::from(b.to_be_bytes()[i])).round() as u8
            }))),
            _=>v,
        })
    }
}

pub(super) fn tracks<'a,'b>(
    book:&Books<'a,'b>, node:Node<'a,'b>, (base,limit):(f64,f64), is_region:bool,
    style:Style<'a>, time:&impl Fn(&str)->Option<f64>, out:&mut Vec<Track>,
) {
    let extent=style.get("extent").and_then(|s|book.pair(s)).unwrap_or([1.,1.]);
    let seq=node.attribute("timeContainer")==Some("seq");
    let mut previous=base;
    let inline=node.children().filter(|n|book.element(*n,"animate")||book.element(*n,"set"));
    let referenced=node.attribute("animate").unwrap_or("").split_ascii_whitespace().take(16)
        .filter_map(|key|book.animations.get(key).copied());
    for child in referenced.chain(inline).take(32) {
        if out.len()>=48 {break;}
        let offset=if seq {previous} else {base};
        let Some(start)=child.attribute("begin").map(time).unwrap_or(Some(0.)).map(|v|offset+v) else {continue;};
        let Some(edge)=child.attribute("end").map(|s|time(s).map(|v|offset+v)).unwrap_or(Some(limit)) else {continue;};
        let Some(duration)=child.attribute("dur").map(time).unwrap_or(Some(edge.min(limit)-start)) else {continue;};
        if !start.is_finite() || duration<=0. {continue;}
        let is_set=book.element(child,"set");
        let repeat=match child.attribute("repeatCount") {
            None=>1., Some("indefinite")=>f64::INFINITY,
            Some(value)=>match value.parse::<f64>() {Ok(v) if v.is_finite() && v>0.=>v,_=>continue},
        };
        let end=(start+duration*repeat).min(edge).min(limit);
        if end<=start {continue;}
        previous=end;
        let mode=child.attribute("calcMode").unwrap_or("linear");
        if !is_set && !matches!(mode,"discrete"|"linear") {continue;}
        let discrete=is_set || mode=="discrete";
        let freeze=child.attribute("fill")==Some("freeze");
        let props=book.resolve(child);
        for (key,property) in [
            ("opacity",Property::Opacity),("color",Property::Ink),("backgroundColor",Property::Background),
            ("origin",Property::Origin),("extent",Property::Extent),("position",Property::Position),
            ("visibility",Property::Visible),("display",Property::Visible),
        ] {
            if out.len()>=48 {break;}
            let Some(raw)=props.get(key) else {continue;};
            let parse=|v:&str| match property {
                Property::Opacity=>numeric(v).map(|s|Value::Scalar(s.clamp(0.,1.))),
                Property::Ink|Property::Background=>color(v).map(Value::Color),
                Property::Origin=>book.pair(v).map(|a|Value::Point(a.map(|x|x.clamp(-2.,2.)))),
                Property::Extent=>book.pair(v).filter(|a|a.iter().all(|x|*x>0.)).map(|a|Value::Point(a.map(|x|x.min(2.)))),
                Property::Position=>super::anchored_position(book,v,extent).map(Value::Point),
                Property::Visible=>match v {"visible"|"auto"=>Some(Value::Visible(true)),"hidden"|"none"=>Some(Value::Visible(false)),_=>None},
            };
            let Some(values)=raw.split(';').take(33).map(|s|parse(s.trim())).collect::<Option<Vec<_>>>() else {continue;};
            if values.is_empty() || values.len()>32 || (is_set && values.len()!=1) {continue;}
            let discrete=discrete||property==Property::Visible;
            let n=values.len();
            let keys=if let Some(times)=child.attribute("keyTimes").filter(|_|!is_set) {
                let Some(ks)=times.split(';').take(33).map(|v|numeric(v.trim())).collect::<Option<Vec<_>>>() else {continue;};
                if ks.len()!=n || ks[0]!=0. || ks.iter().any(|v|!(0.0..=1.0).contains(v))
                    || ks.windows(2).any(|ab|ab[0]>ab[1]) || (!discrete && n>1 && ks[n-1]!=1.) {continue;}
                ks
            } else {
                let denominator=(if discrete {n} else {n.saturating_sub(1)}).max(1) as f32;
                (0..n).map(|i|i as f32/denominator).collect()
            };
            out.push(Track {property,region:is_region,start,end,duration,freeze,discrete,keys:keys.into_iter().zip(values).collect()});
        }
    }
}

