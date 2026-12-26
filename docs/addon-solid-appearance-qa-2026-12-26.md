# HyperMedia official add-on Solid backdrop correction — 26 Dec 2026

**Local experimental candidate**, isolated copy of the validated candidate6 source. No canonical source, installed app, installer or GitHub changed. Build succeeded in 9m26s using Rust/Cargo 1.101.0 and release flags matching candidate6. Exactly one source file changed. EXE size unchanged (87,368,192 bytes). Baseline SHA-256 106C89150042BE49FF9C51E3A11AD362EBE89821CBA3C3469E6597BD7C6A6B90; fixed SHA-256 4990CE177D953DDACADC1644E432D0B898ABBFCCD74C3A410B013BEC1E8ECF2A.

## Root cause
The official look.json protocol supplies translucent colors even when material=solid. Host default window=#20202066, sidebar=#00000000 and content=#14141473; existing add-on code omitted the opaque root correction. Controlled PrintWindow of the same x64 candidate, same private desktop procedure, same 1280×810 client, same dark Solid backdrop, showed standalone #202020 sidebar / #1B1B1B content, but official add-on #A6A6A6 sidebar / #646464 content. These latter pixels equal alpha compositing over white: 32*0.4+255*0.6≈166, and 20*0.45+166*0.55≈100. Same-desktop DwmGetWindowAttribute(38) returned success / 0 for both. This is an incorrectly translucent root in an opaque window, not merely the screen capture failing.

Minimal patch: only for Opaque, non-black, official add-on, set the **resolved window base alpha to 1.0**, preserving its own RGB and all child palette alpha. Existing standalone matte behavior stays identical; no change to Black/OLED or other materials. No allocations, timer or render pipeline changes. See solid-opaque-fix.patch.

## Matched captures (root/sidebar & content) on Windows 11 x64
| Case | Baseline sidebar/content | Fixed sidebar/content | DWM system backdrop on fresh launch |
|---|---|---|---|
| Standalone Dark Solid | #202020 / #1B1B1B | identical | 0 both |
| Official Dark Solid | #A6A6A6 / #646464 | #202020 / #1B1B1B | 0 both |
| Official Light Solid | #FBFBFB / #FDFDFD | #F3F3F3 / #F9F9F9 | 0 both |
| Official custom Solid (#303F5066) | #ACB2B9 / #676B6F | #303F50 / #232C35 | 0 both |
| Official Black/OLED Solid | #000000 / #000000 | identical | 0 both |
| Official Mica | #202020 / #1B1B1B | identical | 2 both |
| Official Acrylic | #3F3F3F / #2C2C2C | identical | 3 both |

RGB pixel comparison: all 1,036,800 pixels exact in each unaffected case (standalone, OLED, Mica, Acrylic); resolved host Solid default/custom/light now composite correctly. Fixed official Dark Solid surface pixels match baseline standalone. 5,594 pixels differ in text/small UI styling due to host vs standalone resolved palette. Tests used synthetic/empty profiles and no personal media; private desktop never switched active.

Live test both baseline and fix: same-process switches dark Solid→Mica→custom Solid→Acrylic→Black/OLED Solid→light Solid→dark Solid all propagated; fixed Solid pixel colors match fresh-case results exactly. DWM attribute stayed at previous Mica/Acrylic ID when returning to Solid for both baseline and fixed; application logged Opaque, rendered pixels opaque, behavior is preexisting and not changed. Actual HyperGlass capture not repeated (can capture active display behind offscreen window even from private desktop). Code explicitly leaves non-opaque and glass unchanged; real-device ARM64 GPU remains unverified.

## Idle paired samples
Three alternating fresh Dark Solid add-on processes per binary, empty library, same test. Median resident RAM 80.25→80.04 MiB; median private commit 78.59→78.60 MiB; all six idle two-second process CPU samples 0.00% of one core. No measured extra idle cost. These are small local UI regression tests, not a new full-player performance benchmark. No EXE size increase.

## Recommendation
Accept the narrowly scoped fix for the next release after integrating it into the exact published source and rerunning tagged CI. Do not switch stable solely on local visual proof. Public artifact acceptance remains separate. Evidence: baseline/results.json, fixed/results.json, pixel-diffs.json, idle-paired.json, fixed-live2/results.json, baseline-live2/results.json, corresponding screenshots. All QA processes exited. All screenshots here show only HyperMedia empty Home on synthetic settings; raw material captures exclude HyperGlass.
