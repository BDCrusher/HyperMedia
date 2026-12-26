# HyperGlass QA - published v0.1.2 x64

Exact released ZIP was installed on the isolated private desktop/profile. Installed executable SHA-256 65FDD59792C8B53E379AEBDEED6667306B9BAC086F20521A061787513FF69844.

Actual host Settings > Appearance > Glass and transparency selected HyperGlass and exported material=glass, Frost=52, Tint=50, Refraction=67, Saturation=62, Surface=50. The exact running HyperMedia binary requested Blurred then Transparent and initialized Windows.Graphics.Capture. The same process reloaded once per independently edited official look.json parameter at both 0 and 100: 10/10 tests passed. Baseline parameters were restored between cases. This confirms that parameter-only official protocol changes trigger live application without reopening the player. The release code merges all five settings, sends four GPU parameters to rf_win::glass::set_look, and stores Surface in HG_SURFACE for palette washes. It is not independent proof of the GPU output for each parameter.

A separate actual host cold-start with isolated settings Frost=7, Tint=21, Refraction=38, Saturation=64, Surface=91 exported those exact five values in look.json, confirming host transmission of nondefault parameters. The actual slider controls are present, but background/pointer-only clicks and drags did not prove slider movement; they may be off due layout shifts or private-desktop input limitations. Do not claim that the controls themselves were success-tested.

Physical HyperGlass visual comparison remains unverified. Windows.Graphics.Capture samples real display data, and an inactive private desktop cannot reliably replace the captured scene with a controlled pattern. No glass framebuffer, blurred desktop, or personal content was captured or saved. Visual verification needs a dedicated visible display or user-approved temporary controlled test desktop with synthetic backdrop, not ordinary user desktop content.

Isolated package was removed through host UI, and all QA processes exited. No production settings, app, installer or upstream catalog changes. No physical ARM64 testing.
