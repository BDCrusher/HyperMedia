/* Local DirectLook shim; static linkage against the pinned upstream headers. */
#include <errno.h>
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <stdlib.h>
#include <dav1d/dav1d.h>

typedef struct {
    const void *planes[3];
    ptrdiff_t stride[2];
    int64_t pts;
    int w, h, depth, layout, matrix, transfer, primaries, full_range;
} DlPicture;
typedef int (*DlOutput)(void *, const DlPicture *);

int dl_dav1d_open(Dav1dContext **ctx, int threads) {
    Dav1dSettings s;
    dav1d_default_settings(&s);
    s.n_threads = threads;
    s.max_frame_delay = threads == 1 ? 1 : 2;
    s.all_layers = 0;
    s.frame_size_limit = 4096u * 2304u * 4u;
    s.logger.callback = NULL;
    return dav1d_open(ctx, &s);
}
void dl_dav1d_close(Dav1dContext *ctx) { dav1d_close(&ctx); }
void dl_dav1d_reset(Dav1dContext *ctx) { dav1d_flush(ctx); }

static int drain(Dav1dContext *ctx, DlOutput emit, void *opaque, unsigned *n) {
    for (;;) {
        Dav1dPicture p = {0};
        const int err = dav1d_get_picture(ctx, &p);
        if (err == DAV1D_ERR(EAGAIN)) return 0;
        if (err < 0) return err;
        if (!p.seq_hdr) {
            dav1d_picture_unref(&p);
            return DAV1D_ERR(EINVAL);
        }
        const DlPicture out = {
            { p.data[0], p.data[1], p.data[2] },
            { p.stride[0], p.stride[1] },
            p.m.timestamp, p.p.w, p.p.h, p.p.bpc, p.p.layout,
            p.seq_hdr->mtrx, p.seq_hdr->trc, p.seq_hdr->pri, p.seq_hdr->color_range
        };
        const int res = emit(opaque, &out);
        dav1d_picture_unref(&p);
        if (res < 0) return res;
        (*n)++;
    }
}

int dl_dav1d_process(Dav1dContext *ctx, const uint8_t *data, size_t len,
                     int64_t pts, DlOutput emit, void *opaque) {
    unsigned n = 0;
    if (!len) return drain(ctx, emit, opaque, &n);
    Dav1dData sample = {0};
    uint8_t *buf = dav1d_data_create(&sample, len);
    if (!buf) return DAV1D_ERR(ENOMEM);
    memcpy(buf, data, len);
    sample.m.timestamp = pts;
    for (;;) {
        int sent = dav1d_send_data(ctx, &sample);
        if (sent < 0 && sent != DAV1D_ERR(EAGAIN)) {
            dav1d_data_unref(&sample);
            return sent;
        }
        const unsigned old = n;
        const int got = drain(ctx, emit, opaque, &n);
        if (got < 0 || !sample.sz) {
            dav1d_data_unref(&sample);
            return got;
        }
        if (old == n && sent == DAV1D_ERR(EAGAIN)) {
            dav1d_data_unref(&sample);
            return DAV1D_ERR(EAGAIN);
        }
    }
}

