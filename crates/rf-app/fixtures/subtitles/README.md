# Synthetic subtitle fixtures

No user recordings or external video are included. The video is solid navy at 320x180, 12 fps. The caption source files are next to the fixtures.

Using the workspace FFmpeg:
- multi.mkv: color source color=c=navy:s=320x180:r=12:d=3; H.264 (-preset ultrafast). Mux native.srt (eng, title Forced English, default+forced) and native.ass (jpn, no disposition) with subtitle stream copy.
- text.webm: same color source with d=2, VP9 (-deadline realtime -cpu-used 8), and native.vtt as WebVTT.
- nonzero-origin.mkv: remux multi.mkv with -map 0 -c copy -output_ts_offset 3.

## MP4 fixtures

- timed-text.mp4: remux video and the English SubRip track from multi.mkv and add japanese.srt. Use -c:v copy -c:s mov_text, and set the languages to eng and jpn.
- Run make_webvtt_mp4.py after generating timed-text.mp4. It replaces the first subtitle track with WebVTT-in-MP4 for webvtt.mp4, and creates edited-text.mp4 with an empty initial edit plus a clipped subtitle interval. All inputs are synthetic.

## Bitmap subtitle fixtures

- Remux multi.mkv to video-only with FFmpeg using -map 0:v -c:v copy, then pass that file to make_bitmap_mkv.py. It adds synthetic Blu-ray PGS display sets split across blocks, merged PGS with an explicit duration and no clear command, a DVD SPU track with a custom palette, and a standalone SUP with a clear command.
- Each subtitle bitmap consists only of test bars, with no external images or media assets.
