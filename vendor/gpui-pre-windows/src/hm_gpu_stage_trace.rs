// Opt-in local probe only: no extra flush, no readback, no blocking query.
use std::{ffi::c_void, io::{BufWriter, Write}, fs::File};
use windows::{core::Interface, Win32::Graphics::Direct3D11::*};

pub(super) struct Trace {
    start: ID3D11Query,
    stop: ID3D11Query,
    clock: ID3D11Query,
    log: BufWriter<File>,
    count: u64,
    pending: Option<u64>,
    width: u32,
    height: u32,
}
impl Trace {
    pub(super) fn open(dev: &ID3D11Device, stage: &str) -> Option<Self> {
        let mut path = std::env::var_os("HYPERMEDIA_GPU_STAGE_TRACE")?;
        if path.is_empty() { return None; }
        path.push(format!(".{stage}.csv"));
        let create = |query| {
            let mut result = None;
            // SAFETY: stack descriptor and initialized output slot outlive this call.
            unsafe { dev.CreateQuery(&D3D11_QUERY_DESC { Query: query, MiscFlags: 0 }, Some(&mut result)) }.ok()?;
            result
        };
        let (start,stop,clock)=(create(D3D11_QUERY_TIMESTAMP)?, create(D3D11_QUERY_TIMESTAMP)?, create(D3D11_QUERY_TIMESTAMP_DISJOINT)?);
        let mut log=BufWriter::new(std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?);
        writeln!(log,"frame,width,height,elapsed_us").ok()?;
        Some(Self{start,stop,clock,log,count:0,pending:None,width:0,height:0})
    }
    fn read<T: Default>(ctx: &ID3D11DeviceContext, query: &ID3D11Query) -> (i32,T) {
        let mut out=T::default();
        // SAFETY: caller pairs each query with its correctly sized D3D11 output type.
        // Raw HRESULT is required: S_FALSE means no usable data even though not an error.
        let code=unsafe {(Interface::vtable(ctx).GetData)(Interface::as_raw(ctx),Interface::as_raw(query),
            (&mut out as *mut T).cast::<c_void>(),std::mem::size_of::<T>() as u32,D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)}.0;
        (code,out)
    }
    pub(super) fn begin(&mut self,ctx: &ID3D11DeviceContext,width:u32,height:u32) -> bool {
        self.count+=1;
        if let Some(frame)=self.pending {
            let (status,clock)=Self::read::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(ctx,&self.clock);
            if status==1{return false}
            if status==0 && !clock.Disjoint.as_bool() && clock.Frequency!=0 {
                let (a,start)=Self::read::<u64>(ctx,&self.start);
                let (b,stop)=Self::read::<u64>(ctx,&self.stop);
                if a==1 || b==1{return false}
                if a==0 && b==0 && let Some(delta)=stop.checked_sub(start) {
                    let _=writeln!(self.log,"{frame},{},{},{:.3}",self.width,self.height,delta as f64*1e6/clock.Frequency as f64);
                    let _=self.log.flush();
                }
            }
            self.pending=None;
        }
        if self.count%20!=0 || self.count>600{return false}
        self.width=width;
        self.height=height;
        // SAFETY: all queries are held on the same live immediate context, not in use by another batch.
        unsafe {ctx.Begin(&self.clock);ctx.End(&self.start);}
        true
    }
    pub(super) fn end(&mut self,ctx:&ID3D11DeviceContext){
        // SAFETY: only after begin accepted on the same context.
        unsafe {ctx.End(&self.stop);ctx.End(&self.clock);}
        self.pending=Some(self.count);
    }
}
