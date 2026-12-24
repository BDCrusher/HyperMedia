//! TTML typesetting beyond the ordinary horizontal ASS-derived caption shape.
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation as _;

use super::super::{ass::{DrawingOp, Look}, subtitles::{Cue, RubyAlign, RubyAnnotation, Sideways, TtmlLayout, Writing}};

fn span_look(look: &Look, range: Range<usize>) -> Look {
    let mut slice=Look {primary:look.primary, secondary:look.secondary,
        underline:look.underline, strike:look.strike, ..Default::default()};
    slice.runs.extend(look.runs.iter().filter_map(|r| {
        let begin=r.bytes.start.max(range.start);
        let end=r.bytes.end.min(range.end);
        if begin>=end { return None; }
        let mut piece=r.clone();
        piece.bytes=begin-range.start..end-range.start;
        Some(piece)
    }));
    slice
}

fn outlined(text:&str, slice:&Look, look:&Look, size:f32, line:f32, outline_px:f32)->Div {
    let face=div().relative().text_size(px(size)).line_height(px(line))
        .font_family(SharedString::from(look.font.clone()))
        .font_weight(if look.bold {FontWeight::BOLD}else{FontWeight::NORMAL})
        .when(look.italic, |d|d.italic()).text_color(rgba(look.primary));
    let mut body=face;
    if outline_px>0.15 && look.outline&255!=0 {
        let d=outline_px.clamp(0.2,4.);
        for (x,y) in [(-d,0.),(d,0.),(0.,-d),(0.,d)] {
            body=body.child(div().absolute().left(px(x)).top(px(y)).w_full().text_color(rgba(look.outline))
                .child(super::styled_text(text,slice,look.outline,look.secondary,0.,Some(look.outline))));
        }
    }
    body.child(div().relative().child(super::styled_text(text,slice,look.primary,look.secondary,0.,None)))
}

fn base_text(text: &str, look: &Look, size: f32, line:f32, outline_px:f32, span: Range<usize>) -> Div {
    outlined(text,&span_look(look,span),look,size,line,outline_px)
}

fn label_text(r: &RubyAnnotation, look: &Look, size: f32) -> Div {
    let label_size=(size*r.ratio).clamp(6.,48.);
    let ink=r.color.unwrap_or(look.primary);
    let text=match r.align {
        RubyAlign::SpaceBetween => r.text.graphemes(true).collect::<Vec<_>>().join("\u{2009}"),
        _ => r.text.clone(),
    };
    div().text_size(px(label_size)).line_height(px(label_size*1.1))
        .font_family(SharedString::from(look.font.clone()))
        .text_color(rgba(ink)).child(text)
}

enum Item<'a> { Plain(Range<usize>), Ruby(&'a RubyAnnotation) }
fn tokenize<'a>(text: &str, layout:&'a TtmlLayout)->Vec<Vec<Item<'a>>> {
    let mut lines=Vec::new();
    let mut offset=0usize;
    let mut annotations=layout.ruby.iter().peekable();
    for line in text.split('\n') {
        let end=offset+line.len();
        let mut at=offset;
        let mut row=Vec::new();
        while let Some(r)=annotations.peek() {
            if r.bytes.start>=end {break;}
            let r=annotations.next().expect("peeked ruby");
            if r.bytes.start<at || r.bytes.end>end {continue;}
            if at<r.bytes.start {row.push(Item::Plain(at..r.bytes.start));}
            row.push(Item::Ruby(r));
            at=r.bytes.end;
        }
        if at<end {row.push(Item::Plain(at..end));}
        lines.push(row);
        offset=end+1;
    }
    lines
}

fn horizontal(text:&str, look:&Look, layout:&TtmlLayout, size:f32, height:f32) -> Div {
    let line_height=layout.line_height.map_or(size*1.13,|n|(n*height).clamp(size*0.8,size*4.));
    let outline=look.outline_width*height;
    let mut lines=div().flex().flex_col().w_full().max_w_full();
    for line in tokenize(text,layout) {
        let mut row=div().flex().items_end().w_full()
            .when(!layout.nowrap,|d|d.flex_wrap())
            .when(layout.nowrap,|d|d.whitespace_nowrap())
            .when(look.alignment%3==2,|d|d.justify_center())
            .when(look.alignment%3==0,|d|d.justify_end());
        let empty=line.is_empty();
        let mut reserve=layout.reserve.map(|r|r*size);
        for item in &line {
            if let Item::Ruby(r)=item {
                let side=usize::from(r.after);
                reserve[side]=reserve[side].max((size*r.ratio).clamp(6.,48.)*1.1);
            }
        }
        let [before,after]=reserve;
        for item in line {
            let element=match item {
                Item::Plain(span)=>base_text(&text[span.clone()],look,size,line_height,outline,span)
                    .pt(px(before)).pb(px(after)),
                Item::Ruby(r)=>{
                    let body=base_text(&text[r.bytes.clone()],look,size,line_height,outline,r.bytes.clone());
                    let label_height=(size*r.ratio).clamp(6.,48.)*1.1;
                    let label=div().w_full().flex()
                        .when(r.align==RubyAlign::Start,|n|n.justify_start())
                        .when(r.align==RubyAlign::End,|n|n.justify_end())
                        .when(matches!(r.align,RubyAlign::Center|RubyAlign::SpaceBetween),|n|n.justify_center())
                        .child(label_text(r,look,size));
                    let slot=div().flex_none().flex().flex_col().items_center();
                    if r.after {
                        slot.pt(px(before)).pb(px((after-label_height).max(0.))).child(body).child(label)
                    } else {
                        slot.pt(px((before-label_height).max(0.))).pb(px(after)).child(label).child(body)
                    }
                }
            };
            row=row.child(element);
        }
        if empty {row=row.h(px(line_height+before+after));}
        lines=lines.child(row);
    }
    lines
}

/// Upright CJK cluster layout. Common paired punctuation has encoded vertical
/// equivalents. GPUI has no vertical OpenType shaping API; other clusters
/// are kept upright rather than incorrectly splitting combining marks.
fn vertical_glyph(slot:&str)->&str {
    match slot {
        "、"=>"\u{fe11}", "。"=>"\u{fe12}", "，"=>"\u{fe10}", "：" => "\u{fe13}", "；"=>"\u{fe14}", "！"=>"\u{fe15}", "？"=>"\u{fe16}",
        "（"|"("=>"\u{fe35}", "）"|")"=>"\u{fe36}", "〈"=>"\u{fe3f}", "〉"=>"\u{fe40}", "《"=>"\u{fe3d}", "》"=>"\u{fe3e}",
        "「"=>"\u{fe41}", "」"=>"\u{fe42}", "『"=>"\u{fe43}", "』"=>"\u{fe44}", "【"=>"\u{fe3b}", "】"=>"\u{fe3c}",
        "〔"=>"\u{fe39}", "〕"=>"\u{fe3a}", "ー"|"—"=>"\u{fe31}", "…"=>"\u{fe19}", _=>slot,
    }
}
fn vertical_slot(grapheme:&str, text:&str, begin:usize, look:&Look, size:f32, outline:f32, layout:&TtmlLayout)->Div {
    if let Some(glyph)=layout.vertical_outlines.get(&begin) {
        let mut style=Look{outline:look.outline,primary:look.primary,..Default::default()};
        for run in look.runs.iter().filter(|run|run.bytes.contains(&begin)) { if let Some(color)=run.primary {style.primary=color;} }
        return vector_run(glyph.clone(),Vec::new(),&style,size,outline,None).0;
    }
    // Punctuation substitution changes UTF-8 length sometimes. Whole-cluster
    // font/color remains applied, but do not index rewritten text by old bytes.
    let glyph=vertical_glyph(grapheme);
    let span=begin..begin+grapheme.len();
    let mut style=span_look(look,span.clone());
    if glyph!=grapheme {
        for r in &mut style.runs {r.bytes=0..glyph.len();}
    }
    let width=size*1.13;
    let height=size*1.11;
    if glyph.chars().all(char::is_whitespace) {return div().w(px(width)).h(px(height));}
    let shape=div().flex_none().w(px(width)).h(px(height)).flex().justify_center().items_center().text_center();
    if text.get(span).is_some() {shape.child(outlined(glyph,&style,look,size,size,outline))} else {shape}
}
fn text_combine(text:&str, span:Range<usize>, look:&Look, size:f32, outline:f32)->Div {
    let count=text[span.clone()].graphemes(true).count();
    let width=size*1.13;
    // Keep the author's characters and use shaping left-to-right in a single
    // upright cell. A smaller font is the fallback when half-width variants
    // or font-provided ligatures are not available to GPUI.
    let combined=(size*(1.7/count.max(1) as f32).min(1.)).max(size*0.30);
    div().flex_none().w(px(width)).h(px(size*1.11)).flex().justify_center().items_center().text_center()
        .child(base_text(&text[span.clone()],look,combined,combined*1.06,outline.min(combined*0.08),span))
}

fn rotated_run(item: &Sideways, look:&Look, size:f32, outline:f32, rtl:bool)->Option<(Div,usize)> {
    Some(vector_run(item.outline.clone()?,item.colors.clone(),look,size,outline,Some(rtl)))
}
fn vector_run(shape:std::sync::Arc<super::super::ass::GlyphShape>,colors:Vec<u32>,look:&Look,size:f32,outline:f32,rotation:Option<bool>)->(Div,usize) {
    let [left,top,right,bottom]=shape.bounds;
    let w=(right-left).max(1.);
    let h=(bottom-top).max(1.);
    let cells=if rotation.is_some(){(w/110.).ceil().clamp(1.,32.) as usize}else{1};
    let ink=look.primary;
    let edge=look.outline;
    let node=canvas(|_,_,_|(),move|bounds,_,window,_|{
        let xmid=(left+right)*0.5;
        let ymid=(top+bottom)*0.5;
        let cx=f32::from(bounds.size.width)*0.5;
        let cy=f32::from(bounds.size.height)*0.5;
        let at=|x:f32,y:f32| {
            if let Some(rtl)=rotation {
                let scale=(size/100.).min((cx*2.-outline).max(1.)/h).min((cy*2.-outline).max(1.)/w);
                let sign=if rtl {1.} else {-1.};
                bounds.origin+point(px(cx-(y-ymid)*scale*sign),px(cy+(x-xmid)*scale*sign))
            } else {
                let scale=(size/100.).min((cx-outline).max(1.)/right.abs().max(left.abs()).max(1.))
                    .min((cy-outline).max(1.)/(bottom-50.).abs().max((top-50.).abs()).max(1.));
                bounds.origin+point(px(cx+x*scale),px(cy+(y-50.)*scale))
            }
        };
        let draw=|window:&mut Window,path:&super::super::ass::GlyphPath,mut painter:PathBuilder,color:u32|{
            if color&255==0{return;}
            for op in &path.ops {
                match *op {
                    DrawingOp::Move(x,y)=>painter.move_to(at(x,y)),
                    DrawingOp::Line(x,y)=>painter.line_to(at(x,y)),
                    DrawingOp::Curve([a,b,c,d,e,f])=>painter.cubic_bezier_to(at(e,f),at(a,b),at(c,d)),
                    DrawingOp::Close=>painter.close(),
                }
            }
            if let Ok(path)=painter.build(){window.paint_path(path,rgba(color));}
        };
        if outline>0.15 {
            for path in &shape.paths{draw(window,path,PathBuilder::stroke(px(outline.clamp(0.2,4.)*2.)),edge);}
        }
        for path in &shape.paths{
            draw(window,path,PathBuilder::fill(),path.run.and_then(|i|colors.get(i)).copied().unwrap_or(ink));
        }
    }).size_full();
    (div().flex_none().w(px(size*1.13)).h(px(size*1.11*cells as f32)).child(node),cells)
}

fn push_vertical_plain(text:&str, span:Range<usize>, look:&Look, layout:&TtmlLayout,size:f32,outline:f32,
    emit:&mut impl FnMut(Div,usize)) {
    let mut start=span.start;
    let mut placed:Vec<_>=layout.combined.iter().map(|r|(r,None))
        .chain(layout.sideways.iter().filter(|r|r.outline.is_some()).map(|r|(&r.bytes,Some(r))))
        .filter(|(r,_)|r.start>=span.start && r.end<=span.end).collect();
    placed.sort_by_key(|(r,_)|r.start);
    let normal=|a:usize,b:usize,emit:&mut dyn FnMut(Div,usize)| {
        for (i,g) in text[a..b].grapheme_indices(true){emit(vertical_slot(g,text,a+i,look,size,outline,layout),1);}
    };
    for (r,shape) in placed {
        if r.start<start {continue;}
        normal(start,r.start,emit);
        if let Some(shape)=shape {
            if let Some((node,n))=rotated_run(shape,look,size,outline,layout.writing==Writing::VerticalRightToLeft){
                emit(node,n);
            }else{normal(r.start,r.end,emit);}
        } else {emit(text_combine(text,r.clone(),look,size,outline),1);}
        start=r.end;
    }
    normal(start,span.end,emit);
}
fn vertical_run(text:&str, span:Range<usize>,look:&Look,layout:&TtmlLayout,size:f32,outline:f32)->(Div,usize) {
    let mut children=Vec::new();
    let mut cells=0;
    push_vertical_plain(text,span,look,layout,size,outline,&mut |d,n|{children.push(d);cells+=n;});
    (div().flex().flex_col().children(children),cells)
}
fn vertical_ruby(text:&str,r:&RubyAnnotation,look:&Look,layout:&TtmlLayout,size:f32,outline:f32)->(Div,usize) {
    let (main,n)=vertical_run(text,r.bytes.clone(),look,layout,size,outline);
    let label_size=(size*r.ratio).clamp(6.,48.);
    let label=div().flex().flex_col().text_size(px(label_size)).line_height(px(label_size*1.05))
        .font_family(SharedString::from(look.font.clone())).text_color(rgba(r.color.unwrap_or(look.primary)))
        .when(r.align==RubyAlign::Start,|n|n.justify_start())
        .when(r.align==RubyAlign::End,|n|n.justify_end())
        .when(r.align==RubyAlign::Center,|n|n.justify_center())
        .when(r.align==RubyAlign::SpaceBetween,|n|n.justify_between())
        .children(r.text.graphemes(true).map(|g|div().text_center().child(vertical_glyph(g).to_owned())));
    let right=match layout.writing {
        Writing::VerticalRightToLeft=>!r.after,
        Writing::VerticalLeftToRight=>r.after,
        Writing::Horizontal=>false,
    };
    let row=div().flex().flex_none().h(px(size*1.11*n.max(1) as f32));
    (if right {row.child(main).child(label)} else {row.child(label).child(main)},n)
}

fn vertical(text:&str,look:&Look,layout:&TtmlLayout,size:f32,available:f32,height:f32)->Div {
    let per_col=if layout.nowrap {usize::MAX/2}else{(available/(size*1.11)).floor().max(1.) as usize};
    let rtl=layout.writing==Writing::VerticalRightToLeft;
    let mut all=Vec::new();
    let gutter=layout.line_height.map_or(size*1.13,|n|(n*height).clamp(size*1.13,size*5.));
    let [before,after]=layout.reserve.map(|r|r*size);
    let (left,right)=if rtl{(after,before)}else{(before,after)};
    let outline=look.outline_width*height;
    let col=||div().flex_none().flex().flex_col().h_full().items_center()
        .min_w(px(gutter+left+right)).pl(px(left)).pr(px(right))
        .when(look.alignment%3==2,|n|n.justify_center())
        .when(look.alignment%3==0,|n|n.justify_end());
    for items in tokenize(text,layout) {
        let mut active=col();
        let mut count=0usize;
        for item in items {
            match item {
                Item::Plain(span)=>{
                    let mut slots=Vec::new();
                    push_vertical_plain(text,span,look,layout,size,outline,&mut |d,n|slots.push((d,n)));
                    for (slot,cells) in slots {
                        if all.len()>=96 {break;}
                        if count>0 && count+cells>per_col {all.push(active);active=col();count=0;}
                        active=active.child(slot);
                        count+=cells;
                    }
                }
                Item::Ruby(r)=>{
                    let (slot,cells)=vertical_ruby(text,r,look,layout,size,outline);
                    if count>0 && count+cells>per_col {all.push(active);active=col();count=0;}
                    active=active.child(slot);
                    count+=cells;
                }
            }
            // Avoid painting hundreds of off-region columns on narrow windows.
            if all.len()>=96 {break;}
        }
        all.push(active);
        if all.len()>=96 {break;}
    }
    if rtl {all.reverse();}
    let block_row=(look.alignment-1)/3;
    div().flex().h_full().w_full().items_start()
        .when(block_row==1,|d|d.justify_center())
        .when((block_row==2 && rtl)||(block_row==0 && !rtl),|d|d.justify_end())
        .children(all)
}

pub(super) fn present(cue:&Cue, look:&Look, layout:&TtmlLayout, viewport:Size<Pixels>, now:f64)->Option<AnyElement> {
    if cue.text.is_empty() {return None;}
    let width=f32::from(viewport.width);
    let height=f32::from(viewport.height);
    let size=(look.size*height).clamp(9.,96.);
    let mut region=look.region.unwrap_or(super::super::subtitles::TtmlRegion{
        origin:[0.04,0.04],extent:[0.92,0.9],padding:[0.;4],background:None,clip:true,
    });
    if layout.writing==Writing::Horizontal && look.region.is_none() {
        region.origin=[0.06,0.035]; region.extent=[0.88,0.92];
    }
    use super::super::subtitles::ttml_motion::{Property,Value};
    let mut opacity=layout.motion_base;
    let mut hidden=layout.motion_hidden;
    let mut animated_ink=None;
    for track in layout.animations.iter() {
        match (track.property,track.sample(now+layout.motion_clock)) {
            (Property::Opacity,Some(Value::Scalar(v)))=>opacity[usize::from(!track.region)]=v,
            (Property::Ink,Some(Value::Color(v)))=>animated_ink=Some(v),
            (Property::Background,Some(Value::Color(v)))=>region.background=Some(v),
            (Property::Origin|Property::Position,Some(Value::Point(v)))=>region.origin=v,
            (Property::Extent,Some(Value::Point(v)))=>region.extent=v,
            (Property::Visible,Some(Value::Visible(v)))=>hidden=!v,
            _=>{},
        }
    }
    let opacity=opacity[0]*opacity[1];
    if hidden || opacity<=0. {return None;}
    let mut effect;
    let mut effect_layout;
    let (look,layout)=if let Some(ink)=animated_ink {
        effect=look.clone();
        effect.primary=ink;
        // Prepared vector outlines retain the color of inline runs. Only
        // override the paragraph color, not an explicitly colored span.
        effect_layout=layout.clone();
        for item in &mut effect_layout.sideways {
            for color in &mut item.colors {
                if *color==look.primary {*color=ink;}
            }
        }
        (&effect,&effect_layout)
    } else {(look,layout)};
    let [x,y]=region.origin;
    let [w,h]=region.extent;
    let [top,right,bottom,left]=region.padding;
    let body=if layout.writing==Writing::Horizontal {horizontal(&cue.text,look,layout,size,height)} else {
        vertical(&cue.text,look,layout,size,(h-top-bottom)*height,height)
    };
    let pane=div().absolute().id("ttml-typeset-text").role(Role::Label).aria_label(cue.text.clone())
        .left(relative(x)).top(relative(y)).w(relative(w)).h(relative(h))
        .flex().flex_col().pt(px(top*height)).pr(px(right*width)).pb(px(bottom*height)).pl(px(left*width))
        .when(region.clip,|d|d.overflow_hidden())
        .when_some(region.background,|d,c|d.bg(rgba(c)))
        .when(layout.writing==Writing::Horizontal && look.alignment<=3,|d|d.justify_end())
        .when(layout.writing==Writing::Horizontal && (4..=6).contains(&look.alignment),|d|d.justify_center())
        .child(body);
    Some(div().absolute().inset_0().opacity(opacity).child(pane).into_any_element())
}
