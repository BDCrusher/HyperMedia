// DirectLook LibRaw sensor helper; compile for Windows x64 from unmodified LibRaw 0.22.3.
#define NOMINMAX
#define LIBRAW_NODLL
#include "libraw/libraw.h"
#include <algorithm>
#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <vector>

static bool write_u32(FILE *f, uint32_t value) {
    unsigned char v[4] = {(unsigned char)value,(unsigned char)(value>>8),
        (unsigned char)(value>>16),(unsigned char)(value>>24)};
    return fwrite(v,1,4,f)==4;
}
int wmain(int argc, wchar_t **argv) {
    if (argc != 4) return 2;
    wchar_t *end=nullptr;
    unsigned long max_side=wcstoul(argv[3],&end,10);
    if (!end || *end || max_side<1 || max_side>4096) return 2;
    FILE *input=nullptr;
    if (_wfopen_s(&input,argv[1],L"rb") || !input) return 3;
    if (_fseeki64(input,0,SEEK_END)) { fclose(input);return 3; }
    auto len=_ftelli64(input);
    fclose(input);
    if (len<32 || len>256LL*1024*1024) return 3;

    LibRaw raw;
    raw.imgdata.rawparams.max_raw_memory_mb=512;
    if (int code=raw.open_file(argv[1]); code) { std::fprintf(stderr,"open %d %s\n",code,libraw_strerror(code));return 4; }
    const auto &size=raw.imgdata.sizes;
    if (!size.raw_width || !size.raw_height ||
        uint64_t(size.raw_width)*size.raw_height>70'000'000) return 4;
    unsigned orig_w=size.width, orig_h=size.height;
    if (size.flip&4) std::swap(orig_w,orig_h);
    if (!orig_w || !orig_h || uint64_t(orig_w)*orig_h>70'000'000) return 4;
    raw.imgdata.params.half_size=(std::max(orig_w,orig_h)>2*max_side);
    raw.imgdata.params.output_bps=8;
    raw.imgdata.params.output_color=1;
    raw.imgdata.params.use_camera_wb=1;
    raw.imgdata.params.gamm[0]=1.0/2.4;
    raw.imgdata.params.gamm[1]=12.92;
    if (int code=raw.unpack();code) {std::fprintf(stderr,"unpack %d %s\n",code,libraw_strerror(code));return 5;}
    if (int code=raw.dcraw_process();code) {std::fprintf(stderr,"process %d %s\n",code,libraw_strerror(code));return 5;}
    int ec=0;
    auto *p=raw.dcraw_make_mem_image(&ec);
    if (!p || ec) {if (p) LibRaw::dcraw_clear_mem(p);return 6;}
    bool ok=p->type==LIBRAW_IMAGE_BITMAP && p->bits==8 && (p->colors==1 || p->colors==3) &&
        p->width && p->height && uint64_t(p->width)*p->height*p->colors<=p->data_size;
    if (ok) {
        unsigned longest=std::max(p->width,p->height);
        unsigned w=p->width,h=p->height;
        if (longest>max_side) {
            w=std::max(1u,(unsigned)(uint64_t(w)*max_side/longest));
            h=std::max(1u,(unsigned)(uint64_t(h)*max_side/longest));
        }
        FILE *out=nullptr;
        ok=!_wfopen_s(&out,argv[2],L"wbx") && out;
        if (ok) {
            ok=fwrite("DLRW1\0\0\0",1,8,out)==8 && write_u32(out,orig_w)&&write_u32(out,orig_h)&&
               write_u32(out,w)&&write_u32(out,h);
            std::vector<unsigned char> row(w*4);
            for (unsigned y=0;y<h && ok;y++) {
                unsigned sy=std::min<unsigned>(p->height-1,(2*y+1)*p->height/(2*h));
                for (unsigned x=0;x<w;x++) {
                    unsigned sx=std::min<unsigned>(p->width-1,(2*x+1)*p->width/(2*w));
                    const auto *v=p->data+(size_t(sy)*p->width+sx)*p->colors;
                    row[4*x]=v[p->colors-1];
                    row[4*x+1]=v[p->colors==3?1:0];
                    row[4*x+2]=v[0];row[4*x+3]=255;
                }
                ok=fwrite(row.data(),1,row.size(),out)==row.size();
            }
            ok=fclose(out)==0 && ok;
        }
    }
    LibRaw::dcraw_clear_mem(p);
    return ok?0:7;
}

