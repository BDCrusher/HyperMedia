[CmdletBinding()]
param([Parameter(Mandatory)][string]$Package,[Parameter(Mandatory)][string]$Evidence,[Parameter(Mandatory)][string]$Fixture)
$ErrorActionPreference='Stop'
if(!$env:GITHUB_ACTIONS){throw 'Do not run isolated cloud smoke against a personal desktop.'}
$Package=(Resolve-Path -LiteralPath $Package).Path
$Evidence=(Resolve-Path -LiteralPath $Evidence).Path
$Fixture=(Resolve-Path -LiteralPath $Fixture).Path
$work=Join-Path $env:RUNNER_TEMP ('HyperMedia-smoke-'+[guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
$addonRoot=Join-Path $work 'rustyfiles-addons'
$addonId=Join-Path $addonRoot 'hypermedia'
$addonVersion=Join-Path $addonId '1.0.0'
New-Item -ItemType Directory -Path $addonVersion -Force|Out-Null
Copy-Item -Path (Join-Path $Package '*') -Destination $addonVersion -Recurse
# Synthetic parent install manifest + documented RustyFiles theme file. No user data.
[ordered]@{version='1.0.0';exe='hypermedia.exe'}|ConvertTo-Json|Set-Content (Join-Path $addonId 'installed.json')
$look=Join-Path $addonRoot 'look.json'
[ordered]@{
 version=1;theme='dark';theme_setting='dark';language='en';accent='#29F7FF';font='Segoe UI Variable Text';text_percent=100;material='solid'
 glass=[ordered]@{frost=50;tint=50;refraction=50;saturation=50;surface=50}
 colors=[ordered]@{window='#202020FF';sidebar='#191919FF';content='#141414FF';card='#2C2C2C';text='#FFFFFFF0';text_secondary='#FFFFFFB3';text_tertiary='#FFFFFF75';border='#FFFFFF14';divider='#FFFFFF12';accent='#29F7FF';accent_text='#000000E6';hover='#FFFFFF0F';pressed='#FFFFFF1A';selection='#FFFFFF16';danger='#FF99A4'}
}|ConvertTo-Json -Depth 4|Set-Content $look
function Smoke([string]$name,[string]$exe,[string[]]$arguments,[string]$lookPath,[bool]$requireVideo=$false){
 $dir=Join-Path $work $name
 $profile=Join-Path $dir 'profile';$library=Join-Path $dir 'library'
 New-Item -ItemType Directory -Path $profile,"$library\Music","$library\Pictures","$library\Videos" -Force|Out-Null
 $trace=Join-Path $Evidence "$name.jsonl"
 $start=[Diagnostics.ProcessStartInfo]::new()
 $start.FileName=$exe;$start.WorkingDirectory=Split-Path $exe
 $start.UseShellExecute=$false;$start.CreateNoWindow=$true
 foreach($arg in $arguments){$start.ArgumentList.Add($arg)}
 $start.Environment['RUSTYFILES_CONFIG_DIR']=$profile
 $start.Environment['HYPERMEDIA_PROFILE']=$profile
 $start.Environment['RUSTYFILES_INSTANCE']="ci-$name-$([guid]::NewGuid().ToString('N'))"
 $start.Environment['RUSTYFILES_LOOK_INSTANCE']="ci-look-$name-$([guid]::NewGuid().ToString('N'))"
 $start.Environment['RUSTYFILES_DIALOG_OFF']='1'
 $start.Environment['DIRECTLOOK_MEDIA_TEST_LIBRARY']=$library
 $start.Environment['DIRECTLOOK_DIAGNOSTICS_OUT']=$trace
 $start.Environment['DIRECTLOOK_DIAGNOSTICS_SECONDS']='6'
 $start.Environment['RUSTYFILES_MUTE']='1'
 # Read the fixture's synthetic theme only; bare standalone has no host theme env.
 foreach($key in 'RUSTYFILES_LOOK','DIRECTLOOK_MEDIA_APPEARANCE_DIR'){[void]$start.Environment.Remove($key)}
 if($lookPath){$start.Environment['RUSTYFILES_LOOK']=$lookPath}
 $p=[Diagnostics.Process]::Start($start)
 try{
  $deadline=(Get-Date).AddSeconds(35)
  $last=$null
  do{
   Start-Sleep -Milliseconds 350
   $p.Refresh()
   if($p.HasExited){throw "$name exited before smoke completed: $($p.ExitCode)"}
   if(Test-Path -LiteralPath $trace){
    foreach($line in Get-Content -LiteralPath $trace -EA SilentlyContinue){
     try{$report=$line|ConvertFrom-Json;if($report.schema -ge 1){$last=$report}}catch{}
    }
   }
   if($last -and $last.elapsed_ms -ge 1000){
    $submissions=$last.metrics.'video.images_submitted_to_gpui'.count
    if(!$requireVideo -or $submissions -gt 0){
     [ordered]@{name=$name;guiDiagnostics=$true;videoSubmissions=$submissions;scope='VM GUI diagnostic; no physical frame/timing or hardware decoder proof'}|ConvertTo-Json -Compress|Write-Output
     return
    }
   }
  }while((Get-Date) -lt $deadline)
  throw "$name did not emit expected GUI diagnostics/video submissions"
 }finally{
  $p.Refresh()
  if(!$p.HasExited){[void]$p.CloseMainWindow();if(!$p.WaitForExit(2000)){$p.Kill();$p.WaitForExit()}}
  $p.Dispose()
 }
}
# Public bare app, then exact RustyFiles manifest dispatch, then video presentation.
Smoke 'standalone' (Join-Path $Package 'hypermedia.exe') @() ''
Smoke 'rustyfiles-addon' (Join-Path $addonVersion 'hypermedia.exe') @('--theme','dark','--lang','en') $look
Smoke 'video-open' (Join-Path $Package 'hypermedia.exe') @('--media',$Fixture) '' $true

