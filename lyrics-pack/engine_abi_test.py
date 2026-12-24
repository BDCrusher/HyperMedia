import ctypes as c,json
from pathlib import Path
p=Path(__file__).resolve().parent/"target/release/hypermedia_lyrics.dll"
dll=c.CDLL(str(p))
assert dll.hypermedia_lyrics_abi()==1 and dll.hypermedia_lyrics_engine_abi()==1
class Args(c.Structure):
    _fields_=[("op",c.c_uint32),("flags",c.c_uint32),("handle",c.c_size_t),("i",c.c_int64*6),("f",c.c_double*6)]
class Out(c.Structure):
    _fields_=[("handle",c.c_size_t),("i",c.c_int64*2),("f",c.c_double*6)]
assert c.sizeof(Args)==112 and c.sizeof(Out)==72
call=dll.hypermedia_lyrics_engine_call;call.argtypes=[c.POINTER(Args),c.POINTER(Out)];call.restype=c.c_int
def run(op,ints=(),floats=(),flags=0,handle=0):
    a=Args(op,flags,handle,(c.c_int64*6)(*ints),(c.c_double*6)(*floats));o=Out()
    assert call(c.byref(a),c.byref(o))==1,(op,ints,floats,flags,handle)
    return o
assert run(1,[1000,0],flags=1).i[0]==1150
assert run(13,[1200,1000,400,0,4]).f[0]>0
s=run(20).handle
assert run(31,floats=[5,0,1],flags=1,handle=s).f[0]==5
assert run(31,floats=[5,.016,1],flags=1,handle=s).f[0]>5
assert run(31,floats=[5.01,.020,1],handle=s).f[0]==5.01
run(23,handle=s)
s=run(21).handle
run(42,[0,0],floats=[10],flags=3,handle=s)
assert run(41,handle=s).i[0]==1
run(42,[1,500],floats=[100],flags=3,handle=s)
assert run(43,[1,500],handle=s).f[0]>0
run(23,handle=s)
s=run(22).handle
assert run(50,floats=[40,20,400],handle=s).f[0]==40
assert run(51,floats=[-100],flags=1,handle=s).i[0]
assert run(52,handle=s).i[0]
assert run(50,floats=[300,20,400],handle=s).f[0]==140
run(54,handle=s);assert not run(52,handle=s).i[0];run(23,handle=s)
data={"sync":"Word","lines":[{"start":1000,"dur":600,"text":"ab cd","agent":"v1","parts":[{"start":1000,"dur":600,"text":"ab cd"}]},{"start":1600,"dur":500,"agent":"v2","text":"歌","parts":[{"start":1600,"dur":500,"text":"歌"}],"translations":[["en","Song"]],"romanization":"uta"},{"start":2100,"dur":500,"agent":"v1000","text":"Both","parts":[]}]}
plan=dll.hypermedia_lyrics_engine_plan;plan.argtypes=[c.c_void_p,c.c_size_t,c.c_void_p,c.c_size_t];plan.restype=c.c_ssize_t
src=json.dumps(data,ensure_ascii=False).encode();out=c.create_string_buffer(65536);n=plan(src,len(src),out,len(out));assert 0<n<=len(out)
rows=json.loads(out.raw[:n]);assert [v["align"]for v in rows]==[0,2,1]
assert [x["dur"] for x in rows[0]["main"]["segments"]]==[300,300]
assert rows[1]["roman"]["text"]=="uta" and rows[1]["translations"]==[["en","Song"]]
assert plan(src,len(src),out,1)==-1
print("Actual DLL ABI: state allocation/free, clock/pause, scroll, interaction, wave, duet, UTF-8/timing, language, bounds PASS")
