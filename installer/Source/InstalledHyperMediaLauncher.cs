using System;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Text;
using System.Windows.Forms;
[assembly:AssemblyTitle("HyperMedia")]
[assembly:AssemblyProduct("HyperMedia")]
[assembly:AssemblyVersion("1.0.8.0")]
static class HyperMediaLauncher {
    // Escape individual argv entries according to Windows command-line rules.
    static string Quote(string a) {
        var result=new StringBuilder("\"");int slash=0;
        foreach(char c in a){
            if(c=='\\'){slash++;continue;}
            if(c=='"'){result.Append('\\',slash*2+1);result.Append(c);}
            else{result.Append('\\',slash);result.Append(c);}
            slash=0;
        }
        result.Append('\\',slash*2);result.Append('"');return result.ToString();
    }
    [STAThread] static int Main(string[] args){
        try{
            string dir=Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location);
            string exe=Path.Combine(dir,"HyperMedia Player.exe");
            if(!File.Exists(exe))throw new FileNotFoundException("The installed HyperMedia program is missing. Please run HyperMedia Setup again.",exe);
            string root=Path.GetDirectoryName(dir);
            var p=new ProcessStartInfo(exe){UseShellExecute=false,CreateNoWindow=true,WorkingDirectory=dir};
            var command=new StringBuilder("--media");
            foreach(string a in args)command.Append(' ').Append(Quote(a));
            p.Arguments=command.ToString();
            string appearance=Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
            p.EnvironmentVariables["DIRECTLOOK_MEDIA_APPEARANCE_DIR"]=Path.Combine(appearance,"rustyfiles");
            // Match the existing --media-default-open route, but keep state outside the removable app folder.
            p.EnvironmentVariables["RUSTYFILES_CONFIG_DIR"]=Path.Combine(root,@"media-ui\format-support\state");
            p.EnvironmentVariables["RUSTYFILES_INSTANCE"]="directlook-format-support-files";
            p.EnvironmentVariables["RUSTYFILES_LOOK_INSTANCE"]="directlook-format-support-preview";
            p.EnvironmentVariables["RUSTYFILES_DIALOG_OFF"]="1";
            p.EnvironmentVariables.Remove("DIRECTLOOK_MEDIA_REFERENCE_STYLE");
            p.EnvironmentVariables.Remove("DIRECTLOOK_MEDIA_TEST_LIBRARY");
            using(var child=Process.Start(p)){}
            return 0;
        }catch(Exception e){MessageBox.Show(e.Message,"HyperMedia",MessageBoxButtons.OK,MessageBoxIcon.Error);return 1;}
    }
}