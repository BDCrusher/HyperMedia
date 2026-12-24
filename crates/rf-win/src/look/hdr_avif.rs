//! High-precision PQ/HLG still AVIF and HEIF through an already-installed FFmpeg.
//! The Windows thumbnail codec on tested machines quantizes before returning RGB.
use anyhow::{Context, Result, bail, ensure};
use image::{ImageBuffer, Rgba};
use std::{
    fs::File, io::{Read, Seek, SeekFrom}, os::windows::process::CommandExt,
    path::{Component, Path, PathBuf, Prefix}, process::{Command, Stdio},
    thread, time::{Duration, Instant},
};

pub type Rgba16Image = ImageBuffer<Rgba<u16>, Vec<u16>>;
const MAX_INPUT: u64 = 64 << 20;
const MAX_META: u64 = 4 << 20;
const MAX_PIXELS: u64 = 24_000_000;
const MAX_FORMAT: u64 = 4096;
const TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header { width:u32, height:u32, primaries:u8, transfer:u8, matrix:u8, full:bool, depth:u8, geometry:Geometry }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Geometry { crop:Option<[u32;4]>, angle:u8, mirror:Option<u8> }

impl Geometry {
    pub(super) fn parse(props:&[([u8;4], &[u8])], width:u32, height:u32) -> Result<Self> {
        let mut result=Self::default();
        let mut last=0;
        for (key, value) in props {
            let rank=match key {b"clap"=>1,b"irot"=>2,b"imir"=>3,b"auxC"=>bail!("Auxiliary image"),_=>continue};
            ensure!(rank>last,"Duplicate or out-of-order still-image transforms");
            last=rank;
            match rank {
                1 => result.crop=Some(Self::aperture(value,width,height)?),
                2 => match value { [angle @ 0..=3]=>result.angle=*angle, _=>bail!("Invalid still-image rotation") },
                _ => match value { [axis @ 0..=1]=>result.mirror=Some(*axis), _=>bail!("Invalid still-image mirror") },
            }
        }
        Ok(result)
    }

    fn aperture(bytes:&[u8], width:u32, height:u32) -> Result<[u32;4]> {
        ensure!(bytes.len()==32,"Malformed still-image clean aperture");
        let mut values=[0u32;8];
        for (n,v) in bytes.chunks_exact(4).zip(&mut values) { *v=u32::from_be_bytes(n.try_into()?); }
        fn axis(size:u32, num:u32, den:u32, offset:u32, offset_den:u32) -> Result<(u32,u32)> {
            ensure!(den!=0 && num%den==0 && offset_den!=0,"Fractional or invalid aperture size");
            let span=num/den;
            ensure!(span!=0 && span<=size,"Aperture exceeds still-image bounds");
            // Use exact rational arithmetic, including signed center offsets.
            let d=i64::from(offset_den);
            let twice_origin=i64::from(size-span)*d+2*i64::from(offset as i32);
            ensure!(twice_origin>=0 && twice_origin%(2*d)==0,"Fractional or negative aperture origin");
            let start=u32::try_from(twice_origin/(2*d))?;
            ensure!(start<=size-span,"Aperture exceeds still-image bounds");
            Ok((start,span))
        }
        let (x,w)=axis(width,values[0],values[1],values[4],values[5])?;
        let (y,h)=axis(height,values[2],values[3],values[6],values[7])?;
        Ok([x,y,w,h])
    }

    fn output_size(self,w:u32,h:u32)->(u32,u32) {
        let (w,h)=self.crop.map_or((w,h),|[_,_,cw,ch]|(cw,ch));
        if self.angle%2==1 {(h,w)} else {(w,h)}
    }
    pub(super) fn apply(self, image:Rgba16Image) -> Rgba16Image {
        if self==Self::default() { return image; }
        let [x,y,w,h]=self.crop.unwrap_or([0,0,image.width(),image.height()]);
        let (out_w,out_h)=if self.angle%2==1 {(h,w)} else {(w,h)};
        ImageBuffer::from_fn(out_w,out_h,|a,b| {
            let a=if self.mirror==Some(1) {out_w-1-a} else {a};
            let b=if self.mirror==Some(0) {out_h-1-b} else {b};
            let (col,row)=match self.angle {
                1=>(w-1-b,a), // HEIF counts counter-clockwise quarter-turns.
                2=>(w-1-a,h-1-b),
                3=>(b,h-1-a),
                _=>(a,b),
            };
            *image.get_pixel(x+col,y+row)
        })
    }
}

pub(super) fn local(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(p))
        if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))) && path.is_absolute()
}

pub(super) fn ffmpeg_path() -> Option<PathBuf> {
    let config = std::env::var_os("RUSTYFILES_CONFIG_DIR").filter(|x| !x.is_empty()).map(PathBuf::from)
        .or_else(crate::portable::data_dir)
        .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("rustyfiles")));
    let app = config.map(|p| p.join("format-support"));
    let own = app.iter().flat_map(|p| [
        p.join("ffmpeg-9.1").join("ffmpeg-9.1.exe"), p.join("ffmpeg-9.1.exe"),
    ]);
    let user = std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Microsoft/WinGet/Links/ffmpeg.exe"));
    let program = std::env::var_os("ProgramFiles").map(|base| PathBuf::from(base).join("ffmpeg/bin/ffmpeg.exe"));
    own.chain(user).chain(program).find(|p| local(p) && p.is_file())
}

pub fn available() -> bool { ffmpeg_path().is_some() }
pub fn hint(path: &Path) -> bool { probe(path).is_ok() }

fn number(data: &mut &[u8], n:usize) -> Result<u32> {
    let part=data.get(..n).context("Truncated HEIF metadata")?;
    *data=&data[n..];
    Ok(part.iter().fold(0,|v,&b| (v<<8)|u32::from(b)))
}

pub(super) fn children(mut b:&[u8]) -> Result<Vec<([u8;4], &[u8])>> {
    let mut out=Vec::new();
    while !b.is_empty() {
        ensure!(out.len()<4096 && b.len()>=8,"Invalid ISO image box list");
        let kind=b[4..8].try_into()?;
        let (len,head)=match u32::from_be_bytes(b[..4].try_into()?) {
            0 => (b.len() as u64,8),
            1 => (u64::from_be_bytes(b.get(8..16).context("Truncated large ISO box")?.try_into()?),16),
            n => (u64::from(n),8),
        };
        ensure!((head as u64..=b.len() as u64).contains(&len),"Invalid ISO image box length");
        let len=len as usize;
        out.push((kind,&b[head..len]));
        b=&b[len..];
    }
    Ok(out)
}

pub(super) fn exactly<'a>(b:&[([u8;4], &'a [u8])], key:&[u8;4]) -> Result<&'a [u8]> {
    let mut found=b.iter().filter(|(k,_)| k==key).map(|(_,p)|*p);
    let first=found.next().context("Required still-photo metadata is missing")?;
    ensure!(found.next().is_none(),"Duplicate still-photo metadata");
    Ok(first)
}

pub(super) fn lengths(b:&[u8], primary:u32) -> Result<Vec<usize>> {
    let mut b=b;
    let flags=number(&mut b,4)?;
    let width=match flags>>24 {0=>2,1=>4,_=>bail!("Unsupported item association version")};
    let n=number(&mut b,4)?;
    ensure!(n<=4096,"Too many ISO image item associations");
    let (field,mask)=if flags & 1==0 { (1,0x7f) } else { (2,0x7fff) };
    let mut props=Vec::new();
    for _ in 0..n {
        let id=number(&mut b,width)?;
        let any=number(&mut b,1)?;
        for _ in 0..any {
            let raw=(number(&mut b,field)? & mask) as usize;
            if id==primary && raw!=0 {
                ensure!(props.len()<256 && !props.contains(&raw),"Ambiguous primary properties");
                props.push(raw);
            }
        }
    }
    ensure!(b.is_empty(),"Unexpected association data");
    Ok(props)
}

#[derive(Debug)]
struct Grid { width:u32, height:u32, cols:u32, tiles:Vec<GridTile> }
#[derive(Debug)]
enum GridTile { Coded{ id:u32, width:u32, height:u32 }, Derived(Grid) }

impl GridTile {
    fn size(&self)->(u32,u32) {
        match self {
            Self::Coded{width,height,..}=>(*width,*height),
            Self::Derived(grid)=>(grid.width,grid.height),
        }
    }
}
struct Alpha { id:u32, depth:u8, premultiplied:bool, grid:Option<Grid> }
struct Plan { header:Header, grid:Option<Grid>, primary:u32, thumbnails:bool, alpha:Option<Alpha> }

fn wide(b:&mut &[u8], n:usize) -> Result<u64> {
    ensure!(n<=8,"Invalid ISO image extent field width");
    let bytes=b.get(..n).context("Truncated ISO image extent")?;
    *b=&b[n..];
    Ok(bytes.iter().fold(0,|v,&x|(v<<8)|u64::from(x)))
}

pub(super) fn grid_extent(meta:&[([u8;4], &[u8])], item:u32, f:&mut File, file_size:u64) -> Result<[u32;4]> {
    let mut b=exactly(meta,b"iloc")?;
    let version=number(&mut b,4)?>>24;
    ensure!(version<=2,"Unsupported grid location version");
    let sizes=number(&mut b,2)? as usize;
    let (off,len,base,idx)=((sizes>>12)&15,(sizes>>8)&15,(sizes>>4)&15,if version==0 {0} else {sizes&15});
    let id_width=if version==2 {4} else {2};
    let entries=number(&mut b,id_width)?;
    ensure!(entries<=4096,"Too many grid location entries");
    let mut result=None;
    for _ in 0..entries {
        let id=number(&mut b,id_width)?;
        let method=if version==0 {0} else {number(&mut b,2)?};
        let data_ref=number(&mut b,2)?;
        let base_offset=wide(&mut b,base)?;
        let count=number(&mut b,2)?;
        ensure!(count<=4096,"Too many grid extents");
        if id==item {ensure!(result.is_none() && count==1 && method<=1 && data_ref==0,"Unsupported grid extent");}
        for _ in 0..count {
            let extent_idx=wide(&mut b,idx)?;
            let offset=wide(&mut b,off)?;
            let length=wide(&mut b,len)?;
            if id!=item { continue; }
            ensure!(extent_idx==0 && matches!(length,8|12),"Invalid grid payload size");
            let start=base_offset.checked_add(offset).context("Grid payload offset overflow")?;
            let end=start.checked_add(length).context("Grid payload range overflow")?;
            let mut buf=[0u8;12];
            let payload=&mut buf[..length as usize];
            if method==0 {
                ensure!(end<=file_size,"Grid payload outside the file");
                f.seek(SeekFrom::Start(start))?;
                f.read_exact(payload)?;
            }else {
                let data=exactly(meta,b"idat")?;
                ensure!(end<=data.len() as u64,"Grid payload outside idat");
                payload.copy_from_slice(&data[start as usize..end as usize]);
            }
            ensure!(number(&mut &payload[..],1)?==0,"Unsupported grid payload version");
            let flags=payload[1];
            let dim=match flags {0=>2,1=>4,_=>bail!("Unknown grid payload flags")};
            ensure!(payload.len()==4+dim*2,"Invalid grid payload");
            let (rows,cols)=(u32::from(payload[2])+1,u32::from(payload[3])+1);
            let mut wh=&buf[4..length as usize];
            result=Some([rows,cols,number(&mut wh,dim)?,number(&mut wh,dim)?]);
        }
    }
    ensure!(b.is_empty(),"Unexpected grid location data");
    result.context("Grid payload location missing")
}

pub(super) fn grid_ids(meta:&[([u8;4], &[u8])], item:u32, count:u32) -> Result<Vec<u32>> {
    let mut b=exactly(meta,b"iref")?;
    let n=match number(&mut b,4)? {0=>2,0x01000000=>4,_=>bail!("Invalid grid reference version")};
    let mut ids=None;
    for (kind,mut payload) in children(b)? {
        if &kind!=b"dimg" {continue;}
        if number(&mut payload,n)?!=item {continue;}
        ensure!(ids.is_none() && number(&mut payload,2)?==count,"Grid reference count mismatch");
        let refs=(0..count).map(|_|number(&mut payload,n)).collect::<Result<Vec<_>>>()?;
        ensure!(payload.is_empty(),"Unexpected grid reference data");
        ids=Some(refs);
    }
    ids.context("Grid references missing")
}

fn is_thumbnail(meta:&[([u8;4], &[u8])], id:u32, primary:u32) -> Result<bool> {
    if !meta.iter().any(|(k,_)|k==b"iref") {return Ok(false);}
    let mut b=exactly(meta,b"iref")?;
    let n=match number(&mut b,4)? {0=>2,0x01000000=>4,_=>bail!("Invalid thumbnail reference version")};
    let mut found=false;
    for (kind,mut p) in children(b)? {
        if &kind!=b"thmb" || number(&mut p,n)?!=id {continue;}
        ensure!(!found && number(&mut p,2)?==1 && number(&mut p,n)?==primary && p.is_empty(),
            "Ambiguous still-photo thumbnail");
        found=true;
    }
    Ok(found)
}

fn auxiliary_alpha(meta:&[([u8;4], &[u8])], item:u32, primary:u32) -> Result<bool> {
    let mut b=exactly(meta,b"iref")?;
    let n=match number(&mut b,4)? {0=>2,0x01000000=>4,_=>bail!("Invalid alpha reference version")};
    let mut found=false;
    let mut premultiplied=false;
    for (kind,mut p) in children(b)? {
        if &kind==b"prem" {
            if number(&mut p,n)?==primary {
                ensure!(!premultiplied && number(&mut p,2)?==1 && number(&mut p,n)?==item && p.is_empty(),
                    "Invalid HDR alpha premultiplication reference");
                premultiplied=true;
            }
            continue;
        }
        if &kind!=b"auxl" || number(&mut p,n)?!=item {continue;}
        ensure!(!found && number(&mut p,2)?==1 && number(&mut p,n)?==primary && p.is_empty(),
            "Ambiguous still-photo alpha reference");
        found=true;
    }
    ensure!(found,"HDR alpha channel has no master image reference");
    Ok(premultiplied)
}

fn raster(props:&[([u8;4], &[u8])]) -> Result<(u32,u32)> {
    let mut b=exactly(props,b"ispe")?.strip_prefix(&[0,0,0,0]).context("Invalid raster description")?;
    let w=number(&mut b,4)?;
    let h=number(&mut b,4)?;
    ensure!(b.is_empty() && (1..=8192).contains(&w) && (1..=8192).contains(&h)
        && u64::from(w)*u64::from(h)<=MAX_PIXELS,"HDR still exceeds the pixel budget");
    Ok((w,h))
}

fn depth_of(props:&[([u8;4], &[u8])]) -> Result<u8> {
    let p=exactly(props,b"pixi")?.strip_prefix(&[0,0,0,0]).context("Invalid sample-depth description")?;
    match p {
        [3,10,10,10]=>Ok(10),
        [3,12,12,12]=>Ok(12),
        _=>bail!("HDR route requires 10- or 12-bit three-channel source samples"),
    }
}

fn alpha_depth_of(props:&[([u8;4], &[u8])])->Result<u8> {
    let p=exactly(props,b"pixi")?.strip_prefix(&[0;4]).context("Invalid alpha sample depth")?;
    let [1,depth @ (8|10|12)]=p else {bail!("Unsupported alpha sample depth");};
    Ok(*depth)
}

type ItemProps<'a> = Vec<([u8;4], &'a [u8])>;

struct GridParser<'a,'work,F>{
    meta:&'a [([u8;4], &'a [u8])],
    props_for:F,
    file:&'work mut File,
    file_size:u64,
    grids:&'work [u32],
    coded:&'work [u32],
    header:Header,
    expected_color:&'a [u8],
    inherited_color:bool,
    alpha_type:Option<&'a [u8]>,
    stack:Vec<u32>,
    visited:std::collections::HashSet<u32>,
    leaf_count:usize,
    leaf_pixels:u64,
    assembly_pixels:u64,
}

impl<'a,'work,F:Fn(u32)->Result<ItemProps<'a>>> GridParser<'a,'work,F>{
    fn parse(&mut self, id:u32, width:u32, height:u32)->Result<Grid>{
        ensure!(self.stack.len()<4 && !self.stack.contains(&id),"Cyclic or deeply nested HDR grid");
        self.stack.push(id);
        self.visited.insert(id);
        let [rows,cols,out_w,out_h]=grid_extent(self.meta,id,self.file,self.file_size)?;
        ensure!((out_w,out_h)==(width,height) && rows*cols<=64,"Unsupported grid dimensions");
        let ids=grid_ids(self.meta,id,rows*cols)?;
        let mut tiles=Vec::with_capacity(ids.len());
        for child in ids {
            let is_derived=self.grids.contains(&child) || self.stack.contains(&child);
            ensure!(is_derived || self.coded.contains(&child),"Unexpected grid tile set");
            let p=(self.props_for)(child)?;
            let (w,h)=raster(&p)?;
            ensure!(!p.iter().any(|(k,v)|matches!(k,b"clap"|b"irot"|b"imir") ||
                k==b"auxC" && !v.strip_prefix(&[0;4]).is_some_and(|a|self.alpha_type==Some(a))),
                "Transformed or incompatible auxiliary child tile");
            if p.iter().any(|(k,_)|k==b"pixi") {
                let depth=if self.alpha_type.is_some(){alpha_depth_of(&p)?}else{depth_of(&p)?};
                ensure!(depth==self.header.depth,"Inconsistent grid depth");
            }
            if self.alpha_type.is_none() && ((self.inherited_color && !is_derived) || p.iter().any(|(k,_)|k==b"colr")) {
                ensure!(exactly(&p,b"colr")?==self.expected_color,"Inconsistent grid color");
            }
            let tile=if is_derived {
                GridTile::Derived(self.parse(child,w,h)?)
            } else {
                self.visited.insert(child);
                self.leaf_count+=1;
                self.leaf_pixels+=u64::from(w)*u64::from(h);
                ensure!(self.leaf_count<=64 && self.leaf_pixels<=MAX_PIXELS,"HDR grid expansion exceeds the tile budget");
                GridTile::Coded{id:child,width:w,height:h}
            };
            tiles.push(tile);
        }
        let (w,h)=tiles.first().context("Grid has no tiles")?.size();
        ensure!(tiles.iter().all(|t|t.size()==(w,h)),"Unequal tile dimensions");
        let expanded=u64::from(w)*u64::from(h)*u64::from(rows*cols);
        self.assembly_pixels+=expanded;
        ensure!(w*(cols-1)<width && width<=w*cols && h*(rows-1)<height && height<=h*rows
            && expanded<=MAX_PIXELS && self.assembly_pixels<=2*MAX_PIXELS,
            "Grid tile geometry exceeds the budget");
        self.stack.pop();
        Ok(Grid{width,height,cols,tiles})
    }
}

fn primary_info(meta:&[u8], avif:bool, f:&mut File, file_size:u64) -> Result<Plan> {
    let children1=children(meta.strip_prefix(&[0,0,0,0]).context("Unsupported ISO meta version")?)?;
    let pitm=exactly(&children1,b"pitm")?;
    let n=match pitm.first() { Some(0)=>2,Some(1)=>4,_=>bail!("Unsupported primary item version") };
    let primary=number(&mut pitm.get(4..).context("Truncated primary item")?,n)?;
    let mut iinf=exactly(&children1,b"iinf")?;
    let width=match number(&mut iinf,4)?>>24 {0=>2,1=>4,_=>bail!("Unsupported item-info version")};
    let count=number(&mut iinf,width)?;
    let descriptions=children(iinf)?;
    ensure!(count as usize==descriptions.len(),"Invalid ISO image item count");
    let mut codec=None;
    let direct=if avif {b"av01"} else {b"hvc1"};
    let mut coded=Vec::new();
    let mut nested=Vec::new();
    let mut all_ids=std::collections::HashSet::new();
    for (kind, mut prop) in descriptions {
        ensure!(&kind==b"infe","Unknown ISO image item description");
        let width=match number(&mut prop,4)?>>24 {2=>2,3=>4,_=>bail!("Unsupported image item description version")};
        let id=number(&mut prop,width)?;
        ensure!(id!=0 && all_ids.insert(id),"Duplicate or invalid still item ID");
        let protected=number(&mut prop,2)?;
        let typ=prop.get(..4).context("Image item type is missing")?;
        if id==primary {
            ensure!(codec.is_none() && protected==0 && (typ==direct || typ==b"grid"),
                "HDR route requires a direct or gridded AV1/HEVC still");
            codec=Some(typ==b"grid");
        } else if typ==direct {
            ensure!(protected==0 && coded.len()<72,"Unexpected tile item");
            coded.push(id);
        } else if typ==b"grid" {
            ensure!(protected==0 && nested.len()<16,"Unexpected derived grid item");
            nested.push(id);
        } else {
            ensure!(matches!(typ,b"Exif"|b"mime"|b"uri "), "Unsupported auxiliary or derived ISO image");
        }
    }
    let is_grid=codec.context("Primary still-photo item is missing")?;
    let iprp=children(exactly(&children1,b"iprp")?)?;
    let names=children(exactly(&iprp,b"ipco")?)?;
    let associations=exactly(&iprp,b"ipma")?;
    let props_for=|id|->Result<Vec<([u8;4], &[u8])>> {
        lengths(associations,id)?.into_iter().map(|i|names.get(i-1).copied().context("Invalid property index")).collect()
    };
    let props=props_for(primary)?;
    let (width,height)=raster(&props)?;
    let depth=depth_of(&props)?;
    let geometry=Geometry::parse(&props,width,height)?;
    let mut alpha_id=None;
    let mut primary_prem=false;
    if children1.iter().any(|(k,_)|k==b"iref") {
        let mut refs=exactly(&children1,b"iref")?;
        let n=match number(&mut refs,4)? {0=>2,0x01000000=>4,_=>bail!("Invalid alpha references")};
        for (kind,mut r) in children(refs)? {
            if &kind==b"prem" {
                primary_prem|=number(&mut r,n)?==primary;
            } else if &kind==b"auxl" {
                let id=number(&mut r,n)?;
                let count=number(&mut r,2)?;
                let targets=(0..count).map(|_|number(&mut r,n)).collect::<Result<Vec<_>>>()?;
                ensure!(r.is_empty(),"Unexpected auxiliary reference data");
                if !targets.contains(&primary){continue;}
                ensure!(count==1 && alpha_id.replace(id).is_none(),"Conflicting HDR auxiliary references");
            }
        }
    }
    ensure!(!primary_prem || alpha_id.is_some(),"HDR image has no referenced alpha channel");
    let mut alpha_members=std::collections::HashSet::new();
    let alpha=if let Some(id)=alpha_id {
        let p=props_for(id)?;
        let aux=exactly(&p,b"auxC")?.strip_prefix(&[0;4]).context("Invalid auxiliary channel property")?;
        ensure!(aux==b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0" || !avif && aux==b"urn:mpeg:hevc:2015:auxid:1\0",
            "This HDR still has a non-alpha auxiliary image");
        let premultiplied=auxiliary_alpha(&children1,id,primary)?;
        let (w,h)=raster(&p)?;
        ensure!((w,h)==(width,height),"Alpha dimensions do not match the color image");
        let geometry_props=p.iter().copied().filter(|(k,_)|k!=b"auxC").collect::<Vec<_>>();
        let alpha_geometry=Geometry::parse(&geometry_props,w,h)?;
        ensure!(alpha_geometry==Geometry::default() || alpha_geometry==geometry,"Alpha and color use different transforms");
        let alpha_depth=alpha_depth_of(&p)?;
        ensure!(!avif || alpha_depth==depth,"AVIF alpha depth does not match the color image");
        let grid=if nested.contains(&id) {
            let mut parser=GridParser{
                meta:&children1,props_for,file:f,file_size,grids:&nested,coded:&coded,
                header:Header{width,height,depth:alpha_depth,primaries:1,transfer:16,matrix:1,full:true,geometry:Geometry::default()},
                expected_color:b"",inherited_color:false,alpha_type:Some(aux),stack:Vec::new(),
                visited:std::collections::HashSet::new(),leaf_count:0,leaf_pixels:0,assembly_pixels:0,
            };
            let layout=parser.parse(id,w,h)?;
            alpha_members=parser.visited;
            Some(layout)
        } else {
            ensure!(coded.contains(&id),"Alpha item is not directly coded");
            alpha_members.insert(id);
            None
        };
        Some(Alpha{id,depth:alpha_depth,premultiplied,grid})
    }else{None};
    let mut thumbnails=false;
    let mut tiles=Vec::new();
    for id in coded {
        if alpha_members.contains(&id){continue;}
        let p=props_for(id)?;
        ensure!(!p.iter().any(|(k,_)|k==b"auxC"),"Unreferenced HDR auxiliary tile");
        if is_thumbnail(&children1,id,primary)?{thumbnails=true;}else{tiles.push(id);}
    }
    nested.retain(|id|!alpha_members.contains(id));
    ensure!(is_grid || (tiles.is_empty() && nested.is_empty()),"Unexpected extra still-photo items");
    let first_tile_props=if is_grid && !props.iter().any(|(k,_)|k==b"colr") {
        Some(props_for(*tiles.first().context("Grid has no color signaling or coded tiles")?)?)
    } else {None};
    let inherited_color=first_tile_props.is_some();
    let color_full=exactly(first_tile_props.as_deref().unwrap_or(&props),b"colr")?;
    let color=color_full.strip_prefix(b"nclx").context("HDR image needs explicit nclx color signaling")?;
    let &[0,primaries,0,transfer,0,matrix,range]=color else { bail!("Invalid HDR nclx color signaling") };
    ensure!(matches!(primaries,1|9|12) && matches!(transfer,16|18)
        && matches!(matrix,0|1|5|6|9) && matches!(range,0|128) && (matrix!=0 || range==128),"Unsupported HDR color encoding");
    let header=Header{width,height,primaries,transfer,matrix,full:range==128,depth,geometry};
    if !is_grid {return Ok(Plan{header,grid:None,primary,thumbnails,alpha});}
    let mut parser=GridParser{
        meta:&children1, props_for, file:f, file_size, grids:&nested, coded:&tiles, header,
        expected_color:color_full, inherited_color,alpha_type:None,stack:Vec::new(),visited:std::collections::HashSet::new(),
        leaf_count:0,leaf_pixels:0,assembly_pixels:0,
    };
    let grid=parser.parse(primary,width,height)?;
    ensure!(tiles.iter().chain(&nested).all(|item|parser.visited.contains(item)),"Unreferenced HDR grid item");
    Ok(Plan{header,grid:Some(grid),primary,thumbnails,alpha})
}

fn probe(path:&Path) -> Result<Plan> { Ok(probe_open(path)?.0) }

type Ranges = Vec<std::ops::Range<u64>>;
fn probe_open(path:&Path) -> Result<(Plan, bool, File, Vec<u8>, Ranges)> {
    ensure!(local(path),"HDR still-image decoding requires a local file");
    let mut f=File::open(path)?;
    let size=f.metadata()?.len();
    ensure!((8..=MAX_INPUT).contains(&size),"HDR still exceeds the input budget");
    let mut brand=None;
    let mut meta=None;
    let mut offset=0;
    let mut data=Vec::new();
    for _ in 0..1024 {
        if offset==size { break; }
        let mut h=[0;8];
        f.read_exact(&mut h)?;
        let (n,head)=match u32::from_be_bytes(h[..4].try_into()?) {
            0=>(size-offset,8),1=>{let mut len=[0;8];f.read_exact(&mut len)?;(u64::from_be_bytes(len),16)},
            n=>(u64::from(n),8),
        };
        ensure!((head..=size-offset).contains(&n),"Invalid top-level still photo box");
        let bytes=n-head;
        match &h[4..] {
            b"ftyp" => {
                ensure!(offset==0 && brand.is_none() && (8..=MAX_FORMAT).contains(&bytes)
                    && bytes%4==0,"Invalid still-photo ftyp");
                let mut p=vec![0;bytes as usize];
                f.read_exact(&mut p)?;
                let brands=p[..4].chunks_exact(4).chain(p[8..].chunks_exact(4)).collect::<Vec<_>>();
                ensure!(!brands.iter().any(|x|matches!(*x,b"avis"|b"msf1"|b"hevc"|b"hevx")),"HDR sequence is unsupported");
                if brands.contains(&b"avif".as_slice()) { brand=Some(true); }
                else if brands.iter().any(|x|matches!(*x,b"heic"|b"heix"|b"mif1")) { brand=Some(false); }
                else { bail!("Not an AVIF or HEIF still photo"); }
            }
            b"meta" => {
                ensure!(meta.is_none() && (8..=MAX_META).contains(&bytes),"Invalid still-photo metadata size");
                let mut p=vec![0;bytes as usize];
                f.read_exact(&mut p)?;
                meta=Some(p);
            }
            b"mdat" => data.push(offset+head..offset+n),
            b"moov" => bail!("HDR route does not decode mixed still/track containers"),
            _ => {}
        }
        offset+=n;
        f.seek(SeekFrom::Start(offset))?;
    }
    ensure!(offset==size,"Too many still-photo boxes");
    let meta=meta.context("Still-photo metadata not found")?;
    let avif=brand.context("Missing still-photo brand")?;
    let plan=primary_info(&meta,avif,&mut f,size)?;
    Ok((plan,avif,f,meta,data))
}

fn checked_sample_format(stderr:&str, label:&str, h:Header) -> bool {
    let Some(row)=stderr.lines().find(|l|l.contains(label) && l.contains("fmt:") && l.contains("iskey:")) else {
        return false;
    };
    let field=|p:&str|row.split_whitespace().find_map(|w|w.strip_prefix(p));
    let fmt=match field("fmt:"){ Some(s)=>s,None=>return false };
    let valid_format=if h.matrix==0 {
        fmt==format!("gbrp{}le",h.depth)
    } else {
        ["yuv420p","yuv422p","yuv444p"].into_iter().any(|p|fmt==format!("{p}{}le",h.depth))
    };
    valid_format && field("s:").is_some_and(|s|s==format!("{}x{}",h.width,h.height))
}

fn append_grid_graph(grid:&Grid, graph:&mut String, headers:&mut Vec<Header>, h:Header, groups:&mut usize,gray:bool)->Result<String>{
    use std::fmt::Write;
    let mut inputs=String::new();
    let mut positions=Vec::with_capacity(grid.tiles.len());
    for (i,tile) in grid.tiles.iter().enumerate() {
        let (width,height)=tile.size();
        let x=(i as u32%grid.cols)*width;
        let y=(i as u32/grid.cols)*height;
        positions.push(format!("{x}_{y}"));
        let label=match tile {
            GridTile::Coded{id,..}=>{
                let index=headers.len();
                let header=Header{width,height,geometry:Geometry::default(),..h};
                headers.push(header);
                let z=if gray {"setsar=1".into()}else{conversion(header)};
                write!(graph,"[0:i:{id}]showinfo@src{index}=checksum=0,{z}[t{index}];")?;
                format!("t{index}")
            }
            GridTile::Derived(child)=>append_grid_graph(child,graph,headers,h,groups,gray)?,
        };
        write!(inputs,"[{label}]")?;
    }
    let label=format!("g{groups}");
    *groups+=1;
    if positions.len()>1 {
        write!(graph,"{inputs}xstack=inputs={}:layout={}:shortest=1,",positions.len(),positions.join("|"))?;
    } else {write!(graph,"{inputs}")?;}
    write!(graph,"crop={}:{}:0:0[{label}];",grid.width,grid.height)?;
    Ok(label)
}

#[path = "hdr_avif_native.rs"]
mod native;

/// A bounded container/header check, not a promise that every item decodes.
pub fn native_hint(path:&Path) -> bool {
    native::hint(path) || (super::heif_native::supports(path) &&
        (hint(path) || super::bmff_gain::hint(path)))
}

pub fn read(path:&Path, ffmpeg:Option<&Path>) -> Result<(Rgba16Image,u8,u8)> {
    let (plan,is_avif,mut source,meta,ranges)=probe_open(path)?;
    let mut native_error=None;
    if ffmpeg.is_none() && is_avif {
        match native::read(&mut source,&meta,&ranges,&plan) {
            Ok(image)=>return Ok((image,plan.header.primaries,plan.header.transfer)),
            Err(error)=>native_error=Some(error),
        }
    }
    if ffmpeg.is_none() && !is_avif && super::heif_native::supports(path) {
        let h=plan.header;
        match super::heif_native::read(path,0).and_then(|image| {
            ensure!(image.depth==h.depth && image.tags.is_none_or(|tags|tags==(h.primaries,h.transfer))
                && image.alpha==plan.alpha.is_some(), "Decoded HEIF does not match its HDR metadata");
            ensure!(image.pixels.dimensions()==h.geometry.output_size(h.width,h.height),
                "Decoded HEIF geometry disagrees with the container");
            Ok((image.pixels,h.primaries,h.transfer))
        }) {
            Ok(value)=>return Ok(value),
            Err(error)=>native_error=Some(error),
        }
    }
    let Plan{header:h,grid,primary,thumbnails,alpha}=plan;
    let exe=ffmpeg.map(Path::to_path_buf).or_else(ffmpeg_path)
        .ok_or_else(|| {
            let message="This HDR AVIF/HEIF layout needs the optional installed FFmpeg";
            native_error.map_or_else(|| anyhow::anyhow!(message),|e| e.context(message))
        })?;
    ensure!(local(&exe) && exe.is_file(),"HDR codec path must be an installed local FFmpeg executable");
    let mut image=if let Some(grid)=grid {
        let mut graph=String::new();
        let mut headers=Vec::new();
        let label=append_grid_graph(&grid,&mut graph,&mut headers,h,&mut 0,false)?;
        use std::fmt::Write;
        write!(graph,"[{label}]showinfo@combined=checksum=0[z]")?;
        let expected=u64::from(h.width)*u64::from(h.height)*6;
        let (pixels,log)=run_ffmpeg_graph(&exe,path,&graph,expected)?;
        for (i,tile) in headers.into_iter().enumerate() {
            ensure!(checked_sample_format(&log,&format!("showinfo@src{i} @"),tile),
                "FFmpeg did not provide the declared high-bit-depth source tile");
        }
        ensure!(log.lines().any(|l|l.contains("showinfo@combined @") && l.contains("fmt:gbrp16le")
                && l.split_whitespace().any(|x|x==format!("s:{}x{}",h.width,h.height))),
            "FFmpeg did not assemble the declared RGB16 grid");
        gbr_to_rgba(&pixels,h.width,h.height)?
    } else {
        let spec=if thumbnails || alpha.is_some() {format!("0:i:{primary}")} else {"0:v:0".to_owned()};
        read_item(path,&exe,h,&spec)?
    };

    if let Some(alpha)=alpha {
        read_alpha(&exe,path,&alpha,h,&mut image)?;
        if alpha.premultiplied {
            for pixel in image.pixels_mut() {
                super::prem_alpha::straighten(&mut pixel.0,h.depth)?;
            }
        }
    }
    Ok((h.geometry.apply(image),h.primaries,h.transfer))
}

fn read_alpha(exe:&Path,path:&Path,alpha:&Alpha,h:Header,image:&mut Rgba16Image)->Result<()> {
    let (sample_bytes,format)=match alpha.depth {
        8=>(1,"gray"), 10=>(2,"gray10le"), 12=>(2,"gray12le"), _=>unreachable!()
    };
    let expected=u64::from(h.width)*u64::from(h.height)*sample_bytes;
    let fmt=format!("fmt:{format}");
    let verify=|log:&str,label:&str,w:u32,h:u32| {
        let dims=format!("s:{w}x{h}");
        log.lines().any(|l|l.contains(label) && l.contains("iskey:")
            && l.split_whitespace().any(|x|x==dims) && l.split_whitespace().any(|x|x==fmt))
            && log.lines().any(|l|l.contains(label) && l.split_whitespace().any(|x|x=="color_range:pc"))
    };
    let raw=if let Some(grid)=&alpha.grid {
        let mut graph=String::new();
        let mut headers=Vec::new();
        let label=append_grid_graph(grid,&mut graph,&mut headers,Header{depth:alpha.depth,..h},&mut 0,true)?;
        graph.push_str(&format!("[{label}]showinfo@combined=checksum=0[z]"));
        let (raw,log)=run_ffmpeg_until(exe,path,"[z]",&graph,expected,true,true,format)?;
        for (i,tile) in headers.into_iter().enumerate(){
            ensure!(verify(&log,&format!("showinfo@src{i} @"),tile.width,tile.height),
                "FFmpeg did not provide the declared full-range alpha tile");
        }
        ensure!(verify(&log,"showinfo@combined @",h.width,h.height),"Assembled opacity grid has wrong geometry or format");
        raw
    }else{
        let spec=format!("0:i:{}",alpha.id);
        let (raw,log)=run_ffmpeg_until(exe,path,&spec,"showinfo=checksum=0",expected,true,false,format)?;
        ensure!(verify(&log,"Parsed_showinfo_0",h.width,h.height),
            "FFmpeg did not return a full-range alpha plane of the declared size and sample depth");
        raw
    };
    let maximum=(1u32<<alpha.depth)-1;
    for (pixel,value) in image.pixels_mut().zip(raw.chunks_exact(sample_bytes as usize)) {
        let value=if sample_bytes==1 {u32::from(value[0])}
            else {u32::from(u16::from_le_bytes([value[0],value[1]]))};
        ensure!(value<=maximum,"Alpha sample exceeds the declared depth");
        pixel[3]=((value*u32::from(u16::MAX)+maximum/2)/maximum) as u16;
    }
    Ok(())
}

fn conversion(h:Header) -> String {
    let matrix=match h.matrix {0=>"gbr",1=>"709",5=>"470bg",6=>"170m",9=>"2020_ncl",_=>unreachable!()};
    let range=if h.full{"full"}else{"limited"};
    let transfer=if h.transfer==16{"smpte2084"}else{"arib-std-b67"};
    let primaries=match h.primaries{1=>"709",9=>"2020",12=>"smpte432",_=>unreachable!()};
    format!("zscale=matrixin={matrix}:matrix=gbr:rangein={range}:range=full:transferin={transfer}:transfer={transfer}:primariesin={primaries}:primaries={primaries},format=gbrp16le")
}

fn read_item(path:&Path,exe:&Path,h:Header,spec:&str)->Result<Rgba16Image> {
    let filter=format!("showinfo=checksum=0,{}",conversion(h));
    let expected=u64::from(h.width)*u64::from(h.height)*6;
    let (pixels,log)=run_ffmpeg_until(exe,path,spec,&filter,expected,h.geometry.crop.is_some(),false,"gbrp16le")?;
    ensure!(checked_sample_format(&log,"Parsed_showinfo_0",h),"FFmpeg did not provide the declared high-bit-depth source pixels");
    gbr_to_rgba(&pixels,h.width,h.height)
}

pub(super) fn run_ffmpeg(exe:&Path,path:&Path,spec:&str,filter:&str,expected:u64)->Result<(Vec<u8>,String)> {
    run_ffmpeg_until(exe,path,spec,filter,expected,false,false,"gbrp16le")
}

pub(super) fn run_ffmpeg_graph(exe:&Path,path:&Path,graph:&str,expected:u64)->Result<(Vec<u8>,String)> {
    run_ffmpeg_until(exe,path,"[z]",graph,expected,true,true,"gbrp16le")
}

fn run_ffmpeg_until(exe:&Path,path:&Path,spec:&str,filter:&str,expected:u64,ignore_aperture:bool,complex:bool,pixel_format:&str)->Result<(Vec<u8>,String)> {
    let deadline=Instant::now()+TIMEOUT;
    ensure!(expected<=MAX_PIXELS*6,"HDR decode budget exceeded");
    ensure!(local(exe) && exe.is_file() && local(path),"HDR codec and image must be local");
    let mut ff=Command::new(exe).creation_flags(0x0800_0000)
        .args(["-hide_banner","-loglevel","info","-nostats","-nostdin","-protocol_whitelist","file,pipe",
            "-max_alloc","268435456","-f","mov","-enable_drefs","0","-use_absolute_path","0",
            "-threads",if complex {"1"} else {"2"},"-noautorotate"])
        // Honor the coded raster window (e.g. H.265 conformance crop), but not container edits.
        .args(if ignore_aperture {&["-apply_cropping","codec"][..]} else {&[][..]})
        .arg("-i").arg(path)
        .args(if complex {["-filter_complex_threads","2","-filter_complex",filter]}
              else {["-filter_threads","2","-vf",filter]})
        .args(["-map",spec,"-frames:v","1",
            "-pix_fmt",pixel_format,"-threads","1","-f","rawvideo","pipe:1"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout=ff.stdout.take().context("Missing HDR raster pipe")?;
    let mut stderr=ff.stderr.take().context("Missing HDR codec status pipe")?;
    let image=thread::spawn(move || {
        let mut raster=Vec::new();
        stdout.take(expected+1).read_to_end(&mut raster).map(|_|raster)
    });
    let status_reader=thread::spawn(move || {
        let mut log=vec![];
        let mut tmp=[0;4096];
        loop {
            let n=stderr.read(&mut tmp)?;
            if n==0 { return Ok::<_,std::io::Error>(log); }
            let keep=(192*1024usize-log.len()).min(n);
            log.extend_from_slice(&tmp[..keep]);
        }
    });
    let status=loop {
        match ff.try_wait() {
            Ok(Some(s))=>break Some(s),
            Ok(None) if Instant::now()<deadline=>thread::sleep(Duration::from_millis(12)),
            _=>{let _=ff.kill();let _=ff.wait();break None;}
        }
    };
    let pixels=image.join().map_err(|_|anyhow::anyhow!("HDR codec raster thread ended"))??;
    let log=status_reader.join().map_err(|_|anyhow::anyhow!("HDR codec status thread ended"))??;
    ensure!(status.is_some_and(|s|s.success()) && pixels.len() as u64==expected,
        "FFmpeg could not decode the full HDR still");
    Ok((pixels,String::from_utf8_lossy(&log).into_owned()))
}

pub(super) fn gbr_to_rgba(pixels:&[u8],width:u32,height:u32)->Result<Rgba16Image> {
    let pixels_count=u64::from(width)*u64::from(height);
    ensure!(pixels_count<=MAX_PIXELS && pixels.len() as u64==pixels_count*6,"Invalid planar HDR RGB raster");
    let plane=pixels.len()/3;
    let sample=|i:usize|u16::from_le_bytes([pixels[i],pixels[i+1]]);
    let mut rgba=Vec::with_capacity((plane/2)*4);
    // Output is planar GBR, not RGB; keep PQ and HLG codes, not display pixels.
    for i in (0..plane).step_by(2) {
        rgba.extend_from_slice(&[sample(i+2*plane),sample(i),sample(i+plane),u16::MAX]);
    }
    ImageBuffer::from_raw(width,height,rgba).context("Invalid HDR still raster")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aperture_rotation_and_mirroring_preserve_exact_hdr_codes() {
        let crop = [3u32, 1, 2, 1, 1, 2, 0, 1]
            .into_iter().flat_map(u32::to_be_bytes).collect::<Vec<_>>();
        let geometry = Geometry::parse(&[(*b"clap", &crop), (*b"irot", &[1]), (*b"imir", &[1])], 4, 2).unwrap();
        let source = ImageBuffer::from_fn(4, 2, |x, y| Rgba([1000 + (y * 4 + x) as u16, 17, 11, u16::MAX]));
        let result = geometry.apply(source);
        assert_eq!(result.dimensions(), (2, 3));
        assert_eq!(result.pixels().map(|pixel| pixel[0]).collect::<Vec<_>>(), [1007, 1003, 1006, 1002, 1005, 1001]);
    }

    #[test]
    fn invalid_transforms_do_not_offer_hdr_export() {
        assert!(Geometry::parse(&[(*b"imir", &[0]), (*b"irot", &[1])], 4, 2).is_err());
        assert!(Geometry::parse(&[(*b"irot", &[4])], 4, 2).is_err());
        let fractional = [3u32, 1, 2, 1, 1, 3, 0, 1]
            .into_iter().flat_map(u32::to_be_bytes).collect::<Vec<_>>();
        assert!(Geometry::parse(&[(*b"clap", &fractional)], 4, 2).is_err());
    }

    #[test]
    fn grid_reference_order_and_large_item_ids_are_preserved() {
        let mut dimg = Vec::new();
        dimg.extend_from_slice(&22u32.to_be_bytes());
        dimg.extend_from_slice(&2u16.to_be_bytes());
        for id in [0x12003u32, 0x12001] { dimg.extend_from_slice(&id.to_be_bytes()); }
        let mut iref = vec![1, 0, 0, 0];
        iref.extend_from_slice(&(8 + dimg.len() as u32).to_be_bytes());
        iref.extend_from_slice(b"dimg");
        iref.extend_from_slice(&dimg);
        assert_eq!(grid_ids(&[(*b"iref", &iref)], 22, 2).unwrap(), [0x12003, 0x12001]);
        assert!(grid_ids(&[(*b"iref", &iref)], 22, 3).is_err());
    }
}

