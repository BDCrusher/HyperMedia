//! ASS vector masks, scan converted once when a cue is parsed.
//! GPUI clips with rectangles. Rectilinear contours are exact; diagonal and
//! Bezier edges use bounded horizontal bands rather than an unbounded texture.
use super::{DrawingOp, drawing_ops};

const MAX_BANDS: usize = 64;
const EPS: f32 = 1e-6;
type Point = [f32; 2];
type Edge = [Point; 2];
type Band = [f32; 4];

/// Parses vector-only clip forms. Rectangular tags are handled by the caller.
pub(super) fn parse(tag: &str) -> Option<(Vec<DrawingOp>, bool)> {
    let (inverse, body) = tag.strip_prefix("iclip").map(|v|(true,v))
        .or_else(||tag.strip_prefix("clip").map(|v|(false,v)))?;
    let body = body.strip_prefix('(')?.strip_suffix(')')?.trim();
    if body.len() > 8192 { return None; }
    let (scale, path) = if let Some((s,p)) = body.split_once(',') {
        let scale = s.trim().parse::<u8>().ok()?;
        if !(1..=8).contains(&scale) { return None; }
        (scale,p.trim())
    } else { (1,body) };
    if !path.starts_with(['m','n']) { return None; }
    let path = drawing_ops(path,scale);
    if path.len() <= 2 {return None;}
    Some((path,inverse))
}

fn edges(ops: &[DrawingOp], resolution: (f32,f32)) -> Vec<Edge> {
    let norm = |x:f32,y:f32| [x/resolution.0,y/resolution.1];
    let mut out=Vec::new();
    let mut at=None;
    let mut first=None;
    let close=|from:Option<Point>,to:Option<Point>| {
        if let Some((from,to))=from.zip(to) && from!=to {
            Some([from,to])
        } else {None}
    };
    for op in ops {
        match *op {
            DrawingOp::Move(x,y) => {
                out.extend(close(at,first));
                first=Some(norm(x,y));
                at=first;
            }
            DrawingOp::Line(x,y) => {
                let p=norm(x,y);
                out.extend(close(at,Some(p)));
                at=Some(p);
            }
            DrawingOp::Curve([x1,y1,x2,y2,x3,y3]) => if let Some(p0)=at {
                let (p1,p2,p3)=(norm(x1,y1),norm(x2,y2),norm(x3,y3));
                // More segments only when the control polygon is large enough
                // to make curvature visible. Inputs already have bounded size.
                let extent=(p0[0].min(p3[0])-p1[0].min(p2[0])).abs()
                    .max((p0[1].min(p3[1])-p1[1].min(p2[1])).abs());
                let n=if extent>0.25 {16} else {8};
                for k in 1..=n {
                    let t=k as f32/n as f32;
                    let u=1.-t;
                    let p=std::array::from_fn(|i|u*u*u*p0[i]+3.*u*u*t*p1[i]+3.*u*t*t*p2[i]+t*t*t*p3[i]);
                    out.extend(close(at,Some(p)));
                    at=Some(p);
                }
            },
            DrawingOp::Close => {
                out.extend(close(at,first));
                at=None;
                first=None;
            }
        }
    }
    out.extend(close(at,first));
    out
}

fn spans(edges:&[Edge], y:f32, inverse:bool, scratch:&mut Vec<(f32,i32)>) -> Vec<[f32;2]> {
    scratch.clear();
    for &[[x0,y0],[x1,y1]] in edges {
        if (y0 <= y && y < y1) || (y1 <= y && y < y0) {
            scratch.push((x0+(x1-x0)*(y-y0)/(y1-y0),if y1>y0 {1} else {-1}));
        }
    }
    scratch.sort_unstable_by(|a,b|a.0.total_cmp(&b.0));
    let mut inside=Vec::<[f32;2]>::new();
    let mut w=0;
    let mut left=0.;
    let mut i=0;
    while let Some(&(x,_))=scratch.get(i) {
        let old=w;
        while let Some(&(p,delta))=scratch.get(i) {
            if p!=x {break;}
            w+=delta;
            i+=1;
        }
        if old==0 && w!=0 {left=x.clamp(0.,1.);}
        if old!=0 && w==0 {
            let right=x.clamp(0.,1.);
            if right-left>EPS {inside.push([left,right]);}
        }
    }
    if !inverse {return inside;}
    let mut outside=Vec::with_capacity(inside.len()+1);
    let mut previous=0.;
    for [left,right] in inside {
        if left-previous>EPS {outside.push([previous,left]);}
        previous=right;
    }
    if 1.-previous>EPS {outside.push([previous,1.]);}
    outside
}

fn rectangles(edges:&[Edge], levels:&[f32], inverse:bool) -> Option<Vec<Band>> {
    let mut scratch=Vec::new();
    let mut out:Vec<Band>=Vec::new();
    let mut prior:Vec<usize>=Vec::new();
    for pair in levels.windows(2) {
        let (top,bottom)=(pair[0],pair[1]);
        if bottom-top<=EPS {continue;}
        let spans=spans(edges,(top+bottom)*0.5,inverse,&mut scratch);
        let mut current=Vec::with_capacity(spans.len());
        for [left,right] in spans {
            if let Some(&i)=prior.iter().find(|&&i| {
                let [l,_,r,b]=out[i];
                (l-left).abs()<=EPS && (r-right).abs()<=EPS && (b-top).abs()<=EPS
            }) {
                out[i][3]=bottom;
                current.push(i);
            } else {
                if out.len()>=MAX_BANDS {return None;}
                current.push(out.len());
                out.push([left,top,right,bottom]);
            }
        }
        prior=current;
    }
    Some(out)
}

pub(super) fn compile(ops:&[DrawingOp], resolution:(f32,f32), inverse:bool) -> Vec<Band> {
    let edges=edges(ops,resolution);
    let mut levels=vec![0.,1.];
    let (mut min,mut max)=(1f32,0f32);
    let mut diagonal=false;
    for &[[x0,y0],[x1,y1]] in &edges {
        let (y0,y1)=(y0.clamp(0.,1.),y1.clamp(0.,1.));
        min=min.min(y0.min(y1)); max=max.max(y0.max(y1));
        levels.push(y0);levels.push(y1);
        diagonal|=(x1-x0).abs()>EPS && (y1-y0).abs()>EPS;
    }
    if !diagonal {
        levels.sort_unstable_by(f32::total_cmp);
        levels.dedup_by(|a,b|(*a-*b).abs()<=EPS);
        if let Some(exact)=rectangles(&edges,&levels,inverse) {return exact;}
    }
    if max-min<=EPS {
        return if inverse {vec![[0.,0.,1.,1.]]} else {Vec::new()};
    }
    // Concentrate resolution inside the actual clip footprint, not the whole
    // frame. If disjoint spans run out of budget, lower only scanline density.
    for n in [60,30,15,8,4,2,1] {
        levels.clear();
        levels.push(0.);
        levels.extend((0..=n).map(|i|min+(max-min)*i as f32/n as f32));
        levels.push(1.);
        if let Some(out)=rectangles(&edges,&levels,inverse) {return out;}
    }
    // A maliciously fragmented shape still gets deterministic, bounded work.
    // Failing closed avoids exposing the content intended to be clipped.
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn at(bands:&[Band],x:f32,y:f32)->bool {
        bands.iter().any(|[l,t,r,b]|*l<=x && x<*r && *t<=y && y<*b)
    }
    #[test]
    fn scaled_rect_and_inverse_have_exact_bounds() {
        let (ops, inverse)=parse("clip(2,m 40 60 l 160 60 160 140 40 140)").unwrap();
        let bands=compile(&ops,(100.,100.),inverse);
        assert_eq!(bands,vec![[0.2,0.3,0.8,0.7]]);
        let outside=compile(&ops,(100.,100.),true);
        assert_eq!(outside.len(),4);
        assert!(at(&outside,0.1,0.5));
        assert!(!at(&outside,0.5,0.5));
    }
    #[test]
    fn script_uses_vector_mask_and_last_rect_replaces_it() {
        let info="[Script Info]\nPlayResX: 100\nPlayResY: 100\n[Events]\nFormat: Layer, Start, End, Style, Text\n";
        let cue=super::super::parse(&format!("{info}{}",r"Dialogue: 0,0:00:00.00,0:00:02.00,Default,{\clip(m 20 30 l 80 30 80 70 20 70)}Caption")).unwrap();
        let vectors=cue[0].look.as_ref().unwrap().vector_clip.as_ref().unwrap();
        assert_eq!(vectors.as_ref(),&[[0.2,0.3,0.8,0.7]]);
        let cue=super::super::parse(&format!("{info}{}",r"Dialogue: 0,0:00:00.00,0:00:02.00,Default,{\clip(m 20 30 l 80 30 80 70 20 70)\clip(10,10,90,90)}Caption")).unwrap();
        let look=cue[0].look.as_ref().unwrap();
        assert!(look.vector_clip.is_none());
        assert_eq!(look.clip.unwrap().area,[10.,10.,90.,90.]);
    }

    #[test]
    fn winding_hole_and_curved_bounds() {
        let (ops,_) = parse("clip(m 0 0 l 100 0 100 100 0 100 m 30 30 l 30 70 70 70 70 30)").unwrap();
        let bands=compile(&ops,(100.,100.),false);
        assert!(at(&bands,0.2,0.2));
        assert!(!at(&bands,0.5,0.5));
        let (ops,_) = parse("clip(m 0 50 b 0 0 100 0 100 50 b 100 100 0 100 0 50)").unwrap();
        let bands=compile(&ops,(100.,100.),false);
        assert!(at(&bands,0.5,0.5));
        assert!(!at(&bands,0.02,0.14));
        assert!(bands.len()<=MAX_BANDS);
    }
}
