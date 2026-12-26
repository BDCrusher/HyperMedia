#include <cstdint>
#include <cstddef>
#include <span>
#include <limits>
#include "vio/jpeg/decoder.hpp"
extern "C" int hm_vio_scaled_jpeg(const uint8_t* data, size_t len, uint32_t w, uint32_t h, uint8_t* out, size_t bytes) noexcept {
  if(!data||!out||!len||!w||!h||(uint64_t)w*h*4!=bytes)return 0;
  try {
    vio::jpeg::Decoder dec(std::span<const uint8_t>(data,len));
    auto head=dec.header();
    if(!head.width||!head.height||(uint64_t)head.width*head.height>32000000||head.precision!=8||head.lossless)return 0;
    dec.set_output_color(vio::jpeg::ColorSpace::ExtRGBA).set_scale(1,8);
    dec.start();
    if(dec.output_width()!=w||dec.output_height()!=h||dec.output_components()!=4)return 0;
    while(dec.output_scanline()<h){auto* row=out+(size_t)dec.output_scanline()*w*4;if(dec.read_scanlines(&row,1)!=1)return 0;}
    dec.finish();return 1;
  }catch(...){return 0;}
}

