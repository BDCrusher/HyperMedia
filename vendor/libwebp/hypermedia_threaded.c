#include "src/webp/decode.h"
// Full-resolution threaded output, same filtering and upsampling as default.
int hm_webp_threaded(const uint8_t* data,size_t size,uint8_t* out,size_t len,int stride) {
    WebPDecoderConfig cfg;
    if (!WebPInitDecoderConfig(&cfg)) return 0;
    cfg.output.colorspace=MODE_RGBA;
    cfg.output.is_external_memory=1;
    cfg.output.u.RGBA.rgba=out;
    cfg.output.u.RGBA.size=len;
    cfg.output.u.RGBA.stride=stride;
    cfg.options.use_threads=1;
    VP8StatusCode rc=WebPDecode(data,size,&cfg);
    WebPFreeDecBuffer(&cfg.output);
    return rc==VP8_STATUS_OK;
}
