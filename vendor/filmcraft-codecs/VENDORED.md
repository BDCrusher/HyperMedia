# FilmCraft codecs

This is the codecs crate from filmcraft commit c2f65871e998cca4700a74dbcf9348cab51fb06b.
The original MIT and Apache-2.0 licenses and NOTICE are included. The manifest pins
its sibling dependencies to the same revision. Other FilmCraft crates are not patched.
The local GOP cache change allows a host to opt known streaming decoders into a
smaller decoded-frame reserve; the original default remains unchanged.