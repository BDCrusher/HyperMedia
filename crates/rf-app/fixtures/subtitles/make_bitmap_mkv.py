"""Create tiny synthetic MKV embedded subtitle fixtures from a video-only MKV."""
from pathlib import Path
from struct import pack
import sys

ROOT=Path(__file__).resolve().parent
source=Path(sys.argv[1]).read_bytes()

def vint(n):
    for k in range(1,9):
        if n < (1<<(7*k))-1:
            return ((1<<(7*k))|n).to_bytes(k,'big')
    raise OverflowError(n)

def atom(tag,payload):
    return bytes.fromhex(tag)+vint(len(payload))+payload

def uint(tag,n):
    return atom(tag,n.to_bytes(max(1,(n.bit_length()+7)//8),'big'))

def atoms(data):
    i=0
    while i<len(data):
        j=i
        wid=9-data[i].bit_length()
        tag=data[i:i+wid].hex()
        i+=wid
        wid=9-data[i].bit_length()
        val=int.from_bytes(data[i:i+wid],'big')^ (1<<(7*wid))
        i+=wid
        end=len(data) if val==(1<<(7*wid))-1 else i+val
        assert i<=end<=len(data)
        yield tag,data[i:end],data[j:end]
        i=end

def track(num,codec,name,lang='eng',private=b'',preferred=True):
    p=uint('d7',num)+uint('73c5',num)+uint('83',17)+uint('88',int(preferred))
    p+=atom('86',codec.encode())+atom('22b59c',lang.encode())+atom('536e',name.encode())
    if private:p+=atom('63a2',private)
    return atom('ae',p)

def rawblock(num,packet):
    return vint(num)+b'\0\0\0'+packet

def cluster(ts,num,packet,duration=None):
    inner=uint('e7',ts)
    block=rawblock(num,packet)
    if duration is None:
        inner+=atom('a3',block[:3]+b'\x80'+block[4:])
    else:
        inner+=atom('a0',atom('a1',block)+uint('9b',duration))
    return atom('1f43b675',inner)

def seg(t,data=b''):
    return pack('>BH',t,len(data))+data

def pgs_segments(clear=False):
    width,height=96,16
    pcs=pack('>HHBHBBBB',320,180,0,0,0x80 if not clear else 0,0,1,int(not clear))
    if clear: return [seg(0x16,pcs),seg(0x80)]
    pcs+=pack('>HBBHH',4,0,0,112,152)
    # White bars interleaved with transparency to exercise both palette and RLE.
    row=bytes([0,0xa0,1,0,32,0,0xa0,1,0,0])
    rle=row*height
    ods=pack('>HBB',4,0,0xc0)+(len(rle)+4).to_bytes(3,'big')+pack('>HH',width,height)+rle
    return [seg(0x16,pcs),seg(0x14,bytes([1,0,1,235,128,128,255])),seg(0x15,ods),seg(0x80)]

def dvd_packet():
    # One large white run per row; DVD samples use separately coded field rows.
    width,height=216,42
    W=width<<2|1
    run=pack('>H',W)
    top=run*(height//2); bottom=run*(height//2)
    pix=top+bottom
    ctl=4+len(pix)
    def coords(a,b):return ((a<<12)|b).to_bytes(3,'big')
    commands=b'\x01\x03\x00\x10\x04\x00\xf0\x05'+coords(252,252+width-1)+coords(394,394+height-1)
    commands+=b'\x06'+pack('>HH',4,4+len(top))+b'\xff'
    seq=pack('>HH',0,ctl)+commands
    return pack('>HH',4+len(pix)+len(seq),ctl)+pix+seq

head=next(raw for tag,p,raw in atoms(source) if tag=='1a45dfa3')
segment=next(p for tag,p,raw in atoms(source) if tag=='18538067')
orig=list(atoms(segment))
def emit(name,tracks,tail):
    keep=[]
    for tag,p,raw in orig:
        if tag=='1654ae6b': keep.append(atom(tag,p+b''.join(tracks)))
        elif tag in ['1549a966','1f43b675']:keep.append(raw)
    (ROOT/name).write_bytes(head+atom('18538067',b''.join(keep)+b''.join(tail)))

emit('bitmap-split.mkv',[track(2,'S_HDMV/PGS','Split PGS')],
    [cluster(500,2,p) for p in pgs_segments()]+[cluster(1375,2,p) for p in pgs_segments(clear=True)])
emit('bitmap-duration.mkv',[track(2,'S_HDMV/PGS','Duration PGS')],
    [cluster(500,2,b''.join(pgs_segments()),725)])
palette=','.join(['000000','ffffff']+['000000']*14)
private=f'size: 720x480\npalette: {palette}\n'.encode()
emit('bitmap-dvd.mkv',[track(2,'S_VOBSUB','DVD bitmap','jpn',private)],
    [cluster(500,2,dvd_packet(),650)])

def standalone_pgs():
    data=bytearray()
    for ms,segments in [(500,pgs_segments()),(1375,pgs_segments(clear=True))]:
        for segment in segments:
            pts=ms*90
            data+=b'PG'+pack('>II',pts,pts)+segment
    return data

(ROOT/'bitmap-test.sup').write_bytes(standalone_pgs())
