# Published HyperMedia v0.1.3 x64 release add-on QA

Actual RustyFiles 1.3.5-beta.1, Windows 11 x64. Private desktop, isolated profile/local test catalog. Exact published ZIP 40,402,474 bytes, SHA-256 325E29736C97D8A8272D3F95EBAC73F2DE9E75287161376259982EA7C027111C. Installed executable SHA-256 5CFCB856EEB7B85419FEA25FB9A6F66DF693095E5C8FB43947F73BB66C80AEAB, matches manifest, verified on both installs.

- Actual Add-on store Install and Open passed twice, Installed 0.1.3 badge and installed.json version/exe correct.
- Same first running HyperMedia process followed actual host changes Mica -> Dark Solid -> HyperGlass -> Solid -> Light -> Black/OLED -> Dark. Exact surface sample values: Dark sidebar/content #202020/#1B1B1B; Light #F3F3F3/#F9F9F9; OLED #000000/#000000; Dark return same.
- HyperGlass host selection exported material=glass; app logged Blurred -> Transparent and Windows.Graphics.Capture initialization. Surface Wash 0,100,50 isolated official protocol writes each caused exactly one appearance reload in same process. Actual host selection returned Solid, app requested Opaque. No physical glass screenshots/captures were taken, thus this release-package check verifies propagation, not standalone optical measurement; the same source's local candidate passed actual physical checkerboard tests.
- Remove while running verified on second install. Exact process exited and whole isolated addons/hypermedia directory removed. Install returned; separate hypermedia-data retained. First removal also completed by next host launch. All QA processes exited. Isolated copied host unchanged.
- No production changes, no physical desktop switch, no personal backdrop captures, no catalog submission, source or installer modification. Physical ARM64 GPU quality remains unverified.

Release assets and test evidence are referenced in the [compatibility checklist](addon-compatibility.md).
