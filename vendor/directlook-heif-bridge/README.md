# DirectLook bundled HEIF decoder

The isolated Windows x64 decode-only helper links libheif 1.23.7 and libde265 1.1.3. Plug-in discovery and other codec backends are disabled. No FFmpeg, Windows HEIF extension, or unpinned DLL is used.

Official source archives:
- https://codeload.github.com/strukturag/libheif/tar.gz/refs/tags/v1.23.7 — SHA256 90E389CAAD285CA4946461D56D1C115E56BCBB5141D9038050282AF91064FBC7
- https://codeload.github.com/strukturag/libde265/tar.gz/refs/tags/v1.1.3 — SHA256 189BAA08FD6D2DD34DB099DE411BD6B2E6BD5EB88E81236A3D0FA3826B9715C4

Run the following commands after vcvars64.bat from MSVC 14.44.35207. Set D to the absolute directory of the extracted source folders, CMAKE to CMake 3.31.6, and NINJA to a Ninja executable.

~~~cmd
"%CMAKE%" -G Ninja -S "%D%/libde265-1.1.3" -B "%D%/de-build" "-DCMAKE_MAKE_PROGRAM=%NINJA%" -DCMAKE_BUILD_TYPE=Release "-DCMAKE_INSTALL_PREFIX=%D%/sdk" -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded -DBUILD_SHARED_LIBS=OFF -DENABLE_DECODER=OFF -DENABLE_ENCODER=OFF -DENABLE_SDL=OFF || exit /b 1
"%CMAKE%" --build "%D%/de-build" --target install --parallel 8 || exit /b 1
"%CMAKE%" -G Ninja -S "%D%/libheif-1.23.7" -B "%D%/heif-build" "-DCMAKE_MAKE_PROGRAM=%NINJA%" -DCMAKE_BUILD_TYPE=Release "-DCMAKE_INSTALL_PREFIX=%D%/sdk" "-DCMAKE_PREFIX_PATH=%D%/sdk" -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded -DBUILD_SHARED_LIBS=OFF -DENABLE_PLUGIN_LOADING=OFF -DBUILD_TESTING=OFF -DWITH_EXAMPLES=OFF -DWITH_GDK_PIXBUF=OFF -DBUILD_DOCUMENTATION=OFF -DWITH_X265=OFF -DWITH_X264=OFF -DWITH_OpenH264_DECODER=OFF -DWITH_AOM_ENCODER=OFF -DWITH_AOM_DECODER=OFF -DWITH_LIBSHARPYUV=OFF -DCMAKE_CXX_FLAGS=/DLIBDE265_STATIC_BUILD || exit /b 1
"%CMAKE%" --build "%D%/heif-build" --target install --parallel 8 || exit /b 1
cl /nologo /O2 /EHsc /std:c++17 /MT /DLIBHEIF_STATIC_BUILD /I"%D%/sdk/include" decode.cpp /Fe:directlook-heif.exe /link /LIBPATH:"%D%/sdk/lib" heif.lib libde265.lib
~~~

The corresponding source, relinkable bridge object, and license notices are retained in Builds/codec-assets/heif-corresponding-source. The application does not upload files or install codecs when opening a picture.
