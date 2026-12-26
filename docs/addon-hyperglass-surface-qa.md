# HyperGlass Surface Wash correction

The v0.1.2 x64 release was tested on a controlled Windows 11 display against a synthetic colored pattern. The original Surface Wash setting at 0 and 100 yielded identical pixels because the host's base palette alpha replaced the calculated wash. The correction applies the calculated opacity after resolving the host palette, only while HyperGlass is actually shown, preserving host RGB and other materials.

## Verified local release-mode candidate

- Rust 1.101.0 build completed; candidate executable SHA-256 E82B8AF6C9D4B857485666BAC5147223391834478E051097095D0E80E0DA8CCF, 87,368,192 bytes. The local executable size is unchanged from the prior equivalent local candidate; CI build metadata differs.
- Matched endpoint tests on a controlled physical display (11 captures) verified changes for all five inputs. Values were changed through the documented live look.json protocol.

| Setting | Changed interior pixels (0 to 100) | Observed response |
|---|---:|---|
| Frost | 93.63% | Reduced center gradient |
| Tint | 98.50% | Darkened |
| Refraction | 10.72% | Edges changed; center unchanged |
| Saturation | 97.48% | Chroma increased |
| Surface Wash | 98.50% | Mean luminance 97.85 to 55.25 |

The previous Surface Wash result was 0% changed; the corrected result demonstrates an optical response. No personal display content was captured. Host parameter export independently passed, but actual pointer-slider interaction was not independently verified.

Seven full matched screenshots and native material identifiers were identical across standalone Dark/Solid, inherited Dark, Light, custom-color and Black/Solid, Mica and Acrylic. Private RAM differences ranged from -0.10 to +0.46 MiB; short CPU readings showed no meaningful change. These were empty-library comparisons, not a new full media benchmark.

Three isolated wash-logic tests passed. The full application library test harness failed before reaching any theme test because of an existing macro recursion issue in player_settings.rs; this is not a full unit-suite pass. Native release compilation and physical optical tests passed. Physical ARM64 GPU behavior is not certified.
