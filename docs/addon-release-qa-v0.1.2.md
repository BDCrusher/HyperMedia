# Published HyperMedia v0.1.2 x64 release add-on QA

Actual RustyFiles 1.3.5-beta.1, Windows 11 x64. Private desktop, isolated profile and local test catalog; no production configuration changed, no catalog PR submitted. Exact tagged release ZIP, 40,402,001 bytes, SHA-256 4F0EEFEFD0020D28B9BC36009A5E6D4E49C52B0F6C5BF2B832080F40F88D7BF5.

- Install from Add-on store: passed, Installed 0.1.2 badge, installed.json version 0.1.2 and exe hypermedia.exe, installed executable SHA-256 65FDD59792C8B53E379AEBDEED6667306B9BAC086F20521A061787513FF69844.
- Open from card: passed, exact installed process showed empty Home.
- Actual host Appearance controls, same running HyperMedia process: Mica -> Dark Solid -> HyperGlass -> Solid -> Light -> Black (OLED) -> Dark.
- Dark Solid rendered sidebar/content RGB #202020/#1B1B1B; Light Solid #F3F3F3/#F9F9F9; OLED #000000/#000000; return Dark same #202020/#1B1B1B. Previous washed-out Solid color resolved.
- HyperGlass selection propagated to host look.json material=glass, app requested Blurred then Transparent; returning Solid requested Opaque. Actual compositor quality not evaluated because private-desktop captures may leak behind-window desktop pixels; no HyperGlass image acquired.
- Remove from card while running: passed, installed HyperMedia process exited, isolated addons/hypermedia subtree deleted, Install returned. Independent hypermedia-data retained. QA host process also exited; host copy hash unchanged.
- No actual physical ARM64/compositor testing; release CI ARM64 functional checks are separate. No full post-release media/codec benchmark or filesystem/registry-wide trace in this run.

The released ZIP and native executable digests matched the [published manifests](https://github.com/BDCrusher/HyperMedia/releases/tag/v0.1.2).
