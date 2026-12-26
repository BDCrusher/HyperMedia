param([string]$Latest=(Join-Path $PSScriptRoot '..\..\ci-installer-input'),[switch]$CheckLayout)
$ErrorActionPreference='Stop'
$sourceDir=(Resolve-Path -LiteralPath $PSScriptRoot).Path
$root=(Resolve-Path -LiteralPath (Join-Path $sourceDir '..')).Path
$releases=Join-Path $root 'Releases'
$packages=Join-Path $root 'Packages'
$setupLatest=Join-Path $root 'Latest'
$evidence=Join-Path $root 'Evidence'
foreach($dir in @($releases,$packages,$setupLatest,$evidence)){
 if(!(Test-Path -LiteralPath $dir -PathType Container)){New-Item -ItemType Directory -Path $dir|Out-Null}
 $resolved=(Resolve-Path -LiteralPath $dir).Path
 if(!$resolved.StartsWith($root+'\',[StringComparison]::OrdinalIgnoreCase)-or ((Get-Item -LiteralPath $resolved).Attributes-band[IO.FileAttributes]::ReparsePoint)){throw "Unsafe setup path $resolved"}
}
$Latest=(Resolve-Path -LiteralPath $Latest).Path
$build=Get-Content -LiteralPath "$Latest\build.json" -Raw | ConvertFrom-Json
$hash=(Get-FileHash -LiteralPath "$Latest\directlook.exe").Hash.ToLowerInvariant()
if($hash -ne $build.sha256.ToLowerInvariant()){throw 'Latest checksum mismatch.'}
$version=(Get-Item -LiteralPath "$Latest\directlook.exe").VersionInfo.FileVersion
if($version -notmatch '^[0-9]+(\.[0-9]+){1,3}$'){throw 'Invalid version.'}
$version="$version-"+$hash.Substring(0,8)
$csc="$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
$icon=Join-Path $root '..\crates\rf-app\assets\directmedia.ico'
$common=@('/nologo','/target:winexe','/platform:x64','/optimize+','/reference:System.Windows.Forms.dll','/reference:System.Drawing.dll','/reference:System.IO.Compression.dll','/reference:System.Web.Extensions.dll','/reference:Microsoft.CSharp.dll',"/win32icon:$icon")
if($CheckLayout){
 foreach($p in @("$sourceDir\HyperMediaSetup.cs","$sourceDir\Catalog.json",$icon,"$Latest\Launch HyperMedia.exe","$setupLatest\HyperMedia Setup.exe")){if(!(Test-Path -LiteralPath $p -PathType Leaf)){throw "Missing $p"}}
 $existing=(Get-FileHash -LiteralPath "$setupLatest\HyperMedia Setup.exe").Hash
 [pscustomobject]@{StableHash=$hash;SetupHash=$existing;ReleaseFolder=$releases;PackageFolder=$packages;LatestSetup="$setupLatest\HyperMedia Setup.exe";SourceFolder=$sourceDir;EvidenceFolder=$evidence}
 return
}
$stage=Join-Path $root ("stage-"+[guid]::NewGuid().ToString('N'))
if(!$stage.StartsWith($root+'\',[StringComparison]::OrdinalIgnoreCase)){throw 'Invalid stage.'}
New-Item -ItemType Directory -Path $stage | Out-Null
try {
  $version | Set-Content -LiteralPath "$sourceDir\Version.txt" -Encoding UTF8
  & $csc @common "/resource:$sourceDir\Version.txt,Version.txt" "/resource:$Latest\build.json,CurrentBuild.json" "/out:$stage\HyperMedia Maintenance.exe" "$sourceDir\HyperMediaSetup.cs"
  if($LASTEXITCODE -ne 0){throw 'Maintenance build failed.'}
  Copy-Item -LiteralPath "$Latest\directlook.exe" -Destination "$stage\directlook.exe"
  & $csc /nologo /target:winexe /platform:x64 /optimize+ /reference:System.Windows.Forms.dll "/win32icon:$icon" "/out:$stage\hypermedia.exe" "$sourceDir\InstalledHyperMediaLauncher.cs"
  if($LASTEXITCODE-ne 0){throw 'Installed launcher build failed.'}
  Copy-Item -LiteralPath "$stage\hypermedia.exe" -Destination "$stage\Launch DirectLook Media.exe"
  # Actual standalone launcher execution without development workspace.
  $probeRoot=Join-Path $stage 'launcher-qa'
  $probeApp=Join-Path $probeRoot 'app';New-Item -ItemType Directory -Path $probeApp -Force|Out-Null
  & $csc /nologo /target:winexe /platform:x64 "/out:$probeApp\HyperMedia Player.exe" "$sourceDir\InstalledLauncherProbe.cs"
  if($LASTEXITCODE-ne 0){throw 'Installed launcher probe compile failed.'}
  Copy-Item -LiteralPath "$stage\hypermedia.exe" -Destination "$probeApp\hypermedia.exe"
  $testFile=Join-Path $probeApp 'sample with spaces & symbols.png'
  [IO.File]::WriteAllText($testFile,'probe')
  $lp=Start-Process -FilePath "$probeApp\hypermedia.exe" -ArgumentList ('"'+$testFile+'"') -PassThru -Wait -WindowStyle Hidden
  $resultPath=Join-Path $probeApp 'launcher-probe.txt'
  for($retry=0;$retry-lt 30 -and !(Test-Path -LiteralPath $resultPath);$retry++){Start-Sleep -Milliseconds 100}
  if($lp.ExitCode-ne 0-or !(Test-Path -LiteralPath $resultPath)){throw 'Standalone launcher did not run its sibling executable.'}
  $result=Get-Content -LiteralPath $resultPath
  if($result.Count-lt 6-or $result[0]-ne '--media'-or $result[1]-ne $testFile-or $result[2]-ne $probeApp-or $result[3]-ne (Join-Path $probeRoot 'media-ui\format-support\state')-or $result[4]-ne 'directlook-format-support-preview'){throw "Standalone launcher arguments/state mismatch: $($result -join '|')"}
  $resolvedProbe=(Resolve-Path -LiteralPath $probeRoot).Path
  if($resolvedProbe-ne $probeRoot-or !$resolvedProbe.StartsWith($stage+'\',[StringComparison]::OrdinalIgnoreCase)){throw 'Unsafe launcher test path'}
  Remove-Item -LiteralPath $resolvedProbe -Recurse -Force
  Get-ChildItem -LiteralPath $Latest -File | Where-Object {$_.Extension -in '.txt','.md','.ps1','.json'} | ForEach-Object {Copy-Item -LiteralPath $_.FullName -Destination $stage}
  if(Test-Path -LiteralPath "$Latest\Third-party notices"){Copy-Item -LiteralPath "$Latest\Third-party notices" -Destination $stage -Recurse}
  $lic=Join-Path $root '..\LICENSE'
  if(Test-Path -LiteralPath $lic){Copy-Item -LiteralPath $lic -Destination "$stage\RustyFiles-LICENSE.txt"}
  # Local-only optional pack is a separate dormant DLL, not a core file.
  # It becomes active only via the player settings' explicit Install local pack action.
  $optionalSource=Join-Path $Latest 'Optional packs'
  $optionalVerified=$null
  if(Test-Path -LiteralPath "$optionalSource\manifest.json" -PathType Leaf){
    $optional=Get-Content -LiteralPath "$optionalSource\manifest.json" -Raw|ConvertFrom-Json
    if($optional.file -ne 'hypermedia_lyrics.dll' -or $optional.sha256 -notmatch '^[a-fA-F0-9]{64}$' -or [long]$optional.bytes -le 0){throw 'Invalid lyrics pack manifest'}
    $optionalDll=Join-Path $optionalSource 'hypermedia_lyrics.dll'
    if(!(Test-Path -LiteralPath $optionalDll -PathType Leaf)-or (Get-Item -LiteralPath $optionalDll).Length-ne[long]$optional.bytes-or (Get-FileHash -LiteralPath $optionalDll).Hash-ne$optional.sha256){throw 'Local lyrics pack verification failed'}
    $packStage=Join-Path $stage 'Optional packs'
    New-Item -ItemType Directory -Path $packStage|Out-Null
    Copy-Item -LiteralPath $optionalDll,"$optionalSource\manifest.json" -Destination $packStage
    $optionalVerified=$optional.sha256.ToLowerInvariant()
  }
  $core=[ordered]@{}
  foreach($file in @('directlook.exe','hypermedia.exe','Launch DirectLook Media.exe','HyperMedia Maintenance.exe')){$core[$file]=(Get-FileHash -LiteralPath (Join-Path $stage $file)).Hash.ToLowerInvariant()}
  $core|ConvertTo-Json|Set-Content -LiteralPath "$stage\installed-core.json" -Encoding UTF8
  @("HyperMedia installation",$version) | Set-Content -LiteralPath "$stage\.hypermedia-setup" -Encoding UTF8
  $zip=Join-Path $packages ("payload-stage-"+[guid]::NewGuid().ToString("N")+".zip")
  if(Test-Path -LiteralPath $zip){Remove-Item -LiteralPath $zip}
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  [IO.Compression.ZipFile]::CreateFromDirectory($stage,$zip,[IO.Compression.CompressionLevel]::Fastest,$false)
  $catalog=Join-Path $sourceDir 'Catalog.json'
  if(!(Test-Path -LiteralPath $catalog)){throw 'Missing verified upstream catalog snapshot.'}
  $out=Join-Path $stage "HyperMedia-Setup-$($hash.Substring(0,8)).exe"
  & $csc @common "/resource:$sourceDir\Version.txt,Version.txt" "/resource:$Latest\build.json,CurrentBuild.json" "/resource:$zip,Payload.zip" "/resource:$catalog,Catalog.json" "/out:$out" "$sourceDir\HyperMediaSetup.cs"
  if($LASTEXITCODE -ne 0){throw 'Setup build failed.'}
  $test=Join-Path ([IO.Path]::GetTempPath()) ("HyperMedia-Setup-QA-"+[guid]::NewGuid().ToString('N'))
  $proc=Start-Process -FilePath $out -ArgumentList @('--verify-payload',('"' + $test + '"')) -PassThru -Wait -WindowStyle Hidden
  if($proc.ExitCode -ne 0){throw "Payload verify failed ($($proc.ExitCode))."}
  $actual=(Get-FileHash -LiteralPath "$test\directlook.exe").Hash.ToLowerInvariant()
  if($actual -ne $hash){throw 'Extracted executable mismatch.'}
  if($optionalVerified){$extractedPack=Join-Path $test "Optional packs\hypermedia_lyrics.dll";if(!(Test-Path -LiteralPath $extractedPack)-or (Get-FileHash -LiteralPath $extractedPack).Hash.ToLowerInvariant()-ne$optionalVerified){throw "Extracted optional lyrics pack mismatch"}}
  $modeTest=Join-Path ([IO.Path]::GetTempPath()) ("HyperMedia-Setup-Modes-"+[guid]::NewGuid().ToString('N'))
  $modeProc=Start-Process -FilePath $out -ArgumentList @('--verify-modes',('"' + $modeTest + '"')) -PassThru -Wait -WindowStyle Hidden
  if($modeProc.ExitCode -ne 0){if(Test-Path -LiteralPath "$modeTest\ERROR.txt"){Get-Content -LiteralPath "$modeTest\ERROR.txt"};throw "Mode verification failed ($($modeProc.ExitCode))."}
  $modeResult=Get-Content -LiteralPath "$modeTest\PASS.txt" -Raw
  $controlEvidence=Join-Path ([IO.Path]::GetTempPath()) ("HyperMedia-Setup-Controls-"+[guid]::NewGuid().ToString('N')+'.txt')
  $pc=Start-Process -FilePath $out -ArgumentList @('--verify-controls',('"' + $controlEvidence + '"')) -PassThru -Wait -WindowStyle Hidden
  if($pc.ExitCode-ne 0 -or !(Test-Path -LiteralPath $controlEvidence)){if(Test-Path -LiteralPath ($controlEvidence+'.error.txt')){Get-Content -LiteralPath ($controlEvidence+'.error.txt')};throw 'Installer UI control checks failed.'}
  $controlResult=Get-Content -LiteralPath $controlEvidence -Raw
  $matEvidence=Join-Path ([IO.Path]::GetTempPath()) ("HyperMedia-Setup-Materials-"+[guid]::NewGuid().ToString('N')+'.txt')
  $pm=Start-Process -FilePath $out -ArgumentList @('--verify-materials',('"' + $matEvidence + '"')) -PassThru -Wait -WindowStyle Hidden
  if($pm.ExitCode-ne 0 -or !(Test-Path -LiteralPath $matEvidence)){throw 'Installer material checks failed.'}
  $materialResult=Get-Content -LiteralPath $matEvidence -Raw
  # Only publish after every isolated verification has passed.
  $setupHash=(Get-FileHash -LiteralPath $out).Hash
  $release=Join-Path $releases "HyperMedia-Setup-$($hash.Substring(0,8)).exe"
  if((Test-Path -LiteralPath $release) -and (Get-FileHash -LiteralPath $release).Hash-ne$setupHash){
    $release=Join-Path $releases "HyperMedia-Setup-$($hash.Substring(0,8))-$($setupHash.Substring(0,8).ToLowerInvariant()).exe"
  }
  if(!(Test-Path -LiteralPath $release)){Copy-Item -LiteralPath $out -Destination $release}
  if((Get-FileHash -LiteralPath $release).Hash-ne$setupHash){throw 'Archived release checksum mismatch'}
  $packageHash=(Get-FileHash -LiteralPath $zip).Hash
  $package=Join-Path $packages "HyperMedia-payload-$($hash.Substring(0,8)).zip"
  if((Test-Path -LiteralPath $package) -and (Get-FileHash -LiteralPath $package).Hash-ne$packageHash){
    $package=Join-Path $packages "HyperMedia-payload-$($hash.Substring(0,8))-$($packageHash.Substring(0,8).ToLowerInvariant()).zip"
  }
  if(!(Test-Path -LiteralPath $package)){Move-Item -LiteralPath $zip -Destination $package}
  if((Get-FileHash -LiteralPath $package).Hash-ne$packageHash){throw 'Archived package checksum mismatch'}
  $canonical=Join-Path $setupLatest 'HyperMedia Setup.exe'
  if(!(Test-Path -LiteralPath $canonical) -or (Get-FileHash -LiteralPath $canonical).Hash-ne$setupHash){
    if(Test-Path -LiteralPath $canonical){
      $prior=(Get-FileHash -LiteralPath $canonical).Hash
      $found=$false;foreach($file in (Get-ChildItem -LiteralPath $releases -File -Filter 'HyperMedia-Setup-*.exe')){if((Get-FileHash -LiteralPath $file.FullName).Hash-eq$prior){$found=$true;break}}
      if(!$found){throw 'Existing setup is not backed up in Releases; not replacing it'}
    }
    $newLink=Join-Path $setupLatest ("setup-"+[guid]::NewGuid().ToString('N')+".tmp")
    try{
      New-Item -ItemType HardLink -Path $newLink -Target $release|Out-Null
      if(Test-Path -LiteralPath $canonical){[IO.File]::Replace($newLink,$canonical,[NullString]::Value)}else{[IO.File]::Move($newLink,$canonical)}
    }finally{if(Test-Path -LiteralPath $newLink){Remove-Item -LiteralPath $newLink -Force}}
  }
  if((Get-FileHash -LiteralPath $canonical).Hash-ne$setupHash){throw 'Latest setup verification failed'}
  if((Test-Path -LiteralPath $zip) -and $zip.StartsWith($packages+"\payload-stage-",[StringComparison]::OrdinalIgnoreCase)){Remove-Item -LiteralPath $zip -Force}
  $out=$release;$zip=$package
  $qa=[ordered]@{source=$Latest;stable_sha256=$hash;version=$version;setup=$out;latest_setup=$canonical;setup_sha256=(Get-FileHash -LiteralPath $out).Hash;setup_bytes=(Get-Item -LiteralPath $out).Length;payload_bytes=(Get-Item -LiteralPath $zip).Length;extracted_sha256=$actual;optional_lyrics_sha256=$optionalVerified;verified=$modeResult;ui_controls=$controlResult;native_materials=$materialResult;live_installation=$false;checked=(Get-Date).ToString('o')}
  $qa|ConvertTo-Json|Set-Content -LiteralPath "$evidence\Setup verification.json" -Encoding UTF8
  if((Resolve-Path -LiteralPath $test).Path -eq $test -and $test.StartsWith([IO.Path]::GetTempPath(),[StringComparison]::OrdinalIgnoreCase)){Remove-Item -LiteralPath $test -Recurse -Force}
  if((Resolve-Path -LiteralPath $modeTest).Path -eq $modeTest -and $modeTest.StartsWith([IO.Path]::GetTempPath(),[StringComparison]::OrdinalIgnoreCase)){Remove-Item -LiteralPath $modeTest -Recurse -Force}
  $qa|ConvertTo-Json
} finally {
  if($zip -and $zip.StartsWith($packages+"\payload-stage-",[StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $zip)){Remove-Item -LiteralPath $zip -Force}
  if(Test-Path -LiteralPath $stage){$resolved=(Resolve-Path -LiteralPath $stage).Path;if($resolved -eq $stage -and $resolved.StartsWith($root+'\stage-',[StringComparison]::OrdinalIgnoreCase)){Remove-Item -LiteralPath $stage -Recurse -Force}}
}





