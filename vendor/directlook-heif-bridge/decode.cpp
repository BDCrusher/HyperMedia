// DirectLook HEIF decode helper. Private, bounded shared-memory protocol. No encoder or plugin loading.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <libheif/heif.h>
#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <memory>
#include <vector>

static constexpr uint64_t max_pixels = 50'000'000;
struct SharedView {
  HANDLE section = nullptr;
  void* data = nullptr;
  ~SharedView() {
    if (data) UnmapViewOfFile(data);
    if (section) CloseHandle(section);
  }
  bool open(const wchar_t* name, size_t size) {
    section = OpenFileMappingW(FILE_MAP_WRITE, FALSE, name);
    if (!section) return false;
    data = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, size);
    return data && VirtualAlloc(data, size, MEM_COMMIT, PAGE_READWRITE) == data;
  }
};
static bool good(heif_error e) {
  if (e.code == heif_error_Ok) return true;
  std::fprintf(stderr, "libheif %d/%d: %s\n", e.code, e.subcode, e.message ? e.message : "");
  return false;
}
static bool shape(int w, int h) {
  return w > 0 && h > 0 && w <= 16384 && h <= 16384 && uint64_t(w)*h <= max_pixels;
}
static bool decode(const wchar_t* path, const wchar_t* out, uint32_t id) {
  std::ifstream f(std::filesystem::path(path), std::ios::binary | std::ios::ate);
  const auto len = f.tellg();
  if (len < 32 || len > 128 * 1024 * 1024) return false;
  std::vector<uint8_t> bytes(static_cast<size_t>(len));
  f.seekg(0);
  if (!f.read(reinterpret_cast<char*>(bytes.data()), len)) return false;
  using Context = std::unique_ptr<heif_context, decltype(&heif_context_free)>;
  Context ctx(heif_context_alloc(), heif_context_free);
  if (!ctx) return false;
  auto limits = *heif_get_global_security_limits();
  limits.max_image_size_pixels = max_pixels;
  limits.max_number_of_tiles = 128;
  limits.max_color_profile_size = 4 << 20;
  limits.max_memory_block_size = 420ull << 20;
  limits.max_total_memory = 800ull << 20;
  limits.max_sequence_frames = 256;
  if (!good(heif_context_set_security_limits(ctx.get(), &limits))
      || !good(heif_context_read_from_memory_without_copy(ctx.get(), bytes.data(), bytes.size(), nullptr))) return false;
  heif_image_handle* raw = nullptr;
  if (!good(id ? heif_context_get_image_handle(ctx.get(), id, &raw)
               : heif_context_get_primary_image_handle(ctx.get(), &raw))) return false;
  const std::unique_ptr<heif_image_handle, decltype(&heif_image_handle_release)> handle(raw, heif_image_handle_release);
  if (!handle || !shape(heif_image_handle_get_ispe_width(raw), heif_image_handle_get_ispe_height(raw))) return false;
  const int input_depth = heif_image_handle_get_luma_bits_per_pixel(raw);
  if (input_depth < 8 || input_depth > 16) return false;
  const bool alpha = heif_image_handle_has_alpha_channel(raw) != 0;
  std::unique_ptr<heif_decoding_options, decltype(&heif_decoding_options_free)> opt(
      heif_decoding_options_alloc(), heif_decoding_options_free);
  if (!opt) return false;
  opt->ignore_transformations = id ? 1 : 0;
  opt->strict_decoding = 1;
  opt->convert_hdr_to_8bit = 0;
  opt->output_image_nclx_profile_passthrough = 1;
  opt->num_codec_threads = 2;
  heif_image* decoded = nullptr;
  const bool wide = input_depth > 8;
  const auto chroma = wide ? (alpha ? heif_chroma_interleaved_RRGGBBAA_LE : heif_chroma_interleaved_RRGGBB_LE)
                           : (alpha ? heif_chroma_interleaved_RGBA : heif_chroma_interleaved_RGB);
  if (!good(heif_decode_image(raw, &decoded, heif_colorspace_RGB, chroma, opt.get()))) return false;
  const std::unique_ptr<heif_image, decltype(&heif_image_release)> image(decoded, heif_image_release);
  int w = heif_image_get_width(decoded, heif_channel_interleaved);
  int h = heif_image_get_height(decoded, heif_channel_interleaved);
  int stride = 0;
  const uint8_t* plane = heif_image_get_plane_readonly(decoded, heif_channel_interleaved, &stride);
  const int bits = heif_image_get_bits_per_pixel_range(decoded, heif_channel_interleaved);
  const int channels = alpha ? 4 : 3;
  const int bytes_per_sample = wide ? 2 : 1;
  if (!plane || !shape(w,h) || stride < w*channels*bytes_per_sample || bits < input_depth || bits > (wide ? 16 : 8)) return false;
  uint32_t p = 0, t = 0;
  heif_color_profile_nclx* pc = nullptr;
  if (heif_image_get_nclx_color_profile(decoded, &pc).code == heif_error_Ok && pc) {
    p = pc->color_primaries; t = pc->transfer_characteristics;
    heif_nclx_color_profile_free(pc);
  }
  pc = nullptr;
  if ((p==0 || p==2 || t==0 || t==2) &&
      heif_image_handle_get_nclx_color_profile(raw,&pc).code == heif_error_Ok && pc) {
    p = pc->color_primaries; t = pc->transfer_characteristics;
    heif_nclx_color_profile_free(pc);
  }
  const auto size = heif_image_handle_get_raw_color_profile_size(raw);
  if (size > 4 * 1024 * 1024) return false;
  std::vector<uint8_t> icc(size);
  if (size && !good(heif_image_handle_get_raw_color_profile(raw, icc.data()))) return false;
  std::vector<uint8_t> exif;
  if (!id && heif_image_handle_get_number_of_metadata_blocks(raw, "Exif") > 0) {
    heif_item_id item = 0;
    if (heif_image_handle_get_list_of_metadata_block_IDs(raw, "Exif", &item, 1) == 1) {
      const auto n = heif_image_handle_get_metadata_size(raw, item);
      if (n >= 12 && n <= 1024 * 1024) {
        exif.resize(n);
        if (heif_image_handle_get_metadata(raw, item, exif.data()).code != heif_error_Ok) exif.clear();
      }
    }
  }
  const bool prem = alpha && heif_image_is_premultiplied_alpha(decoded);
  const uint32_t header[] = {uint32_t(w), uint32_t(h), uint32_t(input_depth), p, t,
      uint32_t(alpha), uint32_t(icc.size()), uint32_t(exif.size())};
  // Round metadata padding up to a 16-bit sample boundary.
  const size_t offset = (40 + icc.size() + exif.size() + 1) & ~size_t(1);
  SharedView output;
  if (!output.open(out, offset + size_t(w)*h*8U)) return false;
  auto dst = static_cast<uint8_t*>(output.data);
  std::memcpy(dst+8, header, sizeof header);
  if (!icc.empty()) std::memcpy(dst+40, icc.data(), icc.size());
  if (!exif.empty()) std::memcpy(dst+40+icc.size(), exif.data(), exif.size());
  const uint32_t max_code = (1u<<bits) - 1;
  auto pixels = reinterpret_cast<uint16_t*>(dst+offset);
  for (int y = 0; y < h; ++y) {
    const uint8_t* src = plane + size_t(y)*stride;
    for (int x = 0; x < w; ++x) {
      auto pix = &pixels[(size_t(y)*w+x)*4];
      pix[3] = 65535;
      for (int c = 0; c < channels; ++c) {
        uint32_t code = *src++;
        if (wide) code |= uint32_t(*src++)<<8;
        if (code > max_code) return false;
        pix[c] = wide ? uint16_t((code*65535u + max_code/2) / max_code) : uint16_t(code*257u);
      }
      if (prem && pix[3] != 0 && pix[3] != 65535) {
        for (auto c : {0,1,2})
          pix[c] = uint16_t(std::min(65535u, (uint32_t(pix[c])*65535u + pix[3]/2) / pix[3]));
      }
    }
  }
  // Publish the success marker only after all samples have been initialized.
  std::memcpy(dst, "DLHF2\0\0\0", 8);
  return true;
}
int wmain(int argc, wchar_t** argv) {
  if (argc != 4) return 2;
  wchar_t* end = nullptr;
  const auto id = std::wcstoul(argv[3], &end, 10);
  if (!end || *end || end == argv[3]) return 2;
  try { return decode(argv[1], argv[2], uint32_t(id)) ? 0 : 1; }
  catch (...) { return 1; }
}
