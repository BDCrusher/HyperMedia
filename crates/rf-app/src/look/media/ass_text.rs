//! Shape transformed ASS text off the UI thread and reuse its outlines.
//! No frame-by-frame raster allocation or per-animation cache key.
use std::{collections::{HashMap,HashSet}, sync::{Arc, OnceLock}, time::{Duration,Instant}};
use gpui_kit::*;
#[path = "ttml_vertical.rs"] mod ttml_vertical;
use resvg::{tiny_skia::PathSegment,usvg};
use super::{ass::{DrawingOp, GlyphPath, GlyphShape, Look, Paint}, ass_fonts, subtitles::{Captions,Cue}};

#[cfg(target_os="windows")]
fn font_root()->std::path::PathBuf {
    std::env::var_os("SystemRoot").map(std::path::PathBuf::from)
        .unwrap_or_else(||r"C:\Windows".into()).join("Fonts")
}
fn fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>>=OnceLock::new();
    FONTS.get_or_init(|| {
        let mut db=usvg::fontdb::Database::new();
        // Do not scan every installed font before the first cue can display.
        #[cfg(target_os="windows")]
        for file in ["arial.ttf","arialbd.ttf","ariali.ttf","arialbi.ttf","segoeui.ttf","segoeuib.ttf",
                     "segoeuii.ttf","seguisym.ttf"] {let _=db.load_font_file(font_root().join(file));}
        db.load_font_data(include_bytes!("../../../assets/fonts/BricolageGrotesque-Regular.otf").to_vec());
        db.set_sans_serif_family("Segoe UI");
        Arc::new(db)
    }).clone()
}

#[cfg(target_os="windows")]
fn requested_fonts(db:&mut usvg::fontdb::Database,families:&HashSet<String>){
    use std::path::{Path,PathBuf};
    use windows_registry::{CURRENT_USER,LOCAL_MACHINE};
    let stock=font_root();
    let user=std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .map(|p|p.join(r"Microsoft\Windows\Fonts")).and_then(|p|p.canonicalize().ok());
    let Some(stock)=stock.canonicalize().ok() else{return};
    let mut paths=HashSet::new();
    let mut bytes=0;
    for (hive,root) in [(LOCAL_MACHINE,Some(&stock)),(CURRENT_USER,user.as_ref())] {
        let Some(root)=root else{continue};
        let Ok(key)=hive.open(r"Software\Microsoft\Windows NT\CurrentVersion\Fonts") else {continue};
        let Ok(values)=key.values() else {continue};
        for (name,_) in values.take(2560) {
            let lower=name.to_lowercase();
            if !families.iter().any(|f|lower.strip_prefix(f).is_some_and(|rest|rest.is_empty()||rest.starts_with([' ','(']))) {continue;}
            let Ok(value)=key.get_string(&name) else{continue};
            let file=Path::new(&value);
            // Registry aliases must still point to an installed local font.
            let file=if file.components().count()==1 {root.join(file)}
                else if file.starts_with(root.as_path())||file.starts_with(font_root())||user.as_ref().is_some_and(|p|file.starts_with(p)){
                    file.to_owned()
                } else if let Some(name)=file.file_name().filter(|_|file.is_absolute()) {
                    // Win32 and canonical extended paths can differ; never follow
                    // the supplied parent, only look up the filename under Fonts.
                    root.join(name)
                } else {continue};
            let Ok(file)=file.canonicalize() else{continue};
            if !file.starts_with(root.as_path()) || !file.extension().is_some_and(|e|
                ["ttf","otf","ttc","otc"].iter().any(|x|e.eq_ignore_ascii_case(x))) ||
                paths.contains(&file) {continue;}
            let Ok(meta)=file.metadata() else{continue};
            if !meta.is_file()||meta.len()>24*1024*1024||bytes+meta.len()>48*1024*1024{continue;}
            bytes+=meta.len();
            let _=db.load_font_file(&file);
            paths.insert(file);
            if paths.len()>=12{return;}
        }
    }
}
pub(super) fn has_transform(look:&Look)->bool {
    look.vector_scale!=[1.;2] || look.vector_shear!=[0.;2] || look.vector_rotation!=0. || look.text_tilt!=[0.;2] ||
        look.transforms.iter().any(|t|t.scale.iter().chain(t.shear.iter()).chain(t.tilt.iter()).any(Option::is_some)||t.rotation.is_some())
}
fn escape(s:&str) -> String {
    let mut out=String::new();
    for c in s.chars() {
        out.push_str(match c{
            '&'=>"&amp;", '<'=>"&lt;", '>'=>"&gt;", '"'=>"&quot;", '\''=>"&apos;",
            _=>{if !c.is_control()||c=='\t'{out.push(c);} continue;}
        });
    }
    out
}

pub(super) fn prepare(captions:&mut Captions,faces:&[ass_fonts::Face]){
    let Captions::Text(cues)=captions else{return};
    if !cues.iter().any(|c|!c.text.is_empty()&&c.look.as_ref().is_some_and(has_transform)){return;}
    let mut options=usvg::Options{fontdb:fonts(),font_family:"Segoe UI".into(),..Default::default()};
    #[cfg(target_os="windows")]
    {
        let requested: HashSet<_>=cues.iter().filter_map(|c|c.look.as_ref())
            .filter(|l|has_transform(l)).flat_map(|l|std::iter::once(&l.font).chain(l.runs.iter().filter_map(|r|r.font.as_ref())))
            .map(|n|n.trim().trim_start_matches('@').to_lowercase())
            .filter(|f|!matches!(f.as_str(),"arial"|"segoe ui"|"segoe ui symbol"|"sans-serif")).take(48).collect();
        if !requested.is_empty(){requested_fonts(options.fontdb_mut(),&requested);}
    }
    let mut aliases=HashMap::<String,&str>::new();
    for face in faces {
        options.fontdb_mut().load_font_data(face.bytes.clone());
        for n in &face.names {
            aliases.entry(n.clone()).or_insert(face.alias.as_str());
        }
    }
    let expires=Instant::now()+Duration::from_secs(4);
    let mut total=0usize;
    for cue in cues {
        if total>96_000||Instant::now()>=expires {break;}
        if cue.text.is_empty()||!cue.look.as_ref().is_some_and(has_transform){continue;}
        let Some(shape)=shape(cue,&options,&aliases) else {continue};
        let count=shape.paths.iter().map(|p|p.ops.len()).sum::<usize>();
        if total+count>96_000{break;}
        total+=count;
        if let Some(look)=&mut cue.look{look.glyph_shape=Some(Arc::new(shape));}
    }
}

fn prepare_ttml_upright(cues:&mut [Cue], db:&mut usvg::fontdb::Database) {
    use super::subtitles::Writing;
    use unicode_segmentation::UnicodeSegmentation as _;
    use usvg::fontdb::{Family,Query,Style,Weight};
    let is_vertical=|l:&Look|l.ttml_layout.as_ref().is_some_and(|t|matches!(t.writing,Writing::VerticalRightToLeft|Writing::VerticalLeftToRight));
    if !cues.iter().any(|c|c.look.as_ref().is_some_and(is_vertical)){return;}
    #[cfg(target_os="windows")]
    {
        let families=cues.iter().filter_map(|c|c.look.as_ref()).filter(|l|is_vertical(l))
            .flat_map(|l|std::iter::once(&l.font).chain(l.runs.iter().filter_map(|r|r.font.as_ref())))
            .map(|f|f.to_lowercase()).take(32).collect();
        requested_fonts(db,&families);
        let _=db.load_font_file(font_root().join("YuGothR.ttc"));
        let _=db.load_font_file(font_root().join("msyh.ttc"));
    }
    let deadline=Instant::now()+Duration::from_millis(1000);
    let mut budget=65_536usize;
    let mut cache=HashMap::new();
    for c in cues {
        if Instant::now()>=deadline || budget==0 {break;}
        let Some(l)=c.look.as_mut().filter(|l|is_vertical(l)) else {continue};
        let Some(layout)=l.ttml_layout.as_mut() else {continue};
        for (i,g) in c.text.grapheme_indices(true) {
            if Instant::now()>=deadline || budget==0 {break;}
            if !g.chars().next().is_some_and(|c|matches!(c as u32,0x21..=0x2f|0x3a..=0x40|0x5b..=0x60|0x7b..=0x7e|0x2000..=0x206f|0x3000..=0x9fff|0xf900..=0xfaff|0xff01..=0xffef|0x20000..=0x323af)) {continue;}
            if layout.combined.iter().any(|r|r.contains(&i)) || layout.sideways.iter().any(|r|r.bytes.contains(&i)){continue;}
            let family=l.runs.iter().rev().find(|r|r.bytes.contains(&i)&&r.font.is_some()).and_then(|r|r.font.as_deref()).unwrap_or(&l.font);
            let bold=l.runs.iter().rev().find_map(|r|r.bytes.contains(&i).then_some(r.bold).flatten()).unwrap_or(l.bold);
            let italic=l.runs.iter().rev().find_map(|r|r.bytes.contains(&i).then_some(r.italic).flatten()).unwrap_or(l.italic);
            let key=(g.to_owned(),family.to_owned(),bold,italic);
            let shape=cache.entry(key).or_insert_with(|| {
                let query=|name|db.query(&Query{families:&[Family::Name(name)],weight:if bold{Weight::BOLD}else{Weight::NORMAL},style:if italic{Style::Italic}else{Style::Normal},..Default::default()});
                let requested=query(family);
                // A named installed face retains first refusal. Once it supplies a
                // horizontal glyph but no alternate, preserve its font choice.
                let id=requested.filter(|&id| db.with_face_data(id,|data,index|{
                    let Some(face)=rustybuzz::Face::from_slice(data,index) else{return false};
                    g.chars().next().is_some_and(|ch|face.glyph_index(ch).is_some())
                }).unwrap_or(false));
                let shape=id.or_else(||query("Yu Gothic")).or_else(||query("Microsoft YaHei"))
                    .and_then(|id|db.with_face_data(id,|data,index|ttml_vertical::shape(data,index,g))).flatten()?;
                let n=shape.paths.iter().map(|p|p.ops.len()).sum::<usize>();
                if n>budget{return None;}
                budget-=n;
                Some(Arc::new(shape))
            });
            if let Some(shape)=shape {layout.vertical_outlines.insert(i,shape.clone());}
        }
    }
}

pub(super) fn prepare_ttml_sideways(cues:&mut [Cue]) {
    if cues.iter().any(|c|c.look.as_ref().and_then(|l|l.ttml_layout.as_ref()).is_some_and(|t|t.writing!=super::subtitles::Writing::Horizontal)) {
        let mut upright_fonts=fonts();
        prepare_ttml_upright(cues,Arc::make_mut(&mut upright_fonts));
    }
    if !cues.iter().any(|c| c.look.as_ref().and_then(|l|l.ttml_layout.as_ref()).is_some_and(|l|!l.sideways.is_empty())) {return;}
    let mut options=usvg::Options{fontdb:fonts(),font_family:"Segoe UI".into(),..Default::default()};
    #[cfg(target_os="windows")]
    {
        let requested:HashSet<_>=cues.iter().filter_map(|c|c.look.as_ref())
            .filter(|l|l.ttml_layout.as_ref().is_some_and(|t|!t.sideways.is_empty()))
            .flat_map(|l|std::iter::once(&l.font).chain(l.runs.iter().filter_map(|r|r.font.as_ref())))
            .map(|f|f.trim().to_lowercase()).filter(|f|!matches!(f.as_str(),"arial"|"segoe ui"))
            .take(32).collect();
        if !requested.is_empty(){requested_fonts(options.fontdb_mut(),&requested);}
    }
    let deadline=Instant::now()+Duration::from_millis(1200);
    let aliases=HashMap::new();
    let mut budget=96_000usize;
    let mut cache=HashMap::<String,Arc<GlyphShape>>::new();
    for cue in cues {
        let Some(look)=cue.look.as_mut() else {continue;};
        let Some(mut layout)=look.ttml_layout.take() else {continue;};
        for item in &mut layout.sideways {
            if budget==0 || Instant::now()>=deadline {break;}
            let Some(text)=cue.text.get(item.bytes.clone()) else {continue;};
            let mut copy=Look{font:look.font.clone(),primary:look.primary,bold:look.bold,italic:look.italic,
                underline:look.underline,strike:look.strike,..Default::default()};
            copy.runs=look.runs.iter().filter_map(|r|{
                let a=r.bytes.start.max(item.bytes.start);let b=r.bytes.end.min(item.bytes.end);
                if a>=b{return None;}
                let mut r=r.clone();r.bytes=a-item.bytes.start..b-item.bytes.start;Some(r)
            }).collect();
            let key=format!("{:?}",(&text,&copy.font,copy.bold,copy.italic,copy.underline,copy.strike,&copy.runs));
            item.colors=copy.runs.iter().map(|r|r.primary.unwrap_or(copy.primary)).collect();
            if let Some(outline)=cache.get(&key) {item.outline=Some(outline.clone());continue;}
            let fragment=Cue{start:0.,end:1.,max_end:1.,text:text.into(),look:Some(copy)};
            let Some(shape)=shape(&fragment,&options,&aliases) else {continue;};
            let count=shape.paths.iter().map(|p|p.ops.len()).sum::<usize>();
            if count>budget {budget=0;break;}
            budget-=count;
            let shape=Arc::new(shape);
            if cache.len()<512 {cache.insert(key,shape.clone());}
            item.outline=Some(shape);
        }
        look.ttml_layout=Some(layout);
    }
}

fn shape(cue:&Cue,options:&usvg::Options<'_>,aliases:&HashMap<String,&str>)->Option<GlyphShape>{
    use std::fmt::Write as _;
    let look=cue.look.as_ref()?;
    if cue.text.chars().count()>512||cue.text.lines().count()>16{return None;}
    let mut doc=String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="65536" height="4096">"#);
    let family=|n:&str|escape(aliases.get(&n.trim().trim_start_matches('@').to_lowercase()).copied().unwrap_or(n));
    let mut start=0usize;
    for (i,line) in cue.text.split('\n').enumerate(){
        let end=start+line.len();
        write!(doc,r#"<text x="0" y="{}" xml:space="preserve" font-size="100" font-family="{}, Segoe UI, sans-serif" font-weight="{}" font-style="{}">"#,
            100+i*116,family(&look.font),if look.bold{"bold"}else{"normal"},if look.italic{"italic"}else{"normal"}).ok()?;
        let mut at=start;
        for (index,run) in look.runs.iter().enumerate() {
            let a=run.bytes.start.max(start);
            let b=run.bytes.end.min(end);
            if b<=a {continue;}
            if a>at{doc.push_str(&escape(cue.text.get(at..a)?));}
            let color=index+1;
            write!(doc,r##"<tspan fill="#{color:06x}" font-family="{}, Segoe UI, sans-serif" font-weight="{}" font-style="{}" text-decoration="{}">"##,
                family(run.font.as_deref().unwrap_or(&look.font)),
                if run.bold.unwrap_or(look.bold){"bold"}else{"normal"},
                if run.italic.unwrap_or(look.italic){"italic"}else{"normal"},
                match (run.underline.unwrap_or(look.underline),run.strike.unwrap_or(look.strike)){
                    (true,true)=>"underline line-through",(true,false)=>"underline",(false,true)=>"line-through",_=>"none"
                }).ok()?;
            doc.push_str(&escape(cue.text.get(a..b)?));
            doc.push_str("</tspan>");
            at=b;
        }
        if at<end{doc.push_str(&escape(cue.text.get(at..end)?));}
        doc.push_str("</text>");
        start=end+1;
    }
    doc.push_str("</svg>");
    let tree=usvg::Tree::from_str(&doc,options).ok()?;
    let mut paths=Vec::new();
    let mut count=0usize;
    let mut bounds=[f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY];
    extract(tree.root(),&mut paths,&mut bounds,&mut count)?;
    if paths.is_empty()||count==0||bounds.iter().any(|p|!p.is_finite()){return None;}
    Some(GlyphShape{paths,bounds})
}

fn extract(g:&usvg::Group,out:&mut Vec<GlyphPath>,b:&mut [f32;4],count:&mut usize)->Option<()>{
    for node in g.children(){
        match node{
            usvg::Node::Group(g)=>extract(g,out,b,count)?,
            usvg::Node::Text(t)=>extract(t.flattened(),out,b,count)?,
            usvg::Node::Path(p)=>{
                let transformed=p.data().clone().transform(p.abs_transform())?;
                let r=transformed.bounds();
                *b=[b[0].min(r.left()),b[1].min(r.top()),b[2].max(r.right()),b[3].max(r.bottom())];
                let color=p.fill().and_then(|f|match f.paint(){usvg::Paint::Color(c)=>Some(*c),_=>None})?;
                let run=((usize::from(color.red)<<16)|(usize::from(color.green)<<8)|usize::from(color.blue)).checked_sub(1);
                let mut ops=Vec::new();
                let mut last=(0.,0.);
                for cmd in transformed.segments(){
                    *count+=1;
                    if *count>12_000{return None;}
                    ops.push(match cmd{
                        PathSegment::MoveTo(p)=>{last=(p.x,p.y);DrawingOp::Move(p.x,p.y)}
                        PathSegment::LineTo(p)=>{last=(p.x,p.y);DrawingOp::Line(p.x,p.y)}
                        PathSegment::QuadTo(p,e)=>{
                            let (x,y)=last;last=(e.x,e.y);
                            DrawingOp::Curve([x+2.*(p.x-x)/3.,y+2.*(p.y-y)/3.,e.x+2.*(p.x-e.x)/3.,e.y+2.*(p.y-e.y)/3.,e.x,e.y])
                        }
                        PathSegment::CubicTo(a,b,c)=>{last=(c.x,c.y);DrawingOp::Curve([a.x,a.y,b.x,b.y,c.x,c.y])}
                        PathSegment::Close=>DrawingOp::Close
                    });
                }
                if !ops.is_empty(){out.push(GlyphPath{run,ops});}
            }
            _=>{}
        }
    }
    Some(())
}

pub(super) fn element(look:&Look,paint:&Paint,placement:Option<(f32,f32)>,elapsed:f32,slot:u8)->Option<AnyElement>{
    let shape=look.glyph_shape.clone()?;
    let (resolution,align,margin,margin_left,margin_right)=(look.play_res,look.alignment,look.margin,look.margin_left,look.margin_right);
    let fx=(paint.size,paint.scale,paint.shear,paint.rotation,paint.tilt,look.vector_origin);
    let [primary,secondary,outline,shadow_color]=paint.colors;
    let (border,shadow)=(paint.border,paint.shadow);
    let colors:Vec<_>=look.runs.iter().map(|r|{
        let p=r.primary.filter(|&c|c!=look.primary).unwrap_or(primary);
        if r.karaoke.is_some_and(|(a,_,_)|elapsed<a){
            r.secondary.filter(|&c|c!=look.secondary).unwrap_or(secondary)
        }else{p}
    }).collect();
    Some(canvas(|_,_,_|(),move |bounds,_,window,_|{
        let (w,h)=(f32::from(bounds.size.width),f32::from(bounds.size.height));
        if w<=1.||h<=1.{return;}
        let [left,top,right,bottom]=shape.bounds;
        let cx=match align%3 {0=>right,2=>(left+right)*0.5,_=>left};
        let cy=match align {1..=3=>bottom,4..=6=>(top+bottom)*0.5,_=>top};
        let px_size=(fx.0*h).clamp(9.,96.);
        let em=px_size/100.;
        let slot=px_size*f32::from(slot);
        let anchor=placement.map(|(x,y)|(x/resolution.0*w,y/resolution.1*h)).unwrap_or_else(||(
            match align%3 {0=>w*(1.-margin_right),2=>w*0.5,_=>w*margin_left},
            match align{1..=3=>h*(1.-margin)-slot,4..=6=>h*0.5,_=>h*margin+slot}));
        let origin=fx.5.map(|(x,y)|(x/resolution.0*w,y/resolution.1*h)).unwrap_or(anchor);
        let (sin_z,cos_z)=fx.3.to_radians().sin_cos();
        let (sin_x,cos_x)=fx.4[0].to_radians().sin_cos();
        let (sin_y,cos_y)=fx.4[1].to_radians().sin_cos();
        let project=|x:f32,y:f32,dx:f32,dy:f32|{
            let (x,y)=((x-cx)*em*fx.1[0],(y-cy)*em*fx.1[1]);
            let (x,y)=(x+y*fx.2[0]+anchor.0-origin.0,y+x*fx.2[1]+anchor.1-origin.1);
            let (x,y)=(x*cos_z+y*sin_z,-x*sin_z+y*cos_z);
            let z=y*sin_x;
            let y=y*cos_x;
            let (x,z)=(x*cos_y+z*sin_y,-x*sin_y+z*cos_y);
            // Bound the near plane to avoid flashing enormous glyphs at a 3D flip.
            let lens=(h*0.85).max(200.);
            let p=lens/(lens+z).clamp(lens*0.25,lens*4.);
            bounds.origin+point(px(origin.0+x*p+dx),px(origin.1+y*p+dy))
        };
        let stroke=(border[0].max(border[1])*h*2.).clamp(0.,16.);
        let shadow=shadow.map(|v|(v*h).clamp(-16.,16.));
        let render=|window:&mut Window,path:&GlyphPath,mut builder:PathBuilder,color:u32,dx:f32,dy:f32|{
            if color&255==0{return;}
            for command in &path.ops{
                match *command{
                    DrawingOp::Move(x,y)=>builder.move_to(project(x,y,dx,dy)),
                    DrawingOp::Line(x,y)=>builder.line_to(project(x,y,dx,dy)),
                    DrawingOp::Curve([a,b,c,d,e,f])=>builder.cubic_bezier_to(project(e,f,dx,dy),project(a,b,dx,dy),project(c,d,dx,dy)),
                    DrawingOp::Close=>builder.close(),
                }
            }
            if let Ok(path)=builder.build(){window.paint_path(path,rgba(color));}
        };
        for path in &shape.paths{
            if shadow[0].abs()+shadow[1].abs()>0.25{render(window,path,PathBuilder::fill(),shadow_color,shadow[0],shadow[1]);}
        }
        if stroke>0.25{
            for path in &shape.paths{render(window,path,PathBuilder::stroke(px(stroke)),outline,0.,0.);}
        }
        for path in &shape.paths {
            let color=path.run.and_then(|i|colors.get(i)).copied().unwrap_or(primary);
            render(window,path,PathBuilder::fill(),color,0.,0.);
        }
    }).absolute().inset_0().into_any_element())
}
