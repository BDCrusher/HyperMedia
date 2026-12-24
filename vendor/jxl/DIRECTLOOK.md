# DirectLook BT.709 correction

Source: jxl 0.8.0 from crates.io, with changes in src/color/tf.rs.
The crate retains its BSD-3-Clause LICENSE.

Match libjxl's BT.709 extension below 0.018: negative linear samples
continue on the straight branch, instead of reflecting the power curve.
The strict bike and bike_5 cases exercise these out-of-gamut samples.
https://github.com/libjxl/libjxl/blob/v0.13.0/lib/jxl/cms/transfer_functions-inl.h
