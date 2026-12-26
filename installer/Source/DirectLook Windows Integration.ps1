param([Parameter(Mandatory)][ValidateSet('Defaults','CleanupLegacy','RefreshBrand','Enable','Sync','Restore')][string]$Action)
$ErrorActionPreference='Stop'
trap {
    [Console]::Error.WriteLine("DIRECTLOOK_SETUP: " + $_.Exception.Message)
    exit 1
}
Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1')
Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Management\Microsoft.PowerShell.Management.psd1')
$latest=$PSScriptRoot
$source=Join-Path $latest 'directlook.exe'
function Hash($p) {
    $stream=[IO.File]::OpenRead($p)
    $digest=[Security.Cryptography.SHA256]::Create()
    try { [BitConverter]::ToString($digest.ComputeHash($stream)).Replace('-','') }
    finally { $digest.Dispose(); $stream.Dispose() }
}
function Plain($p,$mustExist=$true) {
    if (!(Test-Path -LiteralPath $p)) {
        if ($mustExist) { throw "Missing: $p" }
        return
    }
    if ((Get-Item -LiteralPath $p -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Linked installations are not supported by this setup.'
    }
}
function AtomicText($path,$data) {
    $tmp=$path+'.'+[guid]::NewGuid().ToString('N')+'.tmp'
    try {
        [IO.File]::WriteAllText($tmp,($data | ConvertTo-Json -Compress))
        if (Test-Path -LiteralPath $path) { [IO.File]::Replace($tmp,$path,[NullString]::Value) }
        else { [IO.File]::Move($tmp,$path) }
    } finally { if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp } }
}
function VerifiedBuild {
    Plain $latest
    Plain $source
    $m=Get-Content -LiteralPath (Join-Path $latest 'build.json') -Raw | ConvertFrom-Json
    $h=Hash $source
    if ($m.sha256 -ne $h) { throw 'The Latest build does not match its release manifest.' }
    return $h
}
function NotifyAssociations {
    Add-Type 'using System; using System.Runtime.InteropServices; public static class DLNotify { [DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, IntPtr a, IntPtr b); }'
    [DLNotify]::SHChangeNotify(0x08000000,0,[IntPtr]::Zero,[IntPtr]::Zero)
}
function RegistrationSource {
    $h=VerifiedBuild
    $branded=Join-Path $latest 'HyperMedia Player.exe'
    if (Test-Path -LiteralPath $branded -PathType Leaf) {
        Plain $branded
        if ((Hash $branded) -ne $h) { throw 'The branded HyperMedia executable does not match its release manifest.' }
        return $branded
    }
    return $source
}
function Defaults {
    $registrationSource=RegistrationSource
    $extensions=@($env:DIRECTLOOK_ASSOC_EXTENSIONS -split ',' | Sort-Object -Unique)
    if (!$extensions.Count -or @($extensions | Where-Object {$_ -notmatch '^[a-z0-9]{2,8}$'}).Count) { throw 'Invalid media format list.' }
    $root=[Microsoft.Win32.Registry]::CurrentUser
    $prog='BDCrusher.DirectLookMedia.Default'
    $name='HyperMedia'
    $cap='Software\BDCrusher\DirectLookMedia\Capabilities'
    function WriteValue($key,$valueName,$value) {
        $k=$root.CreateSubKey($key)
        try { $k.SetValue($valueName,$value,[Microsoft.Win32.RegistryValueKind]::String) }
        finally { $k.Dispose() }
    }
    $registered=$root.OpenSubKey('Software\RegisteredApplications')
    if ($registered) {
        try {
            $existing=$registered.GetValue($name)
            if ($existing -and $existing -ne $cap) { throw 'Another program already uses the HyperMedia registration name.' }
        } finally { $registered.Dispose() }
    }
    $type="Software\Classes\$prog"
    WriteValue $type '' $name
    WriteValue "$type\DefaultIcon" '' ('"'+$registrationSource+'",0')
    WriteValue "$type\shell\open\command" '' ('"'+$registrationSource+'" --media-default-open "%1"')
    WriteValue $cap 'ApplicationName' $name
    WriteValue $cap 'ApplicationDescription' 'Open photos, video and audio in HyperMedia.'
    WriteValue $cap 'ApplicationIcon' ('"'+$registrationSource+'",0')
    $associations=$root.CreateSubKey("$cap\FileAssociations")
    try {
        foreach ($old in $associations.GetValueNames()) {
            if ($old.TrimStart('.') -notin $extensions) { $associations.DeleteValue($old,$false) }
        }
        foreach ($ext in $extensions) { $associations.SetValue(".$ext",$prog,[Microsoft.Win32.RegistryValueKind]::String) }
    } finally { $associations.Dispose() }
    foreach ($ext in $extensions) {
        WriteValue "Software\Classes\.$ext\OpenWithProgids" $prog ''
    }
    WriteValue 'Software\RegisteredApplications' $name $cap
    $null=RefreshBrand
    # Distinguish the two choices while users move defaults to the current app.
    # Do not create an old entry on a fresh install or change any launch command.
    $legacyPath='Software\Classes\BDCrusher.DirectLookMedia.Player'
    $legacyApp='Software\Classes\Applications\DirectLook Open.exe'
    $legacyExe=[IO.Path]::GetFullPath((Join-Path $latest '..\Shell Integration\DirectLook Open.exe'))
    $oldType=$root.OpenSubKey($legacyPath)
    $oldApp=$root.OpenSubKey($legacyApp)
    try {
        if ($oldType -and $oldApp -and $oldType.GetValue('DirectLookMediaOwner') -eq $legacyExe -and $oldApp.GetValue('DirectLookMediaOwner') -eq $legacyExe) {
            $oldName='HyperMedia (legacy launcher)'
            WriteValue $legacyPath '' $oldName
            WriteValue "$legacyPath\Application" 'ApplicationName' $oldName
            WriteValue $legacyApp 'FriendlyAppName' $oldName
        }
    } finally { if ($oldType) { $oldType.Dispose() }; if ($oldApp) { $oldApp.Dispose() } }
    NotifyAssociations
    Start-Process ('ms-settings:defaultapps?registeredAppUser='+[uri]::EscapeDataString($name))
    "Registered $($extensions.Count) media file types. Choose HyperMedia in Windows Settings."
}
function CleanupLegacy {
    $null=VerifiedBuild
    $root=[Microsoft.Win32.Registry]::CurrentUser
    $classes=[Microsoft.Win32.Registry]::ClassesRoot
    $legacy='BDCrusher.DirectLookMedia.Player'
    $oldApp='Applications\DirectLook Open.exe'
    $aliases=@($legacy,$oldApp)
    $canonical='BDCrusher.DirectLookMedia.Default'
    $cap='Software\BDCrusher\DirectLookMedia\Capabilities'
    $launcher=[IO.Path]::GetFullPath((Join-Path $latest '..\Shell Integration\DirectLook Open.exe'))
    $owned=@()
    try {
        foreach($alias in $aliases) {
            $k=$root.OpenSubKey("Software\Classes\$alias",$true)
            if (!$k) { continue }
            $owned+=[pscustomobject]@{Alias=$alias;Key=$k}
            if ($k.GetValue('DirectLookMediaOwner') -ne $launcher) { throw 'The old entry is not owned by this installation. Nothing was removed.' }
        }
        if (!$owned.Count) { 'There is no old DirectLook entry from this installation to remove.'; return }
        $next=$root.OpenSubKey("Software\Classes\$canonical\shell\open\command")
        $registered=$root.OpenSubKey('Software\RegisteredApplications')
        try {
            if (!$next -or $next.GetValue('') -notin @(('"'+$source+'" --media-default-open "%1"'),('"'+(RegistrationSource)+'" --media-default-open "%1"')) -or !$registered -or $registered.GetValue('HyperMedia') -ne $cap) {
                throw 'Register HyperMedia with Open Windows Default apps first. Nothing was removed.'
            }
        } finally { if ($next) {$next.Dispose()}; if ($registered) {$registered.Dispose()} }
        Add-Type @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class DLDefaultCommand {
    [DllImport("shlwapi.dll", CharSet=CharSet.Unicode, EntryPoint="AssocQueryStringW")]
    private static extern int Query(uint flags, uint kind, string extension, string verb, StringBuilder value, ref uint length);
    public static string Open(string extension) {
        uint n = 0;
        Query(0, 1, extension, "open", null, ref n);
        if (n == 0 || n > 32768) return null;
        var b = new StringBuilder((int)n);
        return Query(0, 1, extension, "open", b, ref n) == 0 ? b.ToString() : null;
    }
}
'@
        $oldCommand='"'+$launcher+'"'
        $choices=$root.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts')
        $active=@()
        $extensionKeys=@($classes.GetSubKeyNames() | Where-Object { $_.StartsWith('.') })
        if ($choices) { $extensionKeys+=@($choices.GetSubKeyNames()) }
        try {
            foreach ($ext in @($extensionKeys | Sort-Object -Unique)) {
                $id=$null
                if ($choices) {
                    foreach ($rel in @('UserChoiceLatest\ProgId','UserChoice')) {
                        $choice=$choices.OpenSubKey("$ext\$rel")
                        if ($choice) {
                            try { $id=$choice.GetValue('ProgId') } finally { $choice.Dispose() }
                            if ($id) { break }
                        }
                    }
                }
                if (!$id) {
                    $type=$classes.OpenSubKey($ext)
                    if ($type) { try {$id=$type.GetValue('')} finally {$type.Dispose()} }
                }
                $effective=[DLDefaultCommand]::Open($ext)
                if ($id -in $aliases -or ($effective -and $effective.StartsWith($oldCommand,[StringComparison]::OrdinalIgnoreCase))) { $active+=$ext }
            }
        } finally { if ($choices) { $choices.Dispose() } }
        if ($active.Count) {
            $examples=($active | Select-Object -First 5) -join ', '
            throw "The old entry still opens $($active.Count) file types ($examples). Use Open Windows Default apps, then switch them from the legacy launcher to HyperMedia. Nothing was removed."
        }
        # Clean up only entries written by our older launcher, never Explorer's protected choices.
        foreach ($ext in @($extensionKeys | Sort-Object -Unique)) {
            $key=$root.OpenSubKey("Software\Classes\$ext\OpenWithProgids",$true)
            if ($key) { try { $key.DeleteValue($legacy,$false) } finally { $key.Dispose() } }
        }
        foreach($entry in $owned) {
            $entry.Key.Dispose()
            $root.DeleteSubKeyTree("Software\Classes\$($entry.Alias)",$false)
        }
        NotifyAssociations
        'Removed the unused DirectLook entry. Current defaults and the Space preview were not changed.'
    } finally { foreach ($entry in $owned) { $entry.Key.Dispose() } }
}
# Rename only registrations owned by this exact player. Do not change ProgIDs,
# extension lists, default choices, launcher paths, or the RustyFiles preview.
function RefreshBrand {
    $null=VerifiedBuild
    $root=[Microsoft.Win32.Registry]::CurrentUser
    $cap='Software\BDCrusher\DirectLookMedia\Capabilities'
    $reg='Software\RegisteredApplications'
    $canonical='Software\Classes\BDCrusher.DirectLookMedia.Default'
    $legacy='Software\Classes\BDCrusher.DirectLookMedia.Player'
    $legacyApp='Software\Classes\Applications\DirectLook Open.exe'
    $legacyExe=[IO.Path]::GetFullPath((Join-Path $latest '..\Shell Integration\DirectLook Open.exe'))
    $expected=@(('"'+$source+'" --media-default-open "%1"'),('"'+(RegistrationSource)+'" --media-default-open "%1"'))
    $expectedLegacy='"'+$legacyExe+'" "%1"'
    function Read-BrandValue($path,$name) {
        $k=$root.OpenSubKey($path)
        if ($k) { try { return $k.GetValue($name) } finally { $k.Dispose() } }
    }
    function Set-BrandValue($path,$name,$value) {
        $k=$root.OpenSubKey($path,$true)
        if (!$k) { throw "Missing expected HyperMedia registration: $path" }
        try { $k.SetValue($name,$value,[Microsoft.Win32.RegistryValueKind]::String) } finally { $k.Dispose() }
    }
    $oldNames=@('DirectLook Media','DirectMedia') | Where-Object { (Read-BrandValue $reg $_) -eq $cap }
    $new=Read-BrandValue $reg 'HyperMedia'
    if ($new -and $new -ne $cap) { throw 'Another program already uses the HyperMedia registration name.' }
    $registered=0
    if ((Read-BrandValue "$canonical\shell\open\command" '') -in $expected -and ($oldNames -or $new -eq $cap)) {
        Set-BrandValue $canonical '' 'HyperMedia'
        Set-BrandValue $cap 'ApplicationName' 'HyperMedia'
        Set-BrandValue $cap 'ApplicationDescription' 'Open photos, video and audio in HyperMedia.'
        Set-BrandValue $reg 'HyperMedia' $cap
        if ($oldNames) {
            $k=$root.OpenSubKey($reg,$true)
            try { foreach ($oldName in $oldNames) { $k.DeleteValue($oldName,$false) } } finally { $k.Dispose() }
        }
        $registered=1
    }
    $legacyCount=0
    if ((Read-BrandValue $legacy 'DirectLookMediaOwner') -eq $legacyExe -and
        (Read-BrandValue $legacyApp 'DirectLookMediaOwner') -eq $legacyExe -and
        (Read-BrandValue "$legacy\shell\open\command" '') -eq $expectedLegacy -and
        (Read-BrandValue "$legacyApp\shell\open\command" '') -eq $expectedLegacy) {
        Set-BrandValue $legacy '' 'HyperMedia (legacy launcher)'
        Set-BrandValue "$legacy\Application" 'ApplicationName' 'HyperMedia (legacy launcher)'
        Set-BrandValue $legacyApp 'FriendlyAppName' 'HyperMedia (legacy launcher)'
        $legacyCount=1
    }
    $menuCount=0
    $sfa=$root.OpenSubKey('Software\Classes\SystemFileAssociations')
    if ($sfa) {
        try {
            foreach ($ext in $sfa.GetSubKeyNames()) {
                if ($ext -notmatch '^\.[a-z0-9]{2,8}$') { continue }
                $verb="Software\Classes\SystemFileAssociations\$ext\shell\BDCrusher.DirectLookMedia"
                if ((Read-BrandValue "$verb\command" '') -ne $expectedLegacy) { continue }
                Set-BrandValue $verb '' 'Open with HyperMedia'
                $menuCount++
            }
        } finally { $sfa.Dispose() }
    }
    NotifyAssociations
    "Renamed HyperMedia entries: defaults app $registered, legacy launcher $legacyCount, context menus $menuCount."
}
if ($Action -eq 'RefreshBrand') { RefreshBrand; return }
if ($Action -eq 'CleanupLegacy') { CleanupLegacy; return }
if ($Action -eq 'Defaults') { Defaults; return }

$base=Join-Path $env:LOCALAPPDATA 'rustyfiles'
$install=Join-Path $base 'current'
$marker=Join-Path $base 'directlook-media-pairing.json'
if ($Action -eq 'Sync' -and !(Test-Path -LiteralPath $marker)) { return }
Plain $base
Plain $install
$dest=Join-Path $install 'directlook.exe'
$manager=Join-Path $install 'rustyfiles.exe'
$backup=Join-Path $base 'directlook-media-original.exe'
$route=Join-Path $install 'directlook-media-route.json'
Plain $dest
Plain $manager
foreach ($f in @($backup,$marker,$route)) { Plain $f $false }
$lock=[Threading.Mutex]::new($false,'Local\BDCrusher.DirectLookMedia.Pairing')
$held=$false
$stage=Join-Path $install ('directlook-'+[guid]::NewGuid().ToString('N')+'.tmp')
try {
    try { $held=$lock.WaitOne(0) } catch [Threading.AbandonedMutexException] { $held=$true }
    if (!$held) { throw 'Another preview setup is running.' }
    $managerHash=Hash $manager
    $current=Hash $dest
    $record=$null
    if (Test-Path -LiteralPath $marker) {
        $record=Get-Content -LiteralPath $marker -Raw | ConvertFrom-Json
        if ($record.source -ne $source -or $record.manager -ne $managerHash) {
            throw 'RustyFiles or the Media location changed. No files were replaced.'
        }
        if ($record.preview -ne $current -or $record.original -ne (Hash $backup) -or $record.route -ne (Hash $route)) {
            throw 'The preview or its backup changed outside setup. No files were replaced.'
        }
    }
    if ($Action -eq 'Restore' -and !$record) { throw 'There is no preview backup made by this setting.' }
    if ($Action -ne 'Restore') { $wanted=VerifiedBuild } else { $wanted=$record.original }
    if ($record -and $current -eq $wanted) { 'RustyFiles preview is already up to date.'; return }
    if (!$record) {
        # Only explicitly tested stock pairings may be replaced.
        $known=@{
            '8463C0D89D023A529C6EE01FA5CE808040EEEC73CD2CC2E6377A56C1BC419DB3'='1E44FA9EF0252EDFA20F21063166926BE5ECA7335CFD6D52C07D576B8F377853'
            'F945EABE16E2D3443CC31A87CD46A3A50EA3E982C8358561C6247BAA0C07A3D4'='1601712C0B8F16FFE88D5D3A56D6BA573F0EE7B8FCB31F74B9DCFB272674FB32'
        }
        if ($known[$managerHash] -ne $current) { throw 'This exact RustyFiles and stock preview pair has not been verified. No files were replaced.' }
        if ((Test-Path -LiteralPath $backup) -or (Test-Path -LiteralPath $route)) { throw 'A previous preview setup or backup already exists. Nothing was overwritten.' }
    }
    foreach ($p in @(Get-Process -Name rustyfiles,directlook -ErrorAction SilentlyContinue)) {
        if ($p.Path -in @($manager,$dest)) { throw 'Exit RustyFiles (including its tray icon) and close its Space preview, then try again. HyperMedia can stay open.' }
    }
    if ($Action -eq 'Restore') { $inputFile=$backup } else { $inputFile=$source }
    Copy-Item -LiteralPath $inputFile -Destination $stage
    if ((Hash $stage) -ne $wanted -or (Hash $dest) -ne $current -or (Hash $manager) -ne $managerHash) {
        throw 'An executable changed during setup. Try again.'
    }
    if ($Action -eq 'Restore') {
        [IO.File]::Replace($stage,$dest,[NullString]::Value)
        if ((Hash $dest) -ne $wanted) { throw 'Could not verify the restored stock preview.' }
        Remove-Item -LiteralPath $route,$marker,$backup
        'Restored the original RustyFiles preview. Open RustyFiles again.'
        return
    }
    $newRoute=$false
    $newBackup=$false
    $replaced=$false
    try {
        if (!$record) {
            [IO.File]::Copy($dest,$backup,$false)
            $newBackup=$true
            if ((Hash $backup) -ne $current) { throw 'Could not verify the stock preview backup.' }
            $state=Join-Path (Split-Path -Parent $latest) 'media-ui\format-support\state'
            AtomicText $route @{executable=$source;state=$state;instance='directlook-format-support-preview'}
            $newRoute=$true
        }
        $previous=$stage+'.rollback'
        [IO.File]::Replace($stage,$dest,$previous)
        $replaced=$true
        if ((Hash $dest) -ne $wanted) { throw 'Could not verify the installed preview.' }
        $stock=if ($record) { $record.original } else { $current }
        AtomicText $marker @{source=$source;manager=$managerHash;original=$stock;preview=$wanted;route=(Hash $route)}
    } catch {
        if ($replaced) { [IO.File]::Replace($previous,$dest,[NullString]::Value) }
        if ($newRoute) { Remove-Item -LiteralPath $route }
        if ($newBackup) { Remove-Item -LiteralPath $backup }
        throw
    }
    if (Test-Path -LiteralPath $previous) { Remove-Item -LiteralPath $previous -ErrorAction SilentlyContinue }
    'HyperMedia is paired with RustyFiles. Open RustyFiles again to use it with Space.'
} finally {
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -ErrorAction SilentlyContinue }
    if ($held) { $lock.ReleaseMutex() }
    $lock.Dispose()
}
