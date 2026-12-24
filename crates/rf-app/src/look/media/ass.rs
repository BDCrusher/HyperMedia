//! Bounded native ASS/SSA overlay with rich inline styling and cue animation.
use super::subtitles::{Cue, MAX_CUES, MAX_CUE_CHARS, time};
use std::{collections::HashMap, ops::Range};
#[path = "ass_vectorclip.rs"]
mod ass_vectorclip;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Run {
    pub(super) bytes: Range<usize>,
    pub(super) primary: Option<u32>,
    pub(super) secondary: Option<u32>,
    pub(super) font: Option<String>,
    pub(super) bold: Option<bool>,
    pub(super) italic: Option<bool>,
    pub(super) underline: Option<bool>,
    pub(super) strike: Option<bool>,
    pub(super) karaoke: Option<(f32, f32, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placement {
    pub(super) from: (f32, f32),
    pub(super) to: (f32, f32),
    pub(super) start: f32,
    pub(super) end: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Transform {
    pub(super) start: f32,
    pub(super) end: Option<f32>,
    pub(super) accel: f32,
    pub(super) size: Option<f32>,
    pub(super) colors: [Option<u32>; 4],
    pub(super) alpha: [Option<u8>; 4],
    pub(super) border: [Option<f32>; 2],
    pub(super) shadow: [Option<f32>; 2],
    pub(super) blur: Option<f32>,
    pub(super) scale: [Option<f32>; 2],
    pub(super) shear: [Option<f32>; 2],
    pub(super) rotation: Option<f32>,
    pub(super) tilt: [Option<f32>;2],
    pub(super) clip: Option<RectClip>,
}

pub(super) struct Paint {
    pub(super) size: f32,
    pub(super) colors: [u32; 4],
    pub(super) border: [f32; 2],
    pub(super) shadow: [f32; 2],
    pub(super) blur: f32,
    pub(super) scale: [f32; 2],
    pub(super) shear: [f32; 2],
    pub(super) rotation: f32,
    pub(super) tilt: [f32;2],
    pub(super) clip: Option<RectClip>,
}

fn mix(from: f32, to: f32, f: f32) -> f32 { from + (to - from) * f }
fn color_mix(a: u32, b: u32, f: f32) -> u32 {
    let a=a.to_be_bytes();
    let b=b.to_be_bytes();
    u32::from_be_bytes(std::array::from_fn(|i|mix(f32::from(a[i]),f32::from(b[i]),f).round() as u8))
}
impl Look {
    pub(super) fn paint(&self, elapsed: f32, duration: f32) -> Paint {
        let mut p=Paint { size:self.size, colors:[self.primary,self.secondary,self.outline,self.shadow_color],
            border:self.border_axis.map(|v|v.unwrap_or(self.outline_width)),
            shadow:self.shadow_axis.map(|v|v.unwrap_or(self.shadow)), blur:self.blur,
            scale:self.vector_scale, shear:self.vector_shear, rotation:self.vector_rotation, tilt:self.text_tilt, clip:self.clip };
        for t in &self.transforms {
            let end=t.end.unwrap_or(duration);
            let fraction=if end>t.start { ((elapsed-t.start)/(end-t.start)).clamp(0.,1.) }
                else if elapsed>=t.start { 1. } else { 0. };
            let f=fraction.powf(t.accel);
            if f<=0. {continue;}
            for (i,c) in p.colors.iter_mut().enumerate(){
                let target=t.colors[i].map_or(*c,|v|(v & !255)|(*c & 255));
                let target=t.alpha[i].map_or(target,|a|(target & !255)|u32::from(a));
                *c=color_mix(*c,target,f);
            }
            let tween=|v:&mut f32, target:Option<f32>|{if let Some(t)=target{*v=mix(*v,t,f);}};
            tween(&mut p.size,t.size);
            tween(&mut p.blur,t.blur);
            tween(&mut p.rotation,t.rotation);
            for i in 0..2 {
                tween(&mut p.border[i],t.border[i]); tween(&mut p.shadow[i],t.shadow[i]);
                tween(&mut p.scale[i],t.scale[i]); tween(&mut p.shear[i],t.shear[i]); tween(&mut p.tilt[i],t.tilt[i]);
            }
            if let Some(target)=t.clip {
                let initial=if target.inverse { [0.;4] } else { [0.,0.,self.play_res.0,self.play_res.1] };
                let source=p.clip.filter(|c|c.inverse==target.inverse).map_or(initial,|c|c.area);
                p.clip=Some(RectClip {area:std::array::from_fn(|i|mix(source[i],target.area[i],f)),inverse:target.inverse});
            }
        }
        p
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RectClip {
    pub(super) area: [f32; 4],
    pub(super) inverse: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Envelope {
    pub(super) opacity: [f32; 3],
    pub(super) times: [f32; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum DrawingOp {
    Move(f32, f32), Line(f32, f32), Curve([f32; 6]), Close,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct GlyphShape {
    pub(super) paths: Vec<GlyphPath>,
    pub(super) bounds: [f32;4],
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct GlyphPath {
    pub(super) run: Option<usize>,
    pub(super) ops: Vec<DrawingOp>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Look {
    pub(super) font: String,
    pub(super) size: f32,
    pub(super) primary: u32,
    pub(super) secondary: u32,
    pub(super) outline: u32,
    pub(super) outline_width: f32,
    pub(super) border_axis: [Option<f32>; 2],
    pub(super) shadow_axis: [Option<f32>; 2],
    pub(super) blur: f32,
    pub(super) shadow: f32,
    pub(super) shadow_color: u32,
    pub(super) background: u32,
    pub(super) alignment: u8,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) margin: f32,
    pub(super) margin_left: f32,
    pub(super) margin_right: f32,
    pub(super) layer: i32,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(super) placement: Option<Placement>,
    pub(super) fade: (f32, f32),
    pub(super) envelope: Option<Envelope>,
    pub(super) transforms: Vec<Transform>,
    pub(super) vector_scale: [f32; 2],
    pub(super) vector_shear: [f32; 2],
    pub(super) vector_rotation: f32,
    pub(super) vector_origin: Option<(f32, f32)>,
    pub(super) vector_baseline: f32,
    pub(super) text_tilt: [f32;2],
    pub(super) glyph_shape: Option<std::sync::Arc<GlyphShape>>,
    pub(super) clip: Option<RectClip>,
    pub(super) vector_clip: Option<std::sync::Arc<Vec<[f32; 4]>>>,
    pub(super) runs: Vec<Run>,
    pub(super) drawing: Vec<DrawingOp>,
    pub(super) play_res: (f32, f32),
    pub(super) region: Option<super::subtitles::TtmlRegion>,
    pub(super) ttml_image: Option<std::sync::Arc<super::subtitles::TtmlImage>>,
    pub(super) ttml_layout: Option<super::subtitles::TtmlLayout>,
}

impl Default for Look {
    fn default() -> Self {
        Self { font: "Segoe UI".into(), size: 22., primary: 0xFFFFFF_FF, secondary: 0xFFFF00_FF,
            outline: 0x000000_FF, outline_width: 1.5, shadow: 0., shadow_color: 0x000000_A0,
            background: 0, alignment: 2, bold: false, italic: false, margin: 12., margin_left: 10.,
            margin_right: 10., layer: 0, underline: false, strike: false, placement: None,
            fade: (0., 0.), envelope: None, transforms: Vec::new(), vector_scale: [1.;2], vector_shear: [0.;2], vector_rotation: 0., vector_origin: None, vector_baseline: 0., text_tilt: [0.;2], glyph_shape: None, clip: None, vector_clip: None, runs: Vec::new(), drawing: Vec::new(), play_res: (384., 288.), region: None, border_axis: [None; 2], shadow_axis: [None; 2], blur: 0., ttml_image: None, ttml_layout: None }
    }
}

fn color(raw: &str) -> Option<u32> {
    let raw = raw.trim();
    let value = raw.strip_prefix("&H").or_else(|| raw.strip_prefix("&h"))
        .and_then(|s| u32::from_str_radix(s.trim_end_matches('&'), 16).ok())
        .or_else(|| raw.parse::<i32>().ok().map(|i| i as u32))?;
    let [a, b, g, r] = value.to_be_bytes();
    Some(u32::from_be_bytes([r, g, b, 255 - a]))
}

fn schema(raw: &str) -> Vec<String> {
    raw.split(',').take(32).map(|s| s.trim().to_ascii_lowercase()).collect()
}

fn field<'a>(names: &[String], parts: &[&'a str], name: &str) -> Option<&'a str> {
    names.iter().position(|n| n == name).and_then(|i| parts.get(i)).map(|p| p.trim())
}

fn bool_num(s: Option<&str>) -> bool { s.and_then(|s| s.parse::<i32>().ok()).is_some_and(|n| n != 0) }

fn alignment(n: u8, old: bool) -> u8 {
    if old { match n { 1..=3 => n, 5..=7 => n + 2, 9..=11 => n - 5, _ => 2 } }
    else if (1..=9).contains(&n) { n }
    else { 2 }
}

fn style(schema: &[String], raw: &str, old: bool) -> Option<(String, Look)> {
    let parts: Vec<_> = raw.splitn(32, ',').collect();
    let get = |name| field(schema, &parts, name);
    let name = get("name")?.to_ascii_lowercase();
    let base = Look::default();
    let font = get("fontname").map(|f| f.chars().filter(|c| !c.is_control()).take(64).collect::<String>())
        .filter(|s| !s.is_empty()).unwrap_or_else(|| base.font.clone());
    let size = get("fontsize").and_then(|s| s.parse::<f32>().ok()).filter(|n| n.is_finite()).unwrap_or(base.size).clamp(8.0, 300.);
    let primary = get("primarycolour").and_then(color).unwrap_or(base.primary);
    let background = if get("borderstyle") == Some("3") {
        get("backcolour").and_then(color).unwrap_or(base.background)
    } else { 0 };
    let alignment = alignment(get("alignment").and_then(|s| s.parse().ok()).unwrap_or(2), old);
    let margin = get("marginv").and_then(|s| s.parse::<f32>().ok()).filter(|n| n.is_finite())
        .unwrap_or(base.margin).clamp(0., 600.);
    let number = |key, default| get(key).and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite()).unwrap_or(default);
    Some((name, Look { font, size, primary, background, alignment, margin,
        secondary: get("secondarycolour").and_then(color).unwrap_or(base.secondary),
        outline: get("outlinecolour").and_then(color).unwrap_or(base.outline),
        outline_width: number("outline", base.outline_width).clamp(0., 10.),
        shadow: number("shadow", base.shadow).clamp(0., 10.),
        shadow_color: get("backcolour").and_then(color).unwrap_or(base.shadow_color),
        margin_left: number("marginl", base.margin_left).clamp(0., 600.),
        margin_right: number("marginr", base.margin_right).clamp(0., 600.),
        underline: bool_num(get("underline")), strike: bool_num(get("strikeout")),
        bold: bool_num(get("bold")), italic: bool_num(get("italic")),
        vector_scale: [number("scalex",100.),number("scaley",100.)].map(|v|v.clamp(1.,1000.)/100.),
        vector_rotation: number("angle",0.).clamp(-36000.,36000.),
        ..base }))
}

fn decimal(raw: &str) -> Option<f32> {
    raw.trim().parse::<f32>().ok().filter(|f| f.is_finite())
}

fn arguments(raw: &str) -> Option<Vec<f32>> {
    raw.strip_prefix('(')?.strip_suffix(')')?.split(',').take(12).map(decimal).collect()
}

fn hex_alpha(raw: &str) -> Option<u8> {
    let hex = raw.strip_prefix("&H").or_else(|| raw.strip_prefix("&h"))?.trim_end_matches('&');
    u8::from_str_radix(hex, 16).ok().map(|a| 255 - a)
}

fn tags(block: &str) -> impl Iterator<Item = &str> {
    let mut rest = block;
    std::iter::from_fn(move || {
        let start = rest.find('\\')? + 1;
        let mut depth = 0u16;
        let mut end = rest.len();
        for (i, c) in rest[start..].char_indices() {
            match c {
                '(' => depth = depth.saturating_add(1),
                ')' => depth = depth.saturating_sub(1),
                '\\' if depth == 0 => { end = start + i; break; }
                _ => {}
            }
        }
        let tag = &rest[start..end];
        rest = &rest[end..];
        Some(tag)
    })
}

fn motion(tag: &str) -> Option<Placement> {
    if let Some(args) = tag.strip_prefix("pos").and_then(arguments) {
        let [x, y] = *args.as_slice() else { return None };
        return Some(Placement { from: (x, y), to: (x, y), start: 0., end: Some(0.) });
    }
    let args = tag.strip_prefix("move").and_then(arguments)?;
    let (&[x, y, dx, dy] | &[x, y, dx, dy, _, _]) = args.as_slice() else { return None };
    Some(Placement { from: (x, y), to: (dx, dy),
        start: args.get(4).map_or(0., |ms| *ms / 1000.),
        end: args.get(5).map(|ms| *ms / 1000.) })
}

fn transform(tag: &str) -> Option<Transform> {
    let raw = tag.strip_prefix("t(")?.strip_suffix(')')?;
    let split = raw.find('\\')?;
    let numeric = raw[..split].trim().trim_end_matches(',').trim();
    let values = if numeric.is_empty() { Vec::new() }
        else { numeric.split(',').take(4).map(decimal).collect::<Option<Vec<_>>>()? };
    let (start, end, accel) = match values.as_slice() {
        [] => (0., None, 1.),
        [accel] => (0., None, *accel),
        [start, end] => (*start / 1000., Some(*end / 1000.), 1.),
        [start, end, accel] => (*start / 1000., Some(*end / 1000.), *accel),
        _ => return None,
    };
    let mut t = Transform { start, end, accel: accel.clamp(0.05, 10.), ..Default::default() };
    let num=|tag:&str,prefix:&str|tag.strip_prefix(prefix).and_then(decimal);
    for tag in tags(&raw[split..]).take(32) {
        if let Some(n)=num(tag,"fs") {t.size=Some(n.clamp(8.,300.));continue;}
        if let Some(n)=num(tag,"bord") {t.border=[Some(n.clamp(0.,10.));2];continue;}
        if let Some(n)=num(tag,"shad") {t.shadow=[Some(n.clamp(0.,10.));2];continue;}
        if let Some(n)=num(tag,"blur").or_else(||num(tag,"be").map(|n|n*0.5)){
            t.blur=Some(n.clamp(0.,6.));continue;
        }
        if let Some(n)=num(tag,"frx"){t.tilt[0]=Some(n.clamp(-36000.,36000.));continue;}
        if let Some(n)=num(tag,"fry"){t.tilt[1]=Some(n.clamp(-36000.,36000.));continue;}
        if let Some(n)=num(tag,"frz").or_else(||num(tag,"fr")){
            t.rotation=Some(n.clamp(-36000.,36000.));continue;
        }
        if let Some(a)=tag.strip_prefix("alpha").and_then(hex_alpha){t.alpha=[Some(a);4];continue;}
        if let Some(c)=tag.strip_prefix('c').and_then(color){t.colors[0]=Some(c);continue;}
        for (i,(c,a)) in [("1c","1a"),("2c","2a"),("3c","3a"),("4c","4a")].into_iter().enumerate() {
            if let Some(color)=tag.strip_prefix(c).and_then(color){t.colors[i]=Some(color);}
            if let Some(alpha)=tag.strip_prefix(a).and_then(hex_alpha){t.alpha[i]=Some(alpha);}
        }
        for (i,(b,h,s,w)) in [("xbord","xshad","fscx","fax"),("ybord","yshad","fscy","fay")].into_iter().enumerate(){
            if let Some(n)=num(tag,b){t.border[i]=Some(n.clamp(0.,10.));}
            if let Some(n)=num(tag,h){t.shadow[i]=Some(n.clamp(-12.,12.));}
            if let Some(n)=num(tag,s){t.scale[i]=Some(n.clamp(1.,1000.)/100.);}
            if let Some(n)=num(tag,w){t.shear[i]=Some(n.clamp(-5.,5.));}
        }
        if let Some(clip)=rectangular_clip(tag){t.clip=Some(clip);}
    }
    Some(t)
}

fn rectangular_clip(tag: &str) -> Option<RectClip> {
    let (inverse, raw) = if let Some(raw) = tag.strip_prefix("iclip") { (true, raw) }
        else { (false, tag.strip_prefix("clip")?) };
    let args = arguments(raw)?;
    let [left, top, right, bottom] = *args.as_slice() else { return None };
    Some(RectClip { area: [left, top, right, bottom].map(|x| x.clamp(-1_000_000., 1_000_000.)), inverse })
}

fn fade_envelope(tag: &str) -> Option<Envelope> {
    let args = tag.strip_prefix("fade").and_then(arguments)?;
    let [a, b, c, t0, t1, t2, t3] = *args.as_slice() else { return None };
    let times = [t0, t1, t2, t3].map(|ms| (ms / 1000.).clamp(0., 86_400.));
    if !times.windows(2).all(|pair| pair[0] <= pair[1]) { return None; }
    Some(Envelope { opacity: [a, b, c].map(|alpha| 1. - alpha.clamp(0., 255.) / 255.), times })
}

fn drawing_ops(raw: &str, scale: u8) -> Vec<DrawingOp> {
    let mut tokens = raw.split_ascii_whitespace().peekable();
    let factor = 2.0f32.powi(i32::from(scale.clamp(1, 8) - 1));
    let next = |s: &str| decimal(s).map(|n| (n / factor).clamp(-16384., 16384.));
    let mut result = Vec::new();
    let mut op = "";
    let mut open = false;
    while let Some(&head) = tokens.peek() {
        if result.len() >= 128 { break; }
        if head.len() == 1 && head.as_bytes()[0].is_ascii_alphabetic() {
            op = tokens.next().unwrap_or("");
            if op == "c" && open { result.push(DrawingOp::Close); open = false; }
            continue;
        }
        let count = match op { "m" | "n" | "l" => 2, "b" => 6, _ => { tokens.next(); continue } };
        let mut v = [0.; 6];
        let mut good = true;
        for number in &mut v[..count] {
            if let Some(n) = tokens.peek().and_then(|s| next(s)) {
                *number = n;
                tokens.next();
            } else { good = false; break }
        }
        if !good {
            if tokens.peek().is_some_and(|s| s.len() != 1 || !s.as_bytes()[0].is_ascii_alphabetic()) {
                tokens.next();
            }
            continue;
        }
        match op {
            "m" | "n" => {
                if op == "m" && open { result.push(DrawingOp::Close); }
                result.push(DrawingOp::Move(v[0], v[1]));
                open = true;
                op = "l";
            }
            "l" if open => result.push(DrawingOp::Line(v[0], v[1])),
            "b" if open => result.push(DrawingOp::Curve(v)),
            _ => {}
        }
    }
    if open { result.push(DrawingOp::Close); }
    result
}

fn display(text: &str, look: &mut Look, styles: &HashMap<String, Look>) -> String {
    let mut out = String::new();
    let mut drawing_text = String::new();
    let mut rest = text;
    let mut drawing = 0;
    let mut count = 0;
    let mut run = Run::default();
    let mut run_start = 0;
    let mut karaoke = 0.;
    let mut parsed_tags = 0;
    let mut vector_clip = None;
    let base = look.clone();
    let flush = |out: &str, look: &mut Look, run: &mut Run, start: &mut usize| {
        if *start < out.len() && look.runs.len() < 128 {
            run.bytes = *start..out.len();
            look.runs.push(run.clone());
            *start = out.len();
        }
    };
    while !rest.is_empty() && count < MAX_CUE_CHARS {
        if let Some(block) = rest.strip_prefix('{') && let Some(end) = block.find('}') {
            flush(&out, look, &mut run, &mut run_start);
            for tag in tags(&block[..end]).take(64) {
                if parsed_tags >= 256 { break; }
                parsed_tags += 1;
                if let Some(mode) = tag.strip_prefix('p').and_then(|n| n.parse::<u8>().ok()) {
                    if drawing != 0 && !drawing_text.is_empty() && look.drawing.is_empty() {
                        look.drawing = drawing_ops(&drawing_text, drawing);
                        drawing_text.clear();
                    }
                    drawing = mode.min(8);
                } else if let Some(a) = tag.strip_prefix("an").and_then(|s| s.parse().ok()) {
                    look.alignment = alignment(a, false);
                } else if let Some(p) = motion(tag) {
                    if look.placement.is_none() { look.placement = Some(p); }
                } else if let Some(f) = tag.strip_prefix("fad").and_then(arguments) && let [a, b] = *f.as_slice() {
                    look.fade = ((a / 1000.).clamp(0., 30.), (b / 1000.).clamp(0., 30.));
                } else if let Some(envelope) = fade_envelope(tag) {
                    look.envelope = Some(envelope);
                } else if let Some(t) = transform(tag) {
                    if look.transforms.len() < 12 { look.transforms.push(t); }
                } else if let Some(clip) = rectangular_clip(tag) {
                    look.clip = Some(clip);
                    vector_clip = None;
                } else if let Some((ops,inverse)) = ass_vectorclip::parse(tag) {
                    look.clip = None;
                    vector_clip = Some((ops,inverse));
                } else if let Some(args) = tag.strip_prefix("org").and_then(arguments)
                    && let [x,y] = *args.as_slice() {
                    look.vector_origin=Some((x.clamp(-65536.,65536.),y.clamp(-65536.,65536.)));
                } else if let Some(x)=tag.strip_prefix("fscx").and_then(decimal) {
                    look.vector_scale[0]=x.clamp(1.,1000.)/100.;
                } else if let Some(y)=tag.strip_prefix("fscy").and_then(decimal) {
                    look.vector_scale[1]=y.clamp(1.,1000.)/100.;
                } else if let Some(x)=tag.strip_prefix("fax").and_then(decimal) {
                    look.vector_shear[0]=x.clamp(-5.,5.);
                } else if let Some(y)=tag.strip_prefix("fay").and_then(decimal) {
                    look.vector_shear[1]=y.clamp(-5.,5.);
                } else if let Some(n)=tag.strip_prefix("frx").and_then(decimal) {
                    look.text_tilt[0]=n.clamp(-36000.,36000.);
                } else if let Some(n)=tag.strip_prefix("fry").and_then(decimal) {
                    look.text_tilt[1]=n.clamp(-36000.,36000.);
                } else if let Some(n)=tag.strip_prefix("frz").or_else(||tag.strip_prefix("fr")).and_then(decimal) {
                    look.vector_rotation=n.clamp(-36000.,36000.);
                } else if let Some(n)=tag.strip_prefix("pbo").and_then(decimal) {
                    look.vector_baseline=n.clamp(-8192.,8192.);
                } else if let Some(n)=tag.strip_prefix("kt").and_then(decimal) {
                    karaoke=(n/100.).clamp(0.,86_400.);
                    run.karaoke=None;
                } else if let Some(c) = tag.strip_prefix("1c").or_else(|| tag.strip_prefix('c')).and_then(color) {
                    if out.is_empty() { look.primary = c; }
                    run.primary = Some(c);
                } else if let Some(c) = tag.strip_prefix("2c").and_then(color) {
                    if out.is_empty() { look.secondary = c; }
                    run.secondary = Some(c);
                } else if let Some(c) = tag.strip_prefix("3c").and_then(color) {
                    look.outline = c;
                } else if let Some(c) = tag.strip_prefix("4c").and_then(color) {
                    look.shadow_color = c;
                } else if let Some(a) = tag.strip_prefix("2a").and_then(hex_alpha) {
                    let c=(run.secondary.unwrap_or(look.secondary) & !255)|u32::from(a);
                    if out.is_empty(){look.secondary=c;} run.secondary=Some(c);
                } else if let Some(a) = tag.strip_prefix("3a").and_then(hex_alpha) {
                    look.outline=(look.outline & !255)|u32::from(a);
                } else if let Some(a) = tag.strip_prefix("4a").and_then(hex_alpha) {
                    look.shadow_color=(look.shadow_color & !255)|u32::from(a);
                } else if let Some(a) = tag.strip_prefix("alpha").or_else(|| tag.strip_prefix("1a")).and_then(hex_alpha) {
                    if tag.starts_with("alpha") {
                        let c=(run.secondary.unwrap_or(look.secondary) & !255)|u32::from(a);
                        if out.is_empty(){look.secondary=c;} run.secondary=Some(c);
                        look.outline=(look.outline & !255)|u32::from(a);
                        look.shadow_color=(look.shadow_color & !255)|u32::from(a);
                    }
                    let color = (run.primary.unwrap_or(look.primary) & !0xff) | u32::from(a);
                    if out.is_empty() { look.primary = color; }
                    run.primary = Some(color);
                } else if let Some(sz) = tag.strip_prefix("fs").and_then(decimal) {
                    if out.is_empty() { look.size = sz.clamp(8., 300.); }
                } else if let Some(sz) = tag.strip_prefix("bord").and_then(decimal) {
                    look.outline_width = sz.clamp(0., 10.);
                    look.border_axis = [None; 2];
                } else if let Some(v) = tag.strip_prefix("xbord").and_then(decimal) {
                    look.border_axis[0] = Some(v.clamp(0., 10.));
                } else if let Some(v) = tag.strip_prefix("ybord").and_then(decimal) {
                    look.border_axis[1] = Some(v.clamp(0., 10.));
                } else if let Some(v) = tag.strip_prefix("xshad").and_then(decimal) {
                    look.shadow_axis[0] = Some(v.clamp(-12., 12.));
                } else if let Some(v) = tag.strip_prefix("yshad").and_then(decimal) {
                    look.shadow_axis[1] = Some(v.clamp(-12., 12.));
                } else if let Some(v) = tag.strip_prefix("blur").and_then(decimal) {
                    look.blur = v.clamp(0., 6.);
                } else if let Some(v) = tag.strip_prefix("be").and_then(decimal) {
                    look.blur = v.clamp(0., 4.) * 0.5;
                } else if let Some(sz) = tag.strip_prefix("shad").and_then(decimal) {
                    look.shadow = sz.clamp(0., 10.);
                    look.shadow_axis = [None; 2];
                } else if let Some(font) = tag.strip_prefix("fn") {
                    run.font = Some(if font.is_empty() { base.font.clone() } else { font.chars().take(64).collect() });
                } else if let Some(n) = tag.strip_prefix('b').and_then(|s| s.parse::<i32>().ok()) {
                    if out.is_empty() { look.bold = n != 0; }
                    run.bold = Some(n != 0);
                } else if let Some(n) = tag.strip_prefix('i').and_then(|s| s.parse::<i32>().ok()) {
                    if out.is_empty() { look.italic = n != 0; }
                    run.italic = Some(n != 0);
                } else if matches!(tag, "u0" | "u1") {
                    run.underline = Some(tag == "u1");
                } else if matches!(tag, "s0" | "s1") {
                    run.strike = Some(tag == "s1");
                } else if let Some(raw) = tag.strip_prefix("kf").or_else(|| tag.strip_prefix("ko")).or_else(|| tag.strip_prefix(['k','K']))
                    && let Some(cs) = decimal(raw)
                {
                    let end = karaoke + (cs / 100.).clamp(0., 120.);
                    run.karaoke = Some((karaoke, end, tag.starts_with("kf") || tag.starts_with('K')));
                    karaoke = end;
                } else if let Some(sty) = tag.strip_prefix('r') {
                    let original = if sty.is_empty() { &base } else { styles.get(&sty.to_ascii_lowercase()).unwrap_or(&base) };
                    run = Run { font: Some(original.font.clone()), primary: Some(original.primary),
                        secondary: Some(original.secondary), bold: Some(original.bold), italic: Some(original.italic),
                        underline: Some(original.underline), strike: Some(original.strike), ..Run::default() };
                }
            }
            rest = &block[end+1..];
        } else if let Some(simple) = rest.strip_prefix("\\N").or_else(|| rest.strip_prefix("\\n")) {
            if drawing == 0 { out.push('\n'); }
            count += 1;
            rest = simple;
        } else if let Some(simple) = rest.strip_prefix("\\h") {
            if drawing == 0 { out.push('\u{a0}'); }
            count += 1;
            rest = simple;
        } else {
            let c = rest.chars().next().expect("nonempty label");
            rest = &rest[c.len_utf8()..];
            if !c.is_control() {
                if drawing == 0 { out.push(c); }
                else { drawing_text.push(c); }
                count += 1;
            }
        }
    }
    flush(&out, look, &mut run, &mut run_start);
    if drawing != 0 && !drawing_text.is_empty() && look.drawing.is_empty() {
        look.drawing = drawing_ops(&drawing_text, drawing);
    }
    if let Some((ops,inverse)) = vector_clip {
        look.vector_clip = Some(std::sync::Arc::new(ass_vectorclip::compile(&ops,look.play_res,inverse)));
    }
    out
}

pub(super) fn parse(text: &str) -> anyhow::Result<Vec<Cue>> {
    let mut style_schema = Vec::new();
    let mut events_schema = Vec::new();
    let mut styles = HashMap::new();
    let mut cues = Vec::new();
    let mut section = String::new();
    let (mut width, mut height): (f32, f32) = (384., 288.);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line.to_ascii_lowercase();
            continue;
        }
        if line.len() > 64 * 1024 { continue; }
        let Some((name, values)) = line.split_once(':') else { continue };
        let name = name.trim();
        let values = values.trim();
        match section.as_str() {
            "[script info]" if name.eq_ignore_ascii_case("PlayResX") => { width = decimal(values).filter(|w| *w > 0.).unwrap_or(width).clamp(32., 16384.); }
            "[script info]" if name.eq_ignore_ascii_case("PlayResY") => {
                height = decimal(values).filter(|h| *h > 0.).unwrap_or(height).clamp(32., 16384.);
            }
            "[v4+ styles]" | "[v4 styles]" if name.eq_ignore_ascii_case("Format") => style_schema = schema(values),
            "[v4+ styles]" | "[v4 styles]" if name.eq_ignore_ascii_case("Style") && styles.len() < 256 => {
                if let Some((key, look)) = style(&style_schema, values, section == "[v4 styles]") { styles.insert(key, look); }
            }
            "[events]" if name.eq_ignore_ascii_case("Format") => events_schema = schema(values),
            "[events]" if name.eq_ignore_ascii_case("Dialogue") => {
                if cues.len() >= MAX_CUES { anyhow::bail!("The subtitle file contains too many cues."); }
                if events_schema.last().is_none_or(|name| name != "text") { continue; }
                let parts: Vec<_> = values.splitn(events_schema.len(), ',').collect();
                let get = |name| field(&events_schema, &parts, name);
                let (Some(start), Some(end), Some(raw)) =
                    (get("start").and_then(time), get("end").and_then(time), get("text"))
                    else { continue };
                if end <= start { continue; }
                let mut look = get("style").and_then(|s| styles.get(&s.to_ascii_lowercase()))
                    .or_else(|| styles.get("default")).cloned().unwrap_or_default();
                if let Some(margin) = get("marginv").and_then(|s| s.parse::<f32>().ok())
                    .filter(|n| n.is_finite() && *n > 0.) { look.margin = margin; }
                if let Some(margin) = get("marginl").and_then(decimal).filter(|n| *n > 0.) { look.margin_left = margin; }
                if let Some(margin) = get("marginr").and_then(decimal).filter(|n| *n > 0.) { look.margin_right = margin; }
                look.play_res = (width, height);
                look.layer = get("layer").and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                let text = display(raw, &mut look, &styles);
                if text.is_empty() && look.drawing.is_empty() { continue; }
                // Convert script-space sizes into relative display values.
                look.size = (look.size / height).clamp(0.012, 0.20);
                look.margin = (look.margin / height).clamp(0., 0.30);
                look.margin_left = (look.margin_left / width).clamp(0., 0.25);
                look.margin_right = (look.margin_right / width).clamp(0., 0.25);
                look.outline_width /= height;
                look.shadow /= height;
                look.blur /= height;
                for axis in look.border_axis.iter_mut().chain(look.shadow_axis.iter_mut()).flatten() {
                    *axis /= height;
                }
                for t in &mut look.transforms {
                    if let Some(v)=&mut t.size { *v /= height; }
                    if let Some(v)=&mut t.blur { *v /= height; }
                    for v in t.border.iter_mut().chain(t.shadow.iter_mut()).flatten() { *v /= height; }
                }
                cues.push(Cue { start, end, text, max_end: end, look: Some(look) });
            }
            _ => {}
        }
    }
    super::subtitles::finish_cues(cues)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn color_border_and_vector_transforms_keep_independent_time_windows() {
        let mut look=Look::default();
        assert_eq!(display(r"{\1c&HFF0000&\t(100,300,\1c&H0000FF&\bord4)\t(500,700,\1c&H00FF00&\xbord8\frz90)\kt75\k20}A",&mut look,&HashMap::new()),"A");
        assert_eq!(look.transforms.len(),2);
        assert_eq!(look.paint(0.01,1.).colors[0],0x0000FFFF);
        let first=look.paint(0.4,1.);
        assert_eq!(first.colors[0],0xFF0000FF);
        assert_eq!(first.border,[4.;2]);
        let later=look.paint(0.8,1.);
        assert_eq!(later.colors[0],0x00FF00FF);
        assert_eq!(later.border,[8.,4.]);
        assert_eq!(later.rotation,90.);
        assert_eq!(look.runs[0].karaoke,Some((0.75,0.95,false)));
    }
    #[test]
    fn asymmetric_outline_shadow_and_edge_softening_are_parsed() {
        let mut look = Look::default();
        assert_eq!(display(r"{\bord3\xbord1\ybord4\shad0\xshad-2\yshad5\blur1.5}Glow", &mut look, &HashMap::new()), "Glow");
        assert_eq!(look.border_axis, [Some(1.),Some(4.)]);
        assert_eq!(look.shadow_axis, [Some(-2.),Some(5.)]);
        assert_eq!(look.blur, 1.5);
    }
    #[test]
    fn rectangular_clips_and_animated_targets_stay_in_script_coordinates() {
        let mut look = Look::default();
        let label = display(r"{\clip(-8,20,300,200)\t(0,500,\clip(20,30,250,175))}Title", &mut look, &HashMap::new());
        assert_eq!(label, "Title");
        assert_eq!(look.clip.unwrap().area, [-8., 20., 300., 200.]);
        let t = look.transforms[0];
        assert_eq!(t.end, Some(0.5));
        assert_eq!(t.clip.unwrap().area, [20., 30., 250., 175.]);
        assert_eq!(rectangular_clip("clip(m 0 0 l 8 8)"), None);
        assert_eq!(rectangular_clip("clip(NaN,0,4,4)"), None);
        assert_eq!(rectangular_clip("iclip(0,0,4,4)"), Some(RectClip { area: [0., 0., 4., 4.], inverse: true }));
    }

    #[test]
    fn three_alpha_fade_has_ordered_boundaries_and_real_opacities() {
        let mut look = Look::default();
        assert_eq!(display(r"{\fade(255,0,255,100,500,1500,2000)}Title", &mut look, &HashMap::new()), "Title");
        assert_eq!(look.envelope, Some(Envelope { opacity: [0., 1., 0.], times: [0.1, 0.5, 1.5, 2.] }));
        assert!(fade_envelope("fade(0,0,0,0,20,10,30)").is_none());
    }

    #[test]
    fn all_active_layers_motion_and_typed_runs() {
        let raw = r"[Script Info]
PlayResX: 800
PlayResY: 450
[Events]
Format: Layer, Start, End, Style, Text
Dialogue: 2,0:00:02.00,0:00:05.00,Default,{\move(200,100,300,140,0,1500)\fad(250,200)\t(0,1000,\fs30\alpha&H00&)\k25}Hé{\kf50\fnArial\2c&H00FF00&}llo
Dialogue: 1,0:00:01.00,0:00:03.00,Default,{\pos(400,225)\p1}m 0 0 l 10 0 10 10 0 10{\p0}";
        let cues = parse(raw).unwrap();
        let visible = super::super::subtitles::active(&cues, 2.5);
        assert_eq!(visible.len(), 2);
        let shape = visible[0].look.as_ref().unwrap();
        assert_eq!(shape.drawing.first(), Some(&DrawingOp::Move(0., 0.)));
        let look = visible[1].look.as_ref().unwrap();
        assert_eq!(look.placement.unwrap().to, (300., 140.));
        assert_eq!(look.fade, (0.25, 0.20));
        assert_eq!(look.transforms[0].size, Some(30. / 450.));
        assert_eq!(&visible[1].text[look.runs[0].bytes.clone()], "Hé");
        assert_eq!(look.runs[1].font.as_deref(), Some("Arial"));
        assert_eq!(look.runs[1].karaoke, Some((0.25, 0.75, true)));
        assert_eq!(super::super::subtitles::active(&cues, 4.).len(), 1);
    }

    #[test]
    fn malformed_drawing_doesnt_emit_a_close_without_a_move() {
        assert!(drawing_ops("l 0 0 c b 1 2 3 4 5 6", 1).is_empty());
        assert_eq!(drawing_ops("m 0 0 l 1 1 c c", 1), vec![
            DrawingOp::Move(0., 0.), DrawingOp::Line(1., 1.), DrawingOp::Close,
        ]);
    }

    #[test]
    fn ass_style_and_leading_tags() {
        let raw = "[Script Info]\nPlayResY: 400\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, Bold, Italic, Alignment, MarginV\nStyle: Default,Arial,20,&H000000FF,-1,-1,2,12\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:01.00,0:00:02.50,Default,{\\an8}Hello, world!\\NLine two";
        let cues = parse(raw).unwrap();
        let cue = &cues[0];
        let look = cue.look.as_ref().unwrap();
        assert_eq!(cue.text, "Hello, world!\nLine two");
        assert_eq!(look.font, "Arial");
        assert_eq!(look.primary, 0xFF0000FF);
        assert_eq!(look.alignment, 8);
        assert!(look.italic && look.bold);
        assert_eq!(look.size, 0.05);
    }
}
