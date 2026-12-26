using System;
using System.IO;
using System.Text;
static class LauncherProbe {
    static int Main(string[] args){
        File.WriteAllLines("launcher-probe.txt",new[]{String.Join("\n",args),Environment.CurrentDirectory,Environment.GetEnvironmentVariable("RUSTYFILES_CONFIG_DIR"),Environment.GetEnvironmentVariable("RUSTYFILES_LOOK_INSTANCE"),Environment.GetEnvironmentVariable("DIRECTLOOK_MEDIA_APPEARANCE_DIR")},Encoding.UTF8);
        return 0;
    }
}