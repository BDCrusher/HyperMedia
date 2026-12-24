"""Generate a split DVD IDX/SUB pair and standalone TTML from a synthetic video."""
from pathlib import Path
from struct import pack
import shutil
import sys

src = Path(sys.argv[1])
dst = Path(sys.argv[2])
dst.mkdir(parents=True, exist_ok=True)
for name in ("idx-sidecar", "ttml-sidecar", "missing-pair"):
    shutil.copyfile(src, dst/f"{name}.mkv")

def dvd_packet():
    width, height = 216, 42
    row = pack(">H", (width << 2) | 1)
    field = row*(height//2)
    control = 4+2*len(field)
    xy = lambda a,b: ((a<<12)|b).to_bytes(3,"big")
    commands = (b"\x01\x03\x00\x10\x04\x00\xf0\x05"
                + xy(252,252+width-1)+xy(394,394+height-1)
                + b"\x06"+pack(">HH",4,4+len(field))+b"\xff")
    finish = control+4+len(commands)
    seq = pack(">HH",0,finish)+commands
    seq += pack(">HH",57,finish)+b"\x02\xff"
    return pack(">HH",control+len(seq),control)+field+field+seq

def sector(channel, payload, first=True):
    # MPEG-2 pack and private stream 1: PTS on the first packet only.
    header=bytes.fromhex("000001ba4400040004010189c3f8")
    pts = bytes.fromhex("2180035f91") if first else b""
    pes=bytes([0x80,0x80 if pts else 0,len(pts)])+pts+bytes([channel])+payload
    packet=header+b"\0\0\1\xbd"+pack(">H",len(pes))+pes
    pad=2048-len(packet)-6
    return packet+b"\0\0\1\xbe"+pack(">H",pad)+b"\xff"*pad

spu=dvd_packet()
(dst/"idx-sidecar.sub").write_bytes(sector(0x22,spu[:22])+sector(0x23,spu)
                                    +sector(0x22,spu[22:],False))
palette=", ".join(["000000","ffffff"]+["000000"]*14)
idx = f"""# VobSub index file, v7 (do not modify this line!)
size: 720x480
palette: {palette}
langidx: 2
id: en, index: 2
timestamp: 00:00:00:500, filepos: 000000000
id: fr, index: 3
timestamp: 00:00:00:500, filepos: 000000800
"""
for name in ("idx-sidecar", "missing-pair"):
    (dst/f"{name}.idx").write_text(idx,encoding="ascii")

(dst/"ttml-sidecar.ttml").write_text("""<?xml version="1.0" encoding="UTF-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttp="http://www.w3.org/ns/ttml#parameter" ttp:frameRate="25">
 <body begin="250ms"><div><p begin="7f" dur="650ms">Native TTML &amp; time<br/>Second subtitle line</p></div></body>
</tt>
""",encoding="utf-8")
