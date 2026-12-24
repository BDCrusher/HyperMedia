cbuffer Paint : register(b0) { int2 origin; uint packed; uint image; };
Texture2D<uint> Video : register(t0);
struct V { float4 position : SV_Position; };
V vs(uint id : SV_VertexID) {
    V o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.position=float4(uv*float2(2,-2)+float2(-1,1),0,1);
    return o;
}
float4 ps(V i) : SV_Target {
    uint outp=packed;
    if(image!=0){outp=Video.Load(int3(int2(i.position.xy)-origin,0));}
    return float4(float((outp>>16)&255),float((outp>>8)&255),float(outp&255),255.0)/255.0;
}

cbuffer NativeYuv : register(b1) {
    uint4 plane_bits;
    float4 levels;
    float4 co;
    uint4 packed_shape;
    float4 packed_ratios;
};
Texture2D<uint2> Chroma : register(t1);
uint yuv_byte(float v) {
    precise float q=v*255.0+0.5;
    return (uint)clamp(q,0.0,255.0);
}
float4 ps_yuv_identity(V i) : SV_Target {
    uint2 p=uint2(int2(i.position.xy)-origin);
    precise float norm=plane_bits.x==6 ? (1.0/1023.0) : (1.0/255.0);
    precise float lum=(float(Video.Load(int3(p,0))>>plane_bits.x)*norm-levels.x)*levels.y;
    uint2 uv=Chroma.Load(int3(p>>1,0))>>plane_bits.x;
    precise float cb=(float(uv.x)*norm-levels.z)*levels.w;
    precise float cr=(float(uv.y)*norm-levels.z)*levels.w;
    precise float blue=lum+co.x*cb;
    precise float green=(lum+co.y*cb)+co.z*cr;
    precise float red=lum+co.w*cr;
    return float4(float(yuv_byte(red)),float(yuv_byte(green)),float(yuv_byte(blue)),255.0)/255.0;
}
uint packed_component(uint x,uint y) {
    return (Video.Load(int3(x/3,y,0))>>((x%3)*10))&1023;
}
float packed_luma(uint2 p) {
    return float(packed_component(p.x,p.y))*packed_ratios.z;
}
float4 ps_packed_yuv(V i):SV_Target {
    uint2 tid=uint2(int2(i.position.xy)-origin);
    precise float sx=(float(tid.x)+0.5)*packed_ratios.x;
    precise float sy=(float(tid.y)+0.5)*packed_ratios.y;
    precise float lum;
    if (packed_shape.x==packed_shape.z && packed_shape.y==packed_shape.w) {
        lum=(packed_luma(tid)-levels.x)*levels.y;
    } else {
        precise float fx=clamp(sx-0.5,0.0,float(packed_shape.x-1));
        precise float fy=clamp(sy-0.5,0.0,float(packed_shape.y-1));
        uint2 p=uint2(fx,fy);
        uint2 p1=min(p+1,packed_shape.xy-1);
        precise float tx=fx-float(p.x);
        precise float ty=fy-float(p.y);
        precise float a=packed_luma(p),b=packed_luma(uint2(p1.x,p.y)),c=packed_luma(uint2(p.x,p1.y)),d=packed_luma(p1);
        precise float top=a+(b-a)*tx;
        precise float bot=c+(d-c)*tx;
        lum=(top+(bot-top)*ty-levels.x)*levels.y;
    }
    uint2 uvpos=min(uint2(sx,sy),packed_shape.xy-1)>>1;
    uint cy=uvpos.y+plane_bits.y;
    uint cx=uvpos.x*2;
    uint2 uv=uint2(packed_component(cx,cy),packed_component(cx+1,cy));
    precise float cb=(float(uv.x)*packed_ratios.z-levels.z)*levels.w;
    precise float cr=(float(uv.y)*packed_ratios.z-levels.z)*levels.w;
    precise float blue=lum+co.x*cb;
    precise float green=(lum+co.y*cb)+co.z*cr;
    precise float red=lum+co.w*cr;
    return float4(float(yuv_byte(red)),float(yuv_byte(green)),float(yuv_byte(blue)),255.0)/255.0;
}
// Same exact integer YUV loads and bilinear luma arithmetic as the compute route.
float raw_luma(uint2 p){return float(Video.Load(int3(p,0))>>plane_bits.x)*packed_ratios.z;}
float4 ps_yuv_scaled(V i):SV_Target{
    uint2 tid=uint2(int2(i.position.xy)-origin);
    precise float sx=(float(tid.x)+0.5)*packed_ratios.x;
    precise float sy=(float(tid.y)+0.5)*packed_ratios.y;
    precise float fx=clamp(sx-0.5,0.0,float(packed_shape.x-1));
    precise float fy=clamp(sy-0.5,0.0,float(packed_shape.y-1));
    uint2 p=uint2(fx,fy);
    uint2 p1=min(p+1,packed_shape.xy-1);
    precise float tx=fx-float(p.x);
    precise float ty=fy-float(p.y);
    precise float a=raw_luma(p),b=raw_luma(uint2(p1.x,p.y)),c=raw_luma(uint2(p.x,p1.y)),d=raw_luma(p1);
    precise float top=a+(b-a)*tx;
    precise float bot=c+(d-c)*tx;
    precise float lum=(top+(bot-top)*ty-levels.x)*levels.y;
    uint2 uvpos=min(uint2(sx,sy),packed_shape.xy-1)>>1;
    uint2 uv=Chroma.Load(int3(uvpos,0))>>plane_bits.x;
    precise float cb=(float(uv.x)*packed_ratios.z-levels.z)*levels.w;
    precise float cr=(float(uv.y)*packed_ratios.z-levels.z)*levels.w;
    precise float blue=lum+co.x*cb;
    precise float green=(lum+co.y*cb)+co.z*cr;
    precise float red=lum+co.w*cr;
    return float4(float(yuv_byte(red)),float(yuv_byte(green)),float(yuv_byte(blue)),255.0)/255.0;
}