
from pathlib import Path
from struct import pack,unpack_from
src=Path(__file__).parent/'timed-text.mp4'
data=src.read_bytes()
def U(data,at=0):return unpack_from('>I',data,at)[0]
def B(typ,payload=b''):return pack('>I4s',len(payload)+8,typ)+payload
def boxes(data):
 i=0
 while i<len(data):
  n=U(data,i)
  assert n>=8 and i+n<=len(data)
  yield data[i+4:i+8],data[i+8:i+n],i
  i+=n
def get(data,typ):return next(p for t,p,i in boxes(data) if t==typ)
top=list(boxes(data))
moov=get(data,b'moov')
tracks=[p for t,p,_ in boxes(moov) if t==b'trak']
target=tracks[1]
stbl=target
for x in (b'mdia',b'minf',b'stbl'): stbl=get(stbl,x)
sizes=get(stbl,b'stsz')
assert U(sizes,4)==0
sizes=[U(sizes,12+4*i) for i in range(U(sizes,8))]
chunks=get(stbl,b'stco')
chunks=[U(chunks,8+4*i) for i in range(U(chunks,4))]
layout=get(stbl,b'stsc')
layout=[unpack_from('>III',layout,8+12*i) for i in range(U(layout,4))]
a=0
edits=[]
new_sizes=[]
for i,p in enumerate(chunks,1):
 count=max((r for r in layout if r[0]<=i),key=lambda r:r[0])[1]
 for _ in range(count):
  old=data[p:p+sizes[a]]
  length=unpack_from('>H',old)[0]
  text=old[2:2+length]
  if text:
   if b'one' in text: text=b'<i>MP4 WebVTT caption one</i>'
   new=B(b'vttc',B(b'payl',text))
  else:
   new=B(b'vtte')
  edits.append((p,p+len(old),new))
  new_sizes.append(len(new))
  p+=len(old)
  a+=1
assert a==len(sizes)
edits.sort()
def offset(pos):return pos+sum(len(p)-(b-a) for a,b,p in edits if b<=pos)
def tree(data, active=False):
 chunks=[]
 for k,p,i in boxes(data):
  if k==b'trak':
   p=tree(p,p==target)
  elif k in (b'mdia',b'minf',b'stbl'): p=tree(p,active)
  elif k==b'stco':
   p=p[:8]+b''.join(pack('>I',offset(v)) for (v,) in __import__('struct').iter_unpack('>I',p[8:]))
  elif active and k==b'stsz':
   p=p[:12]+b''.join(pack('>I',v) for v in new_sizes)
  elif active and k==b'stsd':
   p=p[:8]+B(b'wvtt',bytes(6)+b'\0\1'+B(b'vttC',b'WEBVTT\n\n'))
  chunks.append(B(k,p))
 return b''.join(chunks)
out=[]
assert next(i for t,p,i in top if t==b'moov')>next(i for t,p,i in top if t==b'mdat')
for k,p,i in top:
 if k==b'moov': p=tree(p)
 if k==b'mdat':
  last=i+8
  d=[]
  for a,b,new in edits:
   assert last<=a<=b<=i+8+len(p)
   d.extend((data[last:a],new));last=b
  d.append(data[last:i+8+len(p)])
  p=b''.join(d)
 out.append(B(k,p))
(src.parent/'webvtt.mp4').write_bytes(b''.join(out))

# With media bytes unchanged, insert a leading empty edit followed by a
# one-second window starting at subtitle media time 600 ms.
def timescale(box):
 return U(box,20 if box[0]==1 else 12)
vscale=timescale(get(moov,b'mvhd'))
tscale=timescale(get(get(target,b'mdia'),b'mdhd'))
def edited(data, active=False):
 out=[]
 for k,p,_ in boxes(data):
  if k==b'trak': p=edited(p,p==target)
  if active and k==b'edts':
   ln=2
   p=B(b'elst',pack('>II',0,ln)+pack('>Iii',vscale*4//10,-1,65536)+pack('>Iii',vscale,tscale*6//10,65536))
  out.append(B(k,p))
 return b''.join(out)
(src.parent/'edited-text.mp4').write_bytes(b''.join(B(k,edited(p) if k==b'moov' else p) for k,p,_ in top))
