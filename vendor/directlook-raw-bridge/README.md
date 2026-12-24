# DirectLook camera sensor helper

The built-in camera RAW path launches a bounded local helper compiled from **LibRaw 0.22.3**, with no codec download at run time. The bridge is statically linked with the MSVC runtime, so it depends only on Windows system libraries. It is launched only when a supported RAW sensor file needs decoding. Existing WIC, embedded-preview, and native DNG routes remain available.

- LibRaw, its imported code, and their attribution are covered by the accompanying COPYRIGHT and license files. DirectLook uses the CDDL 1.0 option for LibRaw. The native library source files were not modified.
- Complete upstream source: https://github.com/LibRaw/LibRaw/archive/refs/tags/0.22.3.tar.gz
- Verified codeload archive SHA-256: 7EDF96C5B70CFF88980A02AB0FC8AF125CB6A4A377985573C654439D9D02355C
- Exact corresponding archive is available locally at Builds/qa-parity-formats/libraw-source/libraw-0.22.3.tar.gz. The independent bridge source is alongside this README.

## Rebuild

1. Extract the pinned archive into a fresh scratch directory. Change the build flags in its scratch Makefile.msvc from /MD to /MT. This changes the compiler runtime link choice, not LibRaw native library source files.
2. From the Visual Studio 2022 x64 developer command prompt run:
   nmake.exe /NOLOGO /F Makefile.msvc lib\libraw_static.lib
3. Copy directlook_raw.cpp alongside the scratch Makefile, then run:
   cl.exe /nologo /EHsc /std:c++17 /O2 /MT /I. /Fe:directlook-raw-0.22.3.exe directlook_raw.cpp lib\libraw_static.lib ws2_32.lib
4. Set DIRECTLOOK_RAW_HELPER to the absolute verified helper path before compiling DirectLook. The build embeds the helper bytes in the app.
5. Ship this README, COPYRIGHT, LICENSE.CDDL, LICENSE.LGPL and the corresponding complete LibRaw source, or make the exact source available via the source link above.

The tested local helper is 1,284,608 bytes; SHA-256 E1E47160E27F0011C341D8A4FCA54FA97089E849730860BC2C58AE261695E1AE.
The helper handles decoder-supported variants, not all camera models, proprietary compressed DNG variants, or RED R3D.
