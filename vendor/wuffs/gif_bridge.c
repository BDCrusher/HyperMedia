// Streaming Wuffs GIF bridge. The caller owns the read context, decoder owns canvas.
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#define WUFFS_IMPLEMENTATION
#define WUFFS_CONFIG__STATIC_FUNCTIONS
#define WUFFS_CONFIG__MODULES
#define WUFFS_CONFIG__MODULE__BASE
#define WUFFS_CONFIG__MODULE__GIF
#include "wuffs-v0.4.c"
typedef ptrdiff_t (*hm_read)(void*,uint8_t*,size_t);
typedef struct { void *user; hm_read read; wuffs_base__image_decoder *d; wuffs_base__io_buffer src; uint8_t *input,*canvas,*work,*backup; size_t pixels,worklen,backupcap; uint32_t w,h; wuffs_base__pixel_buffer pb; wuffs_base__rect_ie_u32 previous; uint8_t disposal; int first_only; } hm_gif;
void hm_gif_free(hm_gif*s){if(s){free(s->d);free(s->input);free(s->canvas);free(s->work);free(s->backup);free(s);}}
static int refill(hm_gif*s){
 if(s->src.meta.closed)return 0;
 wuffs_base__io_buffer__compact(&s->src);
 size_t room=s->src.data.len-s->src.meta.wi;
 if(!room)return 0;
 ptrdiff_t n=s->read(s->user,s->src.data.ptr+s->src.meta.wi,room);
 if(n<0||(size_t)n>room)return 0;
 if(!n)s->src.meta.closed=true;
 else s->src.meta.wi+=(size_t)n;
 return 1;
}
hm_gif* hm_gif_new(void*user,hm_read read,uint32_t w,uint32_t h){
 if(!read||!w||!h||w>8192||h>8192||(uint64_t)w*h>8388608)return NULL;
 hm_gif*s=calloc(1,sizeof(*s));if(!s)return NULL;
 s->user=user;s->read=read;s->w=w;s->h=h;s->pixels=(size_t)w*h*4;
 s->d=wuffs_gif__decoder__alloc_as__wuffs_base__image_decoder();s->input=malloc(65536);
 if(!s->d||!s->input)goto bad;
 s->src=wuffs_base__make_io_buffer(wuffs_base__make_slice_u8(s->input,65536),wuffs_base__make_io_buffer_meta(0,0,0,false));
 wuffs_base__image_config ic={0};
 for(;;){wuffs_base__status st=wuffs_base__image_decoder__decode_image_config(s->d,&ic,&s->src);if(!st.repr)break;if(st.repr!=wuffs_base__suspension__short_read||!refill(s))goto bad;}
 if(wuffs_base__pixel_config__width(&ic.pixcfg)!=w||wuffs_base__pixel_config__height(&ic.pixcfg)!=h)goto bad;
 wuffs_base__pixel_config__set(&ic.pixcfg,WUFFS_BASE__PIXEL_FORMAT__RGBA_NONPREMUL,WUFFS_BASE__PIXEL_SUBSAMPLING__NONE,w,h);
 wuffs_base__range_ii_u64 range=wuffs_base__image_decoder__workbuf_len(s->d);if(range.max_incl>64u*1024u*1024u)goto bad;
 s->worklen=(size_t)range.max_incl;
 s->work=malloc(s->worklen?s->worklen:1);s->canvas=calloc(1,s->pixels);
 if(!s->work||!s->canvas)goto bad;
 if(wuffs_base__pixel_buffer__set_from_slice(&s->pb,&ic.pixcfg,wuffs_base__make_slice_u8(s->canvas,s->pixels)).repr)goto bad;
 return s;
bad:hm_gif_free(s);return NULL;
}
static void dispose(hm_gif*s){
 wuffs_base__rect_ie_u32 b=s->previous;size_t width=(size_t)(b.max_excl_x-b.min_incl_x)*4;
 if(s->disposal==WUFFS_BASE__ANIMATION_DISPOSAL__RESTORE_BACKGROUND){
  for(uint32_t y=b.min_incl_y;y<b.max_excl_y;y++)memset(s->canvas+((size_t)y*s->w+b.min_incl_x)*4,0,width);
 }else if(s->disposal==WUFFS_BASE__ANIMATION_DISPOSAL__RESTORE_PREVIOUS){
  for(uint32_t y=b.min_incl_y;y<b.max_excl_y;y++)memcpy(s->canvas+((size_t)y*s->w+b.min_incl_x)*4,s->backup+(size_t)(y-b.min_incl_y)*width,width);
 }
}
// 1 frame, 0 clean EOF, -1 malformed/decode error. Canvas borrowed until next call/free.
int hm_gif_next(hm_gif*s,const uint8_t**pixels,size_t*len,uint32_t*delay){
 if(!s||!pixels||!len||!delay)return -1;
 dispose(s);s->disposal=0;
 wuffs_base__frame_config fc={0};
 for(;;){wuffs_base__status st=wuffs_base__image_decoder__decode_frame_config(s->d,&fc,&s->src);if(!st.repr)break;if(st.repr==wuffs_base__note__end_of_data)return 0;if(st.repr!=wuffs_base__suspension__short_read||!refill(s))return -1;}
 wuffs_base__rect_ie_u32 b=wuffs_base__frame_config__bounds(&fc);
 if(b.max_excl_x>s->w||b.max_excl_y>s->h||b.min_incl_x>=b.max_excl_x||b.min_incl_y>=b.max_excl_y)return -1;
 uint8_t d=wuffs_base__frame_config__disposal(&fc);
 if(!s->first_only&&d==WUFFS_BASE__ANIMATION_DISPOSAL__RESTORE_PREVIOUS){
  size_t row=(size_t)(b.max_excl_x-b.min_incl_x)*4,bytes=row*(b.max_excl_y-b.min_incl_y);
  if(bytes>s->backupcap){uint8_t*p=realloc(s->backup,bytes);if(!p)return -1;s->backup=p;s->backupcap=bytes;}
  for(uint32_t y=b.min_incl_y;y<b.max_excl_y;y++)memcpy(s->backup+(size_t)(y-b.min_incl_y)*row,s->canvas+((size_t)y*s->w+b.min_incl_x)*4,row);
 }
 for(;;){wuffs_base__status st=wuffs_base__image_decoder__decode_frame(s->d,&s->pb,&s->src,wuffs_base__frame_config__overwrite_instead_of_blend(&fc)?WUFFS_BASE__PIXEL_BLEND__SRC:WUFFS_BASE__PIXEL_BLEND__SRC_OVER,wuffs_base__make_slice_u8(s->work,s->worklen),NULL);if(!st.repr)break;if(st.repr!=wuffs_base__suspension__short_read||!refill(s))return -1;}
 s->previous=b;s->disposal=d;
 *pixels=s->canvas;*len=s->pixels;*delay=(uint32_t)(wuffs_base__frame_config__duration(&fc)/WUFFS_BASE__FLICKS_PER_MILLISECOND);return 1;
}


int hm_gif_first_thumb(hm_gif*s,const uint8_t**pixels,size_t*len,uint32_t*delay){if(!s)return -1;s->first_only=1;return hm_gif_next(s,pixels,len,delay);}
