use rustybuzz::{ttf_parser::{GlyphId, OutlineBuilder}, Direction, Face, UnicodeBuffer};
use super::{DrawingOp, GlyphPath, GlyphShape};

#[derive(Default)]
struct Outline { ops: Vec<DrawingOp>, x: f32, y: f32, ox: f32, oy: f32, scale: f32 }
impl Outline {
    fn point(&self, x:f32, y:f32)->(f32,f32) { ((self.ox+x)*self.scale, -(self.oy+y)*self.scale) }
}
impl OutlineBuilder for Outline {
    fn move_to(&mut self,x:f32,y:f32) { let (a,b)=self.point(x,y); self.ops.push(DrawingOp::Move(a,b)); self.x=x; self.y=y; }
    fn line_to(&mut self,x:f32,y:f32) { let (a,b)=self.point(x,y); self.ops.push(DrawingOp::Line(a,b)); self.x=x; self.y=y; }
    fn quad_to(&mut self,x:f32,y:f32,a:f32,b:f32) { self.curve_to((self.x+2.*x)/3.,(self.y+2.*y)/3.,(a+2.*x)/3.,(b+2.*y)/3.,a,b); }
    fn curve_to(&mut self,x:f32,y:f32,a:f32,b:f32,c:f32,d:f32) {
        let (x,y)=self.point(x,y); let (a,b)=self.point(a,b); let (e,f)=self.point(c,d);
        self.ops.push(DrawingOp::Curve([x,y,a,b,e,f])); self.x=c; self.y=d;
    }
    fn close(&mut self) { self.ops.push(DrawingOp::Close); }
}

pub(super) fn shape(data:&[u8],index:u32,text:&str)->Option<GlyphShape> {
    let face=Face::from_slice(data,index)?;
    let shape=|direction| {
        let mut buffer=UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.set_direction(direction);
        buffer.guess_segment_properties();
        rustybuzz::shape(&face,&[],buffer)
    };
    let vertical=shape(Direction::TopToBottom);
    let horizontal=shape(Direction::LeftToRight);
    let ids=|b:&rustybuzz::GlyphBuffer|b.glyph_infos().iter().map(|g|g.glyph_id).collect::<Vec<_>>();
    let vi=ids(&vertical);
    if vi.is_empty() || vi.contains(&0) || vi==ids(&horizontal) {return None;}
    let scale=100./face.units_per_em() as f32;
    let mut bounds=[f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY];
    let (mut x,mut y)=(0.,0.);
    let mut paths=Vec::new();
    for (g,p) in vertical.glyph_infos().iter().zip(vertical.glyph_positions()){
        let mut out=Outline{ox:x+p.x_offset as f32,oy:y+p.y_offset as f32,scale,..Default::default()};
        if let Some(r)=face.outline_glyph(GlyphId(g.glyph_id as u16),&mut out) {
            let (a,b)=out.point(r.x_min as f32,r.y_max as f32);let (c,d)=out.point(r.x_max as f32,r.y_min as f32);
            bounds=[bounds[0].min(a),bounds[1].min(b),bounds[2].max(c),bounds[3].max(d)];
            paths.push(GlyphPath{run:None,ops:out.ops});
        }
        x+=p.x_advance as f32;y+=p.y_advance as f32;
    }
    (!paths.is_empty()).then_some(GlyphShape{paths,bounds})
}
