// C ABI v1 for native lyrics rendering calculations. All values are POD,
// and opaque state is allocated/freed by the DLL that owns its allocator.
#[repr(C)]
#[derive(Clone,Copy,Default)]
pub struct Args {pub op:u32,pub flags:u32,pub handle:usize,pub i:[i64;6],pub f:[f64;6]}
#[repr(C)]
#[derive(Clone,Copy,Default)]
pub struct Out {pub handle:usize,pub i:[i64;2],pub f:[f64;6]}
