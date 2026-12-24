cbuffer Params : register(b0) {
  uint4 shape;  // visible width, height, output width, height
  uint4 crop;   // crop origin xy and sample bit shift z
  float4 ratios; // x ratio, y ratio, 1/1023
  float4 levels; // yoff, yscale, coff, cscale
  float4 co;     // bu, gu, gv, rv
};
Texture2D<uint> Luma : register(t0);
Texture2D<uint2> Chroma : register(t1);
RWTexture2D<uint> Result : register(u0);
float L(uint2 p) {
   return float(Luma.Load(int3(int2(p+crop.xy),0)) >> crop.z) * ratios.z;
}
uint byte_value(float x) {
   precise float q=x*255.0+0.5;
   return (uint)clamp(q,0.0,255.0);
}
void convert_exact(uint3 tid) {
   if (tid.x>=shape.z || tid.y>=shape.w) return;
   precise float sx=(float(tid.x)+0.5)*ratios.x;
   precise float sy=(float(tid.y)+0.5)*ratios.y;
   precise float fx=clamp(sx-0.5,0.0,float(shape.x-1));
   precise float fy=clamp(sy-0.5,0.0,float(shape.y-1));
   uint2 p=uint2(fx,fy);
   uint2 p1=min(p+1,shape.xy-1);
   precise float tx=fx-float(p.x);
   precise float ty=fy-float(p.y);
   precise float a=L(p), b=L(uint2(p1.x,p.y)), c=L(uint2(p.x,p1.y)), d=L(p1);
   precise float top=a+(b-a)*tx;
   precise float bot=c+(d-c)*tx;
   precise float lum=(top+(bot-top)*ty-levels.x)*levels.y;
   uint2 uvpos=(min(uint2(sx,sy),shape.xy-1)>>1)+(crop.xy>>1);
   uint2 sample=Chroma.Load(int3(int2(uvpos),0))>>crop.z;
   precise float cb=(float(sample.x)*ratios.z-levels.z)*levels.w;
   precise float cr=(float(sample.y)*ratios.z-levels.z)*levels.w;
   precise float blue=lum+co.x*cb;
   precise float green=(lum+co.y*cb)+co.z*cr;
   precise float red=lum+co.w*cr;
   Result[tid.xy]=byte_value(blue)|(byte_value(green)<<8)|(byte_value(red)<<16)|0xff000000;
}

// Every dispatch variant calls the same exact pixel function.
[numthreads(16,8,1)]
void main(uint3 tid:SV_DispatchThreadID) {convert_exact(tid);}
[numthreads(8,8,1)]
void tile8x8(uint3 tid:SV_DispatchThreadID) {convert_exact(tid);}
[numthreads(32,4,1)]
void tile32x4(uint3 tid:SV_DispatchThreadID) {convert_exact(tid);}
[numthreads(32,8,1)]
void tile32x8(uint3 tid:SV_DispatchThreadID) {convert_exact(tid);}

// At exact visible size the existing bilinear coefficients tx and ty are
// exactly zero. All normalized luma values are finite and nonnegative.
// Computing just that one luma load produces the same byte conversion.
[numthreads(16,8,1)]
void native_one_to_one(uint3 tid:SV_DispatchThreadID) {
    if (tid.x>=shape.z || tid.y>=shape.w) return;
    if (shape.x!=shape.z || shape.y!=shape.w) {
        convert_exact(tid);
        return;
    }
    precise float lum=(L(tid.xy)-levels.x)*levels.y;
    uint2 uvpos=(tid.xy>>1)+(crop.xy>>1);
    uint2 sample=Chroma.Load(int3(int2(uvpos),0))>>crop.z;
    precise float cb=(float(sample.x)*ratios.z-levels.z)*levels.w;
    precise float cr=(float(sample.y)*ratios.z-levels.z)*levels.w;
    precise float blue=lum+co.x*cb;
    precise float green=(lum+co.y*cb)+co.z*cr;
    precise float red=lum+co.w*cr;
    Result[tid.xy]=byte_value(blue)|(byte_value(green)<<8)|(byte_value(red)<<16)|0xff000000;
}