[CmdletBinding()]
param(
 [Parameter(Mandatory)][ValidateSet('x64','arm64')][string]$Architecture,
 [Parameter(Mandatory)][ValidateSet('x86_64-pc-windows-msvc','aarch64-pc-windows-msvc')][string]$Target
)
$ErrorActionPreference='Stop'
if(!$env:GITHUB_ACTIONS){throw 'This script is for an isolated GitHub Actions Windows VM.'}
$root=(Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$evidence=Join-Path $root 'ci-evidence'
$dist=Join-Path $root 'ci-dist'
$targetDir=Join-Path $root 'target-ci'
New-Item -ItemType Directory -Path $evidence,$dist -Force|Out-Null
$expectedTarget=if($Architecture -eq 'arm64'){'aarch64-pc-windows-msvc'}else{'x86_64-pc-windows-msvc'}
$expectedOS=if($Architecture -eq 'arm64'){'Arm64'}else{'X64'}
$expectedPE=if($Architecture -eq 'arm64'){0xAA64}else{0x8664}
if($Target -ne $expectedTarget -or [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne $expectedOS){throw 'Runner architecture does not match matrix; do not cross-compile/emulate this test.'}
$toolchain="1.101.0-$Target"
function Invoke-Checked([string]$name,[scriptblock]$command){
 & $command 2>&1 | Tee-Object -FilePath (Join-Path $evidence "$name.log")
 if($LASTEXITCODE -ne 0){throw "$name failed (exit $LASTEXITCODE)"}
}
function Assert-Pe([string]$path){
 $fs=[IO.File]::OpenRead($path);$r=[IO.BinaryReader]::new($fs)
 try{
  if($r.ReadUInt16() -ne 0x5A4D){throw "Missing MZ: $path"}
  $fs.Position=0x3c;$offset=$r.ReadInt32();$fs.Position=$offset
  if($r.ReadUInt32() -ne 0x4550 -or $r.ReadUInt16() -ne $expectedPE){throw "PE architecture mismatch: $path"}
 }finally{$r.Dispose();$fs.Dispose()}
}
# Native compiler and target from rustup, exact Rust release shared by both jobs.
Invoke-Checked 'rust-install' { rustup toolchain install $toolchain --profile minimal }
$rustInfo=rustc "+$toolchain" -vV
if($LASTEXITCODE -ne 0 -or $rustInfo -notcontains "host: $Target"){throw 'Rust compiler is not native'}
$rustInfo | Set-Content (Join-Path $evidence 'rust-toolchain.txt')
$vswhere=(Get-Command vswhere.exe -ErrorAction SilentlyContinue).Source
if(!$vswhere){$vswhere=Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'}
$component=if($Architecture -eq 'arm64'){'Microsoft.VisualStudio.Component.VC.Tools.ARM64'}else{'Microsoft.VisualStudio.Component.VC.Tools.x86.x64'}
$vs=& $vswhere -latest -products '*' -requires $component -property installationPath|Select-Object -First 1
if(!$vs){throw "Visual Studio component absent: $component"}
$vcvars=Join-Path $vs 'VC\Auxiliary\Build\vcvarsall.bat'
$vcarch=if($Architecture -eq 'arm64'){'arm64'}else{'amd64'}
$envLines=& cmd.exe /d /c "call `"$vcvars`" $vcarch >nul && set"
if($LASTEXITCODE -ne 0){throw 'vcvarsall failed'}
foreach($line in $envLines){if($line -match '^([^=]+)=(.*)$'){[Environment]::SetEnvironmentVariable($Matches[1],$Matches[2],'Process')}}
if($env:VSCMD_ARG_TGT_ARCH -ne $Architecture){throw "VC target mismatch: $env:VSCMD_ARG_TGT_ARCH"}
if($Architecture -eq 'arm64'){
 $llvm=@((Join-Path $vs 'VC\Tools\Llvm\ARM64\bin'),(Join-Path $vs 'VC\Tools\Llvm\bin'),(Join-Path $vs 'VC\Tools\Llvm\x64\bin')) | Where-Object {Test-Path (Join-Path $_ 'clang.exe')} | Select-Object -First 1
 if($llvm){$env:Path="$llvm;$env:Path"}
 if(!(Get-Command clang.exe -EA SilentlyContinue)){throw 'ring on ARM64 requires clang (not present).'}
}
if(!(Get-Command link.exe -EA SilentlyContinue)){throw 'MSVC linker unavailable'}
$env:CARGO_TARGET_DIR=$targetDir
$env:CARGO_INCREMENTAL='0'
$env:CARGO_TERM_COLOR='never'
# Avoid environment-provided native payloads or pinned URL from the developer machine.
foreach($key in 'DIRECTLOOK_CODEC_PAYLOAD_DIR','DIRECTLOOK_RAW_HELPER','DIRECTLOOK_HEIF_HELPER','DIRECTLOOK_LIBASS_ARCHIVE','HYPERMEDIA_LYRICS_PACK_SHA256','HYPERMEDIA_LYRICS_PACK_BYTES','HYPERMEDIA_LYRICS_PACK_URL','HYPERMEDIA_LANGUAGE_PACK_SHA256','HYPERMEDIA_LANGUAGE_ZIP_SHA256','RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS'){Remove-Item -LiteralPath "Env:$key" -ErrorAction SilentlyContinue; if(Test-Path -LiteralPath "Env:$key"){throw "Failed to clear $key"}}
$packSource=Join-Path $root 'lyrics-pack'
Push-Location $packSource
try{
 Invoke-Checked 'lyrics-unit-tests' { cargo "+$toolchain" test --release --target $Target --locked -j 2 }
 Invoke-Checked 'lyrics-dll-build' { cargo "+$toolchain" build --release --target $Target --locked -j 2 }
}finally{Pop-Location}
$release=Join-Path $targetDir "$Target/release"
$pack=Join-Path $release 'hypermedia_lyrics.dll'
Assert-Pe $pack
$packSha=(Get-FileHash -LiteralPath $pack).Hash.ToLowerInvariant()
$packSize=(Get-Item -LiteralPath $pack).Length
$probe=Join-Path $evidence 'lyrics-probe.exe'
Invoke-Checked 'lyrics-probe-build' { rustc "+$toolchain" --target $Target --edition 2024 -C target-feature=+crt-static -o $probe (Join-Path $PSScriptRoot 'ci-lyrics-native-probe.rs') }
Assert-Pe $probe
Invoke-Checked 'lyrics-native-abi' { & $probe $pack }
# Match the host's exact architecture-specific DLL on disk. No public URL is configured:
# the tested versioned DLL is adjacent in the ZIP and only installed by user choice.
$env:HYPERMEDIA_LYRICS_PACK_SHA256=$packSha
$env:HYPERMEDIA_LYRICS_PACK_BYTES=$packSize.ToString()
Invoke-Checked 'hypermedia-build' { cargo "+$toolchain" --config 'profile.release.package.rf-app.codegen-units=1' build --release --target $Target --locked -j 2 -p rf-app --bin directlook }
$exe=Join-Path $release 'directlook.exe'
Assert-Pe $exe
# Functional native tests; avoid making performance claims on shared virtual hardware.
Invoke-Checked 'player-functional-tests' { cargo "+$toolchain" test --release --target $Target --locked -j 2 -p rf-player --lib --test player --test source --test convert -- --skip huge_file_is_not_read_whole }
# Test D3D offscreen only when using runner's graphics device. A fail is reported and
# not silently interpreted as hardware-accelerated rendering.
Invoke-Checked 'player-offscreen-tests' { cargo "+$toolchain" test --release --target $Target --locked -j 2 -p rf-player --test present }
$commit=(git rev-parse HEAD).Trim()
if($LASTEXITCODE){throw 'Cannot identify tagged source commit'}
$version=if($env:GITHUB_REF_TYPE -eq 'tag'){
 if($env:GITHUB_REF_NAME -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+$'){throw 'Tag must have vX.Y.Z format'}
 $env:GITHUB_REF_NAME.Substring(1)
}else{"dev-$($commit.Substring(0,12))"}
$pkg=Join-Path $root 'ci-package'
$optional=Join-Path $pkg 'Optional packs'
New-Item -ItemType Directory -Path $optional -Force | Out-Null
Copy-Item -LiteralPath $exe -Destination (Join-Path $pkg 'hypermedia.exe')
Copy-Item -LiteralPath $pack -Destination (Join-Path $optional 'hypermedia_lyrics.dll')
Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination $pkg
# Collect public license documents from locked source packages. Metadata itself
# contains local filesystem paths and is deliberately not uploaded.
$licenseDir=Join-Path $pkg 'Third-party notices'
New-Item -ItemType Directory -Path $licenseDir|Out-Null
$inventory=[Collections.Generic.List[string]]::new()
foreach($manifest in (Join-Path $root 'Cargo.toml'),(Join-Path $packSource 'Cargo.toml')){
 $raw=cargo "+$toolchain" metadata --locked --filter-platform $Target --format-version 1 --manifest-path $manifest
 if($LASTEXITCODE){throw 'Dependency license inventory failed'}
 $metadata=$raw | ConvertFrom-Json
 foreach($dep in $metadata.packages){
  $name="$($dep.name)-$($dep.version)"
  $line="$name : $($dep.license)"
  if(!$inventory.Contains($line)){$inventory.Add($line)}
  $path=Split-Path $dep.manifest_path
  $notices=@(Get-ChildItem -LiteralPath $path -File -ErrorAction SilentlyContinue|Where-Object{$_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE|COPYRIGHT|UNLICENSE|AUTHORS)'})
  if($notices){
   $sub=Join-Path $licenseDir $name
   if(!(Test-Path -LiteralPath $sub)){New-Item -ItemType Directory -Path $sub | Out-Null}
   foreach($n in $notices){Copy-Item -LiteralPath $n.FullName -Destination $sub -Force}
  }
 }
}
$inventory|Sort-Object |Set-Content (Join-Path $licenseDir 'dependency-license-identifiers.txt')
# Native C/C++ decoders are not represented in Cargo's dependency list.
foreach($name in 'libwebp','vio','wuffs'){
 $native=Join-Path $root "vendor/$name"
 $sub=Join-Path $licenseDir $name
 New-Item -ItemType Directory -Path $sub -Force|Out-Null
 Get-ChildItem -LiteralPath $native -File | Where-Object {$_.Name -match '^(LICENSE|COPYING|PATENTS|AUTHORS|UPSTREAM-COMMIT)'} | ForEach-Object {Copy-Item -LiteralPath $_.FullName -Destination $sub}
}
$sysroot=rustc "+$toolchain" --print sysroot
$stdNotices=Join-Path $sysroot 'share/doc/rust/COPYRIGHT-library.html'
if(!(Test-Path $stdNotices)){
 Invoke-Checked 'rust-docs-license' { rustup component add rust-docs --toolchain $toolchain }
}
if(Test-Path $stdNotices){Copy-Item -LiteralPath $stdNotices -Destination (Join-Path $licenseDir 'Rust-standard-library-copyright.html')}
else{throw 'Rust library copyright notices unavailable'}
# The documented user entry point and the RustyFiles Add-ons Open call:
# run in isolated profiles and use diagnostics generated only after a GUI opens.
& (Join-Path $PSScriptRoot 'ci-windows-smoke.ps1') -Package $pkg -Evidence $evidence -Fixture (Join-Path $root 'crates/rf-player/tests/data/h264.mp4')
if(!$?){throw 'Application smoke failed'}
# The x64 setup is generated from the same tested executable and notices, in
# the same tagged CI job. It is standalone only; the add-on ZIP stays separate.
$setupSha=$null;$setupBytes=$null
if($Architecture -eq 'x64'){
 $setupInput=Join-Path $root 'ci-installer-input'
 New-Item -ItemType Directory -Path $setupInput -Force|Out-Null
 Copy-Item -LiteralPath $exe -Destination (Join-Path $setupInput 'directlook.exe')
 Copy-Item -LiteralPath $licenseDir -Destination $setupInput -Recurse
 Copy-Item -LiteralPath (Join-Path $root 'installer/Source/DirectLook Windows Integration.ps1') -Destination $setupInput
 $exeHash=(Get-FileHash -LiteralPath $exe).Hash.ToLowerInvariant()
 [ordered]@{build="HyperMedia-$version";sha256=$exeHash;source_commit=$commit;source_repository='https://github.com/BDCrusher/HyperMedia';architecture=$Architecture}|ConvertTo-Json|Set-Content (Join-Path $setupInput 'build.json')
 & (Join-Path $root 'installer/Source/Build-HyperMediaSetup.ps1') -Latest $setupInput
 $qa=Get-Content -LiteralPath (Join-Path $root 'installer/Evidence/Setup verification.json') -Raw|ConvertFrom-Json
 if($qa.extracted_sha256 -ne $exeHash -or !$qa.verified -or !$qa.ui_controls -or $qa.live_installation){throw 'Setup QA mismatch'}
 $setup=Join-Path $dist "hypermedia-$version-x64-setup.exe"
 Copy-Item -LiteralPath $qa.setup -Destination $setup
 $setupSha=(Get-FileHash -LiteralPath $setup).Hash.ToLowerInvariant();$setupBytes=(Get-Item -LiteralPath $setup).Length
 if($setupSha -ne $qa.setup_sha256.ToLowerInvariant()){throw 'Installer checksum mismatch'}
 "$setupSha  $([IO.Path]::GetFileName($setup))"|Set-Content "$setup.sha256" -Encoding ascii
 Copy-Item -LiteralPath (Join-Path $root 'installer/Evidence/Setup verification.json') -Destination (Join-Path $evidence 'setup-qa.json')
}
$zip=Join-Path $dist "hypermedia-$version-$Architecture.zip"
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($pkg,$zip,[IO.Compression.CompressionLevel]::Optimal,$false)
$archive=[IO.Compression.ZipFile]::OpenRead($zip)
try{
 if(!$archive.GetEntry('hypermedia.exe') -or !($archive.Entries|Where-Object{$_.FullName.Replace('\','/') -eq 'Optional packs/hypermedia_lyrics.dll'})){throw 'ZIP lacks root hypermedia.exe or matching DLL'}
}finally{$archive.Dispose()}
$sha=(Get-FileHash -LiteralPath $zip).Hash.ToLowerInvariant()
"$sha  $([IO.Path]::GetFileName($zip))"|Set-Content "$zip.sha256" -Encoding ascii
[ordered]@{
 architecture=$Architecture;target=$Target;version=$version;commit=$commit;rust='1.101.0'
 verification='native-ci-functional-pass';zipSha256=$sha;zipBytes=(Get-Item -LiteralPath $zip).Length
 exeSha256=(Get-FileHash -LiteralPath $exe).Hash.ToLowerInvariant();lyricsSha256=$packSha;lyricsBytes=$packSize
 setupSha256=$setupSha;setupBytes=$setupBytes;scope='Native tests and VM GUI smoke; no real GPU or efficiency certification';optionalCodecs='External optional codec/model coverage not validated'
}|ConvertTo-Json|Set-Content (Join-Path $dist "hypermedia-$version-$Architecture.json")
"Native $Architecture compile, tests, application smoke and ZIP PASS: $sha"

