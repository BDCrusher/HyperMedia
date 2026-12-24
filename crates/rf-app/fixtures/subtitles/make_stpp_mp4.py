"""Build STPP fixtures using FFmpeg and shift one fragmented sample validity window."""
from pathlib import Path
from struct import unpack_from, pack_into, pack
from tempfile import TemporaryDirectory
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
FFMPEG = sys.argv[1] if len(sys.argv) > 1 else "ffmpeg"


def boxes(buf, lo, hi):
    while lo < hi:
        n, kind = unpack_from(">I4s", buf, lo)
        assert 8 <= n <= hi - lo
        yield kind, lo + 8, lo + n
        lo += n


def select(buf, lo, hi, tag):
    return next((a, z) for k, a, z in boxes(buf, lo, hi) if k == tag)


def clip_sample(buf):
    data = bytearray(buf)
    a, z = select(data, 0, len(data), b"moof")
    for k, x, y in boxes(data, a, z):
        if k != b"traf":
            continue
        h, _ = select(data, x, y, b"tfhd")
        if unpack_from(">I", data, h + 4)[0] != 2:
            continue
        f, _ = select(data, x, y, b"tfdt")
        assert data[f] == 1 and unpack_from(">I", data, h)[0] == 0x20038
        assert unpack_from(">I", data, h + 8)[0] == 1150000
        pack_into(">Q", data, f + 4, 650000)
        pack_into(">I", data, h + 8, 300000)
        return bytes(data)
    raise AssertionError("expected an STPP track fragment")


def edit_sample(buf):
    def atom(tag, payload):
        return pack(">I4s", len(payload) + 8, tag) + payload

    ma, mz = select(buf, 0, len(buf), b"moov")
    da, _ = select(buf, 0, len(buf), b"mdat")
    assert ma > da, "offsets retained only when moov follows mdat"
    mv, _ = select(buf, ma, mz, b"mvhd")
    mv_rate = unpack_from(">I", buf, mv + (20 if buf[mv] == 1 else 12))[0]
    movie = bytearray()
    track_number = 0
    for kind, a, z in boxes(buf, ma, mz):
        if kind == b"trak":
            track_number += 1
        if kind != b"trak" or track_number != 2:
            movie += atom(kind, buf[a:z])
            continue
        mdia, end = select(buf, a, z, b"mdia")
        md, _ = select(buf, mdia, end, b"mdhd")
        md_rate = unpack_from(">I", buf, md + (20 if buf[md] == 1 else 12))[0]
        edit = atom(b"edts", atom(b"elst", pack(">IIIiiIii", 0, 2, mv_rate * 4 // 10, -1,
                                               65536, mv_rate, md_rate * 6 // 10, 65536)))
        movie += atom(b"trak", b"".join(edit if k == b"edts" else atom(k, buf[x:y])
                                       for k, x, y in boxes(buf, a, z)))
    return b"".join(atom(k, movie if k == b"moov" else buf[a:z]) for k,a,z in boxes(buf,0,len(buf)))


def authored_layout(buf):
    # Preserve every size/offset while assigning the authored region directly to p.
    modified = re.sub(rb'<p(\s+begin=[^>]+)><span region="Default">',
                      rb'<p region="Default"\1><span>', buf)
    assert modified != buf and len(modified) == len(buf)
    return modified


with TemporaryDirectory(prefix="directlook-stpp-") as working:
    tmp = Path(working)
    srt = tmp / "fixture.srt"
    srt.write_text("1\n00:00:00,540 --> 00:00:01,150\nNative TTML captions in an MP4 track\n", encoding="ascii")
    classic = tmp / "classic.mp4"
    fragmented = tmp / "fragmented.mp4"
    subprocess.run([FFMPEG, "-v", "error", "-y", "-i", str(HERE / "timed-text.mp4"), "-i", str(srt),
                    "-map", "0:v:0", "-map", "1:s:0", "-c:v", "copy", "-c:s", "ttml",
                    "-metadata:s:s:0", "language=eng", "-strict", "experimental", str(classic)], check=True)
    subprocess.run([FFMPEG, "-v", "error", "-y", "-i", str(classic), "-map", "0", "-c", "copy",
                    "-movflags", "+empty_moov+default_base_moof+frag_keyframe", "-frag_duration", "700000",
                    str(fragmented)], check=True)
    frag = fragmented.read_bytes()
    clip = clip_sample(frag)
    untimed = re.sub(rb'<p\s+begin="00:00:00.540"\s+end="00:00:01.150">',
                     lambda m: m[0][:2] + b" " * (len(m[0]) - 3) + b">", clip)
    assert untimed != clip and len(untimed) == len(clip)
    for name, data in [("stpp-classic.mp4", classic.read_bytes()), ("stpp-fragmented.mp4", frag),
                       ("stpp-sample-window.mp4", clip), ("stpp-untimed-window.mp4", untimed),
                       ("stpp-styled.mp4", authored_layout(clip)), ("stpp-edited.mp4", edit_sample(classic.read_bytes()))]:
        (HERE / name).write_bytes(data)

