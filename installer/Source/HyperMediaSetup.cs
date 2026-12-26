using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Reflection;
using System.Security.Cryptography;
using System.Text;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32;

[assembly: AssemblyTitle("HyperMedia Setup")]
[assembly: AssemblyProduct("HyperMedia")]
[assembly: AssemblyDescription("HyperMedia installer and maintenance")]
[assembly: AssemblyVersion("1.0.8.0")]

static class Setup {
    static string Local=Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
    static string AppRoot=Path.Combine(Local,"HyperMedia");
    static string AddonRoot=Path.Combine(Local,@"rustyfiles-addons\hypermedia");
    static string CatalogRoot=Path.Combine(Local,"HyperMedia Add-on Catalog");
    static string Programs=Environment.GetFolderPath(Environment.SpecialFolder.Programs);
    static string Desktop=Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
    static bool TestMode;
    const string PlayerName="HyperMedia Player.exe";
    [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)]static extern bool CreateHardLink(string newFile,string existingFile,IntPtr reserved);
    static readonly bool AddonAvailable=false; // Re-enable only when the integration is supported.
    static readonly string UninstallKey=@"Software\Microsoft\Windows\CurrentVersion\Uninstall\HyperMedia.";
    static readonly JavaScriptSerializer Json=new JavaScriptSerializer { MaxJsonLength=1024*1024 };
    static Color Bg, Card, Ink, Muted, Accent, AccentInk, Border, Hover, Selected;
    static bool Dark=true; static string Backdrop="solid";
    static string Version {get {return ReadResource("Version.txt").Trim();}}
    static string Exe {get {return Assembly.GetExecutingAssembly().Location;}}
    static string ReadResource(string name) {using(var s=Assembly.GetExecutingAssembly().GetManifestResourceStream(name)){if(s==null)throw new InvalidOperationException("Missing package resource: "+name);using(var r=new StreamReader(s,Encoding.UTF8))return r.ReadToEnd();}}
    static Stream Payload(){var s=Assembly.GetExecutingAssembly().GetManifestResourceStream("Payload.zip");if(s==null)throw new InvalidOperationException("This is the maintenance helper, not the installer.");return s;}
    static void WriteText(string path,string data){File.WriteAllText(path,data,new UTF8Encoding(false));}
    static string Hash(string path){using(var s=File.OpenRead(path))using(var sha=SHA256.Create())return BitConverter.ToString(sha.ComputeHash(s)).Replace("-","").ToLowerInvariant();}
    static void Guard(string root,string path) {
        var r=Path.GetFullPath(root).TrimEnd(Path.DirectorySeparatorChar);
        var p=Path.GetFullPath(path);
        if(!p.StartsWith(r+Path.DirectorySeparatorChar,StringComparison.OrdinalIgnoreCase) && !p.Equals(r,StringComparison.OrdinalIgnoreCase))throw new IOException("Path outside HyperMedia installation.");
        for(string x=p;x!=null && (x.Equals(r,StringComparison.OrdinalIgnoreCase)||x.StartsWith(r+Path.DirectorySeparatorChar,StringComparison.OrdinalIgnoreCase));x=Path.GetDirectoryName(x)){
            if((Directory.Exists(x)||File.Exists(x)) && (File.GetAttributes(x)&FileAttributes.ReparsePoint)!=0)throw new IOException("Linked installation paths are not supported: "+x);
            if(x.Equals(r,StringComparison.OrdinalIgnoreCase))break;
        }
    }
    static void Report(Action<int,string> progress,int value,string status){if(progress!=null)progress(value,status);}
    static void Extract(string root,Action<int,string> progress=null) {
        Directory.CreateDirectory(root);
        using(var s=Payload())using(var zip=new ZipArchive(s,ZipArchiveMode.Read)){
            long total=0,completed=0;foreach(var e in zip.Entries)total+=e.Length;
            int last=-1;byte[] buffer=progress==null?null:new byte[128*1024];
            foreach(var e in zip.Entries){
                string dest=Path.GetFullPath(Path.Combine(root,e.FullName.Replace('/','\\')));
                Guard(root,dest);
                if(String.IsNullOrEmpty(e.Name)){Directory.CreateDirectory(dest);continue;}
                Directory.CreateDirectory(Path.GetDirectoryName(dest));
                using(var f=e.Open())using(var o=new FileStream(dest,FileMode.CreateNew,FileAccess.Write))if(progress==null)f.CopyTo(o);else{int count;while((count=f.Read(buffer,0,buffer.Length))>0){o.Write(buffer,0,count);completed+=count;int value=5+(int)(65*completed/Math.Max(1,total));if(value!=last){last=value;Report(progress,value,"Extracting application files...");}}}
            }
        }
        Report(progress,74,"Verifying application checksum...");
        var manifest=Json.Deserialize<Dictionary<string,object>>(File.ReadAllText(Path.Combine(root,"build.json")));
        if(!Hash(Path.Combine(root,"directlook.exe")).Equals((string)manifest["sha256"],StringComparison.OrdinalIgnoreCase))throw new IOException("Media program checksum does not match.");
        if(!File.Exists(Path.Combine(root,"hypermedia.exe"))||!File.Exists(Path.Combine(root,"HyperMedia Maintenance.exe")))throw new IOException("Incomplete package.");
        string inventoryPath=Path.Combine(root,"installed-core.json");
        if(!File.Exists(inventoryPath))throw new IOException("Missing core file inventory.");
        var inventory=Json.Deserialize<Dictionary<string,string>>(File.ReadAllText(inventoryPath));
        foreach(string file in new[]{"directlook.exe","hypermedia.exe","Launch DirectLook Media.exe","HyperMedia Maintenance.exe"}){
            string expected;if(!inventory.TryGetValue(file,out expected)||!File.Exists(Path.Combine(root,file))||!String.Equals(expected,Hash(Path.Combine(root,file)),StringComparison.OrdinalIgnoreCase))throw new IOException("Core file checksum mismatch: "+file);
        }
        string branded=Path.Combine(root,PlayerName),legacy=Path.Combine(root,"directlook.exe");Guard(root,branded);
        if(!CreateHardLink(branded,legacy,IntPtr.Zero))File.Copy(legacy,branded);
        if(!String.Equals(Hash(branded),Hash(legacy),StringComparison.OrdinalIgnoreCase))throw new IOException("Branded executable checksum mismatch.");
        inventory[PlayerName]=inventory["directlook.exe"];WriteText(inventoryPath,Json.Serialize(inventory));
        WriteText(Path.Combine(root,".hypermedia-setup"),"HyperMedia installation\n"+Version);
    }
    static void RemoveOwned(string root,string target){
        Guard(root,target); if(!Directory.Exists(target))return;
        if(!File.Exists(Path.Combine(target,".hypermedia-setup")))throw new IOException("Not a HyperMedia Setup-owned folder: "+target);
        // No reparse points or recursion through links.
        var dirs=new Stack<string>();dirs.Push(target);
        while(dirs.Count>0){var d=dirs.Pop();Guard(root,d);foreach(var f in Directory.EnumerateFiles(d)){Guard(root,f);}foreach(var sub in Directory.EnumerateDirectories(d)){Guard(root,sub);dirs.Push(sub);}}
        Directory.Delete(target,true);
    }
    static void Link(string name,string target,string args,string icon){
        if(TestMode)return;
        Directory.CreateDirectory(Programs);
        dynamic shell=Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell"));
        dynamic l=shell.CreateShortcut(Path.Combine(Programs,name+".lnk"));l.TargetPath=target;l.Arguments=args;l.WorkingDirectory=Path.GetDirectoryName(target);l.IconLocation=icon+",0";l.Save();
    }
    static void Unlink(string name,string owner){
        var path=Path.Combine(Programs,name+".lnk");if(!File.Exists(path))return;
        dynamic shell=Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell"));dynamic l=shell.CreateShortcut(path);
        if(String.Equals((string)l.TargetPath,owner,StringComparison.OrdinalIgnoreCase))File.Delete(path);
    }
    static string DesktopMarker {get{return Path.Combine(AppRoot,".desktop-shortcut");}}
    static bool ShortcutMatches(string path,string target){
        if(!File.Exists(path))return false;
        dynamic shell=Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell"));dynamic link=shell.CreateShortcut(path);
        return String.Equals((string)link.TargetPath,target,StringComparison.OrdinalIgnoreCase)&&String.IsNullOrEmpty((string)link.Arguments);
    }
    static bool SafeShortcutName(string name){return name=="HyperMedia.lnk"||Regex.IsMatch(name??"",@"^HyperMedia \(app(?: [2-9])?\)\.lnk$");}
    static void CreateDesktopShortcut(string target){
        if(String.IsNullOrWhiteSpace(Desktop))throw new IOException("Windows desktop folder is unavailable.");
        Directory.CreateDirectory(Desktop);
        if(File.Exists(DesktopMarker)){string owned=File.ReadAllText(DesktopMarker).Trim();if(SafeShortcutName(owned)&&ShortcutMatches(Path.Combine(Desktop,owned),target))return;}
        for(int i=0;i<10;i++){
            string name=i==0?"HyperMedia.lnk":i==1?"HyperMedia (app).lnk":"HyperMedia (app "+i+").lnk";
            string path=Path.Combine(Desktop,name);if(File.Exists(path)||Directory.Exists(path))continue;
            dynamic shell=Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell"));dynamic link=shell.CreateShortcut(path);
            link.TargetPath=target;link.Arguments="";link.WorkingDirectory=Path.GetDirectoryName(target);link.IconLocation=target+",0";link.Save();
            if(!ShortcutMatches(path,target))throw new IOException("Desktop shortcut verification failed.");
            WriteText(DesktopMarker,name);return;
        }
        throw new IOException("No available HyperMedia desktop shortcut name.");
    }
    static void RemoveDesktopShortcut(string target){
        if(!File.Exists(DesktopMarker))return;string name=File.ReadAllText(DesktopMarker).Trim();
        if(SafeShortcutName(name)&&!String.IsNullOrWhiteSpace(Desktop)){string path=Path.Combine(Desktop,name);if(ShortcutMatches(path,target))File.Delete(path);}
        File.Delete(DesktopMarker);
    }
    enum InstallState { Missing, Open, Update, Repair, Unsafe }
    sealed class InstallInfo {
        public InstallState State; public string Version, Path, Detail;
        public bool Installed {get{return State!=InstallState.Missing;}}
        public string Action {get{return State==InstallState.Missing?"Install":State==InstallState.Update?"Update":State==InstallState.Repair?"Repair":State==InstallState.Unsafe?"Repair":"Open";}}
        public InstallInfo(InstallState state,string version="",string path="",string detail=""){State=state;Version=version;Path=path;Detail=detail;}
    }
    static Dictionary<string,object> ParseBuild(string text){return Json.Deserialize<Dictionary<string,object>>(text);}
    static string Field(Dictionary<string,object> build,string key){object value;return build!=null&&build.TryGetValue(key,out value)?Convert.ToString(value):"";}
    static System.Version BaseVersion(string version){System.Version parsed;return System.Version.TryParse((version??"").Split('-')[0],out parsed)?parsed:new System.Version(0,0);}
    static InstallInfo InspectOwned(string root,string dest,string registeredVersion,Dictionary<string,object> expected,string expectedVersion){
        Guard(root,dest);
        if(!Directory.Exists(dest))return new InstallInfo(InstallState.Repair,registeredVersion,dest,"Installed folder missing.");
        string marker=Path.Combine(dest,".hypermedia-setup");Guard(root,marker);
        if(!File.Exists(marker))return new InstallInfo(InstallState.Unsafe,registeredVersion,dest,"Ownership marker missing; will not overwrite unknown files.");
        var markerLines=File.ReadAllLines(marker);
        if(markerLines.Length<2||markerLines[0].Trim()!="HyperMedia installation")return new InstallInfo(InstallState.Unsafe,registeredVersion,dest,"Installation ownership is invalid.");
        string actualVersion=markerLines[1].Trim();if(String.IsNullOrWhiteSpace(actualVersion))actualVersion=registeredVersion;
        // Critical files only. Optional notices/docs and personal data do not affect whether the player is healthy.
        foreach(string file in new[]{"directlook.exe","hypermedia.exe","Launch DirectLook Media.exe","HyperMedia Maintenance.exe","build.json"}){
            string p=Path.Combine(dest,file);Guard(root,p);
            if(!File.Exists(p)||new FileInfo(p).Length==0)return new InstallInfo(InstallState.Repair,actualVersion,dest,"Missing "+file);
        }
        try{
            var actual=ParseBuild(File.ReadAllText(Path.Combine(dest,"build.json")));string actualHash=Field(actual,"sha256"),expectedHash=Field(expected,"sha256");
            if(!Regex.IsMatch(actualHash,@"^[a-fA-F0-9]{64}$")||!String.Equals(Hash(Path.Combine(dest,"directlook.exe")),actualHash,StringComparison.OrdinalIgnoreCase))
                return new InstallInfo(InstallState.Repair,actualVersion,dest,"Program checksum does not match.");
            bool brandedExpected=false;string inventoryPath=Path.Combine(dest,"installed-core.json");
            if(File.Exists(inventoryPath)){
                var inventory=Json.Deserialize<Dictionary<string,string>>(File.ReadAllText(inventoryPath));brandedExpected=inventory.ContainsKey(PlayerName);
                foreach(string file in new[]{"hypermedia.exe","Launch DirectLook Media.exe","HyperMedia Maintenance.exe"}){
                    string digest;if(!inventory.TryGetValue(file,out digest)||!String.Equals(digest,Hash(Path.Combine(dest,file)),StringComparison.OrdinalIgnoreCase))
                        return new InstallInfo(InstallState.Repair,actualVersion,dest,"Invalid "+file);
                }
            }
            if(String.Equals(actualHash,expectedHash,StringComparison.OrdinalIgnoreCase)){
                string branded=Path.Combine(dest,PlayerName);Guard(root,branded);
                if(!File.Exists(branded))return new InstallInfo(brandedExpected?InstallState.Repair:InstallState.Update,actualVersion,dest,brandedExpected?"Branded executable missing.":"Branded executable update available.");
                if(!Hash(branded).Equals(actualHash,StringComparison.OrdinalIgnoreCase))return new InstallInfo(InstallState.Repair,actualVersion,dest,"Branded executable checksum mismatch.");
                return new InstallInfo(InstallState.Open,actualVersion,dest);
            }
            int comparison=BaseVersion(actualVersion).CompareTo(BaseVersion(expectedVersion));
            DateTimeOffset oldDate,newDate;
            if(comparison==0&&DateTimeOffset.TryParse(Field(actual,"promoted_at"),out oldDate)&&DateTimeOffset.TryParse(Field(expected,"promoted_at"),out newDate))
                comparison=oldDate.CompareTo(newDate);
            if(comparison>0)return new InstallInfo(InstallState.Open,actualVersion,dest,"Installed version is newer than this setup.");
            return new InstallInfo(InstallState.Update,actualVersion,dest,"New build available.");
        }catch(Exception ex){return new InstallInfo(InstallState.Repair,actualVersion,dest,"Invalid install metadata: "+ex.Message);}
    }
    static InstallInfo InspectInstalled(string mode){
        try{using(var k=Registry.CurrentUser.OpenSubKey(UninstallKey+mode)){
            if(k==null)return new InstallInfo(InstallState.Missing);
            string dest=k.GetValue("InstallLocation") as string, version=k.GetValue("DisplayVersion") as string;
            string root=mode=="app"?AppRoot:AddonRoot;if(String.IsNullOrEmpty(dest))return new InstallInfo(InstallState.Unsafe,version,"","Invalid registered location.");
            Guard(root,dest);
            if(mode=="app"&&!String.Equals(dest,Path.Combine(root,"app"),StringComparison.OrdinalIgnoreCase))return new InstallInfo(InstallState.Unsafe,version,dest,"Unexpected install path.");
            if(mode=="addon"&&!String.Equals(Path.GetDirectoryName(dest),root,StringComparison.OrdinalIgnoreCase))return new InstallInfo(InstallState.Unsafe,version,dest,"Unexpected add-on path.");
            return InspectOwned(root,dest,version,ParseBuild(ReadResource("CurrentBuild.json")),Version);
        }}catch(Exception ex){return new InstallInfo(InstallState.Unsafe,"","",ex.Message);}
    }
    static void OpenInstalled(string mode){
        var found=InspectInstalled(mode);if(found.State!=InstallState.Open)throw new IOException("The selected installation needs an update or repair.");
        string launcher=Path.Combine(found.Path,"hypermedia.exe");
        using(var child=Process.Start(new ProcessStartInfo(launcher){UseShellExecute=false,WorkingDirectory=found.Path})){}
    }
    static void RegisterUninstall(string mode,string dir,string helper){
        if(TestMode)return;
        using(var k=Registry.CurrentUser.CreateSubKey(UninstallKey+mode)){
            k.SetValue("DisplayName",mode=="app"?"HyperMedia":"HyperMedia (local RustyFiles add-on)");
            k.SetValue("DisplayVersion",Version);k.SetValue("Publisher","BDCrusher");
            k.SetValue("InstallLocation",dir);k.SetValue("DisplayIcon",Path.Combine(dir,"directlook.exe"));
            k.SetValue("UninstallString","\""+helper+"\" --uninstall "+mode);k.SetValue("NoModify",1);k.SetValue("NoRepair",1);
        }
    }
    static void CleanupAssociations(string exe){
        string prog=@"Software\Classes\BDCrusher.DirectLookMedia.Default", cap=@"Software\BDCrusher\DirectLookMedia\Capabilities";
        string expect="\""+exe+"\" --media-default-open \"%1\"";
        using(var k=Registry.CurrentUser.OpenSubKey(prog+@"\shell\open\command")){if(k==null||!String.Equals(k.GetValue("") as string,expect,StringComparison.OrdinalIgnoreCase))return;}
        using(var k=Registry.CurrentUser.OpenSubKey(cap+@"\FileAssociations")){if(k!=null)foreach(var ext in k.GetValueNames()){if(!System.Text.RegularExpressions.Regex.IsMatch(ext,@"^\.[a-zA-Z0-9]{2,8}$"))continue;using(var o=Registry.CurrentUser.OpenSubKey(@"Software\Classes\"+ext+@"\OpenWithProgids",true)){if(o!=null)o.DeleteValue("BDCrusher.DirectLookMedia.Default",false);}}}
        using(var k=Registry.CurrentUser.OpenSubKey(@"Software\RegisteredApplications",true)){if(k!=null && String.Equals(k.GetValue("HyperMedia") as string,cap,StringComparison.OrdinalIgnoreCase))k.DeleteValue("HyperMedia",false);}
        Registry.CurrentUser.DeleteSubKeyTree(prog,false);Registry.CurrentUser.DeleteSubKeyTree(cap,false);
    }
    static void RemoveOwnedAddonVersions(string root){
        if(!Directory.Exists(root))return;
        var versions=new List<string>();
        foreach(string dir in Directory.GetDirectories(root)){
            string name=Path.GetFileName(dir);
            if(!Regex.IsMatch(name,@"^[0-9]+(\.[0-9]+){1,3}-[0-9a-fA-F]{8}$"))continue;
            Guard(root,dir);if(File.Exists(Path.Combine(dir,".hypermedia-setup"))){CheckClosed(dir);versions.Add(dir);}
        }
        foreach(string dir in versions)RemoveOwned(root,dir);
    }
    static void RemoveCatalogMaintenance(string expectedHash){
        string path=Path.Combine(CatalogRoot,"HyperMedia Maintenance.exe");Guard(CatalogRoot,path);
        if(!File.Exists(path)||!String.Equals(Hash(path),expectedHash,StringComparison.OrdinalIgnoreCase))return;
        if(String.Equals(Exe,path,StringComparison.OrdinalIgnoreCase)){
            string temp=Path.Combine(Path.GetTempPath(),"HyperMedia-catalog-remove-"+Guid.NewGuid().ToString("N")+".exe");File.Copy(Exe,temp);
            Process.Start(new ProcessStartInfo(temp,"--finish-catalog-remove "+Process.GetCurrentProcess().Id+" "+expectedHash){UseShellExecute=false});
        }else File.Delete(path);
    }
    static void CheckClosed(string dir){
        foreach(var p in Process.GetProcessesByName("directlook").Concat(Process.GetProcessesByName(Path.GetFileNameWithoutExtension(PlayerName)))){
            try {if(p.MainModule.FileName.StartsWith(Path.GetFullPath(dir)+Path.DirectorySeparatorChar,StringComparison.OrdinalIgnoreCase))throw new InvalidOperationException("Close the installed HyperMedia window before continuing.");}
            catch(System.ComponentModel.Win32Exception){} catch(InvalidOperationException e){if(e.Message.StartsWith("Close the installed"))throw;} finally{p.Dispose();}
        }
    }
    static string Install(string mode,bool desktopShortcut=false,Action<int,string> progress=null){
        Report(progress,2,"Preparing installation...");
        if(!Environment.Is64BitOperatingSystem)throw new InvalidOperationException("This build requires 64-bit Windows.");
        string root=mode=="app"?AppRoot:AddonRoot, dest=Path.Combine(root,mode=="app"?"app":Version);
        Guard(Local,root);Guard(root,dest);Directory.CreateDirectory(root);CheckClosed(dest);
        string stage=Path.Combine(root,".setup-"+Guid.NewGuid().ToString("N"));
        string old=Path.Combine(root,".previous-"+Guid.NewGuid().ToString("N"));
        try{
            Extract(stage,progress);Report(progress,82,"Installing verified files...");
            if(Directory.Exists(dest)){if(!File.Exists(Path.Combine(dest,".hypermedia-setup")))throw new IOException("Another installation already uses this folder.");Directory.Move(dest,old);}
            try{Directory.Move(stage,dest);}catch{if(Directory.Exists(old)&&!Directory.Exists(dest))Directory.Move(old,dest);throw;}
            if(Directory.Exists(old)){try{RemoveOwned(root,old);}catch{/* Preserve backup if locked. */}}
        }catch{if(Directory.Exists(stage)){try{RemoveOwned(root,stage);}catch{}}throw;}
        if(mode=="app"){
            string launcher=Path.Combine(dest,"hypermedia.exe"),helper=Path.Combine(dest,"HyperMedia Maintenance.exe");
            Report(progress,91,"Creating launch shortcuts...");Link("HyperMedia",launcher,"",launcher);if(desktopShortcut)CreateDesktopShortcut(launcher);RegisterUninstall(mode,dest,helper);Report(progress,100,"Installation complete.");
            return "Installed HyperMedia. Open it from Start. Choose your file defaults from HyperMedia Settings whenever you want.";
        }
        Report(progress,87,"Preparing local add-on catalog...");Guard(Local,CatalogRoot);Directory.CreateDirectory(CatalogRoot);
        string zipPath=Path.Combine(CatalogRoot,"hypermedia.zip");
        using(var s=Payload())using(var o=new FileStream(zipPath,FileMode.Create,FileAccess.Write))s.CopyTo(o);
        var catalog=Json.Deserialize<Dictionary<string,object>>(ReadResource("Catalog.json"));

        var entries=new List<object>();foreach(var x in (System.Collections.IEnumerable)catalog["addons"])entries.Add(x);
        entries.RemoveAll(x=>((Dictionary<string,object>)x)["id"].ToString()=="hypermedia");
        var entry=new Dictionary<string,object>{
            {"id","hypermedia"},{"name","HyperMedia"},{"version",Version},{"license","MIT / bundled notices"},{"by","community"},{"author","BDCrusher"},{"experimental",true},
            {"source","https://github.com/BDCrusher/HyperMedia"},{"summary","Lightweight image, video and audio viewer."},
            {"description","Local test add-on, not listed in the official RustyFiles catalog. Spacebar still opens built-in DirectLook."},
            {"usage","Open HyperMedia from the add-on card. Use the custom catalog launcher when starting RustyFiles. This does not replace DirectLook."},
            {"files",new Dictionary<string,object>{{"x64",new Dictionary<string,object>{{"url",zipPath},{"sha256",Hash(zipPath)},{"size",new FileInfo(zipPath).Length}}}}}
        };
        entries.Add(entry);catalog["addons"]=entries;WriteText(Path.Combine(CatalogRoot,"addons.json"),Json.Serialize(catalog));
        WriteText(Path.Combine(root,"installed.json"),Json.Serialize(new Dictionary<string,string>{{"version",Version},{"exe","hypermedia.exe"}}));
        string maintenance=Path.Combine(CatalogRoot,"HyperMedia Maintenance.exe");
        File.Copy(Path.Combine(dest,"HyperMedia Maintenance.exe"),maintenance,true);
        Link("RustyFiles (local HyperMedia catalog)",maintenance,"--open-catalog",Path.Combine(dest,"directlook.exe"));
        RegisterUninstall(mode,dest,maintenance);Report(progress,100,"Installation complete.");
        return "Installed local add-on. Close RustyFiles normally, then open “RustyFiles (local HyperMedia catalog)” from Start. Its Add-ons page will list HyperMedia. Spacebar stays unchanged.";
    }
    static void OpenCatalog(){
        if(Process.GetProcessesByName("rustyfiles").Length>0){MessageBox.Show("Close RustyFiles normally first; an already-running instance cannot load the custom catalog from this launcher.","HyperMedia",MessageBoxButtons.OK,MessageBoxIcon.Information);return;}
        string path=Path.Combine(Local,@"rustyfiles\current\rustyfiles.exe");
        if(!File.Exists(path)){MessageBox.Show("RustyFiles was not found at its standard per-user install path.","HyperMedia");return;}
        var p=new ProcessStartInfo(path){UseShellExecute=false};p.EnvironmentVariables["RUSTYFILES_ADDONS_MANIFEST"]=Path.Combine(CatalogRoot,"addons.json");Process.Start(p);
    }
    static void Uninstall(string mode,Form dialogOwner=null){
        string label=mode=="app"?"HyperMedia":"HyperMedia add-on";if(StyledDialog(dialogOwner,"Uninstall "+label+"?","This removes the installed "+(mode=="app"?"application and its shortcuts.":"local add-on and its catalog entry.")+"\nYour library and personal settings will be kept.",true,"Uninstall")!=DialogResult.Yes)return;
        string owner=mode=="app"?AppRoot:AddonRoot;
        string dest;
        using(var k=Registry.CurrentUser.OpenSubKey(UninstallKey+mode)){if(k==null)return;dest=k.GetValue("InstallLocation") as string;}
        if(String.IsNullOrEmpty(dest))return;
        Guard(owner,dest);if(mode=="app"&&!String.Equals(dest,Path.Combine(owner,"app"),StringComparison.OrdinalIgnoreCase))throw new IOException("Unexpected installation path.");
        CheckClosed(dest);
        CleanupAssociations(Path.Combine(dest,"directlook.exe"));CleanupAssociations(Path.Combine(dest,PlayerName));
        if(mode=="app"){Unlink("HyperMedia",Path.Combine(dest,"hypermedia.exe"));RemoveDesktopShortcut(Path.Combine(dest,"hypermedia.exe"));}
        else{
            string meta=Path.Combine(owner,"installed.json");if(File.Exists(meta)){var i=Json.Deserialize<Dictionary<string,object>>(File.ReadAllText(meta));if(String.Equals(i["version"] as string,Path.GetFileName(dest),StringComparison.OrdinalIgnoreCase))File.Delete(meta);}
            Unlink("RustyFiles (local HyperMedia catalog)",Path.Combine(CatalogRoot,"HyperMedia Maintenance.exe"));
            string installedHelper=Path.Combine(dest,"HyperMedia Maintenance.exe");
            if(File.Exists(installedHelper))RemoveCatalogMaintenance(Hash(installedHelper));
            foreach(var f in new[]{"addons.json","hypermedia.zip"}){string p=Path.Combine(CatalogRoot,f);Guard(CatalogRoot,p);if(File.Exists(p))File.Delete(p);}
        }
        // Maintenance helper may be executing from app directory; remove remaining files and schedule own file cleanup on next use.
        Guard(owner,dest);
        if(Directory.Exists(dest)){
            if(!File.Exists(Path.Combine(dest,".hypermedia-setup")))throw new IOException("The directory is not owned by this installer.");
            // Copy helper outside its own installation so deletion can finish without another running process.
            if(Exe.StartsWith(dest+Path.DirectorySeparatorChar,StringComparison.OrdinalIgnoreCase)){
                string helper=Path.Combine(Path.GetTempPath(),"HyperMedia-remove-"+Guid.NewGuid().ToString("N")+".exe");File.Copy(Exe,helper);
                var p=new ProcessStartInfo(helper,"--finish-remove \""+dest+"\" "+Process.GetCurrentProcess().Id){UseShellExecute=false};Process.Start(p);
            }else RemoveOwned(owner,dest);
        }
        if(mode=="addon"){RemoveOwnedAddonVersions(owner);if(Directory.Exists(CatalogRoot)&&Directory.GetFileSystemEntries(CatalogRoot).Length==0)Directory.Delete(CatalogRoot);}
        Registry.CurrentUser.DeleteSubKeyTree(UninstallKey+mode,false);
        StyledDialog(dialogOwner,"Uninstalled","HyperMedia was removed. Your personal settings and files were kept.",false,"Done");
    }
    static Color Hex(int v){return Color.FromArgb((v>>16)&255,(v>>8)&255,v&255);}
    static Color Mix(Color a,Color b,double t){return Color.FromArgb((int)(a.R*(1-t)+b.R*t),(int)(a.G*(1-t)+b.G*t),(int)(a.B*(1-t)+b.B*t));}
    static double Lin(int v){double x=v/255.0;return x<=.04045?x/12.92:Math.Pow((x+.055)/1.055,2.4);} static double Lum(Color c){return .2126*Lin(c.R)+.7152*Lin(c.G)+.0722*Lin(c.B);} static double Contrast(Color a,Color b){double x=Lum(a),y=Lum(b);return (Math.Max(x,y)+.05)/(Math.Min(x,y)+.05);} static Color ReadHex(string value,Color under,Color fallback){
        if(String.IsNullOrEmpty(value))return fallback;var v=value.Trim().TrimStart('#');uint n;
        if((v.Length!=6&&v.Length!=8)||!UInt32.TryParse(v,System.Globalization.NumberStyles.HexNumber,null,out n))return fallback;
        if(v.Length==6)return Hex((int)n);return Mix(under,Hex((int)(n>>8)),(n&255)/255.0);
    }
    static Dictionary<string,string> ReadSection(string path,string section){
        var result=new Dictionary<string,string>(StringComparer.OrdinalIgnoreCase);if(!File.Exists(path))return result;
        if(new FileInfo(path).Length>1024*1024)return result;
        string current="";
        foreach(string line in File.ReadLines(path)){
            var trim=line.Trim();if(trim.Length==0||trim.StartsWith("#"))continue;
            if(trim.StartsWith("[")&&trim.EndsWith("]")){current=trim.Substring(1,trim.Length-2).Trim();continue;}
            if(!String.Equals(current,section,StringComparison.OrdinalIgnoreCase))continue;
            var match=Regex.Match(trim,"^([a-zA-Z_][a-zA-Z0-9_]*)\\s*=\\s*\"([^\"]*)\"\\s*(?:#.*)?$");
            if(match.Success)result[match.Groups[1].Value]=match.Groups[2].Value;
        }return result;
    }
    static string Get(Dictionary<string,string> d,string k,string fallback){string v;return d.TryGetValue(k,out v)?v:fallback;}
    [DllImport("dwmapi.dll")]static extern int DwmGetColorizationColor(out uint color,out bool opaque);
    [DllImport("dwmapi.dll")]static extern int DwmSetWindowAttribute(IntPtr hwnd,int attr,ref int value,int size); [DllImport("dwmapi.dll")]static extern int DwmGetWindowAttribute(IntPtr hwnd,int attr,out int value,int size); [StructLayout(LayoutKind.Sequential)]struct Margins{public int left,right,top,bottom;} [DllImport("dwmapi.dll")]static extern int DwmExtendFrameIntoClientArea(IntPtr hwnd,ref Margins margins);
    static void Appearance(string force=null){
        Dictionary<string,string> set=new Dictionary<string,string>();
        string folder=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),"rustyfiles");
        try{set=ReadSection(Path.Combine(folder,"settings.toml"),"");}catch{}
        string theme=force??Get(set,"theme","dark");Backdrop=Get(set,"backdrop","solid");
        if(theme=="system"){try{using(var k=Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"))theme=(k!=null&&Convert.ToInt32(k.GetValue("AppsUseLightTheme",0))==1)?"light":"dark";}catch{theme="dark";}}
        Dark=theme!="light";bool black=theme=="black";
        Bg=Hex(black?0x000000:Dark?0x191919:0xf5f5f5);Card=Hex(black?0x0a0a0a:Dark?0x252525:0xffffff);
        Ink=Hex(Dark?0xf5f5f5:0x202020);Muted=Hex(Dark?0xb8b8b8:0x606060);
        Border=Mix(Bg,Ink,Dark?.15:.13);Hover=Mix(Card,Ink,.055);Selected=Mix(Card,Ink,.085);
        // Match RustyFiles' chosen accent or the Windows accent palette.
        Accent=Hex(Dark?0x60cdff:0x005fb8);
        try{uint n;bool opaque;if(DwmGetColorizationColor(out n,out opaque)==0){var c=Hex((int)(n&0xffffff));Accent=Dark?Mix(c,Color.White,.36):Mix(c,Color.Black,.18);}}catch{}
        Accent=ReadHex(Get(set,"accent_color",""),Bg,Accent);
        string colorFolder=Get(set,"theme_folder","");
        if(force==null&&colorFolder.Length>0&&Path.GetFileName(colorFolder)==colorFolder&&colorFolder!="."&&colorFolder!=".."&&!colorFolder.Contains(":")){
            try{
                string baseFolder=Path.Combine(folder,"themes");string file=Path.Combine(baseFolder,colorFolder,"theme.toml");Guard(baseFolder,file);
                var colors=ReadSection(file,Dark?"dark":"light");
                Bg=ReadHex(Get(colors,"window_bg",""),Bg,Bg);Card=ReadHex(Get(colors,"card_bg",""),Bg,Card);
                Ink=ReadHex(Get(colors,"text",""),Bg,Ink);Muted=ReadHex(Get(colors,"text_secondary",""),Bg,Muted);
                Border=ReadHex(Get(colors,"border",""),Bg,Border);Hover=ReadHex(Get(colors,"tile_hover",""),Card,Hover);
                Selected=ReadHex(Get(colors,"selection",""),Card,Selected);Accent=ReadHex(Get(colors,"accent",""),Bg,Accent);
            }catch{}
        }
        if(String.IsNullOrWhiteSpace(Get(set,"accent_color",""))&&String.IsNullOrWhiteSpace(colorFolder)&&(Math.Max(Accent.R,Math.Max(Accent.G,Accent.B))-Math.Min(Accent.R,Math.Min(Accent.G,Accent.B))<25))Accent=Hex(Dark?0xf99a51:0xa44300); for(int i=0;i<12&&Contrast(Accent,Selected)<4.5;i++)Accent=Mix(Accent,Dark?Color.White:Color.Black,.12); AccentInk=Contrast(Accent,Color.Black)>=Contrast(Accent,Color.White)?Color.Black:Color.White;
    }
    static int Material(string name){
        switch(name.ToLowerInvariant()){
            case "mica":return 2;
            case "micaalt":case "mica_alt":case "tabbed":return 4;
            case "acrylic":case "glass":case "hyperglass":return 3;
            default:return 1;
        }
    }
    static int ApplyMaterial(Form f,bool extend){
        int request=Material(Backdrop),result=-1;
        try{
            int dark=Dark?1:0;DwmSetWindowAttribute(f.Handle,20,ref dark,4);int corner=2;DwmSetWindowAttribute(f.Handle,33,ref corner,4);var setup=f as SetupForm;int nativeBorder=setup==null?unchecked((int)0xFFFFFFFE):SetupForm.NativeBorderColor;if(setup!=null)setup.NativeOutline=DwmSetWindowAttribute(f.Handle,34,ref nativeBorder,4)>=0;else DwmSetWindowAttribute(f.Handle,34,ref nativeBorder,4);
            result=DwmSetWindowAttribute(f.Handle,38,ref request,4);
            if(result>=0 && request!=1 && extend && !(Bg.R==0 && Bg.G==0 && Bg.B==0)){
                // Extend the compositor's surface into the upper frame. Keep all
                // text and cards on the opaque readable theme surface.
                var margins=new Margins{top=36};
                if(DwmExtendFrameIntoClientArea(f.Handle,ref margins)>=0){
                    var strip=new Panel{Left=3,Top=3,Width=f.ClientSize.Width-6,Height=33,BackColor=Bg,Anchor=AnchorStyles.Left|AnchorStyles.Right|AnchorStyles.Top};
                    f.Controls.Add(strip);strip.SendToBack();
                }
            }
        }catch{}
        return result;
    }
    static void Chrome(Form f){ApplyMaterial(f,true);}
    static GraphicsPath Round(Rectangle r,int radius){
        var p=new GraphicsPath();int d=radius*2;

        p.AddArc(r.Left,r.Top,d,d,180,90);p.AddArc(r.Right-d,r.Top,d,d,270,90);
        p.AddArc(r.Right-d,r.Bottom-d,d,d,0,90);p.AddArc(r.Left,r.Bottom-d,d,d,90,90);p.CloseFigure();return p;
    }
    static Label Label(string text,int x,int y,int w,int h,int size,Color color,bool bold=false){
         return new Label{Text=text,Left=x,Top=y,Width=w,Height=h,ForeColor=color,BackColor=Color.Transparent,Font=new Font("Segoe UI",size,bold?FontStyle.Bold:FontStyle.Regular)};
    }
    sealed class ChoiceCard:Control{
        readonly string Title,Detail,Badge; readonly bool IsAddon;bool over,chosen;
        public Color SurfaceColor{get{return chosen?Selected:over&&Enabled?Hover:Card;}} public bool Chosen{get{return chosen;}set{chosen=value;Invalidate(true);}}
        public ChoiceCard(string title,string detail,string badge,bool addon){
            Title=title;Detail=detail;Badge=badge;IsAddon=addon;TabStop=true;AccessibleRole=AccessibleRole.RadioButton;AccessibleName=title;AccessibleDescription=detail;
            SetStyle(ControlStyles.OptimizedDoubleBuffer|ControlStyles.UserPaint|ControlStyles.AllPaintingInWmPaint|ControlStyles.Selectable,true);
            Cursor=Cursors.Hand;BackColor=Bg;
        }
        protected override void OnMouseEnter(EventArgs e){over=Enabled;Invalidate();base.OnMouseEnter(e);}
        protected override void OnMouseLeave(EventArgs e){over=false;Invalidate();base.OnMouseLeave(e);}
        protected override void OnGotFocus(EventArgs e){Invalidate();base.OnGotFocus(e);}
        protected override void OnLostFocus(EventArgs e){Invalidate();base.OnLostFocus(e);}
        protected override void OnMouseDown(MouseEventArgs e){if(Enabled)Focus();base.OnMouseDown(e);}
        protected override bool IsInputKey(Keys k){return k==Keys.Space||k==Keys.Enter||base.IsInputKey(k);}
        protected override void OnKeyDown(KeyEventArgs e){if(Enabled&&(e.KeyCode==Keys.Space||e.KeyCode==Keys.Enter)){OnClick(EventArgs.Empty);e.Handled=true;e.SuppressKeyPress=true;}base.OnKeyDown(e);}
        protected override void OnPaint(PaintEventArgs e){
            var g=e.Graphics;g.SmoothingMode=SmoothingMode.AntiAlias;g.Clear(Bg);
            var r=new Rectangle(1,1,Width-3,Height-3);
            Color cardAccent=Enabled?Accent:Mix(Card,Muted,.55),cardInk=Enabled?Ink:Mix(Card,Ink,.65),cardMuted=Enabled?Muted:Mix(Card,Muted,.7);
            using(var path=Round(r,11))using(var b=new SolidBrush(chosen?Selected:over&&Enabled?Hover:Card))using(var pen=new Pen(chosen?Accent:Border,chosen?1.5f:1f)){g.FillPath(b,path);g.DrawPath(pen,path);}
            var iconRect=new Rectangle(18,19,44,44);
            int cx=iconRect.Left+iconRect.Width/2,cy=iconRect.Top+iconRect.Height/2;
            using(var p=Round(iconRect,10))
            using(var fill=new SolidBrush(Mix(Card,cardAccent,chosen?.17:.12)))
            using(var outline=new Pen(Mix(Card,cardAccent,chosen?.27:.19),1f)){
                g.FillPath(fill,p);g.DrawPath(outline,p);
            }
            using(var pen=new Pen(cardAccent,1.9f)){
                pen.StartCap=pen.EndCap=LineCap.Round;pen.LineJoin=LineJoin.Round;
                if(IsAddon){
                    // Each tile/plus sits on a consistent 24x24 grid, centered at (cx,cy).
                    using(var topLeft=Round(new Rectangle(cx-12,cy-12,10,10),2))
                    using(var topRight=Round(new Rectangle(cx+2,cy-12,10,10),2))
                    using(var bottomLeft=Round(new Rectangle(cx-12,cy+2,10,10),2)){
                        g.DrawPath(pen,topLeft);g.DrawPath(pen,topRight);g.DrawPath(pen,bottomLeft);
                    }
                    g.DrawLine(pen,cx+2,cy+7,cx+12,cy+7);
                    g.DrawLine(pen,cx+7,cy+2,cx+7,cy+12);
                }else{
                    // The monitor body and stand share a symmetric 28x26 bounding box.
                    using(var screen=Round(new Rectangle(cx-14,cy-13,28,20),2))g.DrawPath(pen,screen);
                    g.DrawLine(pen,cx,cy+7,cx,cy+13);
                    g.DrawLine(pen,cx-7,cy+13,cx+7,cy+13);
                }
            }
            using(var titleFont=new Font("Segoe UI Semibold",13))using(var detailFont=new Font("Segoe UI",10))using(var badgeFont=new Font("Segoe UI Semibold",8)){
                TextRenderer.DrawText(g,Title,titleFont,new Rectangle(78,15,Width-132,26),cardInk,TextFormatFlags.Left|TextFormatFlags.NoPadding|TextFormatFlags.SingleLine);
                TextRenderer.DrawText(g,Badge,badgeFont,new Rectangle(78,44,Width-132,18),chosen?Accent:cardMuted,TextFormatFlags.Left|TextFormatFlags.NoPadding|TextFormatFlags.SingleLine);
                TextRenderer.DrawText(g,Detail,detailFont,new Rectangle(78,64,Width-132,Height-69),cardMuted,TextFormatFlags.Left|TextFormatFlags.NoPadding|TextFormatFlags.WordBreak);
            }
            var circle=new Rectangle(Width-40,20,20,20);using(var pen=new Pen(chosen?Accent:cardMuted,1.6f))g.DrawEllipse(pen,circle);
            if(chosen)using(var b=new SolidBrush(Accent))g.FillEllipse(b,circle.X+5,circle.Y+5,10,10);
            if(Focused&&ShowFocusCues)ControlPaint.DrawFocusRectangle(g,new Rectangle(5,5,Width-11,Height-11),Ink,Bg);
        }
    }
    [DllImport("user32.dll")]static extern bool ReleaseCapture();
    [DllImport("user32.dll")]static extern IntPtr SendMessage(IntPtr hwnd,int msg,IntPtr wParam,IntPtr lParam);
    sealed class SetupForm:Form{
        readonly HashSet<Control> dragSources=new HashSet<Control>();
        public SetupForm(){DoubleBuffered=true;SetStyle(ControlStyles.UserPaint|ControlStyles.OptimizedDoubleBuffer|ControlStyles.AllPaintingInWmPaint|ControlStyles.ResizeRedraw,true);}
        static bool Interactive(Control c){return c is ButtonBase||c is ChoiceCard||c is TextBoxBase||c is ComboBox||c is ListBox||c is LinkLabel;}
        public void RegisterDragSurface(Control c){
            if(Interactive(c)||!dragSources.Add(c))return;
            c.MouseDown+=Drag;
            c.ControlAdded+=(s,e)=>RegisterDragSurface(e.Control);
            foreach(Control child in c.Controls)RegisterDragSurface(child);
        }
        public bool DraggableAt(Point client){
            if(!ClientRectangle.Contains(client))return false;
            Point local=client;Control current=this;
            while(current!=null){
                if(Interactive(current))return false;
                Control next=null;
                // Use the WinForms z-order and child bounds, not screen hit-testing,
                // which can ignore controls in an offscreen or translucent form.
                foreach(Control child in current.Controls){if(child.Visible&&child.Bounds.Contains(local)){next=child;break;}}
                if(next==null)return true;
                local=new Point(local.X-next.Left,local.Y-next.Top);current=next;
            }return true;
        }
        public bool DragCoverage(Control c){
            if(Interactive(c))return !dragSources.Contains(c);
            if(!dragSources.Contains(c))return false;
            foreach(Control child in c.Controls)if(!DragCoverage(child))return false;
            return true;
        }
        void Drag(object sender,MouseEventArgs e){
            var c=sender as Control;
            if(e.Button!=MouseButtons.Left||c==null||!IsHandleCreated||!DraggableAt(PointToClient(c.PointToScreen(e.Location))))return;
            ReleaseCapture();SendMessage(Handle,0x00A1,new IntPtr(2),IntPtr.Zero);
        }
        // Paint a solid, pixel-aligned inset frame into the buffered client background.
        // It never touches the clipped/composited outer edge or requires a move repaint.
        public const int FrameInset=2;
        public bool NativeOutline {get;set;}
        public static int NativeBorderColor {get{return Border.R|(Border.G<<8)|(Border.B<<16);}}
        // A simple fixed one-pixel native border; do not request a resizable thick frame.
        // Retain standard non-client calculation so no exposed resize frame is painted.
        protected override CreateParams CreateParams {get{var p=base.CreateParams;p.Style=(p.Style&~0x00040000)|0x00800000;return p;}}
        public static void PaintOutline(Graphics g,int width,int height){
            int i=FrameInset,w=width-2*i,h=height-2*i;
            if(w<2||h<2)return;
            using(var b=new SolidBrush(Border)){
                g.FillRectangle(b,i,i,w,1);g.FillRectangle(b,i,i+h-1,w,1);
                g.FillRectangle(b,i,i+1,1,h-2);g.FillRectangle(b,i+w-1,i+1,1,h-2);
            }
        }
        protected override void OnPaintBackground(PaintEventArgs e){base.OnPaintBackground(e);if(!NativeOutline)PaintOutline(e.Graphics,ClientSize.Width,ClientSize.Height);}
        public void VerifyOutline(){
            using(var img=new Bitmap(ClientSize.Width,ClientSize.Height)){
                DrawToBitmap(img,new Rectangle(0,0,img.Width,img.Height));
                int i=FrameInset,r=img.Width-1-i,b=img.Height-1-i;Color expected=NativeOutline?Bg:Border;
                for(int x=i;x<=r;x++)if(img.GetPixel(x,i).ToArgb()!=expected.ToArgb()||img.GetPixel(x,b).ToArgb()!=expected.ToArgb())throw new IOException("Inset horizontal outline missing.");
                for(int y=i;y<=b;y++)if(img.GetPixel(i,y).ToArgb()!=expected.ToArgb()||img.GetPixel(r,y).ToArgb()!=expected.ToArgb())throw new IOException("Inset vertical outline missing.");
                if(!NativeOutline)for(int x=0;x<img.Width;x++)if(img.GetPixel(x,0).ToArgb()!=Bg.ToArgb()||img.GetPixel(x,img.Height-1).ToArgb()!=Bg.ToArgb())throw new IOException("Fallback outline touches horizontal compositor edge.");
                if(!NativeOutline)for(int y=0;y<img.Height;y++)if(img.GetPixel(0,y).ToArgb()!=Bg.ToArgb()||img.GetPixel(img.Width-1,y).ToArgb()!=Bg.ToArgb())throw new IOException("Fallback outline touches vertical compositor edge.");
            }
        }
    }
    sealed class DesktopOption:CheckBox{
        bool over;
        public DesktopOption(){Text="Desktop shortcut";AccessibleName="Create desktop shortcut";AutoSize=false;Cursor=Cursors.Hand;SetStyle(ControlStyles.UserPaint|ControlStyles.OptimizedDoubleBuffer|ControlStyles.AllPaintingInWmPaint,true);}
        protected override void OnMouseEnter(EventArgs e){over=Enabled;Invalidate();base.OnMouseEnter(e);}
        protected override void OnMouseLeave(EventArgs e){over=false;Invalidate();base.OnMouseLeave(e);}
        protected override void OnCheckedChanged(EventArgs e){Invalidate();base.OnCheckedChanged(e);}
        protected override void OnEnabledChanged(EventArgs e){Invalidate();base.OnEnabledChanged(e);}
        protected override void OnPaint(PaintEventArgs e){
            var g=e.Graphics;var parent=Parent as ChoiceCard;Color surface=parent==null?Card:parent.SurfaceColor;
            g.Clear(surface);g.SmoothingMode=SmoothingMode.AntiAlias;
            Color line=Enabled?(over||Checked?Accent:Muted):Mix(surface,Muted,.35);
            var box=new Rectangle(5,(Height-17)/2,16,16);
            using(var shape=Round(box,4))using(var b=new SolidBrush(Checked&&Enabled?Accent:surface))using(var pen=new Pen(line,1.2f)){g.FillPath(b,shape);g.DrawPath(pen,shape);}
            if(Checked){using(var pen=new Pen(Enabled?AccentInk:line,1.8f)){pen.StartCap=pen.EndCap=LineCap.Round;g.DrawLines(pen,new[]{new Point(box.X+4,box.Y+8),new Point(box.X+7,box.Y+11),new Point(box.X+12,box.Y+5)});}}
            using(var font=new Font("Segoe UI",9.5f)){TextRenderer.DrawText(g,Text,font,new Rectangle(29,0,Width-29,Height),Enabled?Ink:Muted,TextFormatFlags.VerticalCenter|TextFormatFlags.NoPadding|TextFormatFlags.SingleLine);}
            if(Focused&&ShowFocusCues)ControlPaint.DrawFocusRectangle(g,new Rectangle(1,1,Width-3,Height-3),Ink,surface);
        }
    }
    sealed class ThemeProgress:Control{
        int value;
        public int Value{get{return value;}set{this.value=Math.Max(0,Math.Min(100,value));AccessibleDescription=this.value+" percent";Invalidate();}}
        public ThemeProgress(){AccessibleRole=AccessibleRole.ProgressBar;AccessibleName="Installation progress";TabStop=false;SetStyle(ControlStyles.UserPaint|ControlStyles.OptimizedDoubleBuffer|ControlStyles.AllPaintingInWmPaint,true);}
        protected override void OnPaint(PaintEventArgs e){
            var g=e.Graphics;g.Clear(Bg);g.SmoothingMode=SmoothingMode.AntiAlias;var t=new Rectangle(0,0,Width-1,Height-1);
            using(var track=Round(t,Height/2))using(var b=new SolidBrush(Mix(Bg,Ink,.14))){g.FillPath(b,track);
                if(value>0){var saved=g.Save();g.SetClip(track);using(var fill=new SolidBrush(Accent))g.FillRectangle(fill,0,0,(int)Math.Round(Width*value/100.0),Height);g.Restore(saved);}
            }
        }
    }
    sealed class RoundedAction:Button{
        readonly bool Primary,CloseAction;bool over,pressed;
        public RoundedAction(string text,bool primary,bool close=false){
            Text=text;Primary=primary;CloseAction=close;FlatStyle=FlatStyle.Flat;FlatAppearance.BorderSize=0;
            BackColor=Bg;ForeColor=Ink;Font=new Font("Segoe UI Semibold",10);Cursor=Cursors.Hand;
            SetStyle(ControlStyles.UserPaint|ControlStyles.OptimizedDoubleBuffer|ControlStyles.AllPaintingInWmPaint,true);
            if(close){AccessibleName="Close setup";AccessibleDescription="Closes the installer";TabStop=true;}
        }
        protected override void OnMouseEnter(EventArgs e){over=Enabled;Invalidate();base.OnMouseEnter(e);}
        protected override void OnMouseLeave(EventArgs e){over=false;pressed=false;Invalidate();base.OnMouseLeave(e);}
        protected override void OnMouseDown(MouseEventArgs e){if(e.Button==MouseButtons.Left)pressed=true;Invalidate();base.OnMouseDown(e);}
        protected override void OnMouseUp(MouseEventArgs e){pressed=false;Invalidate();base.OnMouseUp(e);}
        protected override void OnGotFocus(EventArgs e){Invalidate();base.OnGotFocus(e);}
        protected override void OnLostFocus(EventArgs e){pressed=false;Invalidate();base.OnLostFocus(e);}
        protected override void OnKeyDown(KeyEventArgs e){if(e.KeyCode==Keys.Space||e.KeyCode==Keys.Enter)pressed=true;Invalidate();base.OnKeyDown(e);}
        protected override void OnKeyUp(KeyEventArgs e){pressed=false;Invalidate();base.OnKeyUp(e);}
        protected override void OnEnabledChanged(EventArgs e){Invalidate();base.OnEnabledChanged(e);}
        protected override void OnPaint(PaintEventArgs e){
            var g=e.Graphics;g.SmoothingMode=SmoothingMode.AntiAlias;g.Clear(Bg);
            Color fill=CloseAction?Bg:Primary?Accent:Card;Color ink=CloseAction?Muted:Primary?AccentInk:Ink;
            if(!Enabled){fill=Mix(Card,Bg,.45);ink=Mix(Muted,Bg,.35);}
            else if(CloseAction&&over){fill=pressed?Hex(0xad2634):Hex(0xd83b4e);ink=Color.White;}
            else if(over||pressed){fill=Mix(fill,Primary?AccentInk:Ink,pressed?.20:.11);if(Primary)ink=Contrast(fill,Color.Black)>=Contrast(fill,Color.White)?Color.Black:Color.White;}
            var r=new Rectangle(1,1,Width-3,Height-3);

            using(var shape=Round(r,CloseAction?9:10))using(var b=new SolidBrush(fill)){g.FillPath(b,shape);if(!Primary&&!CloseAction){using(var p=new Pen(over?Mix(Border,Ink,.22):Border))g.DrawPath(p,shape);}}
            if(CloseAction){using(var p=new Pen(ink,1.7f)){float x=Width/2f,y=Height/2f;g.DrawLine(p,x-5,y-5,x+5,y+5);g.DrawLine(p,x+5,y-5,x-5,y+5);}}
            else{TextRenderer.DrawText(g,Text,Font,r,ink,TextFormatFlags.HorizontalCenter|TextFormatFlags.VerticalCenter|TextFormatFlags.SingleLine|TextFormatFlags.NoPadding);}
            if(Focused&&ShowFocusCues)ControlPaint.DrawFocusRectangle(g,new Rectangle(4,4,Width-8,Height-8),ink,fill);
        }
    }
    static Button Action(string text,int x,int y,int w,bool primary){
        return new RoundedAction(text,primary){Left=x,Top=y,Width=w,Height=40};
    }

    static SetupForm CreateStyledDialog(string title,string message,bool confirmation,string primary){
        var f=new SetupForm{Text=title,BackColor=Bg,ForeColor=Ink,Font=new Font("Segoe UI",10),ClientSize=new Size(530,243),FormBorderStyle=FormBorderStyle.None,MaximizeBox=false,MinimizeBox=false,StartPosition=FormStartPosition.CenterParent,AutoScaleMode=AutoScaleMode.Dpi};
        f.ShowInTaskbar=false;f.Icon=Icon.ExtractAssociatedIcon(Exe);f.HandleCreated+=(s,e)=>Chrome(f);
        f.Shown+=(s,e)=>{int dx=f.Width-f.ClientSize.Width,dy=f.Height-f.ClientSize.Height;if(dx>0||dy>0)f.Size=new Size(f.Width+dx,f.Height+dy);};
        var picture=new PictureBox{Left=26,Top=24,Width=44,Height=44,SizeMode=PictureBoxSizeMode.StretchImage,Image=f.Icon.ToBitmap()};f.Controls.Add(picture);
        f.Controls.Add(Label(title,84,24,389,38,18,Ink,true));
        var close=new RoundedAction("",false,true){Left=474,Top=15,Width=38,Height=30};f.Controls.Add(close);
        var body=Label(message,29,83,472,88,10,Muted);f.Controls.Add(body);
        f.Controls.Add(new Panel{Left=28,Top=177,Width=474,Height=1,BackColor=Border});
        var yes=Action(primary,365,190,136,true);f.Controls.Add(yes);
        var no=Action("Cancel",243,190,112,false);no.Visible=confirmation;f.Controls.Add(no);
        close.Click+=(s,e)=>{f.DialogResult=DialogResult.Cancel;f.Close();};
        no.Click+=(s,e)=>{f.DialogResult=DialogResult.Cancel;f.Close();};
        yes.Click+=(s,e)=>{f.DialogResult=confirmation?DialogResult.Yes:DialogResult.OK;f.Close();};
        f.AcceptButton=confirmation?no:yes;f.CancelButton=confirmation?no:close;
        f.RegisterDragSurface(f);return f;
    }
    static DialogResult StyledDialog(Form owner,string title,string message,bool confirmation,string primary){
        using(var dialog=CreateStyledDialog(title,message,confirmation,primary)){
            if(owner==null){dialog.StartPosition=FormStartPosition.CenterScreen;return dialog.ShowDialog();}
            return dialog.ShowDialog(owner);
        }
    }
    static Form CreateWizard(bool preview,Func<string,InstallInfo> installedCheck=null){
        var f=new SetupForm{Text="HyperMedia Setup",BackColor=Bg,ForeColor=Ink,Font=new Font("Segoe UI",10),ClientSize=new Size(700,481),FormBorderStyle=FormBorderStyle.None,MaximizeBox=false,MinimizeBox=false,StartPosition=FormStartPosition.CenterScreen,AutoScaleMode=AutoScaleMode.Dpi};
        f.Shown+=(s,e)=>{int dx=f.Width-f.ClientSize.Width,dy=f.Height-f.ClientSize.Height;if(dx>0||dy>0)f.Size=new Size(f.Width+dx,f.Height+dy);}; // compensate for the actual fixed border once
        f.Icon=Icon.ExtractAssociatedIcon(Exe);f.HandleCreated+=(s,e)=>Chrome(f);
        var top=new Panel{Left=3,Top=3,Width=694,Height=81,BackColor=Bg};
        var logo=new PictureBox{Left=25,Top=15,Width=48,Height=48,SizeMode=PictureBoxSizeMode.StretchImage,Image=f.Icon.ToBitmap()};
        var title=Label("HyperMedia",85,9,430,39,25,Ink,true);
        var version=Label("SETUP  /  "+Version,87,51,460,22,9,Muted,true);
        var close=new RoundedAction("",false,true){Left=645,Top=9,Width=42,Height=31};
        top.Controls.Add(logo);top.Controls.Add(title);top.Controls.Add(version);top.Controls.Add(close);f.Controls.Add(top);
        
        close.Click+=(s,e)=>f.Close();
        f.Controls.Add(Label("Installation",28,95,640,32,17,Ink,true));
        f.Controls.Add(Label("Choose where HyperMedia should be installed.",29,130,642,24,10,Muted));
        var app=new ChoiceCard("Windows application","Start menu access, Windows uninstall, and optional file associations.","RECOMMENDED",false){Left=28,Top=163,Width=644,Height=111,Chosen=true};
        var addon=new ChoiceCard("RustyFiles add-on",AddonAvailable?"Local add-on store entry and launch shortcut. Built-in Spacebar preview remains unchanged.":"Unavailable until RustyFiles supports external preview integration.",AddonAvailable?"EXPERIMENTAL":"UNAVAILABLE",true){Left=28,Top=287,Width=644,Height=120,Enabled=AddonAvailable,TabStop=AddonAvailable,Cursor=AddonAvailable?Cursors.Hand:Cursors.Default};
        string mode="app";
        Func<string,InstallInfo> installed=installedCheck??(preview?(Func<string,InstallInfo>)(m=>new InstallInfo(InstallState.Missing)):InspectInstalled);
        var desktop=new DesktopOption{Left=270,Top=13,Width=190,Height=30,Checked=false};app.Controls.Add(desktop);
        var uninstall=Action("Uninstall",306,427,112,false);
        f.Controls.Add(app);f.Controls.Add(addon);
        const string idleText="Per-user install  •  no admin  •  your defaults remain yours.";
        var info=Label(idleText,29,436,385,34,9,Muted);f.Controls.Add(info);
        var line=new Panel{Left=28,Top=419,Width=644,Height=1,BackColor=Border};f.Controls.Add(line);
        var progress=new ThemeProgress{Left=29,Top=463,Width=268,Height=9,Visible=false};f.Controls.Add(progress);
        var cancel=Action("Cancel",425,427,108,false);var install=Action("Install",545,427,127,true);
        f.Controls.Add(uninstall);f.Controls.Add(cancel);f.Controls.Add(install);f.AcceptButton=install;f.CancelButton=cancel;
        Action refresh=()=>{
            var found=installed(mode);install.Text=found.Action;uninstall.Visible=found.Installed;
            info.Width=found.Installed?268:385;desktop.Enabled=mode=="app"&&(found.State==InstallState.Missing||found.State==InstallState.Update||found.State==InstallState.Repair);
            install.Enabled=found.State!=InstallState.Unsafe;uninstall.Enabled=found.State!=InstallState.Unsafe;
            cancel.Enabled=app.Enabled=close.Enabled=true;addon.Enabled=AddonAvailable;
            if(found.Installed&&!progress.Visible){
                info.Text="Installed: "+(String.IsNullOrEmpty(found.Version)?"unknown":found.Version)+(String.IsNullOrEmpty(found.Detail)?"":"\n"+found.Detail);
                info.ForeColor=Muted;
            }
        };
        Action resetFooter=()=>{progress.Visible=false;info.Top=436;info.ForeColor=Muted;info.Text=idleText;};
        app.Click+=(s,e)=>{mode="app";app.Chosen=true;addon.Chosen=false;resetFooter();refresh();};
        addon.Click+=(s,e)=>{if(!AddonAvailable||!addon.Enabled)return;mode="addon";addon.Chosen=true;app.Chosen=false;resetFooter();refresh();};
        refresh();
        uninstall.Click+=(s,e)=>{
            if(preview||!installed(mode).Installed||installed(mode).State==InstallState.Unsafe)return;
            try{Uninstall(mode,f);resetFooter();refresh();if(!installed(mode).Installed)info.Text="HyperMedia removed. Personal settings kept.";}
            catch(Exception ex){StyledDialog(f,"Uninstall incomplete",ex.Message,false,"OK");refresh();}
        };
        cancel.Click+=(s,e)=>f.Close();install.Click+=(s,e)=>{
            if(preview)return;
            var found=installed(mode);if(found.State==InstallState.Unsafe)return;if(found.State==InstallState.Open){
                try{OpenInstalled(mode);f.Close();}catch(Exception ex){StyledDialog(f,"Unable to open HyperMedia",ex.Message,false,"OK");refresh();}return;
            }
            if(found.Installed&&!String.IsNullOrEmpty(found.Path)){try{CheckClosed(found.Path);}catch(Exception ex){StyledDialog(f,"Close HyperMedia first",ex.Message,false,"OK");return;}}
            bool makeDesktop=mode=="app"&&desktop.Checked;string installMode=mode;
            install.Enabled=false;cancel.Enabled=false;close.Enabled=false;app.Enabled=addon.Enabled=false;desktop.Enabled=false;uninstall.Enabled=false;
            info.Text="Preparing installation...";info.Top=426;progress.Value=0;progress.Visible=true;f.UseWaitCursor=true;
            var worker=new System.ComponentModel.BackgroundWorker{WorkerReportsProgress=true};
            worker.DoWork+=(sender,job)=>job.Result=Install(installMode,makeDesktop,(value,status)=>worker.ReportProgress(value,status));
            worker.ProgressChanged+=(sender,job)=>{progress.Value=job.ProgressPercentage;info.Text=(string)job.UserState+"  "+job.ProgressPercentage+"%";};
            worker.RunWorkerCompleted+=(sender,job)=>{
                f.UseWaitCursor=false;refresh();
                if(job.Error!=null){resetFooter();StyledDialog(f,"Installation incomplete",job.Error.Message,false,"OK");info.Text="Please resolve the error and retry.";}
                else{progress.Value=100;info.Text=installMode=="app"?"Installed. Ready to open.":"Add-on installed. Ready to open.";info.ForeColor=Ink;}
            };worker.RunWorkerAsync();
        };
        f.Activated+=(s,e)=>{if(!f.UseWaitCursor)refresh();};
        f.FormClosing+=(s,e)=>{if(f.UseWaitCursor)e.Cancel=true;};f.RegisterDragSurface(f);return f;
    }
    static void Wizard(){Application.EnableVisualStyles();Application.SetCompatibleTextRenderingDefault(false);Appearance();Application.Run(CreateWizard(false));}
    [STAThread] static int Main(string[] args){
        try{
                                    if(args.Length==2&&args[0]=="--verify-controls"){
                string output=Path.GetFullPath(args[1]);Guard(Path.GetTempPath(),output);
                Application.EnableVisualStyles();Application.SetCompatibleTextRenderingDefault(false);Appearance();
                using(var form=CreateWizard(true)){
                    form.ShowInTaskbar=false;form.Opacity=0;form.Show();Application.DoEvents();
                    if(form.FormBorderStyle!=FormBorderStyle.None)throw new IOException("Native caption still enabled.");
                    var setupForm=(SetupForm)form;
                    if(!setupForm.DragCoverage(form)||!setupForm.DraggableAt(new Point(10,100))||!setupForm.DraggableAt(new Point(40,445))||setupForm.DraggableAt(new Point(650,447))||setupForm.DraggableAt(new Point(320,200))||setupForm.DraggableAt(new Point(665,27)))throw new IOException("Drag surface coverage or button exclusion failed: "+setupForm.DragCoverage(form)+"/"+setupForm.DraggableAt(new Point(10,100))+"/"+setupForm.DraggableAt(new Point(40,445))+"/"+setupForm.DraggableAt(new Point(650,447))+"/"+setupForm.DraggableAt(new Point(320,200))+"/"+setupForm.DraggableAt(new Point(665,27)));
                    int border;
                    int borderHr=DwmGetWindowAttribute(form.Handle,34,out border,4);
                    if(borderHr>=0&&(!setupForm.NativeOutline||border!=SetupForm.NativeBorderColor))throw new IOException("Native border color did not apply.");if(form.ClientSize!=new Size(700,481))throw new IOException("Native framing altered client size: "+form.ClientSize);if(form.Width-form.ClientSize.Width>2||form.Height-form.ClientSize.Height>2)throw new IOException("Native outline is more than one pixel per edge: "+form.Size+" / "+form.ClientSize);
                    Point original=form.Location;
                    for(int pos=0;pos<32;pos++){form.Location=new Point(original.X+(pos%2==0?1:-1)*((pos%8)*19),original.Y+(pos%3==0?-1:1)*((pos%5)*13));Application.DoEvents();if(borderHr>=0&&(DwmGetWindowAttribute(form.Handle,34,out border,4)<0||border!=SetupForm.NativeBorderColor))throw new IOException("Native border changed during movement.");if(pos%4==0)setupForm.VerifyOutline();}
                    form.Location=original;
                    setupForm.VerifyOutline();
                    ChoiceCard first=null,second=null;RoundedAction close=null;DesktopOption desktop=null;ThemeProgress progress=null;
                    foreach(Control c in form.Controls){
                        if(c is ThemeProgress)progress=(ThemeProgress)c;var card=c as ChoiceCard;if(card!=null){if(first==null)first=card;else second=card;}
                        foreach(Control child in c.Controls){var action=child as RoundedAction;if(action!=null&&action.AccessibleName=="Close setup")close=action;if(child is DesktopOption)desktop=(DesktopOption)child;}
                    }
                    if(first==null||second==null||close==null||!first.Chosen||second.Chosen)throw new IOException("Invalid initial controls.");
                    if(desktop==null||progress==null||desktop.Checked||!desktop.Enabled)throw new IOException("Invalid initial shortcut control.");
                    desktop.Checked=true;if(!desktop.Checked||!first.Chosen)throw new IOException("Shortcut option did not toggle independently.");
                    progress.Value=55;progress.Visible=true;using(var img=new Bitmap(progress.Width,progress.Height)){progress.DrawToBitmap(img,new Rectangle(0,0,img.Width,img.Height));if(img.GetPixel(progress.Width/4,progress.Height/2).ToArgb()!=Accent.ToArgb()||img.GetPixel(progress.Width*3/4,progress.Height/2).ToArgb()==Accent.ToArgb())throw new IOException("Progress accent fill incorrect.");}progress.Visible=false;
                    var click=typeof(Control).GetMethod("OnClick",BindingFlags.Instance|BindingFlags.NonPublic);
                    click.Invoke(second,new object[]{EventArgs.Empty});
                    if(!first.Chosen||second.Chosen||second.Enabled||second.TabStop||!desktop.Enabled)throw new IOException("Disabled add-on responded or exposed keyboard focus.");
                    click.Invoke(first,new object[]{EventArgs.Empty});
                    if(!first.Chosen||second.Chosen||!desktop.Enabled||!desktop.Checked)throw new IOException("Standalone selection failed.");
                    bool closed=false;form.FormClosed+=(s,e)=>closed=true;close.PerformClick();Application.DoEvents();
                    if(!closed)throw new IOException("Custom close failed.");
                }
                InstallState appFound=InstallState.Missing,addonFound=InstallState.Missing;
                using(var wizard=CreateWizard(true,m=>new InstallInfo(m=="app"?appFound:addonFound,"1.0.8-12345678"))){
                    wizard.Opacity=0;wizard.Show();Application.DoEvents();
                    var cards=new List<ChoiceCard>();Button primary=null,remove=null;
                    foreach(Control c in wizard.Controls){var card=c as ChoiceCard;if(card!=null)cards.Add(card);var b=c as Button;if(b!=null){if(b.Text=="Install"||b.Text=="Open")primary=b;if(b.Text=="Uninstall")remove=b;}}
                    if(cards.Count!=2||primary==null||remove==null||primary.Text!="Install"||remove.Visible)throw new IOException("Clean installation mode not detected.");
                    var click=typeof(Control).GetMethod("OnClick",BindingFlags.Instance|BindingFlags.NonPublic);
                    appFound=InstallState.Open;click.Invoke(cards[0],new object[]{EventArgs.Empty});if(primary.Text!="Open"||!remove.Visible)throw new IOException("Installed app did not switch to Open.");
                    click.Invoke(cards[1],new object[]{EventArgs.Empty});if(primary.Text!="Open"||!remove.Visible||!cards[0].Chosen||cards[1].Chosen||cards[1].Enabled)throw new IOException("Disabled add-on changed selection.");

                    appFound=InstallState.Missing;click.Invoke(cards[0],new object[]{EventArgs.Empty});if(primary.Text!="Install"||remove.Visible)throw new IOException("Removed app did not switch to Install.");
                    appFound=InstallState.Update;click.Invoke(cards[0],new object[]{EventArgs.Empty});if(primary.Text!="Update"||!remove.Visible)throw new IOException("Older app did not switch to Update.");
                    appFound=InstallState.Repair;click.Invoke(cards[0],new object[]{EventArgs.Empty});if(primary.Text!="Repair"||!remove.Visible)throw new IOException("Damaged app did not switch to Repair.");


                    appFound=InstallState.Open;click.Invoke(cards[0],new object[]{EventArgs.Empty});if(primary.Text!="Open")throw new IOException("Repaired app did not return to Open.");
                    wizard.Close();
                }
                foreach(bool confirm in new[]{true,false}){
                    using(var dialog=CreateStyledDialog(confirm?"Uninstall HyperMedia?":"Uninstalled","Your personal settings and files will be kept.",confirm,confirm?"Uninstall":"Done")){
                        dialog.Opacity=0;dialog.Show();Application.DoEvents();
                        Button affirmative=null,cancel=null;foreach(Control c in dialog.Controls){var b=c as Button;if(b!=null){if(b.Text=="Uninstall"||b.Text=="Done")affirmative=b;if(b.Text=="Cancel")cancel=b;}}
                        if(affirmative==null||cancel==null||cancel.Visible!=confirm||!dialog.DragCoverage(dialog))throw new IOException("Styled uninstall dialog controls invalid.");
                        if(confirm&&dialog.AcceptButton!=cancel)throw new IOException("Uninstall confirmation default must be Cancel.");
                        if(confirm)cancel.PerformClick();else affirmative.PerformClick();
                        if(dialog.DialogResult!=(confirm?DialogResult.Cancel:DialogResult.OK))throw new IOException("Styled uninstall dialog callback failed.");
                    }
                }
                using(var dialog=CreateStyledDialog("Uninstall HyperMedia?","Personal settings kept.",true,"Uninstall")){
                    dialog.Opacity=0;dialog.Show();Application.DoEvents();foreach(Control c in dialog.Controls){var b=c as Button;if(b!=null&&b.Text=="Uninstall"){b.PerformClick();break;}}
                    if(dialog.DialogResult!=DialogResult.Yes)throw new IOException("Explicit uninstall confirmation failed.");
                }
                WriteText(output,"PASS: mode-specific Install/Open/Update/Repair/Uninstall transitions verified; styled uninstall confirmation/cancel/Done and explicit confirmation tested without removing anything; borderless form, passive drag coverage with button exclusion, thin fixed native border geometry and DWM color verified through 32 alternating moves, client pixels exact at eight sampled positions without duplicate border, default standalone selection, optional desktop checkbox and add-on exclusion, themed progress pixel check, disabled add-on cannot be selected by simulated click, integrated close callback.");
                return 0;
            }
            if(args.Length==2&&args[0]=="--verify-materials"){
                string output=Path.GetFullPath(args[1]);Guard(Path.GetTempPath(),output);
                Application.EnableVisualStyles();Application.SetCompatibleTextRenderingDefault(false);Appearance();
                var report=new List<string>();
                using(var f=new Form()){
                    f.ShowInTaskbar=false;f.Opacity=0;f.CreateControl();
                    foreach(var material in new[]{"solid","mica","micaalt","acrylic","glass"}){
                        Backdrop=material;int hr=ApplyMaterial(f,false),actual;int read=DwmGetWindowAttribute(f.Handle,38,out actual,4);
                        report.Add(material+" requested="+Material(material)+" setHRESULT="+hr+" getHRESULT="+read+" actual="+actual);
                    }
                }
                WriteText(output,String.Join(Environment.NewLine,report));return 0;
            }
            if(args.Length==3&&args[0]=="--render-preview"){
                string output=Path.GetFullPath(args[1]);Guard(Path.GetTempPath(),output);
                Application.EnableVisualStyles();Application.SetCompatibleTextRenderingDefault(false);Appearance(args[2]=="current"?null:args[2]);
                using(var f=CreateWizard(true)){f.ShowInTaskbar=false;f.Opacity=0;f.Show();Application.DoEvents();using(var img=new Bitmap(f.ClientSize.Width,f.ClientSize.Height)){using(var g=Graphics.FromImage(img)){g.Clear(Bg);if(!((SetupForm)f).NativeOutline)SetupForm.PaintOutline(g,img.Width,img.Height);for(int index=f.Controls.Count-1;index>=0;index--){Control c=f.Controls[index];if(!c.Visible)continue;using(var b=new Bitmap(c.Width,c.Height)){c.DrawToBitmap(b,new Rectangle(0,0,b.Width,b.Height));g.DrawImageUnscaled(b,c.Left,c.Top);}} }img.Save(output);}f.Close();}return 0;
            }
            if(args.Length==2&&args[0]=="--verify-payload"){string root=Path.GetFullPath(args[1]);Guard(Path.GetTempPath(),root);if(Directory.Exists(root))throw new IOException("Verify folder already exists.");Extract(root);return 0;}
            if(args.Length==2&&args[0]=="--verify-modes"){
                string root=Path.GetFullPath(args[1]);Guard(Path.GetTempPath(),root);if(Directory.Exists(root))throw new IOException("Verify folder already exists.");
                Directory.CreateDirectory(root);TestMode=true;Local=root;AppRoot=Path.Combine(root,"HyperMedia");AddonRoot=Path.Combine(root,@"rustyfiles-addons\hypermedia");CatalogRoot=Path.Combine(root,"HyperMedia Add-on Catalog");Programs=Path.Combine(root,"Start");Desktop=Path.Combine(root,"Desktop");
                var reported=new List<int>();Install("app",false,(v,t)=>reported.Add(v));Install("addon");
                if(reported.Count<4||reported[0]!=2||reported[reported.Count-1]!=100||Directory.Exists(Desktop)||File.Exists(DesktopMarker))throw new IOException("Default shortcut or progress behavior incorrect.");
                for(int i=1;i<reported.Count;i++)if(reported[i]<reported[i-1])throw new IOException("Install progress went backward.");
                var app=Path.Combine(AppRoot,"app");var addon=Path.Combine(AddonRoot,Version);
                var expected=ParseBuild(ReadResource("CurrentBuild.json"));
                if(InspectOwned(AppRoot,app,Version,expected,Version).State!=InstallState.Open||InspectOwned(AddonRoot,addon,Version,expected,Version).State!=InstallState.Open)throw new IOException("Healthy installed detection failed.");
                var future=new Dictionary<string,object>(expected);future["sha256"]=new string('f',64);future["promoted_at"]="2099-01-01T00:00:00Z";
                if(InspectOwned(AppRoot,app,Version,future,"9.9.9-ffffffff").State!=InstallState.Update)throw new IOException("Older version update detection failed.");
                var old=new Dictionary<string,object>(expected);old["sha256"]=new string('a',64);old["promoted_at"]="2000-01-01T00:00:00Z";
                if(InspectOwned(AppRoot,app,Version,old,"0.1.0-aaaaaaaa").State!=InstallState.Open)throw new IOException("Newer installed version would be downgraded.");
                File.Delete(Path.Combine(app,PlayerName));
                if(InspectOwned(AppRoot,app,Version,expected,Version).State!=InstallState.Repair)throw new IOException("Missing branded player was not flagged for repair.");
                Install("app");
                if(InspectOwned(AppRoot,app,Version,expected,Version).State!=InstallState.Open)throw new IOException("Branded player repair failed.");
                File.Delete(Path.Combine(app,"hypermedia.exe"));
                if(InspectOwned(AppRoot,app,Version,expected,Version).State!=InstallState.Repair)throw new IOException("Missing core file was not flagged for repair.");
                Install("app");
                if(InspectOwned(AppRoot,app,Version,expected,Version).State!=InstallState.Open)throw new IOException("Repair did not restore the missing core file.");
                File.AppendAllText(Path.Combine(addon,"hypermedia.exe"),"corruption-test");
                if(InspectOwned(AddonRoot,addon,Version,expected,Version).State!=InstallState.Repair)throw new IOException("Damaged core file was not flagged for repair.");
                Install("addon");
                if(InspectOwned(AddonRoot,addon,Version,expected,Version).State!=InstallState.Open)throw new IOException("Add-on repair did not restore healthy state.");
                if(Hash(Path.Combine(app,PlayerName))!=Hash(Path.Combine(app,"directlook.exe"))||Hash(Path.Combine(addon,PlayerName))!=Hash(Path.Combine(addon,"directlook.exe")))throw new IOException("Branded player differs from verified executable.");
                if(Hash(Path.Combine(app,"directlook.exe"))!=Hash(Path.Combine(addon,"directlook.exe")))throw new IOException("Installed mode hashes differ.");
                var meta=Json.Deserialize<Dictionary<string,object>>(File.ReadAllText(Path.Combine(AddonRoot,"installed.json")));

                if((string)meta["exe"]!="hypermedia.exe"||(string)meta["version"]!=Version)throw new IOException("Incorrect add-on metadata.");
                var cat=Json.Deserialize<Dictionary<string,object>>(File.ReadAllText(Path.Combine(CatalogRoot,"addons.json")));
                int count=0;foreach(var raw in (System.Collections.IEnumerable)cat["addons"]){var a=(Dictionary<string,object>)raw;if((string)a["id"]=="hypermedia"){count++;var files=(Dictionary<string,object>)a["files"];var file=(Dictionary<string,object>)files["x64"];if(Hash((string)file["url"])!=(string)file["sha256"])throw new IOException("Catalog ZIP hash mismatch.");}}
                if(count!=1)throw new IOException("Missing or duplicate local entry.");
                // Check same-version reinstall, owned-folder deletion, and preservation of state.
                string state=Path.Combine(AppRoot,"user-settings-test.txt");WriteText(state,"keep");
                Directory.CreateDirectory(Desktop);string foreign=Path.Combine(Desktop,"HyperMedia.lnk");WriteText(foreign,"untouched");
                Install("app",true);string own=Path.Combine(Desktop,"HyperMedia (app).lnk"),target=Path.Combine(app,"hypermedia.exe");
                if(!ShortcutMatches(own,target)||File.ReadAllText(foreign)!="untouched")throw new IOException("Optional desktop shortcut or conflict handling failed.");
                Install("app",false);if(!ShortcutMatches(own,target))throw new IOException("Reinstall removed an existing shortcut.");
                RemoveDesktopShortcut(target);if(File.Exists(own)||File.Exists(DesktopMarker)||File.ReadAllText(foreign)!="untouched")throw new IOException("Owned desktop shortcut cleanup failed.");
                RemoveOwned(AppRoot,app);
                string savedCatalogHelper=Path.Combine(CatalogRoot,"HyperMedia Maintenance.exe");
                RemoveCatalogMaintenance(Hash(Path.Combine(addon,"HyperMedia Maintenance.exe")));
                if(File.Exists(savedCatalogHelper))throw new IOException("Catalog maintenance cleanup failed.");
                string foreignVersion=Path.Combine(AddonRoot,"unrelated");Directory.CreateDirectory(foreignVersion);WriteText(Path.Combine(foreignVersion,"keep.txt"),"keep");
                string older=Path.Combine(AddonRoot,"1.0.0-12345678");Directory.CreateDirectory(older);WriteText(Path.Combine(older,".hypermedia-setup"),"owned");
                RemoveOwnedAddonVersions(AddonRoot);if(Directory.Exists(older)||!File.Exists(Path.Combine(foreignVersion,"keep.txt")))throw new IOException("Add-on ownership cleanup failed.");
                if(!File.Exists(state)||Directory.Exists(app)||Directory.Exists(addon))throw new IOException("Failed removal or state preservation.");
                WriteText(Path.Combine(root,"PASS.txt"),"Standalone and add-on installation layout, checksums, local manifest and owned removal passed. Registry and Start menu shortcuts intentionally skipped; desktop opt-in, conflict protection, owned shortcut/add-on/catalog cleanup and real install progress checked in temporary profile. Healthy/older/newer/missing/corrupt core detection and repairs passed.");
                return 0;
            }
            if(args.Length==1&&args[0]=="--open-catalog"){OpenCatalog();return 0;}
            if(args.Length==2&&args[0]=="--uninstall"&&(args[1]=="app"||args[1]=="addon")){
                Application.EnableVisualStyles();Application.SetCompatibleTextRenderingDefault(false);Appearance();
                try{Uninstall(args[1]);}catch(Exception ex){StyledDialog(null,"Uninstall incomplete",ex.Message,false,"OK");return 1;}return 0;
            }
            if(args.Length==3&&args[0]=="--finish-catalog-remove"){
                int parent=Int32.Parse(args[1]);string expected=args[2];if(!Regex.IsMatch(expected,@"^[a-fA-F0-9]{64}$")||!Hash(Exe).Equals(expected,StringComparison.OrdinalIgnoreCase))throw new IOException("Unexpected catalog helper.");
                try{Process.GetProcessById(parent).WaitForExit(30000);}catch(ArgumentException){}
                string path=Path.Combine(CatalogRoot,"HyperMedia Maintenance.exe");Guard(CatalogRoot,path);
                if(File.Exists(path)&&Hash(path).Equals(expected,StringComparison.OrdinalIgnoreCase))File.Delete(path);
                if(Directory.Exists(CatalogRoot)&&Directory.GetFileSystemEntries(CatalogRoot).Length==0)Directory.Delete(CatalogRoot);
                return 0;
            }
            if(args.Length==3&&args[0]=="--finish-remove"){
                string dest=Path.GetFullPath(args[1]);if(!dest.Equals(Path.Combine(AppRoot,"app"),StringComparison.OrdinalIgnoreCase))throw new IOException("Invalid removal path.");
                try{Process.GetProcessById(Int32.Parse(args[2])).WaitForExit(30000);}catch(ArgumentException){}RemoveOwned(AppRoot,dest);return 0;
            }
            Wizard();return 0;
        }catch(Exception e){if(args.Length==2&&args[0].StartsWith("--verify-")){try{var d=Path.GetFullPath(args[1]);Guard(Path.GetTempPath(),d);if(Directory.Exists(d))WriteText(Path.Combine(d,"ERROR.txt"),e.ToString());else WriteText(d+".error.txt",e.ToString());}catch{}return 1;}MessageBox.Show(e.Message,"HyperMedia Setup",MessageBoxButtons.OK,MessageBoxIcon.Error);return 1;}
    }
}









